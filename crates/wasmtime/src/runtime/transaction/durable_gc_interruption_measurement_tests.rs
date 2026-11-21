//! Opt-in public-Store interrupted-cycle measurements. See interruption.md.
//! Observers use the owned mapping, never an ownerless Native open/repair.
use super::durable_gc::context::{blob_len, read_blob_leaf};
use super::durable_gc::page_store::GcPageRef;
use super::durable_gc::paged::{PagedDurableGc, PagedGcConfig};
use super::{ObjectId, ObjectPayload, ObjectValue, PAGED_GC_STREAM};
use crate::prelude::*;
use crate::runtime::vm::block_region::{
    GcBlockKind, MappingIoFaultKind, MappingIoFaultTiming, StorageBackingPin,
    inject_mapping_io_fault,
};
use crate::{Config, Engine, Instance, Module, Store, TransactionPersistentGcConfig};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::time::Instant;

#[path = "durable_gc_interruption_measurement_tests/history.rs"]
mod history;
#[path = "durable_gc_interruption_measurement_tests/protection.rs"]
mod protection;
#[path = "durable_gc_interruption_measurement_tests/protection_capture.rs"]
mod protection_capture;

const PREFIX: &str = "WASMTIME_GC_INTERRUPT_";
const CHILD: &str = "runtime::transaction::durable_gc_interruption_measurement_tests::durable_gc_interruption_child";
const EXIT_MARK: i32 = 73;
const EXIT_RECOVERY: i32 = 74;
const EXIT_BATCH: i32 = 75;
const EXIT_PHASE: i32 = 76;
const CASES: [&str; 3] = ["chain", "shared-cycle", "largearray"];
const PHASE_CUTS: [&str; 4] = ["closing", "sealed", "relocated", "retired"];

fn setting<T: FromStr>(name: &str, default: &str) -> Result<T> {
    let key = format!("{PREFIX}{name}");
    let value = match std::env::var(&key) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => default.to_owned(),
        Err(error) => bail!("{key}: {error}"),
    };
    value
        .parse()
        .ok()
        .with_context(|| format!("invalid {key}={value:?}"))
}

struct Settings {
    nodes: usize,
    array_len: usize,
    restarts: usize,
    reuse_rounds: usize,
    log_blocks: u32,
    max_calls: usize,
    mvcc_interleaving: bool,
    churn_rounds: usize,
    history_every_batches: u64,
    min_work_per_exit: u64,
    gc_budget: String,
    phase_cuts: Vec<String>,
}
impl Settings {
    fn read() -> Result<Self> {
        let s = Self {
            nodes: setting("NODES", "64")?,
            array_len: setting("ARRAY_LEN", "2048")?,
            restarts: setting("RESTARTS", "3")?,
            reuse_rounds: setting("REUSE_ROUNDS", "2")?,
            log_blocks: setting("LOG_BLOCKS", "128")?,
            max_calls: setting("MAX_CALLS", "100000")?,
            mvcc_interleaving: setting("MVCC_INTERLEAVING", "false")?,
            churn_rounds: setting("CHURN_ROUNDS", "4")?,
            history_every_batches: setting("HISTORY_EVERY_BATCHES", "32")?,
            min_work_per_exit: setting("MIN_WORK_PER_EXIT", "1")?,
            gc_budget: setting("GC_BUDGET", "stress")?,
            phase_cuts: setting::<String>("PHASE_CUTS", "")?
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect(),
        };
        ensure!(
            s.nodes >= 2 && s.nodes <= (i32::MAX - 10000) as usize,
            "invalid NODES"
        );
        ensure!(
            s.array_len >= 2 && s.array_len <= i32::MAX as usize,
            "invalid ARRAY_LEN"
        );
        ensure!(
            s.reuse_rounds > 0
                && s.log_blocks > 0
                && s.max_calls > 0
                && s.history_every_batches > 0
                && s.min_work_per_exit > 0,
            "counts must be positive"
        );
        ensure!(
            !s.mvcc_interleaving || matches!(
                crate::TransactionBuildComponents::compiled().visibility,
                crate::TransactionVisibilityMode::Mvcc
            ),
            "MVCC_INTERLEAVING requires transaction-mvcc"
        );
        ensure!(
            s.churn_rounds > 0 && s.churn_rounds <= 10000,
            "CHURN_ROUNDS must be 1..=10000"
        );
        ensure!(
            matches!(s.gc_budget.as_str(), "stress" | "normal"),
            "GC_BUDGET must be stress or normal"
        );
        ensure!(
            s.phase_cuts
                .iter()
                .enumerate()
                .all(|(i, phase)| PHASE_CUTS.contains(&phase.as_str())
                    && !s.phase_cuts[..i].contains(phase)),
            "PHASE_CUTS must be distinct supported phases"
        );
        ensure!(
            s.phase_cuts.windows(2).all(|pair| PHASE_CUTS
                .iter()
                .position(|p| *p == pair[0])
                .unwrap()
                < PHASE_CUTS.iter().position(|p| *p == pair[1]).unwrap()),
            "PHASE_CUTS must follow closing,sealed,relocated,retired order"
        );
        ensure!(
            !s.phase_cuts.iter().any(|p| p == "closing" || p == "sealed") || s.mvcc_interleaving,
            "closing/sealed cuts require MVCC interleaving"
        );
        Ok(s)
    }
    fn length(&self, case: &str) -> usize {
        if case == "largearray" {
            self.array_len
        } else {
            2
        }
    }
}

// Both arms use the same graph, one-slice API budget and durability policy.
// Small work units keep a real Marking checkpoint available for planned exits.
fn gc_config(s: &Settings) -> TransactionPersistentGcConfig {
    if s.gc_budget == "normal" {
        return TransactionPersistentGcConfig {
            max_slices: Some(1),
            ..Default::default()
        };
    }
    TransactionPersistentGcConfig {
        slice_bytes: 256,
        slice_work: 1,
        slices_per_batch: 8,
        metadata_work: 8,
        max_slices: Some(1),
        ..Default::default()
    }
}

fn configured_gc(s: &Settings) -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        interleave_transactions: s.mvcc_interleaving,
        ..gc_config(s)
    }
}

fn runtime_finalization(store: &Store<()>) -> (bool, bool) {
    #[cfg(feature = "transaction-mvcc")]
    {
        store.transaction_state().retained_gc_closing_for_test()
    }
    #[cfg(not(feature = "transaction-mvcc"))]
    {
        let _ = store;
        (false, false)
    }
}

