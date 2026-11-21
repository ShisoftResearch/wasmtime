//! Real-file adapter for the ordinary-only Python scan-oracle fixture subset.
//! Expected objects are read only by the outer assertion after runtime recovery.
//! Physical removal below is corruption injection, not authorized reclamation.

use super::super::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};
use super::*;
use crate::runtime::transaction::{
    ObjectId, ObjectPayload, ObjectTable, ObjectValue, encode_object_record_for_test,
};
use crate::runtime::vm::pack_object_granule_id;
use serde_json::{Value, json};
use std::io::Write;

#[cfg(feature = "transaction-address-offset")]
mod direct_fixture;

const SCOPE: &str = "ordinary-file-v1";
#[cfg(feature = "transaction-address-offset")]
const DEFAULT_FIXTURES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/transaction_gc_scan_oracle/adapter_fixtures_offset.jsonl"
));
#[cfg(not(feature = "transaction-address-offset"))]
const DEFAULT_FIXTURES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/transaction_gc_scan_oracle/adapter_fixtures.jsonl"
));

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value> {
    value
        .get(key)
        .with_context(|| format!("adapter missing field {key}"))
}
fn number(value: &Value) -> Result<u64> {
    value.as_u64().context("adapter expected unsigned integer")
}
fn text(value: &Value) -> Result<&str> {
    value.as_str().context("adapter expected string")
}
fn list(value: &Value) -> Result<&Vec<Value>> {
    value.as_array().context("adapter expected array")
}
fn version(value: &Value) -> Result<u32> {
    Ok(u32::try_from(number(value)?)?)
}
fn optional_id(value: &Value) -> Result<Option<u64>> {
    if value.is_null() {
        Ok(None)
    } else {
        Ok(Some(number(value)?))
    }
}

#[derive(Debug)]
struct Stored {
    location: DataRecordLocation,
    generation: u32,
    bytes: Vec<u8>,
    object: Value,
}

struct Workload {
    #[cfg(feature = "transaction-address-offset")]
    direct: direct_fixture::DirectFixture,
    region: FileBackedMemoryBlockRegion,
    sources: BTreeMap<String, Stored>,
    root_labels: BTreeMap<(u16, u64), String>,
    root_indices: BTreeMap<String, u64>,
    data_serial: u32,
    transactions: Vec<Value>,
    faults: Vec<Value>,
}

impl Workload {
    fn append_data(&mut self, bytes: &[u8]) -> Result<(DataRecordLocation, u32)> {
        self.data_serial = self
            .data_serial
            .checked_add(1)
            .context("adapter data stream overflow")?;
        // A separate allocation stream for every body makes missing-body fault
        // injection unable to remove a root or unrelated live object by accident.
        ensure!(
            self.data_serial < 0x0fff_0000,
            "adapter data stream namespace exhausted"
        );
        let stream = self.region.stream_cursor(0x4000_0000 | self.data_serial);
        let location = self.region.append_data_record(stream, bytes)?;
        let generation = self
            .region
            .view()
            .block_meta(location.data_block)?
            .generation;
        Ok((location, generation))
    }

