//! Opt-in milestone 1 measurements of the public Store API and test-only observers.
//! See tests/transaction_gc_measurements/README.md for the module hook and schema.

use crate::prelude::*;
use crate::runtime::vm::block_region::io_measurement;
use crate::{Config, Engine, Instance, Module, Store, TransactionPersistentGcConfig};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::str::FromStr;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

mod allocation_profile;
mod capacity;
mod cycle_graph;
mod physical;
#[cfg(feature = "transaction-mvcc")]
mod retained;

pub(super) use physical::stress::{multi_store, route};

const PREFIX: &str = "WASMTIME_GC_MEASURE_";
const CASES: [&str; 7] = [
    "unchanged_heap",
    "few_updates",
    "root_removal",
    "churn",
    "large_roots",
    "large_array",
    "cycle_graph",
];

fn setting<T: FromStr>(name: &str, default: &str) -> Result<T> {
    let key = format!("{PREFIX}{name}");
    let text = match std::env::var(&key) {
        Ok(text) => text,
        Err(std::env::VarError::NotPresent) => default.to_owned(),
        Err(error) => bail!("{key}: {error}"),
    };
    text.parse()
        .ok()
        .with_context(|| format!("invalid {key}={text:?}"))
}

/// `RECLAMATION=compacting|non-moving` selects the cycle's reclamation mode.
fn reclamation_setting() -> Result<crate::TransactionGcReclamation> {
    let value: String = setting("RECLAMATION", "compacting")?;
    match value.as_str() {
        "compacting" => Ok(crate::TransactionGcReclamation::Compacting),
        "non-moving" => Ok(crate::TransactionGcReclamation::NonMoving),
        _ => bail!("invalid {PREFIX}RECLAMATION={value:?}: compacting or non-moving"),
    }
}

struct Settings {
    sizes: Vec<usize>,
    cases: Vec<&'static str>,
    rounds: usize,
    seed: u64,
    updates: usize,
    array_factor: usize,
    log_blocks: u32,
    max_calls: usize,
    gc: TransactionPersistentGcConfig,
}

impl Settings {
    fn read() -> Result<Self> {
        Self::read_with_defaults("32,128", "3")
    }

