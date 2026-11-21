//! Selected-seal-only moving authority. No decoded descriptor can construct a
//! carried witness. Old physical bodies are never read during cold admission.
use super::*;
use crate::runtime::transaction::persist::{
    GcCopyScope, direct_move::*, direct_move_graph::*, read_gc_object_ref_in_view,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CarriedMovingWitness {
    record: DirectMoveRecord,
    batch: ControlBatchId,
}
impl CarriedMovingWitness {
    pub(crate) fn record(&self) -> &DirectMoveRecord {
        &self.record
    }
    pub(crate) fn batch(&self) -> ControlBatchId {
        self.batch
    }
}
impl ValidatedControlBundle {
    pub(crate) fn moves(&self) -> impl Iterator<Item = &CarriedMovingWitness> {
        self.moves.iter()
    }
    pub(crate) fn moving_epoch(&self) -> Option<&DirectMoveEpoch> {
        self.moving_epoch.as_ref()
    }
    pub(crate) fn physical_roots(&self) -> &[DirectMoveRoot] {
        &self.physical_roots
    }
    pub(crate) fn read_physical_roots(&self, reader: &GcPageReader) -> Result<Vec<DirectMoveRoot>> {
        let mut metadata = super::super::super::nonobject_metadata::NonobjectMetadata::new();
        metadata.include_carried(self)?;
        for region in 0..reader.region_count()? {
            reader.with_region_view(region, |view| {
                metadata.scan_region(
                    view,
                    region,
                    self.inventory(self.contract().regions[region as usize])?,
                    Some(self),
                )
            })?;
        }
        metadata.finish()?.physical_roots(reader)
    }
    pub(super) fn validate_moving(
        &mut self,
        reader: &GcPageReader,
        records: Vec<DirectMoveRecord>,
        ordinary: &BTreeMap<(u64, u32), copy_origins::OrdinaryCopyOrigin>,
    ) -> Result<()> {
        let Some(epoch) = self.moving_epoch else {
            ensure!(records.is_empty(), "moving records lack epoch authority");
            return Ok(());
        };
        ensure!(
            self.contract.regions.len() == 1
                && epoch.predecessor.scope == self.id().scope
                && epoch.predecessor.serial < self.id().serial
                && epoch.predecessor.nonce < self.id().nonce
                && epoch.records == records.len() as u64
                && epoch.roots == self.physical_roots.len() as u64,
            "moving epoch closure/scope mismatch"
        );
        let mut keys = BTreeSet::new();
        for record in &records {
            record.validate()?;
            ensure!(
                record.epoch <= epoch.epoch
                    && keys.insert((record.replacement.object, record.replacement.version)),
                "duplicate/wrong-epoch moving identity"
            );
            let floor = self
                .floors
                .get(&self.id().scope)
                .context("moving scope lacks floors")?;
            ensure!(
                record.replacement.object < floor.next_object_id
                    && record.epoch < floor.next_gc_epoch
                    && epoch.epoch < floor.next_gc_epoch,
                "moving authority exceeds object/epoch floors"
            );
            ensure!(
                ref_scope(record.replacement) == self.id().scope,
                "moving replacement scope mismatch"
            );
            ensure!(
                self.copies().all(|w| (
                    w.certificate().replacement.object,
                    w.certificate().replacement.version
                ) != (record.replacement.object, record.replacement.version)),
                "moving and in-place authorities conflict"
            );
            match record.authority {
                DirectMoveSourceAuthority::Ordinary(origin) => {
                    ensure!(
                        closed_cuts::is_application_log_stream(origin.stream),
                        "moving origin is not ordinary application publication"
                    );
                    if let Some(raw) =
                        ordinary.get(&(origin.initial.object, origin.initial.version))
                    {
                        ensure!(
                            raw.bind(origin.initial, record.kind)? == origin,
                            "moving record conflicts with retained ordinary origin"
                        );
                    } else {
                        ensure!(
                            self.covers_publication(origin)?,
                            "moving origin is neither retained nor covered"
                        );
                    }
                }
                DirectMoveSourceAuthority::SelectedCommittedMember { batch, member } => {
                    ensure!(
                        batch.scope == self.id().scope
                            && batch.serial < self.id().serial
                            && batch.nonce < self.id().nonce
                            && closed_cuts::is_application_log_stream(member.publication.stream),
                        "selected moving source has invalid provenance batch/publication"
                    );
                    if epoch.normalized {
                        ensure!(
                            batch == epoch.predecessor && record.epoch == epoch.epoch,
                            "fresh selected moving source does not name the immediate predecessor"
                        );
                    }
                    // Source inputs may be retired. This selected complete seal
                    // owns the output; no old control/body/LP is reopened here.
                    ensure!(
                        self.chain_members()
                            .any(|output| output.reference == record.replacement
                                && output.committed
                                && !output.current_chain
                                && output.predecessor == 0
                                && output.publication == member.publication
                                && output.timestamp == member.timestamp),
                        "selected E moving output lacks exact committed destination membership"
                    );
                }
            }
        }
        // Validate current closure bytes and complete physical metadata before
        // admitting witnesses. Source/expected addresses may already be reused.
        let mut sources = Vec::new();
        reader.with_region_view(0, |view| {
            let incarnation = view.storage_incarnation()?;
            for record in &records {
                sources.push(DirectMoveGraphSource {
                    reference: record.replacement,
                    record: read_gc_object_ref_in_view(view, incarnation, record.replacement, false)?,
                });
            }
            let scope = GcCopyScope { incarnation_high: incarnation.high, incarnation_low: incarnation.low, region: 0 };
            let roles = records.iter().map(|r| r.roles).collect::<Vec<_>>();
            if epoch.normalized {
                if crate::runtime::transaction::derived::GC_CERTIFIES_PAYLOAD {
                    validate_normalized_graph(scope, view.bytes_len() as u64, &sources, &roles)?;
                } else {
                    validate_normalized_frames(scope, view.bytes_len() as u64, &sources, &roles)?;
                }
            } else {
                // A nonmoving successor carries exact immutable normalization
                // facts, while the complete member inventory retains routing
                // ancestry and later ordinary versions. It makes no new cuts.
                for source in &sources {
                    ensure!(self.chain_members().any(|m| m.reference == source.reference && m.committed),
                        "carried normalization fact lacks exact retained member authority");
                }
            }
            for (record, source) in records.iter().zip(&sources) {
                ensure!(crate::runtime::vm::TxDataRecordHeader::from_bytes(&source.record[..24])?.kind as u32 == record.kind,
                    "moving descriptor/native kind mismatch");
                ensure!(certified_normalization_digest(&source.record)? == record.semantic_digest,
                    "moving identity-normalization v2 semantic digest mismatch");
                let metadata = crate::runtime::transaction::persist::direct_chain_format::metadata(&source.record)?
                    .context("moving output lacks native chain metadata")?;
                ensure!(metadata.publication == record.authority.publication(),
                    "moving output publication differs from source authority");
                if let DirectMoveSourceAuthority::SelectedCommittedMember { member, .. } = record.authority {
                    ensure!(metadata.timestamp == member.timestamp && metadata.predecessor == 0,
                        "selected E output changes source stamp or retains ancestry");
                }
            }
            let current = records.iter().filter(|r| r.roles & MOVE_CURRENT != 0)
                .map(|r| Ok((r.replacement.object, direct_raw(r.replacement)?)))
                .collect::<Result<BTreeMap<_,_>>>()?;
            for root in &self.physical_roots {
                for slot in &root.slots {
                    if let crate::runtime::transaction::persist::direct_address::DirectObjectValue::Reference {
                        reference, identity: Some(id),
                    } = crate::runtime::transaction::persist::direct_address::decode_direct_root_slot(slot)? {
                        let raw = reference.as_raw()?;
                        if epoch.normalized {
                            ensure!(current.get(&id.object_index) == Some(&raw),
                                "physical root target is outside selected current normalization role");
                        } else {
                            let mut covered = false;
                            for member in self.chain_members().filter(|m| m.reference.object == id.object_index && m.current_chain) {
                                covered |= direct_raw(member.reference)? == raw;
                            }
                            ensure!(covered, "physical root lacks selected chain membership");
                        }
                    }
                }
            }
            Ok(())
        })?;
        self.moves = records
            .into_iter()
            .map(|record| CarriedMovingWitness {
                record,
                batch: self.id(),
            })
            .collect();
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CarriedTraceRebind {
    payload: crate::runtime::transaction::persist::direct_trace_rebind::DirectTraceRebind,
    batch: ControlBatchId,
}
impl CarriedTraceRebind {
    pub(crate) fn payload(
        &self,
    ) -> &crate::runtime::transaction::persist::direct_trace_rebind::DirectTraceRebind {
        &self.payload
    }
    pub(crate) fn batch(&self) -> ControlBatchId {
        self.batch
    }
}
impl ValidatedControlBundle {
    pub(crate) fn trace_rebind(&self) -> Option<&CarriedTraceRebind> {
        self.trace_rebind.as_ref()
    }
    pub(crate) fn trace_checkpoint_manifest(
        &self,
        reader: &GcPageReader,
        required: crate::runtime::transaction::persist::GcPageRef,
    ) -> Result<Option<crate::runtime::transaction::persist::GcPageRef>> {
        super::super::super::control_activation::recover_selected_manifest_requiring(
            reader,
            self,
            self.id().scope,
            Some(required),
        )
    }
    pub(super) fn validate_trace_rebind(
        &mut self,
        reader: &GcPageReader,
        payload: Option<
            crate::runtime::transaction::persist::direct_trace_rebind::DirectTraceRebind,
        >,
    ) -> Result<()> {
        let Some(payload) = payload else {
            ensure!(
                self.moves()
                    .all(|w| w.record().roles & MOVE_RETAINED_E == 0),
                "E-role normalization members lack explicit retained inventory authority"
            );
            return Ok(());
        };
        ensure!(
            self.moving_epoch.is_some(),
            "trace binding lacks complete moving inventory"
        );
        payload.validate_checkpoint(reader, self)?;
        let mut sources = Vec::new();
        reader.with_region_view(0, |view| {
            let incarnation = view.storage_incarnation()?;
            for reference in self
                .moves()
                .filter(|w| w.record().roles & MOVE_RETAINED_E != 0)
                .map(|w| w.record().replacement)
            {
                ensure!(
                    reference.object < payload.tracing_view.birth_frontier,
                    "trace source exceeds original E frontier"
                );
                sources.push(DirectMoveGraphSource {
                    reference,
                    record: read_gc_object_ref_in_view(view, incarnation, reference, false)?,
                });
            }
            Ok(())
        })?;
        let children = sources.iter().map(|s| s.reference).collect::<Vec<_>>();
        let region_bytes = reader.with_region_view(0, |view| Ok(view.bytes_len() as u64))?;
        let scope = GcCopyScope {
            incarnation_high: self.id().scope.incarnation_high,
            incarnation_low: self.id().scope.incarnation_low,
            region: 0,
        };
        let _ = (scope, region_bytes, children);

        let mut entries = Vec::new();
        for source in &sources {
            let r = source.reference;
            let kind = crate::runtime::vm::TxDataRecordHeader::from_bytes(&source.record[..24])?
                .kind as u32;
            entries.push((
                r.object,
                r.version,
                kind,
                r.layout,
                certified_normalization_digest(&source.record)?,
            ));
        }
        ensure!(
            crate::runtime::transaction::persist::direct_trace_rebind::inventory_digest(entries)?
                == payload.inventory_digest,
            "trace E inventory/semantic digest mismatch"
        );
        self.trace_rebind = Some(CarriedTraceRebind {
            payload,
            batch: self.id(),
        });
        Ok(())
    }
}
