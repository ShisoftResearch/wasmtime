//! Offset encoding for the ordinary parser oracle. This is image construction,
//! not a production graph publisher. Every symbolic source gets its own real
//! native reservation, preserving the existing per-body corruption isolation.
//! Bodies are serialized once before any LP, and never rewritten afterward.
use super::*;
use crate::runtime::transaction::persist::{
    DurableDataRecordPointer, PendingPublication, encode_data_record, test_support,
};
use crate::runtime::vm::block_region::direct_append::DirectRecordBatch;

#[derive(Default)]
pub(super) struct DirectFixture {
    // Updated only AFTER the real final LP. Provisional sources never enter it.
    committed: BTreeMap<u64, (u32, String)>,
    // Explicit raw structural targets without an ordinary LP. This separate
    // map is never a committed-object candidate, version floor, or root.
    unpublished: BTreeMap<u64, DurableDataRecordPointer>,
    active: BTreeMap<u64, DurableDataRecordPointer>,
    pending_roots: Vec<NativeRoot>,
    roots: BTreeMap<String, NativeRoot>,
}

#[derive(Clone)]
struct NativeRoot {
    key: String,
    version: u32,
    location: DataRecordLocation,
    generation: u32,
    bytes: Vec<u8>,
}

fn pointer(stored: &Stored) -> DurableDataRecordPointer {
    DurableDataRecordPointer {
        chunk_start_block: stored.location.chunk_start_block,
        data_block: stored.location.data_block,
        data_offset: stored.location.data_offset,
        data_block_generation: stored.generation,
        durable_region_index: 0,
    }
}

fn draft(entry: &Value) -> Result<PendingPublication> {
    let object = field(entry, "object")?;
    let id = number(field(object, "id")?)?;
    let version = version(field(object, "version")?)?;
    let (domain, layout) = match (
        text(field(object, "kind")?)?,
        text(field(object, "layout")?)?,
    ) {
        ("struct", "node") => (PackedGranuleDomain::TStruct, TypeLayoutId::DEFAULT_STRUCT),
        ("array", "array") => (PackedGranuleDomain::TArray, TypeLayoutId::DEFAULT_ARRAY),
        _ => bail!("unsupported adapter feature: object layout/kind"),
    };
    let mut slots = Vec::new();
    for value in list(field(object, "values")?)? {
        slots.push(ObjectValue::I64(
            value.as_i64().context("adapter scalar exceeds i64")?,
        ));
    }
    for value in list(field(object, "refs")?)? {
        slots.push(ObjectValue::Ref(
            optional_id(value)?.map(|object_index| ObjectId { object_index }),
        ));
    }
    let payload = if domain == PackedGranuleDomain::TStruct {
        ObjectPayload::Struct(slots)
    } else {
        ObjectPayload::Array(slots)
    };
    PendingPublication::persistent_object(
        domain,
        id,
        version,
        layout.get(),
        encode_object_record_for_test(id, version, layout.get(), &payload)?,
    )
}

/// Derive explicit no-LP structural targets from INPUT events only. Neither
/// expected results nor final damaged bodies participate in fixture construction.
/// No allocation occurs in a resolver or as a response to a runtime failure.
pub(super) fn unpublished_target_ids(history: &Value) -> Result<BTreeSet<u64>> {
    let mut declared = BTreeSet::new();
    let mut referenced = BTreeSet::new();
    for event in list(field(history, "events")?)? {
        for entry in list(field(event, "entries")?)? {
            let refs = match text(field(entry, "type")?)? {
                "object" => {
                    let object = field(entry, "object")?;
                    declared.insert(number(field(object, "id")?)?);
                    list(field(object, "refs")?)?
                }
                "root" => list(field(entry, "values")?)?,
                _ => continue,
            };
            for value in refs {
                if let Some(id) = optional_id(value)? {
                    referenced.insert(id);
                }
            }
        }
    }
    Ok(referenced.difference(&declared).copied().collect())
}

struct Reserved {
    token: String,
    object: Value,
    draft: PendingPublication,
    batch: DirectRecordBatch,
    pointer: DurableDataRecordPointer,
}