    fn read_with_defaults(default_sizes: &str, default_rounds: &str) -> Result<Self> {
        let sizes: String = setting("SIZES", default_sizes)?;
        let sizes = sizes
            .split(',')
            .map(|s| {
                s.trim()
                    .parse::<usize>()
                    .ok()
                    .context("invalid SIZES entry")
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            !sizes.is_empty() && sizes.iter().all(|&n| n >= 2),
            "sizes must be >= 2"
        );
        ensure!(
            sizes
                .iter()
                .enumerate()
                .all(|(i, n)| !sizes[..i].contains(n)),
            "sizes must be distinct"
        );
        let defaults = TransactionPersistentGcConfig::default();
        let max_slices: u64 = setting("MAX_SLICES", "0")?;
        let selected: String = setting("CASES", &CASES.join(","))?;
        let requested: Vec<_> = selected.split(',').map(str::trim).collect();
        ensure!(
            !requested.is_empty()
                && requested.iter().all(|case| CASES.contains(case))
                && requested
                    .iter()
                    .enumerate()
                    .all(|(i, case)| !requested[..i].contains(case)),
            "CASES must contain distinct supported case names"
        );
        let settings = Self {
            sizes,
            cases: CASES
                .into_iter()
                .filter(|case| requested.contains(case))
                .collect(),
            rounds: setting("ROUNDS", default_rounds)?,
            seed: setting("SEED", "1")?,
            updates: setting("UPDATES", "2")?,
            array_factor: setting("ARRAY_FACTOR", "16")?,
            log_blocks: setting("LOG_BLOCKS", "256")?,
            max_calls: setting("MAX_CALLS", "100000")?,
            gc: TransactionPersistentGcConfig {
                interleave_transactions: false,
                reclamation: reclamation_setting()?,
                slice_bytes: setting("SLICE_BYTES", &defaults.slice_bytes.to_string())?,
                slice_work: setting("SLICE_WORK", &defaults.slice_work.to_string())?,
                slices_per_batch: setting(
                    "SLICES_PER_BATCH",
                    &defaults.slices_per_batch.to_string(),
                )?,
                metadata_cache_bytes: {
                    let value: String = setting("METADATA_CACHE_BYTES", "")?;
                    if value.is_empty() {
                        None
                    } else {
                        Some(
                            value
                                .parse::<usize>()
                                .context("invalid METADATA_CACHE_BYTES")?,
                        )
                    }
                },
                metadata_work: setting("METADATA_WORK", &defaults.metadata_work.to_string())?,
                max_slices: (max_slices != 0).then_some(max_slices),
            },
        };
        ensure!(
            settings.rounds > 0
                && settings.array_factor > 0
                && settings.log_blocks > 0
                && settings.max_calls > 0
                && settings.updates > 0,
            "counts must be positive"
        );
        ensure!(
            !settings.cases.contains(&"cycle_graph") || settings.rounds >= 2,
            "cycle_graph requires ROUNDS >= 2; select the original six cases explicitly for a one-round run"
        );
        for &size in &settings.sizes {
            let length = size
                .checked_mul(settings.array_factor)
                .context("array length overflow")?;
            ensure!(length <= i32::MAX as usize, "array length must fit i32");
        }
        Ok(settings)
    }

    fn json(&self) -> Value {
        json!({
            "sizes": self.sizes, "cases": self.cases, "rounds": self.rounds, "seed": self.seed,
            "updates": self.updates, "array_factor": self.array_factor,
            "log_blocks": self.log_blocks, "log_block_bytes": 512 * 1024,
            "max_calls": self.max_calls,
            "gc": {
                "slice_bytes": self.gc.slice_bytes, "slice_work": self.gc.slice_work,
                "slices_per_batch": self.gc.slices_per_batch,
                "metadata_cache_bytes": self.gc.metadata_cache_bytes,
                "metadata_work": self.gc.metadata_work, "max_slices": self.gc.max_slices,
                "reclamation": format!("{:?}", self.gc.reclamation),
            },
        })
    }
}

// SplitMix64: explicit wrapping arithmetic keeps the workload stable across hosts.
fn random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut n = *state;
    n = (n ^ (n >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    n = (n ^ (n >> 27)).wrapping_mul(0x94d049bb133111eb);
    n ^ (n >> 31)
}

const GRAPH: &str = r#"
(module
  (rec
    (type $N (tstruct (field $value (mut i32)) (field $self (mut (tref null $N)))))
    (type $A (tarray (mut (tref null $N)))))
  (pglobal $array (mut (tref null $A)) (tref.null $A))
  (pglobal $anchor (mut (tref null $N)) (tref.null $N))
  ROOT_DECLS
  (tfunc $node (param $value i32) (result (tref $N))
    (local $n (tref null $N))
    (local.set $n (tstruct.new $N (local.get $value) (tref.null $N)))
    (tstruct.set $N $self (tref.cast_write (local.get $n)) (local.get $n))
    (tref.as_non_null (local.get $n)))
  (tfunc (export "seed") (param $count i32) (param $length i32) (param $seed i32)
    (local $i i32)
    (tglobal.set $anchor (tcall $node (local.get $seed)))
    (tglobal.set $array (tarray.new $A (tglobal.get $anchor) (local.get $length)))
    (local.set $i (i32.const 1))
    (loop $again
      (tarray.set $A (tref.cast_write (tglobal.get $array)) (local.get $i)
        (tcall $node (i32.xor (local.get $seed) (local.get $i))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $again (i32.lt_u (local.get $i) (local.get $count))))
    (tcall $install_roots))
  (tfunc (export "set") (param $i i32) (param $v i32)
    (tstruct.set $N $value
      (tref.cast_write (tarray.get $A (tref.cast_read (tglobal.get $array)) (local.get $i)))
      (local.get $v)))
  (tfunc (export "replace") (param $i i32) (param $v i32)
    (tarray.set $A (tref.cast_write (tglobal.get $array)) (local.get $i)
      (tcall $node (local.get $v))))
  (tfunc (export "remove") (param $i i32)
    (tarray.set $A (tref.cast_write (tglobal.get $array)) (local.get $i) (tref.null $N)))
  (tfunc (export "is_null") (param $i i32) (result i32)
    (tref.is_null (tarray.get $A (tref.cast_read (tglobal.get $array)) (local.get $i))))
  (tfunc (export "read") (param $i i32) (result i32 i32)
    (local $n (tref null $N))
    (local.set $n (tarray.get $A (tref.cast_read (tglobal.get $array)) (local.get $i)))
    (tstruct.get $N $value (tref.cast_read (local.get $n)))
    (tref.eq (local.get $n) (tstruct.get $N $self (tref.cast_read (local.get $n)))))
  (tfunc (export "length") (result i32)
    (tarray.len (tref.cast_read (tglobal.get $array))))
  (tfunc (export "alias") (result i32)
    (tref.eq (tglobal.get $anchor)
      (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.const 0))))
  ROOT_FUNCTIONS)
"#;

fn graph(roots: usize) -> String {
    let mut declarations = String::new();
    let mut functions = String::new();
    // Chunk generated functions to avoid large native frames at larger sizes.
    const CHUNK: usize = 64;
    for i in 0..roots {
        declarations.push_str(&format!(
            "(pglobal $r{i} (mut (tref null $N)) (tref.null $N))"
        ));
    }
    for part in 0..roots.div_ceil(CHUNK) {
        functions.push_str(&format!("(tfunc $install{part}"));
        for i in part * CHUNK..((part + 1) * CHUNK).min(roots) {
            functions.push_str(&format!("(tglobal.set $r{i} (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.const {i})))"));
        }
        functions.push_str(&format!(
            ") (tfunc $check{part} (result i32) (local $ok i32) (local.set $ok (i32.const 1))"
        ));
        for i in part * CHUNK..((part + 1) * CHUNK).min(roots) {
            functions.push_str(&format!("(local.set $ok (i32.and (local.get $ok) (tref.eq (tglobal.get $r{i}) (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.const {i})))))"));
        }
        functions.push_str("(local.get $ok))");
    }
    functions.push_str("(tfunc $install_roots");
    for part in 0..roots.div_ceil(CHUNK) {
        functions.push_str(&format!("(tcall $install{part})"));
    }
    functions.push_str(") (tfunc (export \"check_roots\") (result i32) (local $ok i32) (local.set $ok (i32.const 1))");
    for part in 0..roots.div_ceil(CHUNK) {
        functions.push_str(&format!(
            "(local.set $ok (i32.and (local.get $ok) (tcall $check{part})))"
        ));
    }
    functions.push_str("(local.get $ok))");
    GRAPH
        .replace("ROOT_DECLS", &declarations)
        .replace("ROOT_FUNCTIONS", &functions)
}

fn verify(
    store: &mut Store<()>,
    instance: &Instance,
    expected: &[Option<i32>],
    length: usize,
) -> Result<Value> {
    let mut guest_calls = 0usize;
    let mut non_null_slots = 0usize;
    let len = instance.get_typed_func::<(), i32>(&mut *store, "length")?;
    ensure!(
        len.call(&mut *store, ())? == length as i32,
        "array length changed"
    );
    guest_calls += 1;
    let null = instance.get_typed_func::<i32, i32>(&mut *store, "is_null")?;
    let read = instance.get_typed_func::<i32, (i32, i32)>(&mut *store, "read")?;
    for i in 0..length {
        let value = expected[if i < expected.len() { i } else { 0 }];
        ensure!(
            null.call(&mut *store, i as i32)? == i32::from(value.is_none()),
            "null mismatch at {i}"
        );
        guest_calls += 1;
        if let Some(value) = value {
            non_null_slots += 1;
            ensure!(
                read.call(&mut *store, i as i32)? == (value, 1),
                "value/self-identity mismatch at {i}"
            );
            guest_calls += 1;
        }
    }
    for export in ["alias", "check_roots"] {
        let check = instance.get_typed_func::<(), i32>(&mut *store, export)?;
        ensure!(
            check.call(&mut *store, ())? == 1,
            "root alias mismatch: {export}"
        );
        guest_calls += 1;
    }
    Ok(
        json!({"slots_checked": length, "non_null_slots": non_null_slots,
        "guest_calls": guest_calls}),
    )
}

fn verify_workload(
    store: &mut Store<()>,
    instance: &Instance,
    expected: &[Option<i32>],
    length: usize,
    cycle: Option<cycle_graph::Model>,
) -> Result<Value> {
    if let Some(model) = cycle {
        model.verify(store, instance)
    } else {
        verify(store, instance, expected, length)
    }
}

fn storage(directory: &Path) -> Result<Value> {
    let mut paths = fs::read_dir(directory)?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    paths.sort();
    let mut files = Vec::new();
    let mut logical = 0u64;
    let mut allocated = 0u64;
    for path in paths {
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file(),
            "unexpected non-file in storage: {}",
            path.display()
        );
        let blocks = metadata
            .blocks()
            .checked_mul(512)
            .context("allocated size overflow")?;
        logical = logical
            .checked_add(metadata.len())
            .context("logical size overflow")?;
        allocated = allocated
            .checked_add(blocks)
            .context("allocated size overflow")?;
        files.push(json!({"name": path.file_name().unwrap().to_string_lossy(),
            "logical_bytes": metadata.len(), "allocated_bytes": blocks}));
    }
    Ok(
        json!({"files": files, "logical_bytes": logical, "allocated_bytes": allocated,
        "allocation_source": "Unix st_blocks * 512; filesystem allocation, not device writes"}),
    )
}

fn nanos(start: Instant) -> Result<u64> {
    u64::try_from(start.elapsed().as_nanos())
        .ok()
        .context("elapsed nanoseconds overflow")
}

// Only sibling components are summed. Child timings (GC API calls, setup and
// round breakdowns) are descriptive subsets, never additional parent components.
struct PhaseTimes {
    start: Instant,
    phases: BTreeMap<String, u64>,
}

impl PhaseTimes {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            phases: BTreeMap::new(),
        }
    }

    fn add(&mut self, name: &str, elapsed: u64) -> Result<()> {
        let value = self.phases.entry(name.to_owned()).or_default();
        *value = value
            .checked_add(elapsed)
            .context("phase duration overflow")?;
        Ok(())
    }

    fn record(&mut self, name: &str, start: Instant) -> Result<()> {
        self.add(name, nanos(start)?)
    }

    fn finish(self) -> Result<Value> {
        let elapsed = nanos(self.start)?;
        let accounted = self.phases.values().try_fold(0u64, |sum, value| {
            sum.checked_add(*value).context("phase total overflow")
        })?;
        let residual = elapsed
            .checked_sub(accounted)
            .context("overlapping phase durations")?;
        Ok(json!({"elapsed_ns": elapsed, "phase_ns": self.phases,
            "accounted_ns": accounted, "residual_ns": residual}))
    }
}