    fn publication(&mut self, entry: &Value) -> Result<Option<TxLogEntry>> {
        match text(field(entry, "type")?)? {
            "layout" => {
                let name = text(field(entry, "layout")?)?;
                let kind = text(field(entry, "object_kind")?)?;
                let id = match (name, kind) {
                    ("node", "struct") => TypeLayoutId::DEFAULT_STRUCT,
                    ("array", "array") => TypeLayoutId::DEFAULT_ARRAY,
                    _ => bail!("unsupported adapter feature: arbitrary layouts"),
                };
                let mut layouts = ObjectTable::default();
                layouts.install_recovered_type_layouts(&TypeLayoutRegistry::default())?;
                self.region
                    .append_type_layout_metadata(layouts.require_type_layout(id)?)?;
                Ok(None)
            }
            "object" => {
                #[cfg(feature = "transaction-address-offset")]
                {
                    self.direct_object_publication(entry)
                }
                #[cfg(not(feature = "transaction-address-offset"))]
                {
                    let object = field(entry, "object")?;
                    let id = number(field(object, "id")?)?;
                    let version = version(field(object, "version")?)?;
                    let (domain, layout) = match (
                        text(field(object, "kind")?)?,
                        text(field(object, "layout")?)?,
                    ) {
                        ("struct", "node") => {
                            (PackedGranuleDomain::TStruct, TypeLayoutId::DEFAULT_STRUCT)
                        }
                        ("array", "array") => {
                            (PackedGranuleDomain::TArray, TypeLayoutId::DEFAULT_ARRAY)
                        }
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
                    let record =
                        encode_object_record_for_test(id, version, layout.get(), &payload)?;
                    let logical = pack_object_granule_id(domain, id)?;
                    let bytes = TMemory::encode_publication_data_record(
                        logical,
                        version,
                        domain as u16,
                        layout.get(),
                        &record,
                    )?;
                    let source = field(entry, "source")?;
                    ensure!(
                        number(field(source, "region")?)? == 0,
                        "unsupported adapter feature: multiple regions"
                    );
                    let token = serde_json::to_string(source)?;
                    if let Some(stored) = self.sources.get(&token) {
                        ensure!(
                            stored.bytes == bytes && stored.object == *object,
                            "unsupported adapter feature: symbolic source reused with different contents"
                        );
                    } else {
                        let (location, generation) = self.append_data(&bytes)?;
                        self.sources.insert(
                            token.clone(),
                            Stored {
                                location,
                                generation,
                                bytes,
                                object: object.clone(),
                            },
                        );
                    }
                    let stored = &self.sources[&token];
                    let mut log = TxLogEntry::new(
                        logical,
                        version,
                        0,
                        stored.location.data_block,
                        stored.location.data_offset,
                    );
                    log.set_data_block_generation(stored.generation)?;
                    Ok(Some(log))
                }
            }
            "root" => {
                let key = text(field(entry, "key")?)?;
                let (class, name) = key
                    .split_once(':')
                    .context("adapter root key requires class:name")?;
                ensure!(!name.is_empty(), "adapter root name is empty");
                let domain = match class {
                    "global" => PackedGranuleDomain::TGlobal,
                    "table" => PackedGranuleDomain::TTable,
                    _ => bail!("unsupported adapter feature: root class"),
                };
                let values = list(field(entry, "values")?)?;
                ensure!(
                    domain != PackedGranuleDomain::TGlobal || values.len() == 1,
                    "adapter global roots require one nullable slot; tables may be empty"
                );
                let index = if let Some(index) = self.root_indices.get(key) {
                    *index
                } else {
                    let index = u64::try_from(self.root_indices.len())?;
                    ensure!(index < (1 << 60), "adapter root index overflow");
                    self.root_indices.insert(key.to_owned(), index);
                    self.root_labels
                        .insert((domain as u16, index), key.to_owned());
                    index
                };
                #[cfg(feature = "transaction-address-offset")]
                let payload = self.direct_root_payload(values)?;
                #[cfg(not(feature = "transaction-address-offset"))]
                let payload = {
                    let mut payload = Vec::new();
                    for value in values {
                        let raw = optional_id(value)?
                            .map(|id| id.checked_add(1).context("adapter reference overflow"))
                            .transpose()?
                            .unwrap_or(0);
                        payload.extend_from_slice(&raw.to_le_bytes());
                    }
                    payload
                };
                let version = version(field(entry, "version")?)?;
                let logical = ((domain as u64) << 60) | index;
                let bytes = TMemory::encode_publication_data_record(
                    logical,
                    version,
                    domain as u16,
                    0,
                    &payload,
                )?;
                let (location, generation) = self.append_data(&bytes)?;
                #[cfg(feature = "transaction-address-offset")]
                self.note_root_publication(entry, location, generation, &bytes)?;
                let mut log = TxLogEntry::new(
                    logical,
                    version,
                    0,
                    location.data_block,
                    location.data_offset,
                );
                log.set_data_block_generation(generation)?;
                Ok(Some(log))
            }
            _ => bail!("unsupported adapter feature: nonordinary entry or scalar frontier carrier"),
        }
    }

    fn transaction(&mut self, event: &Value) -> Result<()> {
        ensure!(
            text(field(event, "type")?)? == "transaction",
            "unsupported adapter feature: copy certificates"
        );
        ensure!(
            field(event, "retained")?.as_bool() == Some(true),
            "unsupported adapter feature: retired origin LP or proof"
        );
        let key = field(event, "key")?;
        ensure!(
            number(field(key, "region")?)? == 0,
            "unsupported adapter feature: multiple regions"
        );
        let stream_id = u32::try_from(number(field(key, "stream")?)?)?;
        ensure!(
            closed_cuts::is_application_log_stream(stream_id),
            "adapter requested reserved application stream"
        );
        let txid = u32::try_from(number(field(key, "txid")?)?)?;
        ensure!(txid <= u32::MAX >> 1, "adapter txid overflow");
        let committed = field(event, "committed")?
            .as_bool()
            .context("adapter commit action must be boolean")?;
        let stream = self.region.stream_cursor(stream_id);
        #[cfg(feature = "transaction-address-offset")]
        self.prepare_direct_transaction(event)?;
        let mut last = None;
        let mut log_blocks = BTreeSet::new();
        let mut data_chunks = BTreeSet::new();
        for entry in list(field(event, "entries")?)? {
            ensure!(
                committed || text(field(entry, "type")?)? != "layout",
                "unsupported adapter feature: provisional layout declarations"
            );
            if let Some(mut entry) = self.publication(entry)? {
                entry.tx_meta = txid << 1; // Append provisional entries only.
                entry.seal_crc32();
                let meta = self.region.view().block_meta(entry.data_block)?;
                data_chunks.insert((meta.chunk_start, meta.chunk_blocks));
                let receipt = self.region.append_log_entry_with_receipt(stream, entry)?;
                log_blocks.insert(receipt.block());
                last = Some(receipt);
            }
        }
        let last =
            last.context("unsupported adapter feature: transaction with no log publication")?;
        for (start, blocks) in data_chunks {
            self.region
                .flush(start as usize * BLOCK_SIZE, blocks as usize * BLOCK_SIZE)?;
        }
        self.region.fence()?;
        for block in log_blocks {
            self.region.flush(block as usize * BLOCK_SIZE, BLOCK_SIZE)?;
        }
        self.region.fence()?;
        let actual_lp = if committed {
            let block = self.region.mark_last_log_entry_committed(stream, last)?;
            self.region.flush(block as usize * BLOCK_SIZE, BLOCK_SIZE)?;
            self.region.fence()?;
            let view = self.region.view();
            let header = view.log_block_header(block)?;
            let index = header
                .entry_count
                .checked_sub(1)
                .context("adapter empty committed log")?;
            ensure!(
                view.log_block_entry(block, index)?.tx_meta & 1 == 1,
                "real commit LP was not installed"
            );
            json!({"block":block,"generation":view.block_meta(block)?.generation,
                   "sequence":header.block_seq,"entry":index})
        } else {
            Value::Null
        };
        #[cfg(feature = "transaction-address-offset")]
        if committed {
            self.direct_commit(event)?;
        }
        self.transactions.push(
            json!({"symbolic":key,"actual_stream":stream_id,"actual_txid":txid,
            "actual_final_lp":actual_lp}),
        );
        Ok(())
    }

    fn damage_bodies(&mut self, bodies: &Value) -> Result<()> {
        let mut final_bodies = BTreeMap::new();
        for body in list(bodies)? {
            let token = serde_json::to_string(field(body, "source")?)?;
            ensure!(
                self.sources.contains_key(&token),
                "unsupported adapter feature: raw orphan without publication event"
            );
            ensure!(
                final_bodies.insert(token, field(body, "object")?).is_none(),
                "adapter duplicate final body"
            );
        }
        for (token, stored) in &self.sources {
            match final_bodies.get(token) {
                Some(value) if **value == stored.object => {}
                Some(value) if **value == json!({"corrupt":true}) => {
                    self.region.write(
                        stored.location.data_block as usize * BLOCK_SIZE
                            + stored.location.data_offset as usize,
                        &[255; 24],
                    )?;
                    self.faults
                        .push(json!({"source":serde_json::from_str::<Value>(token)?,
                        "action":"corruption_malformed_body"}));
                }
                None => {
                    // Fault injection into a retained-LP image, NOT a proof or
                    // authorization to reclaim production object storage.
                    self.region.retire_chunk_for_gc(
                        stored.location.chunk_start_block,
                        BlockKind::ObjectData,
                    )?;
                    self.faults
                        .push(json!({"source":serde_json::from_str::<Value>(token)?,
                        "action":"corruption_missing_body"}));
                }
                _ => bail!("unsupported adapter feature: well-formed payload bit changes"),
            }
        }
        self.region.flush(0, self.region.view().bytes_len())?;
        self.region.fence()?;
        Ok(())
    }
}

fn known_runtime_error(error: crate::Error) -> Result<Value> {
    let detail = format!("{error:#}");
    let code = if detail.contains("distinct committed ordinary origins") {
        "ordinary_version_conflict"
    } else if detail.contains("missing reachable committed object ") {
        "missing_reachable_object"
    } else if detail.contains("selected reachable ordinary object data is missing") {
        "missing_reachable_body"
    } else if detail.contains("invalid reachable object ")
        && detail.contains("publication data record extends beyond data chunk tail")
    {
        "body_mismatch"
    } else {
        return Err(error.context("unexpected runtime error in scan-oracle adapter"));
    };
    Ok(json!({"ok":false,"error":{"code":code,"detail":detail}}))
}

fn observe(recovered: &RecoveredRegion, labels: &BTreeMap<(u16, u64), String>) -> Result<Value> {
    let live = recovered.materialize_reachable_objects()?;
    let source = recovered
        .cloned_mapped_region_source()
        .context("adapter recovery source missing")?;
    let mut table = ObjectTable::default();
    table.rebuild_from_mapped_recovered_object_winners(
        &recovered.type_layouts,
        &live,
        source.clone(),
    )?;
    let mut objects = Vec::new();
    for winner in live {
        let (kind, slots) = match table.payload(ObjectId {
            object_index: winner.object_id,
        })? {
            ObjectPayload::Struct(values) => ("struct", values),
            ObjectPayload::Array(values) => ("array", values),
        };
        let layout = match (kind, winner.type_layout_id) {
            ("struct", id) if id == TypeLayoutId::DEFAULT_STRUCT.get() => "node",
            ("array", id) if id == TypeLayoutId::DEFAULT_ARRAY.get() => "array",
            _ => bail!("adapter observed unsupported runtime layout"),
        };
        let mut values = Vec::new();
        let mut refs = Vec::new();
        let mut saw_ref = false;
        for slot in slots {
            match slot {
                ObjectValue::I64(value) if !saw_ref => values.push(json!(value)),
                ObjectValue::Ref(value) => {
                    saw_ref = true;
                    refs.push(json!(value.map(|id| id.object_index)));
                }
                _ => bail!("adapter observed unexpected payload slot/order"),
            }
        }
        objects.push(
            json!({"id":winner.object_id,"version":winner.version,"kind":kind,
            "layout":layout,"values":values,"refs":refs}),
        );
    }
    let mut roots = Vec::new();
    for winner in &recovered.winners {
        let domain = packed_granule_domain(winner.logical_id)?;
        if !matches!(
            domain,
            PackedGranuleDomain::TGlobal | PackedGranuleDomain::TTable
        ) {
            continue;
        }
        let index = winner.logical_id & ((1 << 60) - 1);
        let key = labels
            .get(&(domain as u16, index))
            .context("adapter observed unknown root class/key")?;
        with_publication_payload_from_source(
            source.as_ref(),
            winner.data_block,
            winner.data_offset,
            &mut |header, _, bytes| {
                ensure!(
                    header.kind == domain as u16,
                    "adapter observed root kind mismatch"
                );
                let slot_bytes = if matches!(
                    crate::TransactionBuildComponents::compiled().addressing,
                    crate::TransactionAddressingMode::PersistentOffset
                ) {
                    16
                } else {
                    8
                };
                ensure!(
                    bytes.len() % slot_bytes == 0,
                    "adapter observed partial root slot"
                );
                ensure!(
                    domain != PackedGranuleDomain::TGlobal || bytes.len() == slot_bytes,
                    "adapter global root shape changed"
                );
                let values = bytes
                    .chunks_exact(slot_bytes)
                    .map(|slot| -> Result<Value> {
                        #[cfg(not(feature = "transaction-address-offset"))]
                        {
                            let raw = u64::from_le_bytes(slot.try_into().unwrap());
                            Ok(json!(raw.checked_sub(1)))
                        }
                        #[cfg(feature = "transaction-address-offset")]
                        {
                            use crate::runtime::transaction::direct_address::DirectRef;
                            use crate::runtime::transaction::persist::direct_address::{
                                DirectObjectValue, decode_direct_root_slot,
                            };
                            let DirectObjectValue::Reference {
                                reference,
                                identity,
                            } = decode_direct_root_slot(slot)?
                            else {
                                bail!("adapter observed non-reference root value");
                            };
                            ensure!(
                                matches!(reference, DirectRef::Null | DirectRef::Persistent(_)),
                                "adapter observed unexpected inline root"
                            );
                            Ok(json!(identity.map(|id| id.object_index)))
                        }
                    })
                    .collect::<Result<Vec<_>>>()?;
                roots.push(json!({"key":key,"version":winner.version,"values":values}));
                Ok(())
            },
        )?;
    }
    roots.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
    let (allocation_frontier, floors) = recovered.committed_object_floors()?;
    let floors = floors
        .into_iter()
        .map(|(id, version)| json!({"id":id,"version":version}))
        .collect::<Vec<_>>();
    Ok(json!({"ok":true,"result":{"live":objects,"roots":roots,
        "allocation_frontier":allocation_frontier,"recorded_version_floors":floors}}))
}

fn run_history(history: &Value) -> Result<Value> {
    ensure!(
        number(field(history, "schema")?)? == 1,
        "unsupported adapter history schema"
    );
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("ordinary-scan.region");
    let mut workload = Workload {
        #[cfg(feature = "transaction-address-offset")]
        direct: direct_fixture::DirectFixture::default(),
        region: FileBackedMemoryBlockRegion::create_for_test(&path, 32)?,
        sources: BTreeMap::new(),
        root_labels: BTreeMap::new(),
        root_indices: BTreeMap::new(),
        data_serial: 0,
        transactions: Vec::new(),
        faults: Vec::new(),
    };
    // The caller explicitly requests structural targets for references with no
    // object declaration/ordinary LP anywhere in this INPUT history. They are
    // not committed candidates and never participate in oracle version floors.
    #[cfg(feature = "transaction-address-offset")]
    let unpublished_ids = direct_fixture::unpublished_target_ids(history)?;
    #[cfg(feature = "transaction-address-offset")]
    for &id in &unpublished_ids {
        workload.write_unpublished_target(id)?;
    }
    for event in list(field(history, "events")?)? {
        workload.transaction(event)?;
    }
    #[cfg(feature = "transaction-address-offset")]
    workload.validate_before_damage()?;
    workload.damage_bodies(field(history, "bodies")?)?;
    #[cfg(feature = "transaction-address-offset")]
    let root_fault_bindings = workload.root_fault_bindings()?;
    let incarnation = workload.region.storage_incarnation()?;
    let placements = workload
        .sources
        .iter()
        .map(|(token, s)| {
            Ok(json!({
        "symbolic":serde_json::from_str::<Value>(token)?,"actual":{"region":0,
                "incarnation_high":incarnation.high,"incarnation_low":incarnation.low,
        "chunk":s.location.chunk_start_block,"block":s.location.data_block,
        "generation":s.generation,"offset":s.location.data_offset,"len":s.bytes.len()}}))
        })
        .collect::<Result<Vec<_>>>()?;
    #[cfg(feature = "transaction-address-offset")]
    let unpublished_bindings = workload.unpublished_bindings();
    let Workload {
        region,
        root_labels,
        transactions,
        faults,
        ..
    } = workload;
    drop(region);
    let region = FileBackedMemoryBlockRegion::open_for_test(&path)?;
    let result = recover_region(&region.view(), region.load_type_layout_metadata()?);
    let mut row = match result {
        Ok(recovered) => {
            #[cfg(feature = "transaction-address-offset")]
            {
                let (_, floors) = recovered.committed_object_floors()?;
                ensure!(
                    unpublished_ids.iter().all(|id| !floors.contains_key(id)),
                    "explicit unpublished target acquired a committed version floor"
                );
            }
            match observe(&recovered, &root_labels) {
                Ok(row) => row,
                Err(error) => known_runtime_error(error)?,
            }
        }
        Err(error) => {
            #[cfg(feature = "transaction-address-offset")]
            {
                direct_fixture::classify_root_fault(error, &root_fault_bindings)?
            }
            #[cfg(not(feature = "transaction-address-offset"))]
            {
                known_runtime_error(error)?
            }
        }
    };
    #[cfg(feature = "transaction-address-offset")]
    {
        row["explicit_unpublished_targets"] = unpublished_bindings;
        row["direct_root_fault_bindings"] = root_fault_bindings;
    }
    row["adapter_scope"] = json!(SCOPE);
    row["physical_faults"] = json!(faults);
    row["source_bindings"] = json!(placements);
    row["transaction_bindings"] = json!(transactions);
    Ok(row)
}

fn check_expected(fixture: &Value, observed: &Value) -> Result<()> {
    // Expectations cannot enter the storage writer, scanner or materializer.
    #[cfg(feature = "transaction-address-offset")]
    if let Some(code) = fixture.get("expected_physical_error") {
        ensure!(
            fixture["addressing_policy"] == "offset"
                && fixture["native_contract"] == "stale_physical_root_rejection",
            "physical expectation lacks explicit input contract"
        );
        ensure!(
            observed["ok"] == false
                && observed["error"]["code"] == *code
                && observed["error"]["native_phase"] == "direct_root_prefix"
                && observed["direct_root_fault_bindings"]
                    .as_array()
                    .is_some_and(|v| !v.is_empty()),
            "adapter physical-root mismatch for {}: {observed}",
            fixture["name"]
        );
        return Ok(());
    }
    if let Some(code) = fixture.get("expected_error") {
        ensure!(
            observed["ok"] == false && observed["error"]["code"] == *code,
            "adapter mismatch for {}: expected error {code}, actual {observed}",
            fixture["name"]
        );
    } else {
        ensure!(
            observed["ok"] == true,
            "adapter expected success for {}: {observed}",
            fixture["name"]
        );
        let result = &observed["result"];
        let logical = json!({"live":result["live"],"roots":result["roots"],
            "allocation_frontier":result["allocation_frontier"]});
        ensure!(
            logical == fixture["expected_logical"],
            "adapter logical mismatch for {}: {logical}",
            fixture["name"]
        );
        ensure!(
            result["recorded_version_floors"] == fixture["expected_recorded_version_floors"],
            "adapter version floors differ for {}",
            fixture["name"]
        );
    }
    Ok(())
}

#[test]
fn scan_oracle_real_file_ordinary_histories() -> Result<()> {
    let input = match std::env::var_os("WASMTIME_SCAN_ORACLE_FIXTURES") {
        Some(path) => std::fs::read_to_string(path)?,
        None => DEFAULT_FIXTURES.to_owned(),
    };
    let mut rows = Vec::new();
    let mut names = BTreeSet::new();
    for line in input.lines().filter(|line| !line.trim().is_empty()) {
        let fixture: Value = serde_json::from_str(line)?;
        ensure!(
            fixture["adapter_scope"] == SCOPE,
            "unsupported adapter fixture scope"
        );
        let name = text(field(&fixture, "name")?)?;
        ensure!(
            names.insert(name.to_owned()),
            "duplicate adapter fixture name"
        );
        let mut row = run_history(field(&fixture, "history")?)
            .with_context(|| format!("scan-oracle input {name}"))?;
        row["name"] = json!(name);
        row["schema"] = json!(1);
        row["seed"] = fixture["seed"].clone();
        row["transaction_mvcc"] = json!(matches!(
            crate::TransactionBuildComponents::compiled().visibility,
            crate::TransactionVisibilityMode::Mvcc
        ));
        check_expected(&fixture, &row)?;
        rows.push(row);
    }
    ensure!(!rows.is_empty(), "adapter fixture input is empty");
    if let Some(path) = std::env::var_os("WASMTIME_SCAN_ORACLE_RESULTS") {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        for row in &rows {
            serde_json::to_writer(&mut file, row)?;
            file.write_all(b"\n")?;
        }
    }
    Ok(())
}

#[test]
fn scan_oracle_unexpected_errors_are_not_semantic_successes() {
    let error = known_runtime_error(format_err!(
        "invalid reachable object 1: unmodeled storage or programming failure"
    ))
    .unwrap_err();
    assert!(format!("{error:#}").contains("unexpected runtime error"));
}