impl Workload {
    fn reserve_direct(
        &mut self,
        publication: &PendingPublication,
    ) -> Result<(DirectRecordBatch, DurableDataRecordPointer)> {
        self.data_serial = self
            .data_serial
            .checked_add(1)
            .context("adapter data stream overflow")?;
        ensure!(
            self.data_serial < 0x0fff_0000,
            "adapter data stream namespace exhausted"
        );
        let stream = self.region.stream_cursor(0x4000_0000 | self.data_serial);
        let length = encode_data_record(publication)?.len();
        let batch = self.region.prepare_direct_records(stream, &[length])?;
        let location = batch.locations()[0];
        let pointer = DurableDataRecordPointer {
            chunk_start_block: location.chunk_start_block,
            data_block: location.data_block,
            data_offset: location.data_offset,
            data_block_generation: batch.generations()[0],
            durable_region_index: 0,
        };
        Ok((batch, pointer))
    }

    /// Called explicitly by run_history, BEFORE processing any transaction.
    /// A missing committed child (e.g. 999) may have allocated typed bytes but
    /// still has no ordinary publication authority. Physical dangling-target
    /// faults remain separate, in damage_bodies; this helper never repairs them.
    pub(super) fn write_unpublished_target(&mut self, id: u64) -> Result<()> {
        ensure!(
            !self.direct.unpublished.contains_key(&id),
            "duplicate explicit unpublished target"
        );
        let layout = TypeLayoutId::DEFAULT_STRUCT;
        let publication = PendingPublication::persistent_object(
            PackedGranuleDomain::TStruct,
            id,
            1,
            layout.get(),
            encode_object_record_for_test(id, 1, layout.get(), &ObjectPayload::Struct(vec![]))?,
        )?;
        let (batch, at) = self.reserve_direct(&publication)?;
        let encoded =
            test_support::encode_persisted_publications_for_test(&[publication], &[at], |_| {
                bail!("explicit orphan has no references")
            })?;
        let bytes = encode_data_record(&encoded[0])?;
        let locations = self.region.write_direct_records(batch, &[bytes])?;
        ensure!(
            locations[0].data_block == at.data_block && locations[0].data_offset == at.data_offset,
            "unpublished target reservation changed"
        );
        self.direct.unpublished.insert(id, at);
        Ok(())
    }

    pub(super) fn prepare_direct_transaction(&mut self, event: &Value) -> Result<()> {
        self.direct.pending_roots.clear();
        let mut active = self.direct.unpublished.clone();
        for (&id, (_, token)) in &self.direct.committed {
            active.insert(id, pointer(&self.sources[token]));
        }
        let mut current = BTreeMap::new();
        let mut reserved = Vec::new();
        let mut tokens = BTreeSet::new();
        for entry in list(field(event, "entries")?)? {
            if text(field(entry, "type")?)? != "object" {
                continue;
            }
            let publication = draft(entry)?;
            let object = field(entry, "object")?;
            let id = number(field(object, "id")?)?;
            let source = field(entry, "source")?;
            ensure!(
                number(field(source, "region")?)? == 0,
                "unsupported adapter feature: multiple regions"
            );
            let token = serde_json::to_string(source)?;
            if !tokens.insert(token.clone()) {
                continue;
            }
            let at = if let Some(stored) = self.sources.get(&token) {
                ensure!(
                    stored.object == *object,
                    "unsupported adapter feature: symbolic source reused with different contents"
                );
                // Reuse the original bytes EXACTLY, including their original
                // physical edges. A later event cannot silently reserialize them.
                pointer(stored)
            } else {
                let (batch, at) = self.reserve_direct(&publication)?;
                reserved.push(Reserved {
                    token,
                    object: object.clone(),
                    draft: publication,
                    batch,
                    pointer: at,
                });
                at
            };
            ensure!(
                current.insert(id, at).is_none(),
                "unsupported adapter feature: multiple object versions in one direct batch"
            );
            active.insert(id, at);
        }
        let drafts = reserved.iter().map(|r| r.draft.clone()).collect::<Vec<_>>();
        let assigned = reserved.iter().map(|r| r.pointer).collect::<Vec<_>>();
        let encoded = test_support::encode_persisted_publications_for_test(
            &drafts,
            &assigned,
            |id| {
                active.get(&id.object_index).copied().context("adapter direct target needs same-transaction, prior committed, or explicitly unpublished source")
            },
        )?;
        for (r, encoded) in reserved.into_iter().zip(encoded) {
            let bytes = encode_data_record(&encoded)?;
            let locations = self
                .region
                .write_direct_records(r.batch, core::slice::from_ref(&bytes))?;
            let location = locations[0];
            ensure!(
                location.data_block == r.pointer.data_block
                    && location.data_offset == r.pointer.data_offset,
                "adapter direct destination changed"
            );
            self.sources.insert(
                r.token,
                Stored {
                    location,
                    generation: r.pointer.data_block_generation,
                    bytes,
                    object: r.object,
                },
            );
        }
        self.direct.active = active;
        Ok(())
    }