fn process_memory() -> Value {
    let unsupported = |reason: String| {
        json!({
            "status": "unsupported", "rss_bytes": null, "hwm_bytes": null,
            "gc_component_peak_bytes": null,
            "scope": "whole process; HWM is cumulative since process start", "reason": reason,
        })
    };
    if !cfg!(target_os = "linux") {
        return unsupported("/proc/self/status measurements require Linux".to_owned());
    }
    let status = match fs::read_to_string("/proc/self/status") {
        Ok(status) => status,
        Err(error) => return unsupported(error.to_string()),
    };
    let bytes = |key: &str| {
        let mut words = status
            .lines()
            .find_map(|line| line.strip_prefix(key))?
            .split_whitespace();
        let kib = words.next()?.parse::<u64>().ok()?;
        if words.next()? != "kB" || words.next().is_some() {
            return None;
        }
        kib.checked_mul(1024)
    };
    let rss = bytes("VmRSS:");
    let hwm = bytes("VmHWM:");
    json!({
        "status": if rss.is_some() && hwm.is_some() { "supported" } else { "partial_or_unsupported" },
        "source": "/proc/self/status VmRSS and VmHWM; kernel kB multiplied by 1024",
        "scope": "whole process; HWM is cumulative since process start",
        "rss_bytes": rss, "hwm_bytes": hwm,
        "gc_component_peak_bytes": null,
    })
}