const GRAPH: &str = r#"
(module
  (rec
    (type $N (tstruct (field $v (mut i32)) (field $next (mut (tref null $N)))
                     (field $shared (mut (tref null $N)))))
    (type $A (tarray (mut (tref null $N)))))
  (pglobal $head (mut (tref null $N)) (tref.null $N))
  (pglobal $alias (mut (tref null $N)) (tref.null $N))
  (pglobal $tail (mut (tref null $N)) (tref.null $N))
  (pglobal $array (mut (tref null $A)) (tref.null $A))
  (pglobal $extra (mut (tref null $N)) (tref.null $N))
  (tfunc (export "churn") (param $round i32) (param $abort i32)
    (tstruct.set $N $v (tref.cast_write (tglobal.get $head))
      (i32.add (i32.const 1000000) (local.get $round)))
    (tarray.set $A (tref.cast_write (tglobal.get $array)) (i32.const 0) (tglobal.get $tail))
    (tglobal.set $extra (tstruct.new $N (local.get $round) (tglobal.get $extra) (tglobal.get $head)))
    (if (local.get $abort) (then unreachable)))
  (tfunc (export "seed") (param $count i32) (param $length i32) (param $base i32) (param $cycle i32)
    (local $i i32) (local $head (tref null $N)) (local $tail (tref null $N))
    (loop $build
      (local.set $head (tstruct.new $N (i32.add (local.get $base) (local.get $i))
        (local.get $head) (if (result (tref null $N)) (local.get $cycle)
          (then (local.get $tail)) (else (tref.null $N)))))
      (if (i32.eqz (local.get $i)) (then (local.set $tail (local.get $head))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $build (i32.lt_u (local.get $i) (local.get $count))))
    (if (local.get $cycle) (then
      (tstruct.set $N $next (tref.cast_write (local.get $tail)) (local.get $head))
      (tstruct.set $N $shared (tref.cast_write (local.get $tail)) (local.get $tail))))
    (tglobal.set $head (local.get $head))
    (tglobal.set $alias (local.get $head))
    (tglobal.set $tail (local.get $tail))
    (tglobal.set $array (tarray.new $A (local.get $head) (local.get $length)))
    (tarray.set $A (tref.cast_write (tglobal.get $array))
      (i32.sub (local.get $length) (i32.const 1)) (local.get $tail)))
  (tfunc (export "check") (param $count i32) (param $length i32) (param $cycle i32) (result i32)
    (local $n (tref null $N)) (local $i i32)
    (if (i32.eqz (tref.eq (tglobal.get $head) (tglobal.get $alias))) (then unreachable))
    (if (i32.ne (tarray.len (tref.cast_read (tglobal.get $array))) (local.get $length)) (then unreachable))
    (local.set $n (tglobal.get $head))
    (local.set $i (local.get $count))
    (loop $walk
      (local.set $i (i32.sub (local.get $i) (i32.const 1)))
      (if (i32.ne (tstruct.get $N $v (tref.cast_read (local.get $n)))
        (if (result i32) (i32.and (i32.eq (local.get $i) (i32.sub (local.get $count) (i32.const 1)))
          (i32.eqz (tref.is_null (tglobal.get $extra))))
          (then (i32.add (i32.const 1000000) (tstruct.get $N $v (tref.cast_read (tglobal.get $extra)))))
          (else (i32.add (i32.const 10000) (local.get $i))))) (then unreachable))
      (if (i32.eqz (tref.eq (tstruct.get $N $shared (tref.cast_read (local.get $n)))
        (if (result (tref null $N)) (local.get $cycle)
          (then (tglobal.get $tail)) (else (tref.null $N))))) (then unreachable))
      (if (i32.eqz (local.get $i)) (then
        (if (i32.eqz (tref.eq (local.get $n) (tglobal.get $tail))) (then unreachable))))
      (local.set $n (tstruct.get $N $next (tref.cast_read (local.get $n))))
      (br_if $walk (local.get $i)))
    (if (i32.eqz (tref.eq (local.get $n)
      (if (result (tref null $N)) (local.get $cycle)
        (then (tglobal.get $head)) (else (tref.null $N))))) (then unreachable))
    (loop $slots
      (if (i32.eqz (tref.eq
        (tarray.get $A (tref.cast_read (tglobal.get $array)) (local.get $i))
        (if (result (tref null $N)) (i32.or (i32.eq (local.get $i) (i32.sub (local.get $length) (i32.const 1)))
            (i32.and (i32.eqz (local.get $i)) (i32.eqz (tref.is_null (tglobal.get $extra)))))
          (then (tglobal.get $tail)) (else (tglobal.get $head))))) (then unreachable))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $slots (i32.lt_u (local.get $i) (local.get $length))))
    (i32.const 1)))
"#;

fn engine_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    Ok((engine, module))
}
fn ns(start: Instant) -> Result<u64> {
    u64::try_from(start.elapsed().as_nanos()).context("elapsed overflow")
}
fn checked_recovery_sample(sample: impl serde::Serialize) -> Result<Value> {
    let sample = serde_json::to_value(sample)?;
    ensure!(sample["valid"] == true, "invalid recovery measurement");
    for (total, unique, repeated) in [
        (
            "gc_record_reads",
            "unique_gc_records",
            "repeated_gc_record_reads",
        ),
        (
            "gc_record_bytes",
            "unique_gc_record_bytes",
            "repeated_gc_record_bytes",
        ),
    ] {
        let count = |key: &str| sample[key].as_u64().context("missing recovery counter");
        ensure!(
            Some(count(total)?) == count(unique)?.checked_add(count(repeated)?),
            "recovery counter partition mismatch: {total}"
        );
    }
    Ok(sample)
}

fn emit(ledger: &mut File, value: Value) -> Result<()> {
    serde_json::to_writer(&mut *ledger, &value)?;
    ledger.write_all(b"\n")?;
    ledger.flush()?;
    // The record describing an intentional process exit must survive that exit.
    ledger.sync_data()?;
    Ok(())
}
fn storage(directory: &Path) -> Result<Value> {
    let mut files = Vec::new();
    for name in ["memory", "log"] {
        let path = directory.join(name);
        if path.exists() {
            let meta = fs::metadata(path)?;
            files.push(json!({"name": name, "logical_bytes": meta.len(),
                "allocated_bytes": meta.blocks().checked_mul(512).context("st_blocks overflow")?}));
        }
    }
    Ok(
        json!({"files": files, "scope": "native files only; Unix st_blocks * 512 is filesystem allocation, not device traffic"}),
    )
}

// The oracle learns only numeric identities from the seed. Values, every edge,
// cycle closure, shared aliases and every array slot are independently modeled.
fn learn(store: &Store<()>, s: &Settings) -> Result<Value> {
    let table = store.transaction_object_table();
    let mut nodes = BTreeMap::new();
    let mut arrays = Vec::new();
    for id in table.persistent_object_ids()? {
        match table.payload(id)? {
            ObjectPayload::Struct(fields) => {
                if let Some(ObjectValue::I32(value)) = fields.first() {
                    if *value >= 10000 {
                        ensure!(
                            nodes.insert(*value, id.object_index).is_none(),
                            "duplicate node value"
                        );
                    }
                }
            }
            ObjectPayload::Array(slots) => arrays.push((id.object_index, slots)),
            _ => bail!("unexpected object kind"),
        }
    }
    let ids = (0..s.nodes)
        .map(|i| {
            nodes
                .get(&(10000 + i as i32))
                .copied()
                .context("missing seeded node")
        })
        .collect::<Result<Vec<_>>>()?;
    let head = ObjectValue::Ref(Some(ObjectId {
        object_index: ids[s.nodes - 1],
    }));
    let current = arrays
        .into_iter()
        .filter(|(_, slots)| slots.first() == Some(&head))
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    ensure!(current.len() == 1, "missing/ambiguous current array");
    Ok(json!({"nodes": ids, "array": current[0]}))
}
fn verify(
    store: &Store<()>,
    oracle: &Value,
    s: &Settings,
    case: &str,
    exact: bool,
) -> Result<Value> {
    let ids = oracle["nodes"]
        .as_array()
        .context("oracle nodes missing")?
        .iter()
        .map(|v| v.as_u64().context("invalid oracle ID"))
        .collect::<Result<Vec<_>>>()?;
    ensure!(ids.len() == s.nodes, "oracle node count changed");
    let reference =
        |id: Option<u64>| ObjectValue::Ref(id.map(|object_index| ObjectId { object_index }));
    let cycle = case == "shared-cycle";
    for (i, &id) in ids.iter().enumerate() {
        let next = if i > 0 {
            Some(ids[i - 1])
        } else if cycle {
            ids.last().copied()
        } else {
            None
        };
        let expected = ObjectPayload::Struct(vec![
            ObjectValue::I32(if i == ids.len() - 1 {
                oracle["head_value"].as_i64().unwrap_or(10000 + i as i64) as i32
            } else {
                10000 + i as i32
            }),
            reference(next),
            reference(cycle.then_some(ids[0])),
        ]);
        ensure!(
            store
                .transaction_object_table()
                .payload(ObjectId { object_index: id })?
                == expected,
            "value/edge/identity mismatch at node {i}, ID {id}"
        );
    }
    let array = oracle["array"].as_u64().context("oracle array missing")?;
    let mut slots = vec![reference(ids.last().copied()); s.length(case)];
    *slots.last_mut().unwrap() = reference(Some(ids[0]));
    let extras = oracle["extras"].as_array().cloned().unwrap_or_default();
    if !extras.is_empty() {
        slots[0] = reference(Some(ids[0]));
    }
    for (i, extra) in extras.iter().enumerate() {
        let id = extra.as_u64().context("invalid extra ID")?;
        ensure!(
            store
                .transaction_object_table()
                .payload(ObjectId { object_index: id })?
                == ObjectPayload::Struct(vec![
                    ObjectValue::I32((i + 1) as i32),
                    reference(if i == 0 { None } else { extras[i - 1].as_u64() }),
                    reference(ids.last().copied()),
                ]),
            "churn allocation identity/value/edge mismatch"
        );
    }
    ensure!(
        store.transaction_object_table().payload(ObjectId {
            object_index: array
        })? == ObjectPayload::Array(slots),
        "array alias/length mismatch"
    );
    let mut expected_roots = [ids[0], *ids.last().unwrap(), array]
        .into_iter()
        .map(|object_index| ObjectId { object_index })
        .collect::<std::collections::BTreeSet<_>>();
    if let Some(extra) = extras.last() {
        expected_roots.insert(ObjectId {
            object_index: extra.as_u64().context("invalid extra root")?,
        });
    }
    ensure!(
        store.transaction_state().persistent_root_ids()? == expected_roots,
        "persistent root identities changed"
    );
    if exact {
        let mut expected = ids.clone();
        expected.push(array);
        expected.extend(extras.iter().map(|v| v.as_u64().unwrap()));
        expected.sort_unstable();
        let actual = store
            .transaction_object_table()
            .persistent_object_ids()?
            .into_iter()
            .map(|id| id.object_index)
            .collect::<Vec<_>>();
        ensure!(
            actual == expected,
            "completed collector retained unexpected objects or lost identities"
        );
    }
    Ok(
        json!({"nodes_checked": ids.len(), "array_slots_checked": s.length(case), "exact_live_set": exact,
        "values_edges_numeric_identity_and_aliases": true,
        "head_value": oracle["head_value"].as_i64().unwrap_or(10000 + s.nodes as i64 - 1),
        "extras": extras, "extra_count": extras.len(), "array_slot_zero_moved": !extras.is_empty()}),
    )
}
// Checked storage permits one module instance per Store. Instantiate only
// after admission (churn) or when collection has completed (guest validation).
fn guest_instance<'a>(
    store: &mut Store<()>,
    module: &Module,
    instance: &'a mut Option<Instance>,
) -> Result<&'a Instance> {
    if instance.is_none() {
        *instance = Some(Instance::new(store, module, &[])?);
    }
    Ok(instance.as_ref().unwrap())
}