    pub(super) fn direct_object_publication(&self, entry: &Value) -> Result<Option<TxLogEntry>> {
        let publication = draft(entry)?;
        let token = serde_json::to_string(field(entry, "source")?)?;
        let stored = self
            .sources
            .get(&token)
            .context("adapter object body was not reserved")?;
        ensure!(
            stored.object == *field(entry, "object")?,
            "adapter reserved object identity changed"
        );
        let mut log = TxLogEntry::new(
            publication.logical_id,
            publication.version,
            0,
            stored.location.data_block,
            stored.location.data_offset,
        );
        log.set_data_block_generation(stored.generation)?;
        Ok(Some(log))
    }

    pub(super) fn direct_root_payload(&self, values: &[Value]) -> Result<Vec<u8>> {
        let slots = values
            .iter()
            .map(|value| {
                optional_id(value)?
                    .map(|id| {
                        let at = self
                            .direct
                            .active
                            .get(&id)
                            .copied()
                            .context("adapter root has no exact physical target")?;
                        Ok((ObjectId { object_index: id }, at))
                    })
                    .transpose()
            })
            .collect::<Result<Vec<_>>>()?;
        test_support::encode_root_slots_for_test(&slots)
    }

    pub(super) fn direct_commit(&mut self, event: &Value) -> Result<()> {
        for entry in list(field(event, "entries")?)? {
            if text(field(entry, "type")?)? != "object" {
                continue;
            }
            let object = field(entry, "object")?;
            let id = number(field(object, "id")?)?;
            let version = version(field(object, "version")?)?;
            let token = serde_json::to_string(field(entry, "source")?)?;
            if self
                .direct
                .committed
                .get(&id)
                .is_none_or(|(previous, _)| version > *previous)
            {
                self.direct.committed.insert(id, (version, token));
            }
        }
        for root in self.direct.pending_roots.drain(..) {
            if self
                .direct
                .roots
                .get(&root.key)
                .is_none_or(|old| old.version < root.version)
            {
                self.direct.roots.insert(root.key.clone(), root);
            }
        }
        self.direct.active.clear();
        Ok(())
    }

    pub(super) fn note_root_publication(
        &mut self,
        entry: &Value,
        location: DataRecordLocation,
        generation: u32,
        bytes: &[u8],
    ) -> Result<()> {
        self.direct.pending_roots.push(NativeRoot {
            key: text(field(entry, "key")?)?.to_owned(),
            version: version(field(entry, "version")?)?,
            location,
            generation,
            bytes: bytes.to_vec(),
        });
        Ok(())
    }

    /// Verify the exact writer output before damage. This grants no commitment
    /// or production authority; it prevents fixture construction faults from
    /// being relabeled as the later intentional body corruption.
    pub(super) fn validate_before_damage(&self) -> Result<()> {
        for stored in self.sources.values() {
            let at = stored.location.data_block as usize * BLOCK_SIZE
                + stored.location.data_offset as usize;
            ensure!(
                self.region.read(at, stored.bytes.len())? == stored.bytes,
                "adapter source changed before fault injection"
            );
        }
        let view = self.region.view();
        let index = DataChunkIndex::new(view.num_blocks());
        for root in self.direct.roots.values() {
            let at =
                root.location.data_block as usize * BLOCK_SIZE + root.location.data_offset as usize;
            ensure!(
                self.region.read(at, root.bytes.len())? == root.bytes,
                "adapter root changed before fault injection"
            );
            validate_direct_root_addresses(
                &view,
                &index,
                &root.bytes[size_of::<TxDataRecordHeader>()..],
            )?;
        }
        Ok(())
    }