fn store_objects(store: &Store<()>) -> Value {
    let table = store.transaction_object_table();
    let runtime_metadata = store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .map(|runtime| {
            runtime
                .retained_metadata_counts_for_test()
                .expect("measurement Runtime metadata count observation failed")
        });
    let usage = table.heap.usage();
    let mut heap = serde_json::Map::new();
    macro_rules! usage_fields {
        ($($field:ident),* $(,)?) => { $(heap.insert(stringify!($field).to_owned(), json!(usage.$field));)* };
    }
    usage_fields!(
        record_cells,
        occupied_cells,
        free_cells,
        disabled_cells,
        cell_capacity,
        cell_bytes,
        volatile_records,
        mapped_records,
        volatile_backing_bytes,
        volatile_encoded_bytes,
        owned_payload_bytes,
        transient_reserved_bytes,
        transient_peak_reserved_bytes,
        arena_metadata_bytes,
        arena_metadata_overlap_peak_bytes,
        arena_admission_transient_peak_bytes,
        arena_free_bytes,
        arena_occupied_bytes,
        arena_internal_slack_bytes,
        arena_reused_line_bytes,
        arena_freed_span_bytes,
        arena_reclamation_debt_bytes,
        arena_splits,
        arena_coalesces,
        arena_free_list_probes,
        arena_order_probes,
        arena_history_word_touches,
        arena_admitted_zeroed_bytes,
        arena_allocation_zeroed_bytes,
        arena_payload_copied_bytes,
        arena_metadata_written_bytes,
        arena_max_steps,
        arena_max_byte_work
    );
    json!({
        "resident_object_table_live_count": table.live_count(),
        "object_table_slot_length": table.slot_count(),
        "object_table_actual_metadata_entries": table.metadata_entry_count_for_test(),
        "runtime_retained_metadata_counts": runtime_metadata,
        "heap_usage": heap,
        "source": "Store ObjectTable logical high-water, actual sparse entries, heap.usage, and test-only retained Runtime metadata counts (O(N) observer); counts/capacities, not RSS or total owner peak; next_object_index is an allocation floor, not a live-entry count",
    })
}

fn io_snapshot(snapshot: &io_measurement::Snapshot) -> Value {
    let mut counters = serde_json::Map::new();
    macro_rules! fields {
        ($($field:ident),* $(,)?) => { $(counters.insert(stringify!($field).to_owned(), json!(snapshot.$field));)* };
    }
    fields!(
        write_attempted_calls,
        write_attempted_bytes,
        write_successful_calls,
        write_successful_bytes,
        read_attempted_calls,
        read_attempted_bytes,
        read_successful_calls,
        read_successful_bytes,
        flush_attempted_calls,
        flush_attempted_requested_bytes,
        flush_successful_calls,
        flush_successful_requested_bytes,
        flush_attempted_expanded_page_bytes,
        flush_expanded_page_bytes,
        flush_msync_attempted_calls,
        flush_msync_successful_calls,
        flush_msync_attempted_argument_bytes,
        flush_msync_successful_argument_bytes,
        fence_data_attempted_calls,
        fence_data_successful_calls,
        fence_all_attempted_calls,
        fence_all_successful_calls,
        write_adjacent_transitions,
        write_nonadjacent_transitions,
        write_backward_transitions,
        write_overlap_previous_calls,
        write_mapping_switches,
        registered_mappings,
        mapping_registry_overflow_calls,
        dax_operations_excluded,
    );
    for (class, values) in io_measurement::WriteClass::ALL
        .iter()
        .zip(snapshot.by_class.iter())
    {
        for (field, value) in [
            ("write_attempted_calls", values.write_attempted_calls),
            ("write_attempted_bytes", values.write_attempted_bytes),
            ("write_successful_calls", values.write_successful_calls),
            ("write_successful_bytes", values.write_successful_bytes),
        ] {
            counters.insert(format!("class_{}_{field}", class.name()), json!(value));
        }
    }
    json!({
        "counters": counters, "counter_overflowed": snapshot.counter_overflowed,
        "write_classification": snapshot.write_classification,
        "dax_supported": snapshot.dax_supported, "device_bytes_supported": snapshot.device_bytes_supported,
        "filesystem_operations_supported": snapshot.filesystem_operations_supported,
    })
}

fn io_delta(before: &Value, after: &Value) -> Result<Value> {
    let mut delta = serde_json::Map::new();
    for (name, after) in after["counters"]
        .as_object()
        .context("invalid I/O snapshot")?
    {
        let before = before["counters"][name]
            .as_u64()
            .context("invalid I/O counter")?;
        let value = after
            .as_u64()
            .and_then(|value| value.checked_sub(before))
            .context("I/O counter regressed")?;
        delta.insert(name.clone(), json!(value));
    }
    Ok(Value::Object(delta))
}

fn add_io(total: &mut serde_json::Map<String, Value>, delta: &Value) -> Result<()> {
    for (name, value) in delta.as_object().context("invalid I/O delta")? {
        let previous = total.get(name).and_then(Value::as_u64).unwrap_or(0);
        let next = previous
            .checked_add(value.as_u64().context("invalid I/O counter")?)
            .context("I/O aggregate overflow")?;
        total.insert(name.clone(), json!(next));
    }
    Ok(())
}