fn guest_verify(
    store: &mut Store<()>,
    module: &Module,
    s: &Settings,
    case: &str,
    instance: &mut Option<Instance>,
) -> Result<()> {
    let instance = guest_instance(store, module, instance)?;
    ensure!(
        instance
            .get_typed_func::<(i32, i32, i32), i32>(&mut *store, "check")?
            .call(
                store,
                (
                    s.nodes as i32,
                    s.length(case) as i32,
                    i32::from(case == "shared-cycle")
                )
            )?
            == 1,
        "guest oracle failed"
    );
    Ok(())
}

fn blob(reader: &mut super::persist::GcPageReader, reference: GcPageRef) -> Result<Vec<u8>> {
    let len = blob_len(reader, reference)?;
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < len {
        let (page, at) = read_blob_leaf(reader, reference, bytes.len() as u64)?;
        let part = page.get(at..).context("context cursor outside leaf")?;
        ensure!(
            !part.is_empty() && part.len() as u64 <= len - bytes.len() as u64,
            "invalid context span"
        );
        bytes.extend_from_slice(part);
    }
    Ok(bytes)
}

// Same raw block counters as durable_gc_measurement_tests/physical.rs, with
// PGC stream metadata and exact block keys retained across subprocesses.
fn observe(store: &Store<()>, directory: &Path) -> Result<Value> {
    let start = Instant::now();
    let state = store.transaction_state();
    let mut reader = state.durable_log.gc_page_reader()?;
    let mut totals = BTreeMap::<String, u64>::new();
    let mut blocks = Vec::new();
    for region in 0..reader.region_count()? {
        reader.with_region_view(region, |view| {
            let inc = view.storage_incarnation()?;
            for block in 0..view.num_blocks() {
                let meta = view.block_meta(u32::try_from(block)?)?;
                let status = match meta.state()? as u8 {
                    0 => "free_blocks",
                    1 => "active_blocks",
                    2 => "sealed_blocks",
                    3 => "retired_blocks",
                    _ => unreachable!(),
                };
                *totals.entry(status.to_owned()).or_default() += 1;
                *totals.entry("total_blocks".to_owned()).or_default() += 1;
                if meta.kind()? == GcBlockKind::Metadata {
                    *totals.entry("metadata_blocks".to_owned()).or_default() += 1;
                } else {
                    *totals.entry(format!("payload_{status}")).or_default() += 1;
                    if meta.is_active_or_sealed()? {
                        *totals
                            .entry("occupied_payload_blocks".to_owned())
                            .or_default() += 1;
                    }
                }
                blocks.push(json!([
                    inc.high,
                    inc.low,
                    region,
                    block,
                    meta.generation,
                    status
                ]));
                if !meta.is_active_or_sealed()? || meta.chunk_start != block as u32 {
                    continue;
                }
                if meta.kind()? == GcBlockKind::Log {
                    let header = view.log_block_header(block as u32)?;
                    if header.stream_id == PAGED_GC_STREAM {
                        *totals.entry("pgc_log_blocks".to_owned()).or_default() += 1;
                        *totals.entry("pgc_log_entries".to_owned()).or_default() +=
                            u64::from(header.entry_count);
                        for entry in 0..header.entry_count {
                            let entry = view.log_block_entry(block as u32, entry)?;
                            ensure!(entry.validate_crc32(), "PGC log metadata CRC invalid");
                        }
                    }
                } else if meta.kind()? == GcBlockKind::ObjectData {
                    let header = view.data_chunk_header(block as u32)?;
                    if header.stream_id == (PAGED_GC_STREAM | 0x4000_0000) {
                        *totals.entry("pgc_data_extents".to_owned()).or_default() += 1;
                        *totals
                            .entry("pgc_data_extent_blocks".to_owned())
                            .or_default() += u64::from(meta.chunk_blocks);
                        let tail = u64::from(header.tail_block_delta)
                            .checked_mul(view.block_size() as u64)
                            .and_then(|bytes| bytes.checked_add(u64::from(header.tail_in_block)))
                            .context("PGC extent tail overflow")?;
                        let total = totals
                            .entry("pgc_data_extent_tail_bytes".to_owned())
                            .or_default();
                        *total = total.checked_add(tail).context("PGC tail total overflow")?;
                    }
                }
            }
            *totals.entry("mapped_bytes".to_owned()).or_default() += (view.num_blocks() as u64)
                .checked_mul(view.block_size() as u64)
                .context("mapped size overflow")?;
            Ok(())
        })?;
    }
    for key in [
        "free_blocks",
        "active_blocks",
        "sealed_blocks",
        "retired_blocks",
        "metadata_blocks",
        "occupied_payload_blocks",
        "pgc_log_blocks",
        "pgc_log_entries",
        "pgc_data_extents",
        "pgc_data_extent_blocks",
        "pgc_data_extent_tail_bytes",
    ] {
        totals.entry(key.to_owned()).or_default();
    }
    // Select authority with the normal owned-mapping metadata scan. This is
    // observer overhead after open, not the cold-open recovery timing.
    let recovered = state
        .durable_log
        .recover_region_snapshot()?
        .context("owned recovery snapshot missing")?;
    let history = history::observe(&mut reader, recovered.gc_manifest)?;
    let protection = protection_capture::observe(store)?;
    let mut checkpoint = Value::Null;
    if let Some(reference) = recovered.gc_manifest {
        let mut collector =
            PagedDurableGc::recover_ref(&mut reader, reference, PagedGcConfig::default())?;
        let r = collector.report();
        let context = collector.context();
        ensure!(
            context.len() == 340 && context.starts_with(b"RGC6"),
            "unexpected runtime GC context schema"
        );
        let count = u64::from_le_bytes(context[4..12].try_into().unwrap());
        let roots = GcPageRef::decode(&context[12..92])?;
        let frontier = GcPageRef::decode(&context[92..172])?;
        let roots = blob(&mut reader, roots)?;
        ensure!(
            count.checked_mul(8) == Some(roots.len() as u64),
            "root context count mismatch"
        );
        let roots = roots
            .chunks_exact(8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
            .collect::<Vec<_>>();
        let final_union_sealed = context[253] == 1;
        let view = collector.view();
        let next_pending = collector.next_pending(&mut reader)?;
        let pending_cursor = match next_pending {
            Some(object_id) => Some(json!({"object_id": object_id,
                "cursor": collector.pending_cursor_for_test(&mut reader, object_id)?
                    .context("pending object has no checkpoint cursor")?})),
            None => None,
        };
        checkpoint = json!({"manifest_ref": reference.encode().to_vec(), "epoch": r.epoch, "sequence": r.sequence, "phase": format!("{:?}", r.phase),
            "root_cursor": r.root_cursor, "discovered": r.discovered, "pending": r.pending, "work": r.work,
            "next_pending_id": next_pending, "next_pending_cursor": pending_cursor,
            "final_union_sealed": final_union_sealed,
            "birth_frontier": view.birth_frontier, "generation": view.generation, "publication_cut": view.publication_cut,
            "captured_root_ids": roots, "captured_root_count": count, "frontier_context_bytes": blob_len(&mut reader, frontier)?,
            "scope": "selected committed PGC manifest recovered through paged reader; committed root/work plus the next pending object's durable scan cursor, not a census of all object cursors"});
    }
    let control = recovered.selected_control.as_ref().map(|selected| json!({
        "birth_stream_floor": selected.birth_floor(), "carried_root_facts": selected.roots().count(),
        "captured_streams": selected.streams().count(),
        "scope": "validated selected control authority; birth floor is a stream allocation floor, not a count of live objects"}));
    let (runtime_closing, runtime_sealed) = runtime_finalization(store);
    Ok(
        json!({"physical": totals, "block_generations": blocks, "checkpoint": checkpoint, "history": history, "protection": protection,
        "runtime_closing": runtime_closing, "runtime_finalized": runtime_sealed,
        "persistent_root_object_ids": recovered.root_object_ids, "selected_control": control,
        "application_frontier": recovered.application_frontier,
        "forgotten_application_commits": recovered.forgotten_application_commits,
        "filesystem": storage(directory)?, "observer_elapsed_ns": ns(start)?,
        "scope": "physical blocks across all owned native log regions; PGC counts include all raw active/sealed stream log entries and data extents, not just selected live dependencies; PGC extent tail bytes sum raw extent-header append positions including headers/padding, not authenticated page payload or exact failed-attempt bytes; Metadata subset overlaps state totals; payload excludes Metadata",
        "unavailable": {"exact_live_checkpoint_bytes": null, "retained_obsolete_gc_bytes": null,
            "staged_or_abandoned_page_bytes": null, "total_native_application_replay_entries": null, "repeated_trace_work": null,
            "reason": "unscoped complete dependency/liveness, abandoned-image, native replay and graph-trace totals remain unavailable; declared history/protection scopes, per-open native visits, accepted logical trace ordinals, isolated failed-attempt PGC image bytes and confirmed retirement are reported separately"}}),
    )
}

#[derive(Default)]
struct Totals {
    calls: u64,
    slices: u64,
    batches: u64,
    metadata_bytes: u64,
    gc_ns: u64,
    max_call_ns: u64,
    retired_bytes: u64,
    reclaimed_chunks: u64,
}
impl Totals {
    fn json(&self) -> Value {
        json!({"calls": self.calls, "slices": self.slices, "durable_batches": self.batches,
            "durable_metadata_bytes": self.metadata_bytes, "gc_api_ns": self.gc_ns, "max_gc_api_ns": self.max_call_ns,
            "control_retired_bytes": self.retired_bytes, "reclaimed_chunk_reports": self.reclaimed_chunks,
            "scope": "sum of per-invocation public reports in this child; retired bytes use control authority; reclaimed chunks count reports, not unique physical identities"})
    }
}

// Each round commits a rewrite, moves a reference and retains one fresh node.
// A second transaction attempts different writes/allocation and traps; compare
// the committed ID inventory as well as the full independent payload oracle.
fn churn(
    store: &mut Store<()>,
    module: &Module,
    directory: &Path,
    ledger: &mut File,
    label: &Value,
    s: &Settings,
    oracle: &mut Value,
    instance: &mut Option<Instance>,
) -> Result<()> {
    let marking = observe(store, directory)?;
    // Initialization/control batches can admit transactions before a PGC
    // marking checkpoint is committed. Wait without changing the oracle.
    if marking["checkpoint"]["phase"] != "Marking" {
        return Ok(());
    }
    let instance = guest_instance(store, module, instance)?;
    let function = instance.get_typed_func::<(i32, i32), ()>(&mut *store, "churn")?;
    let mut extras = oracle["extras"].as_array().cloned().unwrap_or_default();
    let initial = extras.len();
    ensure!(
        initial < s.churn_rounds,
        "all churn rounds already committed"
    );
    let round = initial + 1;
    let before = store.transaction_object_table().persistent_object_ids()?;
    function.call(&mut *store, (round as i32, 0))?;
    let after = store.transaction_object_table().persistent_object_ids()?;
    let added = after
        .iter()
        .filter(|id| !before.contains(id))
        .collect::<Vec<_>>();
    ensure!(added.len() == 1, "churn must publish one fresh identity");
    extras.push(json!(added[0].object_index));
    oracle["extras"] = json!(extras);
    oracle["head_value"] = json!(1000000 + round);
    verify(
        store,
        oracle,
        s,
        label["case"].as_str().context("case missing")?,
        false,
    )?;
    ensure!(
        function.call(&mut *store, (-(round as i32), 1)).is_err(),
        "abort transaction did not trap"
    );
    ensure!(
        store.transaction_object_table().persistent_object_ids()? == after,
        "abort published an identity"
    );
    let checks = verify(store, oracle, s, label["case"].as_str().unwrap(), false)?;
    // No process cut occurs between the committed transaction and this
    // synced oracle update; this is a planned-exit semantic workload.
    let mut file = File::create(directory.join("oracle.json"))?;
    serde_json::to_writer(&mut file, oracle)?;
    file.sync_all()?;
    emit(
        ledger,
        json!({"record": "application_churn", "label": label,
        "round": round, "committed_transactions": 1, "aborted_attempts": 1,
        "new_object_id": added[0].object_index, "latest_head_value": 1000000 + round,
        "oracle": oracle, "before": marking, "snapshot": observe(store, directory)?,
        "validation": checks, "scope": "transactions admitted during open retained-E marking; committed rewrite/ref move/allocation then trapping abort; oracle synced before planned exit"}),
    )?;
    Ok(())
}

fn drive(
    store: &mut Store<()>,
    directory: &Path,
    ledger: &mut File,
    label: &Value,
    s: &Settings,
    interrupt: bool,
    module: &Module,
    oracle: &mut Value,
    instance: &mut Option<Instance>,
    phase_cut: Option<&str>,
) -> Result<Value> {
    let initial_churn = oracle["extras"].as_array().map_or(0, Vec::len);
    let before = observe(store, directory)?;
    let base = &before["checkpoint"];
    let initial_work = base["work"].as_u64().unwrap_or(0);
    let tracing = super::trace_measurement::begin();
    let retiring = super::persist::protection_measurement::begin();
    let mut epoch = if base["phase"] == "Complete" {
        None
    } else {
        base["epoch"].as_u64()
    };
    let mut totals = Totals::default();
    let mut observed_batch = 0;
    for _ in 0..s.max_calls {
        let start = Instant::now();
        let r = store.transaction_persistent_gc(configured_gc(s))?;
        let elapsed = ns(start)?;
        totals.calls += 1;
        totals.slices += r.slices;
        totals.batches += r.durable_batches;
        totals.metadata_bytes += r.durable_metadata_bytes;
        totals.gc_ns += elapsed;
        totals.max_call_ns = totals.max_call_ns.max(elapsed);
        totals.retired_bytes += r.control_retired_bytes;
        totals.reclaimed_chunks += r.reclaimed_chunks.len() as u64;
        if let Some(epoch) = epoch {
            ensure!(epoch == r.epoch, "cycle epoch changed before completion");
        } else if r.epoch != 0 {
            epoch = Some(r.epoch);
        }
        if s.mvcc_interleaving
            && r.transactions_allowed
            && !r.complete
            && r.durable_batches > 0
            && oracle["extras"].as_array().map_or(0, Vec::len) < s.churn_rounds
            && (!interrupt || oracle["extras"].as_array().map_or(0, Vec::len) == initial_churn)
        {
            churn(store, module, directory, ledger, label, s, oracle, instance)?;
        }
        let (closing, sealed) = runtime_finalization(store);
        let phase_reached = match phase_cut {
            Some("closing") => closing,
            Some("sealed") => sealed,
            Some("relocated") => r.copied_objects > 0,
            Some("retired") => r.control_retired_bytes > 0 || !r.reclaimed_chunks.is_empty(),
            None => false,
            Some(_) => bail!("unsupported phase cut"),
        };
        if interrupt {
            ensure!(
                !r.complete,
                "cycle finished before planned exit; increase NODES/ARRAY_LEN or reduce RESTARTS"
            );
        }
        if r.durable_batches > 0 || r.complete || phase_reached {
            let possible_mark_exit = interrupt
                && store
                    .transaction_state()
                    .committed_gc_progress_for_test()
                    .is_some_and(|(phase, work, pending)| {
                        phase == super::durable_gc::GcPhase::Marking
                            && pending > 0
                            && work > initial_work
                            && work - initial_work >= s.min_work_per_exit
                    });
            // A complete physical history census grows with retained history.
            // Sample it during ordinary driving; planned exits and completion
            // always capture the exact current checkpoint and physical image.
            if !possible_mark_exit
                && !r.complete
                && !phase_reached
                && totals.batches != r.durable_batches
                && totals.batches - observed_batch < s.history_every_batches
            {
                continue;
            }
            observed_batch = totals.batches;
            let after = observe(store, directory)?;
            emit(
                ledger,
                json!({"record": "gc_progress", "label": label, "report": {
                "epoch": r.epoch, "slices": r.slices, "durable_batches": r.durable_batches,
                "durable_metadata_bytes": r.durable_metadata_bytes, "complete": r.complete,
                "marked_objects": r.marked_objects, "copied_objects": r.copied_objects, "copied_bytes": r.copied_bytes,
                "reclaimed_chunks": r.reclaimed_chunks, "control_retired_bytes": r.control_retired_bytes,
                "control_forget_batches": r.control_forget_batches, "recovery_retraced": r.recovery_retraced},
                "totals": totals.json(), "snapshot": after}),
            )?;
            let checkpoint = &after["checkpoint"];
            if phase_reached {
                ensure!(!r.complete, "phase cut reached only after cycle completion");
                return Ok(
                    json!({"totals": totals.json(), "before": before, "after": after,
                    "incomplete_marking": false, "cut_phase": phase_cut,
                    "cut_report": {"transactions_allowed":r.transactions_allowed,
                        "copied_objects":r.copied_objects,"copied_bytes":r.copied_bytes,
                        "control_retired_bytes":r.control_retired_bytes,"reclaimed_chunks":r.reclaimed_chunks},
                    "trace":tracing.finish(),"retirement_measurement":retiring.finish()}),
                );
            }
            if interrupt
                && (!s.mvcc_interleaving
                    || initial_churn == s.churn_rounds
                    || oracle["extras"]
                        .as_array()
                        .is_some_and(|v| v.len() > initial_churn))
                && totals.batches > 0
                && checkpoint["phase"] == "Marking"
                && checkpoint["pending"].as_u64().is_some_and(|n| n > 0)
                && checkpoint["work"]
                    .as_u64()
                    .is_some_and(|n| n > initial_work && n - initial_work >= s.min_work_per_exit)
            {
                ensure!(
                    checkpoint["epoch"].as_u64() == epoch,
                    "selected checkpoint epoch differs"
                );
                return Ok(
                    json!({"totals": totals.json(), "before": before, "after": after, "incomplete_marking": true, "trace": tracing.finish(), "retirement_measurement": retiring.finish()}),
                );
            }
            if r.complete {
                ensure!(
                    !s.mvcc_interleaving
                        || oracle["extras"]
                            .as_array()
                            .is_some_and(|v| v.len() == s.churn_rounds),
                    "cycle completed before churn admission"
                );
                return Ok(
                    json!({"totals": totals.json(), "before": before, "after": after, "incomplete_marking": false, "trace": tracing.finish(), "retirement_measurement": retiring.finish()}),
                );
            }
        }
    }
    emit(
        ledger,
        json!({"record":"drive_exhausted","label":label,"totals":totals.json(),
            "snapshot":observe(store,directory)?,"trace":tracing.finish(),
            "retirement_measurement":retiring.finish()}),
    )?;
    bail!("GC exceeded MAX_CALLS without reaching requested cut")
}

// One optional failed checkpoint attempt after an acknowledged marking batch.
// The first matching native fence may be allocation initialization, rather than
// the pre-LP dependency fence. Only the observed error/counters are claimed.
fn interrupt_mark_batch(
    store: &mut Store<()>,
    directory: &Path,
    oracle: &Value,
    s: &Settings,
    case: &str,
    before: Value,
) -> Result<Value> {
    let checkpoint = &before["checkpoint"];
    ensure!(
        checkpoint["phase"] == "Marking"
            && checkpoint["pending"].as_u64().is_some_and(|n| n > 0)
            && checkpoint["sequence"].as_u64().is_some_and(|n| n > 0),
        "batch cut requires a prior committed incomplete marking batch"
    );
    let attempt_before = protection_capture::attempt_snapshot(store)?;
    let pin = StorageBackingPin::open_existing(&directory.join("log"))?;
    let _fault = inject_mapping_io_fault(
        pin.key().clone(),
        MappingIoFaultKind::FenceData,
        1,
        MappingIoFaultTiming::After,
    );
    let tracing = super::trace_measurement::begin();
    let retiring = super::persist::protection_measurement::begin();
    let mut totals = Totals::default();
    for _ in 0..s.max_calls {
        let start = Instant::now();
        let result = store.transaction_persistent_gc(configured_gc(s));
        let elapsed = ns(start)?;
        match result {
            Ok(r) => {
                ensure!(
                    !r.complete
                        && r.durable_batches == 0
                        && Some(r.epoch) == checkpoint["epoch"].as_u64(),
                    "batch cut committed or completed before the requested fence"
                );
                ensure!(
                    r.copied_objects == 0
                        && r.control_retired_bytes == 0
                        && r.reclaimed_chunks.is_empty(),
                    "batch cut reached physical cleaning"
                );
                totals.calls += 1;
                totals.slices += r.slices;
                totals.metadata_bytes += r.durable_metadata_bytes;
                totals.gc_ns += elapsed;
                totals.max_call_ns = totals.max_call_ns.max(elapsed);
            }
            Err(error) => {
                let error = format!("{error:#}");
                ensure!(
                    error.contains("injected actual mapping FenceData fault After"),
                    "unexpected marking batch error: {error}"
                );
                let after = observe(store, directory)?;
                ensure!(
                    after["checkpoint"]["phase"] == "Marking"
                        && after["checkpoint"] == before["checkpoint"],
                    "failed attempt changed the selected committed marking checkpoint"
                );
                for key in [
                    "application_frontier",
                    "forgotten_application_commits",
                    "persistent_root_object_ids",
                ] {
                    ensure!(after[key] == before[key], "batch cut changed {key}");
                }
                let attempt_after = protection_capture::attempt_snapshot(store)?;
                let images = protection::failed_attempt(&attempt_before, &attempt_after, true)
                    .map_err(|e| crate::format_err!("{e}"))?;
                ensure!(
                    attempt_before.published == attempt_after.published,
                    "failed marking attempt changed PGC publication identities"
                );
                let produced = attempt_after.images.difference(&attempt_before.images)
                    .map(|image| json!({"incarnation": [image.extent.incarnation.0, image.extent.incarnation.1],
                        "region": image.extent.region, "chunk": image.extent.chunk,
                        "generation": image.extent.generation, "offset": image.offset,
                        "bytes": image.bytes, "digest": image.digest,
                        "published": attempt_after.published.contains(image)}))
                    .collect::<Vec<_>>();
                let failed_images = json!({"format": "pgc-failed-attempt-v1", "exact": images.exact,
                    "isolated_append_only": true,
                    "inventory_complete": attempt_before.inventory_complete && attempt_after.inventory_complete,
                    "publications_complete": attempt_before.publications_complete && attempt_after.publications_complete,
                    "produced_record_bytes": images.produced_bytes,
                    "produced_published_record_bytes": images.produced_published_bytes,
                    "produced_unpublished_record_bytes": images.produced_unpublished_bytes,
                    "produced_publication_unknown_record_bytes": images.produced_publication_unknown_bytes,
                    "preexisting_newly_published_record_bytes": images.preexisting_newly_published_bytes,
                    "disappeared_record_bytes": images.disappeared_bytes, "produced": produced,
                    "scope": "validated PGC images produced by this isolated append-only marking attempt; excludes allocator headers and non-PGC records; unpublished does not imply reclaimable"});
                let checks = verify(store, oracle, s, case, false)?;
                return Ok(
                    json!({"record": "batch_cut", "before": before, "snapshot": after, "trace": tracing.finish(), "failed_attempt_images": failed_images, "retirement_measurement": retiring.finish(),
                    "successful_call_totals": totals.json(), "attempted_gc_calls": totals.calls + 1,
                    "failed_call": {"error": error, "gc_api_ns": elapsed,
                        "durable_metadata_bytes": null, "slices": null, "durable_batches": null},
                    "validation": checks, "selected_checkpoint_unchanged": true,
                    "application_data_and_frontier_unchanged": true,
                    "hook": "first matching actual native mapping FenceData After while advancing marking",
                    "scope": "error return then process exit, skipping Store Drop; first fence can initialize an extent before checkpoint dependency flush; no claim that all staged pages were flushed or that a syscall was killed; failed-call metadata/slice counters unavailable"}),
                );
            }
        }
    }
    bail!("marking batch performed no matching fence within MAX_CALLS")
}

// Concrete recovery cut reused from durable_gc_integration_tests/pending_publication.
// A pending control publication makes cold open adopt/fence real durable work.
fn prepare_recovery_cut(store: &mut Store<()>, directory: &Path, s: &Settings) -> Result<Value> {
    let mut reserved = false;
    for _ in 0..s.max_calls {
        let r = store.transaction_persistent_gc(configured_gc(s))?;
        ensure!(!r.complete, "completed before control reservation");
        if r.control_capture_encoded_records > 0 {
            reserved = true;
            break;
        }
    }
    ensure!(reserved, "no encoded pending control publication");
    let pin = StorageBackingPin::open_existing(&directory.join("log"))?;
    let _fault = inject_mapping_io_fault(
        pin.key().clone(),
        MappingIoFaultKind::FenceData,
        1,
        MappingIoFaultTiming::After,
    );
    for _ in 0..8 {
        match store.transaction_persistent_gc(configured_gc(s)) {
            Ok(r) => ensure!(!r.complete, "pending publication completed without fault"),
            Err(error) => {
                let error = format!("{error:#}");
                ensure!(
                    error.contains("injected actual mapping"),
                    "unexpected publication error: {error}"
                );
                return Ok(
                    json!({"hook": "actual mapping FenceData After, first matching operation", "error": error}),
                );
            }
        }
    }
    bail!("pending control publication performed no matching fence")
}

#[test]
#[ignore = "internal subprocess only; use durable_gc_interruption_measurements"]
fn durable_gc_interruption_child() -> Result<()> {
    ensure!(
        setting::<String>("CHILD", "")? == "1",
        "child requires driver token"
    );
    let directory =
        PathBuf::from(std::env::var_os(format!("{PREFIX}CHILD_DIR")).context("missing CHILD_DIR")?);
    let ledger_path = std::env::var_os(format!("{PREFIX}LEDGER")).context("missing LEDGER")?;
    let mut ledger = OpenOptions::new().append(true).open(ledger_path)?;
    let stage: String = setting("STAGE", "")?;
    let case: String = setting("CASE", "")?;
    ensure!(CASES.contains(&case.as_str()), "invalid child case");
    let label = json!({"case": case, "arm": setting::<String>("ARM", "")?,
        "stage": stage, "restart": setting::<usize>("RESTART", "0")?, "pid": std::process::id()});
    let s = Settings::read()?;
    let (engine, module) = engine_module()?;
    let mut store = Store::new(&engine, ());
    let mut instance = None;
    let memory = directory.join("memory");
    let log = directory.join("log");
    if stage == "seed" {
        store.create_transaction_storage(&module, &memory, &log, s.log_blocks)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        let seed = instance.get_typed_func::<(i32, i32, i32, i32), ()>(&mut store, "seed")?;
        // Replace an entire graph once to leave ordinary obsolete object data.
        for base in [-(s.nodes as i32), 10000] {
            seed.call(
                &mut store,
                (
                    s.nodes as i32,
                    s.length(&case) as i32,
                    base,
                    i32::from(case == "shared-cycle"),
                ),
            )?;
        }
        let oracle = learn(&store, &s)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join("oracle.json"))?;
        serde_json::to_writer(&mut file, &oracle)?;
        file.sync_all()?;
        let checks = verify(&store, &oracle, &s, &case, false)?;
        ensure!(
            instance
                .get_typed_func::<(i32, i32, i32), i32>(&mut store, "check")?
                .call(
                    &mut store,
                    (
                        s.nodes as i32,
                        s.length(&case) as i32,
                        i32::from(case == "shared-cycle")
                    )
                )?
                == 1,
            "seed guest oracle failed"
        );
        emit(
            &mut ledger,
            json!({"record": "seed", "label": label, "oracle": oracle, "validation": checks, "snapshot": observe(&store, &directory)?}),
        )?;
        return Ok(());
    }
    if stage == "recovery_cut" {
        let pin = StorageBackingPin::open_existing(&log)?;
        let _fault = inject_mapping_io_fault(
            pin.key().clone(),
            MappingIoFaultKind::FenceData,
            1,
            MappingIoFaultTiming::After,
        );
        let run = super::recovery_measurement::begin();
        let start = Instant::now();
        let result = store.open_transaction_storage(&module, &memory, &log);
        let elapsed = ns(start)?;
        let recovery_measurement = checked_recovery_sample(run.finish())?;
        let error = result.expect_err("recovery must reach pending-publication fence");
        let error = format!("{error:#}");
        ensure!(
            error.contains("injected actual mapping"),
            "unexpected recovery error: {error}"
        );
        emit(
            &mut ledger,
            json!({"record": "recovery_interruption", "label": label, "status": "covered",
            "cut": "cold open of pending control publication: first actual FenceData succeeds, acknowledgement is lost",
            "recovery_until_error_ns": elapsed, "recovery_measurement": recovery_measurement, "error": error, "filesystem": storage(&directory)?,
            "scope": "exit follows injected error return from inside open; Rust unwinding/cleanup inside open may already have run; no claim of a kill at the instruction or power failure"}),
        )?;
        std::process::exit(EXIT_RECOVERY);
    }
    let run = super::recovery_measurement::begin();
    let start = Instant::now();
    let result = store.open_transaction_storage(&module, &memory, &log);
    let open_ns = ns(start)?;
    let recovery_measurement = checked_recovery_sample(run.finish())?;
    result?;
    let mut oracle: Value = serde_json::from_slice(&fs::read(directory.join("oracle.json"))?)?;
    let checks = verify(&store, &oracle, &s, &case, false)?;
    let opened = observe(&store, &directory)?;
    // Following a batch-cut exit, the next fresh process must recover the older
    // selected checkpoint; allocation repair may change raw physical counters.
    let previous = read_rows(&PathBuf::from(
        std::env::var_os(format!("{PREFIX}LEDGER")).context("missing LEDGER")?,
    ))?
    .pop()
    .context("missing preceding child terminal record")?;
    if previous["record"] == "batch_cut"
        && previous["label"]["case"] == case
        && previous["label"]["arm"] == label["arm"]
    {
        ensure!(
            opened["checkpoint"] == previous["snapshot"]["checkpoint"],
            "cold recovery changed the checkpoint selected before batch-cut exit"
        );
        for key in [
            "application_frontier",
            "forgotten_application_commits",
            "persistent_root_object_ids",
        ] {
            ensure!(
                opened[key] == previous["snapshot"][key],
                "cold recovery changed {key}"
            );
        }
    }
    emit(
        &mut ledger,
        json!({"record": "cold_open", "label": label, "recovery_ns": open_ns, "recovery_measurement": recovery_measurement,
        "scope": "open_transaction_storage only; excludes engine/module construction, Store construction, observer scans and oracle", "validation": checks, "snapshot": opened}),
    )?;
    if stage == "batch_cut" {
        ensure!(
            setting::<bool>("MARK_BATCH_CUT", "false")?,
            "batch cut must be explicitly enabled"
        );
        ensure!(
            previous["record"] == "mark_exit"
                && previous["label"]["case"] == case
                && previous["label"]["arm"] == label["arm"]
                && previous["label"]["restart"] == label["restart"]
                && previous["progress"]["after"]["checkpoint"] == opened["checkpoint"],
            "batch cut must immediately follow its acknowledged marking exit"
        );
        let mut attempt = interrupt_mark_batch(&mut store, &directory, &oracle, &s, &case, opened)?;
        attempt["label"] = label;
        emit(&mut ledger, attempt)?;
        std::process::exit(EXIT_BATCH);
    }
    if stage == "mark_exit" || stage == "complete" || stage.starts_with("phase_") {
        let phase = stage.strip_prefix("phase_");
        ensure!(
            phase.is_none_or(|p| s.phase_cuts.iter().any(|q| q == p)),
            "phase child target not configured"
        );
        let progress = drive(
            &mut store,
            &directory,
            &mut ledger,
            &label,
            &s,
            stage == "mark_exit",
            &module,
            &mut oracle,
            &mut instance,
            phase,
        )?;
        let checks = verify(&store, &oracle, &s, &case, stage == "complete")?;
        if stage == "complete" {
            guest_verify(&mut store, &module, &s, &case, &mut instance)?;
        }
        emit(
            &mut ledger,
            json!({"record": if phase.is_some() {"phase_exit"} else {stage.as_str()}, "label": label, "progress": progress, "validation": checks}),
        )?;
        if stage == "mark_exit" {
            std::process::exit(EXIT_MARK);
        }
        if phase.is_some() {
            std::process::exit(EXIT_PHASE);
        }
    } else if stage == "prepare_recovery_cut" {
        guest_verify(&mut store, &module, &s, &case, &mut instance)?;
        let fault = prepare_recovery_cut(&mut store, &directory, &s)?;
        emit(
            &mut ledger,
            json!({"record": "pending_publication_exit", "label": label, "fault": fault,
            "filesystem": storage(&directory)?, "scope": "separate postmark recovery fixture after primary comparison; skips Store Drop"}),
        )?;
        std::process::exit(EXIT_MARK);
    } else {
        ensure!(stage == "verify", "unknown child stage");
        let checks = verify(&store, &oracle, &s, &case, true)?;
        guest_verify(&mut store, &module, &s, &case, &mut instance)?;
        emit(
            &mut ledger,
            json!({"record": "final_reopen", "label": label, "validation": checks,
            "guest_values_and_identity": true, "snapshot": observe(&store, &directory)?}),
        )?;
    }
    Ok(())
}