    /// Read-only diagnostic: bind an actual unchanged committed root slot to an
    /// actually damaged source and replay the SAME strict target validator on
    /// that single slot. Classification later requires its complete cause chain
    /// to equal the cold native recovery failure. No expected result enters here.
    pub(super) fn root_fault_bindings(&self) -> Result<Value> {
        use crate::runtime::transaction::direct_address::DirectRef;
        use crate::runtime::transaction::persist::direct_address::{
            DirectObjectValue, decode_direct_root_slot,
        };
        let view = self.region.view();
        let index = DataChunkIndex::new(view.num_blocks());
        let mut bindings = Vec::new();
        for root in self.direct.roots.values() {
            let at =
                root.location.data_block as usize * BLOCK_SIZE + root.location.data_offset as usize;
            ensure!(
                self.region.read(at, root.bytes.len())? == root.bytes,
                "damage unexpectedly changed root bytes"
            );
            ensure!(
                view.block_meta(root.location.data_block)?.generation == root.generation,
                "damage unexpectedly changed root generation"
            );
            for (slot_index, slot) in root.bytes[size_of::<TxDataRecordHeader>()..]
                .chunks_exact(16)
                .enumerate()
            {
                let DirectObjectValue::Reference {
                    reference: DirectRef::Persistent(reference),
                    identity: Some(identity),
                } = decode_direct_root_slot(slot)?
                else {
                    continue;
                };
                for fault in &self.faults {
                    let token = serde_json::to_string(field(fault, "source")?)?;
                    let stored = self
                        .sources
                        .get(&token)
                        .context("bound fault source missing")?;
                    let actual = stored.location.data_block as u64 * BLOCK_SIZE as u64
                        + u64::from(stored.location.data_offset);
                    if actual != reference.file_offset()
                        || stored.generation != reference.generation()
                        || number(field(&stored.object, "id")?)? != identity.object_index
                    {
                        continue;
                    }
                    let error = validate_direct_root_addresses(&view, &index, slot).expect_err(
                        "registered root target damage must fail strict physical validation",
                    );
                    let chain = error
                        .chain()
                        .map(|cause| cause.to_string())
                        .collect::<Vec<_>>();
                    bindings.push(json!({"root_key":root.key,"root_version":root.version,"slot":slot_index,
                        "root_actual":{"block":root.location.data_block,"offset":root.location.data_offset,"generation":root.generation},
                        "target_source":field(fault,"source")?,"target_actual":{"block":stored.location.data_block,"offset":stored.location.data_offset,"generation":stored.generation},
                        "action":field(fault,"action")?,"validator_error_chain":chain}));
                }
            }
        }
        Ok(json!(bindings))
    }

    pub(super) fn unpublished_bindings(&self) -> Value {
        json!(self.direct.unpublished.iter().map(|(id, at)| json!({
            "object":id,"construction":"explicit_typed_unpublished_target_no_lp",
            "actual":{"region":at.durable_region_index,"chunk":at.chunk_start_block,
            "block":at.data_block,"offset":at.data_offset,"generation":at.data_block_generation}
        })).collect::<Vec<_>>())
    }
}

/// Only the actual damaged physical root target and an EXACT same-validator
/// cause chain can add truthful context to the early root gate's rejection.
pub(super) fn classify_root_fault(error: crate::Error, bindings: &Value) -> Result<Value> {
    let chain = error
        .chain()
        .map(|cause| cause.to_string())
        .collect::<Vec<_>>();
    for binding in list(bindings)? {
        if binding["validator_error_chain"] != json!(chain) {
            continue;
        }
        let code = match (text(field(binding, "action")?)?, chain.as_slice()) {
            ("corruption_malformed_body", [cause])
                if cause == "publication data record extends beyond data chunk tail" =>
            {
                "body_mismatch"
            }
            ("corruption_missing_body", [cause])
                if cause == "direct root physical generation or allocation mismatch" =>
            {
                "missing_reachable_body"
            }
            _ => continue,
        };
        return Ok(
            json!({"ok":false,"error":{"code":code,"detail":format!("{error:#}"),
            "native_phase":"direct_root_prefix","native_error_chain":chain}}),
        );
    }
    known_runtime_error(error)
}