fn collect(store: &mut Store<()>, settings: &Settings, directory: &Path) -> Result<Value> {
    let before = storage(directory)?;
    let physical_before = physical::snapshot(store)?;
    let mut physical_peak = physical::Peak::default();
    physical_peak.observe(&physical_before)?;
    let mut calls = Vec::new();
    let (mut slices, mut batches, mut payload, mut copies, mut objects, mut retired, mut elapsed) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut io_total = serde_json::Map::new();
    let mut io_counter_overflowed = false;
    let (mut reused_copy_certificates, mut control_forget_batches) = (0u64, 0u64);
    let (
        mut control_bytes,
        mut control_records,
        mut control_sync_ns,
        mut rollback_bytes,
        mut retired_bytes,
    ) = (0u64, 0u64, 0u64, 0u64, 0u64);
    for _ in 0..settings.max_calls {
        let memory_before = process_memory();
        let objects_before = store_objects(store);
        let physical_call_before = physical::snapshot(store)?;
        physical_peak.observe(&physical_call_before)?;
        let allocation_before = allocation_profile::snapshot()?;
        let io_before = io_measurement::snapshot();
        let start = Instant::now();
        let result = {
            let _phase = allocation_profile::gc_phase()?;
            store.transaction_persistent_gc(settings.gc)
        };
        let ns = nanos(start)?;
        let io_after = io_measurement::snapshot();
        let allocation_after = allocation_profile::snapshot()?;
        let memory_after = process_memory();
        let objects_after = store_objects(store);
        let physical_call_after = physical::snapshot(store)?;
        physical_peak.observe(&physical_call_after)?;
        let report = result?;
        io_counter_overflowed |= io_before.counter_overflowed || io_after.counter_overflowed;
        let io_before = io_snapshot(&io_before);
        let io_after = io_snapshot(&io_after);
        let io_change = io_delta(&io_before, &io_after)?;
        add_io(&mut io_total, &io_change)?;
        elapsed += ns;
        slices += report.slices;
        batches += report.durable_batches;
        payload += report.durable_metadata_bytes;
        copies += report.copied_bytes;
        objects += report.copied_objects;
        retired += report.reclaimed_chunks.len() as u64;
        control_bytes += report.control_capture_encoded_bytes;
        control_records += report.control_capture_encoded_records;
        control_sync_ns += report.control_capture_synchronous_nanos;
        rollback_bytes += report.control_capture_rollback_bytes;
        retired_bytes += report.control_retired_bytes;
        reused_copy_certificates = reused_copy_certificates
            .checked_add(report.reused_copy_certificates)
            .context("reused certificate counter overflow")?;
        control_forget_batches = control_forget_batches
            .checked_add(report.control_forget_batches)
            .context("control forget batch counter overflow")?;
        let complete = report.complete;
        calls.push(json!({
            "epoch": report.epoch, "complete": complete, "slices": report.slices,
            "durable_batches": report.durable_batches,
            "durable_metadata_bytes": report.durable_metadata_bytes,
            "copied_bytes": report.copied_bytes, "copied_objects": report.copied_objects,
            "reclaimed_chunks": report.reclaimed_chunks,
            "marked_objects": report.marked_objects,
            "retained_oversize_chunks": report.retained_oversize_chunks,
            "reclamation": format!("{:?}", report.reclamation),
            "unreclaimed_mixed_chunks": report.unreclaimed_mixed_chunks,
            "unreclaimed_mixed_live_bytes": report.unreclaimed_mixed_live_bytes,
            "unreclaimed_mixed_dead_bytes": report.unreclaimed_mixed_dead_bytes,
            "recovery_retraced": report.recovery_retraced, "elapsed_ns": ns,
            "control_capture_encoded_bytes": report.control_capture_encoded_bytes,
            "control_capture_encoded_records": report.control_capture_encoded_records,
            "control_capture_synchronous_nanos": report.control_capture_synchronous_nanos,
            "control_capture_rollback_bytes": report.control_capture_rollback_bytes,
            "control_retired_bytes": report.control_retired_bytes,
            "reused_copy_certificates": report.reused_copy_certificates,
            "control_forget_batches": report.control_forget_batches,
            "process_memory_before": memory_before, "process_memory_after": memory_after,
            "store_objects_before": objects_before, "store_objects_after": objects_after,
            "physical_before": physical_call_before, "physical_after": physical_call_after,
            "allocation_profile_before": allocation_before, "allocation_profile_after": allocation_after,
            "application_io": {"before": io_before, "after": io_after, "delta": io_change},
        }));
        if complete {
            return Ok(
                json!({"calls": calls, "slices": slices, "durable_batches": batches,
                "durable_metadata_bytes": payload, "copied_bytes": copies, "copied_objects": objects,
                "retired_chunk_events": retired, "elapsed_ns": elapsed,
                "control_capture_encoded_bytes": control_bytes, "control_capture_encoded_records": control_records,
                "control_capture_synchronous_nanos": control_sync_ns, "control_capture_rollback_bytes": rollback_bytes,
                "control_retired_bytes": retired_bytes,
                "reused_copy_certificates": reused_copy_certificates,
                "control_forget_batches": control_forget_batches,
                "application_io": {"counters": io_total, "counter_overflowed": io_counter_overflowed,
                    "scope": "sum of GC-call deltas within one continuous scenario guard; locality predecessors may be outside the GC call",
                    "write_classification": "PrimitiveCallsiteV1", "dax_supported": false,
                    "device_bytes_supported": false, "filesystem_operations_supported": false,
                    "device_bytes": null, "other_backend_bytes": null},
                "physical_before": physical_before, "physical_after": physical_call_after,
                "physical_observed_peak": physical_peak.json(),
                "physical_observation_scope": "complete raw metadata scan before/after every GC API call, including MAX_SLICES returns; synchronous observer work excluded from GC elapsed/IO deltas but included in whole-scenario cost; no Native open",
                "storage_before": before, "storage_after": storage(directory)?}),
            );
        }
    }
    bail!("GC did not finish within MAX_CALLS={}", settings.max_calls)
}