fn child(
    directory: &Path,
    ledger: &Path,
    case: &str,
    arm: &str,
    stage: &str,
    restart: usize,
    expected: i32,
) -> Result<()> {
    let output = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            CHILD,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(format!("{PREFIX}CHILD"), "1")
        .env(format!("{PREFIX}CHILD_DIR"), directory)
        .env(format!("{PREFIX}LEDGER"), ledger)
        .env(format!("{PREFIX}CASE"), case)
        .env(format!("{PREFIX}ARM"), arm)
        .env(format!("{PREFIX}STAGE"), stage)
        .env(format!("{PREFIX}RESTART"), restart.to_string())
        .output()?;
    ensure!(
        output.status.code() == Some(expected),
        "{case}/{arm}/{stage}/{restart}: expected exit {expected}, got {:?}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = read_rows(ledger)?;
    let last = rows.last().context("child wrote no terminal record")?;
    let record = match stage {
        "verify" => "final_reopen",
        "recovery_cut" => "recovery_interruption",
        "prepare_recovery_cut" => "pending_publication_exit",
        stage if stage.starts_with("phase_") => "phase_exit",
        stage => stage,
    };
    ensure!(
        last["record"] == record
            && last["label"]["case"] == case
            && last["label"]["arm"] == arm
            && last["label"]["stage"] == stage
            && last["label"]["restart"].as_u64() == Some(restart as u64),
        "child did not write its expected terminal record (wrong/zero-test binary?)"
    );
    Ok(())
}

fn read_rows(path: &Path) -> Result<Vec<Value>> {
    fs::read_to_string(path)?
        .lines()
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn primary_summary(rows: &[Value], case: &str, arm: &str) -> Result<Value> {
    let rows = rows
        .iter()
        .filter(|r| r["label"]["case"] == case && r["label"]["arm"] == arm)
        .collect::<Vec<_>>();
    let mut totals = BTreeMap::<String, u64>::new();
    let mut peak_occupied = 0;
    let mut peak_pgc_entries = 0;
    let mut completed = false;
    let mut exits = 0;
    let mut batch_exits = 0;
    let mut failed_gc_ns = 0u64;
    for row in rows {
        if row["record"] == "cold_open" {
            *totals.entry("cold_open_ns".to_owned()).or_default() += row["recovery_ns"]
                .as_u64()
                .context("missing cold-open duration")?;
            *totals.entry("cold_opens".to_owned()).or_default() += 1;
        }
        if row["record"] == "batch_cut" {
            batch_exits += 1;
            failed_gc_ns = failed_gc_ns
                .checked_add(
                    row["failed_call"]["gc_api_ns"]
                        .as_u64()
                        .context("missing failed-call duration")?,
                )
                .context("failed-call timing overflow")?;
        }
        if row["record"] == "mark_exit"
            || row["record"] == "phase_exit"
            || row["record"] == "complete"
            || row["record"] == "batch_cut"
        {
            let child_totals = if row["record"] == "batch_cut" {
                &row["successful_call_totals"]
            } else {
                &row["progress"]["totals"]
            };
            for (key, value) in child_totals
                .as_object()
                .context("missing child GC totals")?
            {
                if let Some(value) = value.as_u64() {
                    let total = totals.entry(key.clone()).or_default();
                    if key == "max_gc_api_ns" {
                        *total = (*total).max(value);
                    } else {
                        *total = total.checked_add(value).context("summary overflow")?;
                    }
                }
            }
            exits += usize::from(row["record"] == "mark_exit");
            completed |= row["record"] == "complete";
        }
        if let Some(n) = row["snapshot"]["physical"]["occupied_payload_blocks"].as_u64() {
            peak_occupied = peak_occupied.max(n);
        }
        if let Some(n) = row["snapshot"]["physical"]["pgc_log_entries"].as_u64() {
            peak_pgc_entries = peak_pgc_entries.max(n);
        }
    }
    ensure!(completed, "missing primary completion");
    Ok(json!({"totals": totals, "marking_process_exits": exits,
        "batch_cut_process_exits": batch_exits, "failed_gc_calls": batch_exits,
        "failed_gc_api_ns": failed_gc_ns, "failed_call_metadata_bytes": null,
        "sampled_peak_occupied_payload_blocks": peak_occupied, "sampled_peak_pgc_log_entries": peak_pgc_entries,
        "scope": "sum of disjoint successful-invocation public reports, including batch-cut successes; failed calls/timing separate, failed-call metadata and slices unknown; max successful-call duration is not a hard pause bound; cold-open sum includes batch-cut opens and two final verify opens"}))
}

// Compare identical physical keys across every child, including reused blocks
// whose final state is free. A positive generation advance is physical reuse.
fn generation_reuse(rows: &[Value], case: &str, arm: &str) -> Result<Value> {
    let mut seen = BTreeMap::<(u64, u64, u64, u64), u64>::new();
    let mut reused = std::collections::BTreeSet::new();
    let mut advances = 0u64;
    for row in rows
        .iter()
        .filter(|r| r["label"]["case"] == case && r["label"]["arm"] == arm)
    {
        let sample = if row.get("snapshot").is_some() {
            &row["snapshot"]
        } else {
            &row["progress"]["after"]
        };
        if let Some(blocks) = sample["block_generations"].as_array() {
            for block in blocks {
                let n = |i: usize| block[i].as_u64().context("invalid generation sample");
                let key = (n(0)?, n(1)?, n(2)?, n(3)?);
                let generation = n(4)?;
                if let Some(old) = seen.insert(key, generation) {
                    ensure!(generation >= old, "physical generation regressed");
                    if generation > old {
                        reused.insert(key);
                        advances += generation - old;
                    }
                }
            }
        }
    }
    Ok(
        json!({"observed_generation_advances": advances, "distinct_reused_block_keys": reused.len(),
        "status": if advances > 0 { "observed" } else { "not_observed" },
        "scope": "same incarnation/region/block across all sampled child processes; no reuse inferred from growth or retired-byte subtraction"}),
    )
}

#[test]
#[ignore = "opt-in repeated-process-exit measurements; see tests/transaction_gc_measurements/interruption.md"]
fn durable_gc_interruption_measurements() -> Result<()> {
    let s = Settings::read()?;
    let selection: String = setting("CASES", &CASES.join(","))?;
    let cases = selection.split(',').map(str::trim).collect::<Vec<_>>();
    ensure!(
        !cases.is_empty()
            && cases
                .iter()
                .enumerate()
                .all(|(i, case)| CASES.contains(case) && !cases[..i].contains(case)),
        "CASES must contain distinct supported workloads"
    );
    let path = PathBuf::from(
        std::env::var_os(format!("{PREFIX}LEDGER"))
            .context("set WASMTIME_GC_INTERRUPT_LEDGER to a fresh JSONL path")?,
    );
    let mut ledger = OpenOptions::new()
        .append(true)
        .create_new(true)
        .open(&path)?;
    let parent = std::env::var_os(format!("{PREFIX}STORAGE_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let run = tempfile::tempdir_in(&parent)?;
    let recovery_cut: bool = setting("RECOVERY_CUT", "true")?;
    let mark_batch_cut: bool = setting("MARK_BATCH_CUT", "false")?;
    let budget = configured_gc(&s);
    emit(
        &mut ledger,
        json!({"record": "run", "format": "transaction-gc-interruption-v4",
        "cases": cases, "nodes": s.nodes, "array_len": s.array_len, "restarts": s.restarts,
        "reuse_rounds": s.reuse_rounds, "log_blocks": s.log_blocks, "max_calls": s.max_calls,
        "gc": {"slice_bytes": budget.slice_bytes, "slice_work": budget.slice_work, "slices_per_batch": budget.slices_per_batch, "metadata_work": budget.metadata_work, "max_slices": budget.max_slices}, "gc_budget": s.gc_budget, "min_work_per_exit": s.min_work_per_exit,
        "test_binary": std::env::current_exe()?.to_string_lossy(), "storage_parent": parent.to_string_lossy(),
        "debug_assertions": cfg!(debug_assertions), "transaction_mvcc": matches!(
            crate::TransactionBuildComponents::compiled().visibility,
            crate::TransactionVisibilityMode::Mvcc
        ),
        "native_coverage": super::recovery_measurement::coverage(),
        "phase_cuts": s.phase_cuts,
        "runner_provenance": setting::<String>("PROVENANCE", "unspecified")?,
        "mark_batch_cut": mark_batch_cut, "mvcc_interleaving": s.mvcc_interleaving, "churn_rounds": s.churn_rounds, "history_every_batches": s.history_every_batches,
        "mark_batch_interruption": if mark_batch_cut { "requested: first native FenceData After during each post-mark-exit attempt" } else { "not_covered: MARK_BATCH_CUT=false" },
        "recovery_interruption": if recovery_cut { "requested: pending-control FenceData After hook" } else { "not_covered: disabled by RECOVERY_CUT=false" },
        "timing_scope": "cold process reopen, warm OS page cache allowed; no drop_caches or device traffic claims; summed child GC/open times exclude compiler, observers, ledger sync, process startup and parent orchestration",
        "birth_roots_scope": "captured GC root IDs plus birth_frontier, current recovered persistent root IDs and selected control birth-stream floor; no inferred live/obsolete-byte split"}),
    )?;
    for case in cases {
        for arm in ["uninterrupted", "interrupted"] {
            let directory = run.path().join(format!("{case}-{arm}"));
            fs::create_dir(&directory)?;
            let start = Instant::now();
            child(&directory, &path, case, arm, "seed", 0, 0)?;
            if arm == "interrupted" {
                for restart in 0..s.restarts {
                    child(
                        &directory,
                        &path,
                        case,
                        arm,
                        "mark_exit",
                        restart,
                        EXIT_MARK,
                    )?;
                    if mark_batch_cut {
                        child(
                            &directory,
                            &path,
                            case,
                            arm,
                            "batch_cut",
                            restart,
                            EXIT_BATCH,
                        )?;
                    }
                }
            }
            if arm == "interrupted" {
                for (index, phase) in s.phase_cuts.iter().enumerate() {
                    child(
                        &directory,
                        &path,
                        case,
                        arm,
                        &format!("phase_{phase}"),
                        index,
                        EXIT_PHASE,
                    )?;
                }
            }
            child(&directory, &path, case, arm, "complete", s.restarts, 0)?;
            // Repeated independent cold processes preserve exact values/aliases.
            for restart in 0..2 {
                child(&directory, &path, case, arm, "verify", restart, 0)?;
            }
            let primary_wall_ns = ns(start)?;
            let primary = primary_summary(&read_rows(&path)?, case, arm)?;
            emit(
                &mut ledger,
                json!({"record": "primary_complete", "label": {"case": case, "arm": arm},
                "wall_ns": primary_wall_ns, "summary": primary, "scope": "includes seed, subprocess/module setup, observers, JSONL sync and two final cold verifications"}),
            )?;
            // Subsequent whole cycles exercise retirement and allocation reuse.
            for round in 0..s.reuse_rounds {
                child(
                    &directory,
                    &path,
                    case,
                    arm,
                    "complete",
                    s.restarts + 1 + round,
                    0,
                )?;
            }
            if arm == "interrupted" && recovery_cut {
                child(
                    &directory,
                    &path,
                    case,
                    arm,
                    "prepare_recovery_cut",
                    0,
                    EXIT_MARK,
                )?;
                child(
                    &directory,
                    &path,
                    case,
                    arm,
                    "recovery_cut",
                    0,
                    EXIT_RECOVERY,
                )?;
                child(
                    &directory,
                    &path,
                    case,
                    arm,
                    "complete",
                    s.restarts + s.reuse_rounds + 1,
                    0,
                )?;
            }
            for restart in 2..4 {
                child(&directory, &path, case, arm, "verify", restart, 0)?;
            }
            let rows = read_rows(&path)?;
            let reuse = generation_reuse(&rows, case, arm)?;
            emit(
                &mut ledger,
                json!({"record": "scenario_complete", "label": {"case": case, "arm": arm},
                "generation_reuse": reuse, "filesystem": storage(&directory)?,
                "primary_wall_ns": primary_wall_ns, "wall_including_reuse_and_recovery_fixture_ns": ns(start)?,
                "recovery_interruption": if arm == "interrupted" && recovery_cut { "covered" } else { "not_covered: not requested in this arm" }}),
            )?;
        }
        let rows = read_rows(&path)?;
        let primaries = rows
            .iter()
            .filter(|r| r["record"] == "primary_complete" && r["label"]["case"] == case)
            .cloned()
            .collect::<Vec<_>>();
        ensure!(
            primaries.len() == 2,
            "comparison requires both primary arms"
        );
        emit(
            &mut ledger,
            json!({"record": "comparison", "case": case, "arms": primaries,
            "scope": "primary arms only; excludes subsequent reuse cycles and ancillary pending-publication recovery interruption; arms retain independently learned exact IDs and the same logical graph"}),
        )?;
    }
    emit(
        &mut ledger,
        json!({"record": "complete", "format": "transaction-gc-interruption-v4"}),
    )?;
    Ok(())
}