fn emit(file: &mut File, value: Value) -> Result<()> {
    serde_json::to_writer(&mut *file, &value)?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(())
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn features() -> Vec<&'static str> {
    let mut enabled = Vec::new();
    macro_rules! feature {
        ($($name:literal),* $(,)?) => { $(if cfg!(feature = $name) { enabled.push($name); })* };
    }
    feature!(
        "std",
        "runtime",
        "cranelift",
        "wat",
        "gc",
        "gc-copying",
        "gc-drc",
        "gc-null",
        "transaction",
        "transaction-mvcc",
        "transaction-cc-lockbased",
        "transaction-cc-nowait-abort",
        "transaction-cc-optimistic-validation",
        "transaction-cc-strict-2pl",
        "transaction-cc-timestamp-ordering",
        "transaction-cc-wait-die",
        "transaction-cc-wound-wait"
    );
    enabled
}

#[test]
#[ignore = "opt-in file-backed GC measurements; see tests/transaction_gc_measurements/README.md"]
fn durable_gc_measurements() -> Result<()> {
    let profile = allocation_profile::Run::begin_from_env()?;
    let mut run_times = PhaseTimes::new();
    let start = Instant::now();
    let settings = Settings::read()?;
    let path = std::env::var_os(format!("{PREFIX}LEDGER"))
        .context("set WASMTIME_GC_MEASURE_LEDGER to a new JSONL file")?;
    let mut ledger = OpenOptions::new().write(true).create_new(true).open(path)?;
    let provenance = std::env::var(format!("{PREFIX}PROVENANCE"))
        .ok()
        .map(|text| serde_json::from_str::<Value>(&text))
        .transpose()?;
    emit(
        &mut ledger,
        json!({
            "record": "run", "schema": 5, "settings": settings.json(),
            "allocation_profile": profile.configuration(),
            "started_unix_seconds": SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            "source_commit_at_execution": git(&["rev-parse", "HEAD"]),
            "source_status_at_execution": git(&["status", "--porcelain=v1", "--untracked-files=normal"]),
            "compiled_relevant_features": features(), "full_compiled_feature_list": null,
            "crate_version": env!("CARGO_PKG_VERSION"), "debug_assertions": cfg!(debug_assertions),
            "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
            "test_binary": std::env::current_exe()?.to_string_lossy(), "runner_provenance": provenance,
            "process_id": std::process::id(), "process_memory_at_start": process_memory(),
            "memory_scope": "VmHWM includes compilation, setup, previous cases, application and harness; no GC component peak is claimed",
            "unsupported": {
                "actual_device_bytes": null, "gc_component_peak_bytes": null,
                "page_reads": null, "replay_records": null,
                "retired_bytes": null, "required_live_bytes": null, "retained_obsolete_bytes": null,
                "mark_payload_bytes": null, "cut_payload_bytes": null,
                "reason": "device traffic, component RSS, physical owner-heap peaks, page-read/replay counts and payload breakdown are unmeasured; optional requested-allocation origins/activity/windows are separate and do not identify pure GC workspace; process RSS/HWM is recorded separately",
            },
            "sparse_id": {"status": "unsupported", "reason": "public API cannot select or inspect numeric object IDs; churn is not evidence of numeric sparsity"},
            "timing_scope": "sibling phase_ns are disjoint; elapsed_ns = accounted_ns + residual_ns; GC API time is nested within collect_wall; setup/round timing is nested within scenario timing; scenario includes module preparation and temporary cleanup outside the I/O guard; run timing excludes its own completion emission and process teardown",
            "application_io_scope": "test-only FileBackedMapping boundary; one continuous guard per case/size from before Store creation through final Store drop; GC call deltas and whole-scenario summaries are separate; not device traffic",
            "application_io_limits": {"mapping_registry_capacity": io_measurement::MAPPING_REGISTRY_CAPACITY,
                "worker_only_mappings": "unsupported unless first used on guard thread",
                "other_backends": null, "device_bytes": null, "filesystem_operations": null,
                "classification": "PrimitiveCallsiteV1; coarse native write call sites, including an explicit unclassified category; flush/fence bytes are not split by category"},
        }),
    )?;
    run_times.record("header_and_settings", start)?;
    let start = Instant::now();
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    run_times.record("engine_create", start)?;
    let mut rows = 0;
    let mut scenarios = 0;
    for &size in &settings.sizes {
        for (case_index, case) in CASES.iter().enumerate() {
            if !settings.cases.contains(case) {
                continue;
            }
            let case_start = Instant::now();
            let mut case_times = PhaseTimes::new();
            let mut setup_times = PhaseTimes::new();
            let is_cycle = *case == "cycle_graph";
            let root_count = if *case == "large_roots" { size } else { 0 };
            let length = if is_cycle {
                0
            } else if *case == "large_array" {
                size * settings.array_factor
            } else {
                size
            };
            let start = Instant::now();
            let text = if is_cycle {
                cycle_graph::GRAPH.to_owned()
            } else {
                graph(root_count)
            };
            setup_times.record("graph_generate", start)?;
            let start = Instant::now();
            let module = Module::new(&engine, text)?;
            setup_times.record("module_compile", start)?;
            let start = Instant::now();
            let directory = match std::env::var_os(format!("{PREFIX}STORAGE_DIR")) {
                Some(path) => tempfile::tempdir_in(path)?,
                None => tempfile::tempdir()?,
            };
            let memory = directory.path().join("memory");
            let log = directory.path().join("log");
            let storage_before_scenario = storage(directory.path())?;
            let io_guard = io_measurement::begin();
            let scenario_io_before = io_snapshot(&io_measurement::snapshot());
            setup_times.record("temporary_storage_and_observer_setup", start)?;
            let start = Instant::now();
            let mut store = Store::new(&engine, ());
            setup_times.record("store_construct", start)?;
            let start = Instant::now();
            store.create_transaction_storage(&module, &memory, &log, settings.log_blocks)?;
            setup_times.record("storage_create", start)?;
            let start = Instant::now();
            let mut instance = Instance::new(&mut store, &module, &[])?;
            setup_times.record("instantiate", start)?;
            let start = Instant::now();
            instance
                .get_typed_func::<(i32, i32, i32), ()>(&mut store, "seed")?
                .call(
                    &mut store,
                    (size as i32, length as i32, settings.seed as i32),
                )?;
            setup_times.record("seed", start)?;
            let start = Instant::now();
            let mut cycle = is_cycle.then(|| cycle_graph::Model::new(size, settings.seed));
            let mut expected: Vec<_> = if is_cycle {
                Vec::new()
            } else {
                (0..size)
                    .map(|i| Some(settings.seed as i32 ^ i as i32))
                    .collect()
            };
            setup_times.record("expected_model", start)?;
            let start = Instant::now();
            let setup_verify_before =
                verify_workload(&mut store, &instance, &expected, length, cycle)?;
            setup_times.record("verify_before_gc", start)?;
            // One measured, separately labelled setup collection establishes a checkpoint.
            let start = Instant::now();
            let setup = collect(&mut store, &settings, directory.path())?;
            setup_times.record("collect_wall", start)?;
            let start = Instant::now();
            if let Some(model) = cycle {
                model.verify_gc(&setup)?;
            }
            let setup_verify_after =
                verify_workload(&mut store, &instance, &expected, length, cycle)?;
            setup_times.record("verify_after_gc", start)?;
            let setup_timing = setup_times.finish()?;
            case_times.add("setup", setup_timing["elapsed_ns"].as_u64().unwrap())?;
            let start = Instant::now();
            let mut setup_row = json!({"record": "setup", "case": case, "size": size,
                "array_length": length, "persistent_root_slots": root_count + 2, "gc": setup,
                "timing": setup_timing, "validation_counts": {"before_gc": setup_verify_before, "after_gc": setup_verify_after}});
            if let Some(model) = cycle {
                setup_row["cycle_model"] = model.json();
            }
            emit(&mut ledger, setup_row)?;
            case_times.record("setup_ledger_emit", start)?;
            let mut state = settings.seed ^ size as u64 ^ ((case_index as u64) << 32);
            for round in 0..settings.rounds {
                let mut round_times = PhaseTimes::new();
                let start = Instant::now();
                let mut changes = Vec::new();
                match *case {
                    "cycle_graph" => {
                        changes = cycle.as_mut().context("missing cycle model")?.mutate(
                            &mut store,
                            &instance,
                            round,
                            settings.rounds,
                        )?;
                    }
                    "few_updates" => {
                        let first = (random(&mut state) % (size - 1) as u64) as usize;
                        let update =
                            instance.get_typed_func::<(i32, i32), ()>(&mut store, "set")?;
                        for offset in 0..settings.updates.min(size - 1) {
                            let i = 1 + (first + offset) % (size - 1);
                            let value = random(&mut state) as i32;
                            update.call(&mut store, (i as i32, value))?;
                            expected[i] = Some(value);
                            changes.push(json!({"index": i, "value": value}));
                        }
                    }
                    "root_removal" => {
                        let remove = instance.get_typed_func::<i32, ()>(&mut store, "remove")?;
                        for i in 1..size {
                            if (i - 1) % settings.rounds == round {
                                remove.call(&mut store, i as i32)?;
                                expected[i] = None;
                                changes.push(json!({"index": i, "value": null}));
                            }
                        }
                    }
                    "churn" => {
                        let replace =
                            instance.get_typed_func::<(i32, i32), ()>(&mut store, "replace")?;
                        for i in 1..size {
                            let value = random(&mut state) as i32;
                            replace.call(&mut store, (i as i32, value))?;
                            expected[i] = Some(value);
                            changes.push(json!({"index": i, "value": value}));
                        }
                    }
                    _ => {}
                }
                round_times.record("mutation_and_expected_model", start)?;
                let start = Instant::now();
                let verify_before =
                    verify_workload(&mut store, &instance, &expected, length, cycle)?;
                round_times.record("verify_before_gc", start)?;
                let start = Instant::now();
                let measurement = collect(&mut store, &settings, directory.path())?;
                round_times.record("collect_wall", start)?;
                let start = Instant::now();
                if let Some(model) = cycle {
                    model.verify_gc(&measurement)?;
                }
                let verify_after =
                    verify_workload(&mut store, &instance, &expected, length, cycle)?;
                round_times.record("verify_after_gc", start)?;
                let start = Instant::now();
                drop(store);
                round_times.record("store_drop", start)?;
                let start = Instant::now();
                store = Store::new(&engine, ());
                round_times.record("store_construct", start)?;
                let start = Instant::now();
                {
                    let _phase = allocation_profile::recovery_phase()?;
                    store.open_transaction_storage(&module, &memory, &log)?;
                }
                let reopen_ns = nanos(start)?;
                round_times.add("storage_open", reopen_ns)?;
                let start = Instant::now();
                let allocation_after_open = allocation_profile::snapshot()?;
                let objects_after_open = store_objects(&store);
                if let Some(model) = cycle {
                    model.verify_objects(&objects_after_open)?;
                }
                let memory_after_open = process_memory();
                round_times.record("after_open_observations", start)?;
                let start = Instant::now();
                instance = Instance::new(&mut store, &module, &[])?;
                round_times.record("instantiate", start)?;
                let start = Instant::now();
                let verify_reopen =
                    verify_workload(&mut store, &instance, &expected, length, cycle)?;
                if let Some(model) = cycle {
                    model.verify_objects(&store_objects(&store))?;
                }
                round_times.record("verify_after_reopen", start)?;
                let round_timing = round_times.finish()?;
                case_times.add("rounds", round_timing["elapsed_ns"].as_u64().unwrap())?;
                let start = Instant::now();
                let expected_live = cycle.map_or_else(
                    || expected.iter().filter(|v| v.is_some()).count() + 1,
                    |model| model.live(),
                );
                let checks = cycle.map_or_else(
                    || {
                        json!({"before_gc": true, "after_gc": true, "after_reopen": true,
                        "all_values": true, "self_identity": true, "root_aliases": true})
                    },
                    |model| model.checks(),
                );
                let mut row = json!({
                    "record": "measurement", "case": case, "size": size, "round": round,
                    "array_length": length, "persistent_root_slots": root_count + 2,
                    "expected_live_objects": expected_live,
                    "changes": changes, "gc": measurement, "reopen_elapsed_ns": reopen_ns,
                    "timing": round_timing, "validation_counts": {"before_gc": verify_before,
                        "after_gc": verify_after, "after_reopen": verify_reopen},
                    "store_objects_after_open": objects_after_open,
                    "allocation_profile_after_open": allocation_after_open,
                    "store_objects_after_reopen_validation": store_objects(&store),
                    "process_memory_after_open": memory_after_open,
                    "process_memory_after_reopen_validation": process_memory(),
                    "semantic_checks": checks,
                });
                if let Some(model) = cycle {
                    row["cycle_model"] = model.json();
                }
                emit(&mut ledger, row)?;
                case_times.record("round_ledger_and_final_observations", start)?;
                rows += 1;
            }
            // Keep the same guard through all closes/reopens and the final close.
            let start = Instant::now();
            drop(store);
            case_times.record("final_store_drop", start)?;
            let start = Instant::now();
            let scenario_io_after = io_snapshot(&io_measurement::snapshot());
            drop(io_guard);
            let scenario_io = io_delta(&scenario_io_before, &scenario_io_after)?;
            let storage_after_scenario = storage(directory.path())?;
            let memory_after_scenario = process_memory();
            case_times.record("final_observations", start)?;
            let start = Instant::now();
            // Cleanup is timed but remains outside the continuous I/O guard.
            drop(directory);
            case_times.record("temporary_storage_cleanup", start)?;
            let case_timing = case_times.finish()?;
            emit(
                &mut ledger,
                json!({
                    "record": "scenario_complete", "case": case, "size": size,
                    "rounds": settings.rounds, "array_length": length, "timing": case_timing,
                    "persistent_root_slots": root_count + 2,
                    "application_io": {"before": scenario_io_before, "after": scenario_io_after,
                        "counters": scenario_io,
                        "counter_overflowed": scenario_io_after["counter_overflowed"],
                        "scope": "continuous case/size guard: Store creation, seed, setup GC, mutations, all GC calls, validation, reopens, final Store drop",
                        "write_classification": "PrimitiveCallsiteV1", "dax_supported": false,
                        "device_bytes_supported": false, "filesystem_operations_supported": false,
                        "device_bytes": null, "other_backend_bytes": null},
                    "storage_before": storage_before_scenario, "storage_after": storage_after_scenario,
                    "process_memory_after_scenario": memory_after_scenario,
                }),
            )?;
            run_times.record("cases_including_summary_emission", case_start)?;
            scenarios += 1;
        }
    }
    let run_timing = run_times.finish()?;
    let (allocation_profile, profile_valid) = profile.finish()?;
    emit(
        &mut ledger,
        json!({"record": "complete", "timing": run_timing, "measurement_rows": rows, "scenario_summaries": scenarios,
            "allocation_profile": allocation_profile,
            "process_memory_at_end": process_memory()}),
    )?;
    ensure!(
        profile_valid,
        "allocation profile INVALID; see final ledger snapshot"
    );
    Ok(())
}
