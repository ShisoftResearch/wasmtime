//! Opt-in real-file sparse numeric-ID qualification; no production API additions.
//!
//! Run the ignored exact test with WASMTIME_GC_SPARSE_LEDGER=/new/path.jsonl.
//! Optional prefix WASMTIME_GC_SPARSE_: CASES=compact,sparse, IDS=0,1048576,1099511627776,
//! ROUNDS=3, LOG_BLOCKS=256, STORAGE_DIR=/existing/directory. Select one CASES value
//! per process for separate process HWM. IDs uses existing private allocation
//! frontier admission; all object/root publications and GC use normal Store paths.
//! This standalone ledger has format transaction-gc-sparse-v1, not harness schema 5.

use super::{ObjectId, ObjectPayload, ObjectValue, TransactionPersistentGcConfig};
use crate::prelude::*;
use crate::runtime::vm::{PackedGranuleDomain, pack_object_granule_id};
use crate::{Config, Engine, Instance, Module, Store};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::str::FromStr;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const PREFIX: &str = "WASMTIME_GC_SPARSE_";
const GRAPH: &str = r#"
(module
  (rec (type $N (tstruct (field $value (mut i32)) (field $next (mut (tref null $N))))))
  (pglobal $a (mut (tref null $N)) (tref.null $N))
  (pglobal $b (mut (tref null $N)) (tref.null $N))
  (pglobal $c (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed0") (param i32)
    (tglobal.set $a (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "seed1") (param i32)
    (tglobal.set $b (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "seed2") (param i32)
    (tglobal.set $c (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "link")
    (tstruct.set $N $next (tref.cast_write (tglobal.get $a)) (tglobal.get $b))
    (tstruct.set $N $next (tref.cast_write (tglobal.get $b)) (tglobal.get $c))
    (tstruct.set $N $next (tref.cast_write (tglobal.get $c)) (tglobal.get $a))
    (tglobal.set $b (tglobal.get $a))
    (tglobal.set $c (tref.null $N)))
  (tfunc (export "check") (result i32)
    (local $a (tref null $N)) (local $b (tref null $N)) (local $c (tref null $N))
    (local.set $a (tglobal.get $a))
    (local.set $b (tstruct.get $N $next (tref.cast_read (local.get $a))))
    (local.set $c (tstruct.get $N $next (tref.cast_read (local.get $b))))
    (if (i32.ne (tstruct.get $N $value (tref.cast_read (local.get $a))) (i32.const 10)) (then unreachable))
    (if (i32.ne (tstruct.get $N $value (tref.cast_read (local.get $b))) (i32.const 20)) (then unreachable))
    (if (i32.ne (tstruct.get $N $value (tref.cast_read (local.get $c))) (i32.const 30)) (then unreachable))
    (if (tref.eq (local.get $a) (local.get $b)) (then unreachable))
    (if (tref.eq (local.get $b) (local.get $c)) (then unreachable))
    (if (tref.eq (local.get $c) (local.get $a)) (then unreachable))
    (if (i32.eqz (tref.eq (local.get $a)
          (tstruct.get $N $next (tref.cast_read (local.get $c))))) (then unreachable))
    (if (i32.eqz (tref.eq (local.get $a) (tglobal.get $b))) (then unreachable))
    (if (i32.eqz (tref.is_null (tglobal.get $c))) (then unreachable))
    (i32.const 1)))
"#;

fn setting<T: FromStr>(name: &str, default: &str) -> Result<T> {
    let text = match std::env::var(format!("{PREFIX}{name}")) {
        Ok(text) => text,
        Err(std::env::VarError::NotPresent) => default.to_owned(),
        Err(error) => bail!("{PREFIX}{name}: {error}"),
    };
    text.parse()
        .ok()
        .with_context(|| format!("invalid {PREFIX}{name}={text:?}"))
}

fn ns(start: Instant) -> Result<u64> {
    u64::try_from(start.elapsed().as_nanos()).context("sparse measurement elapsed overflow")
}

fn emit(ledger: &mut File, value: Value) -> Result<()> {
    serde_json::to_writer(&mut *ledger, &value)?;
    ledger.write_all(b"\n")?;
    ledger.flush()?;
    Ok(())
}

fn memory() -> Value {
    let status = fs::read_to_string("/proc/self/status").ok();
    let value = |key: &str| -> Option<u64> {
        let line = status
            .as_ref()?
            .lines()
            .find_map(|line| line.strip_prefix(key))?;
        let mut words = line.split_whitespace();
        let kib = words.next()?.parse::<u64>().ok()?;
        (words.next()? == "kB" && words.next().is_none()).then_some(())?;
        kib.checked_mul(1024)
    };
    let rss = value("VmRSS:");
    let hwm = value("VmHWM:");
    json!({"rss_bytes": rss, "hwm_bytes": hwm,
        "status": if rss.is_some() && hwm.is_some() { "supported" } else { "unsupported_or_partial" },
        "source": "/proc/self/status VmRSS/VmHWM, kernel kB * 1024",
        "scope": "whole process, cumulative HWM includes setup, scans, prior cases/rounds, GC and validation; not a GC-component peak",
        "gc_component_peak_bytes": null, "per_entry_memory_estimate_bytes": null})
}

fn storage(directory: &Path) -> Result<Value> {
    let mut paths = fs::read_dir(directory)?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    paths.sort();
    let mut files = Vec::new();
    let (mut logical, mut allocated) = (0u64, 0u64);
    for path in paths {
        let meta = fs::symlink_metadata(&path)?;
        ensure!(
            meta.is_file(),
            "unexpected storage entry {}",
            path.display()
        );
        let blocks = meta
            .blocks()
            .checked_mul(512)
            .context("allocated size overflow")?;
        logical = logical
            .checked_add(meta.len())
            .context("logical size overflow")?;
        allocated = allocated
            .checked_add(blocks)
            .context("allocated total overflow")?;
        files.push(json!({"name": path.file_name().unwrap().to_string_lossy(),
            "logical_bytes": meta.len(), "allocated_bytes": blocks}));
    }
    Ok(
        json!({"files": files, "logical_bytes": logical, "allocated_bytes": allocated,
        "scope": "file length and Unix st_blocks * 512; neither is write traffic"}),
    )
}

fn table(store: &Store<()>, ids: &[u64; 3]) -> Result<Value> {
    let table = store.transaction_object_table();
    let actual = table
        .persistent_object_ids()?
        .into_iter()
        .map(|id| id.object_index)
        .collect::<Vec<_>>();
    ensure!(
        actual.as_slice() == ids.as_slice(),
        "numeric object identities changed: {actual:?}, expected {ids:?}"
    );
    ensure!(table.live_count() == 3, "live count is not fixed at three");
    let mut candidates = Vec::new();
    let mut after = None;
    while let Some((id, persistent)) = table.next_gc_slot(after) {
        ensure!(candidates.len() < 3, "more than three resident candidates");
        ensure!(persistent, "unexpected nonpersistent candidate");
        candidates.push(id.object_index);
        after = Some(id);
    }
    ensure!(
        candidates.as_slice() == ids.as_slice(),
        "resident candidates differ from exact IDs"
    );
    let frontier = ids[2].checked_add(1).context("ID frontier overflow")?;
    ensure!(
        u64::try_from(table.slot_count())? == frontier,
        "logical table frontier changed"
    );
    for (index, &id) in ids.iter().enumerate() {
        let payload = table.payload(ObjectId { object_index: id })?;
        ensure!(
            payload
                == ObjectPayload::Struct(vec![
                    ObjectValue::I32((index as i32 + 1) * 10),
                    ObjectValue::Ref(Some(ObjectId {
                        object_index: ids[(index + 1) % 3]
                    }))
                ]),
            "cycle payload/identity changed at {id}"
        );
    }
    Ok(
        json!({"numeric_ids": actual, "resident_live_objects": table.live_count(),
        "resident_slot_candidates": candidates.len(), "logical_slot_high_water": table.slot_count(),
        "resident_count_source": "existing next_gc_slot tree candidates, including explicit tombstones; no gaps enumerated",
        "resident_bytes": null, "per_entry_memory_estimate_bytes": null}),
    )
}

fn verify(store: &mut Store<()>, instance: &Instance, ids: &[u64; 3]) -> Result<Value> {
    ensure!(
        instance
            .get_typed_func::<(), i32>(&mut *store, "check")?
            .call(&mut *store, ())?
            == 1,
        "guest cycle/root validation failed"
    );
    table(store, ids)
}

fn scan(store: &Store<()>, ids: &[u64; 3]) -> Result<Value> {
    let before = memory();
    let start = Instant::now();
    // The live Store owns this file. Scan its existing primary mapping rather
    // than opening an ownerless Native handle that may attempt allocator repair.
    // Every measured round separately drops the Store and performs a real cold
    // open before this additional metadata/body scan.
    let recovered = store
        .transaction_state()
        .durable_log
        .recover_region_snapshot()?
        .context("sparse fixture has no owned durable-log snapshot")?;
    let metadata_scan_ns = ns(start)?;
    let start = Instant::now();
    let winners = recovered.materialize_reachable_objects()?;
    let root_materialization_ns = ns(start)?;
    let mut actual = winners
        .iter()
        .map(|winner| winner.object_id)
        .collect::<Vec<_>>();
    actual.sort_unstable();
    ensure!(
        actual.as_slice() == ids.as_slice(),
        "root-driven recovery lost sparse cycle identities"
    );
    let (frontier, floors) = recovered.committed_object_floors()?;
    ensure!(
        floors.keys().copied().collect::<Vec<_>>().as_slice() == ids.as_slice(),
        "committed object floors differ"
    );
    ensure!(
        frontier == ids[2] + 1,
        "committed allocation frontier differs"
    );
    Ok(
        json!({"metadata_scan_ns": metadata_scan_ns, "root_materialization_ns": root_materialization_ns,
        "reachable_numeric_ids": actual, "committed_allocation_frontier": frontier,
        "committed_version_floors": floors, "process_memory_before": before, "process_memory_after": memory(),
        "scope": "real-file runtime-default metadata scan through the live Store's owned primary mapping, followed by root-driven selected body validation; excludes Native open/allocator repair, no body fallback; cold Store open timed separately"}),
    )
}

fn features() -> Vec<&'static str> {
    let mut names = Vec::new();
    macro_rules! enabled {
        ($($name:literal),* $(,)?) => { $(if cfg!(feature = $name) { names.push($name); })* };
    }
    enabled!(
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
    names
}

fn git(args: &[&str]) -> Option<String> {
    let result = Command::new("git").args(args).output().ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8_lossy(&result.stdout).trim().to_owned())
}

#[test]
#[ignore = "opt-in real-file sparse numeric-ID measurements; set WASMTIME_GC_SPARSE_LEDGER"]
fn durable_gc_sparse_numeric_id_measurements() -> Result<()> {
    let ids_text: String = setting("IDS", "0,1048576,1099511627776")?;
    let parsed = ids_text
        .split(',')
        .map(|text| {
            text.trim()
                .parse::<u64>()
                .context("invalid sparse numeric ID")
        })
        .collect::<Result<Vec<_>>>()?;
    let sparse: [u64; 3] = parsed
        .try_into()
        .map_err(|_| format_err!("IDS requires exactly three IDs"))?;
    ensure!(
        sparse[0] == 0
            && sparse[1] > 1
            && sparse[2].checked_sub(sparse[1]).is_some_and(|gap| gap > 1),
        "IDS must describe genuinely sparse increasing numeric identities starting at zero"
    );
    for &id in &sparse {
        pack_object_granule_id(PackedGranuleDomain::TStruct, id)?;
        ensure!(
            usize::try_from(id)?.checked_add(1).is_some(),
            "ID frontier exceeds host representation"
        );
    }
    let rounds: usize = setting("ROUNDS", "3")?;
    let log_blocks: u32 = setting("LOG_BLOCKS", "256")?;
    ensure!(
        rounds > 0 && log_blocks > 0,
        "rounds and log blocks must be positive"
    );
    let selection: String = setting("CASES", "compact,sparse")?;
    let cases = selection.split(',').map(str::trim).collect::<Vec<_>>();
    ensure!(
        !cases.is_empty()
            && cases
                .iter()
                .enumerate()
                .all(|(index, case)| ["compact", "sparse"].contains(case)
                    && !cases[..index].contains(case)),
        "invalid CASES"
    );
    let path = std::env::var_os(format!("{PREFIX}LEDGER"))
        .context("set WASMTIME_GC_SPARSE_LEDGER to a new JSONL path")?;
    let mut ledger = OpenOptions::new().write(true).create_new(true).open(path)?;
    let gc = TransactionPersistentGcConfig {
        max_slices: Some(64),
        ..Default::default()
    };
    emit(
        &mut ledger,
        json!({"record": "run", "format": "transaction-gc-sparse-v1",
        "fixture_variant": "sparse-owned-primary-scan-v2",
        "scan_admission": "existing live Store owned durable-log mapping; no ownerless Native open or repair; every round still drops all old Store state and cold reopens before validating exact identities/values/cycle/aliases",
        "started_unix_seconds": SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        "cases": cases, "sparse_ids": sparse, "compact_ids": [0, 1, 2], "rounds": rounds,
        "log_blocks": log_blocks, "log_block_bytes": 512 * 1024,
        "live_objects": 3, "persistent_global_slots": 3, "non_null_global_roots": 2,
        "graph": "three distinct nodes in one directed cycle; two root slots alias its first node",
        "workload_seed": null, "values": [10, 20, 30], "randomness": "none",
        "gc": {"slice_bytes": gc.slice_bytes, "slice_work": gc.slice_work,
            "slices_per_batch": gc.slices_per_batch, "metadata_cache_bytes": gc.metadata_cache_bytes,
            "metadata_work": gc.metadata_work, "max_slices": gc.max_slices, "max_calls": 100000},
        "id_admission": "private existing runtime allocation frontier before normal guest one-object publications; not a public arbitrary-ID API",
        "source_commit_at_execution": git(&["rev-parse", "HEAD"]),
        "source_status_at_execution": git(&["status", "--porcelain=v1", "--untracked-files=normal"]),
        "compiled_relevant_features": features(), "full_compiled_feature_list": null,
        "debug_assertions": cfg!(debug_assertions), "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
        "test_binary": std::env::current_exe()?.to_string_lossy(),
        "storage_parent": std::env::var_os(format!("{PREFIX}STORAGE_DIR")).unwrap_or_else(|| std::env::temp_dir().into_os_string()).to_string_lossy(),
        "build_environment_at_execution": {"CARGO_NET_OFFLINE": std::env::var("CARGO_NET_OFFLINE").ok(),
            "CARGO_BUILD_JOBS": std::env::var("CARGO_BUILD_JOBS").ok(), "CARGO_TARGET_DIR": std::env::var("CARGO_TARGET_DIR").ok()},
        "process_memory_at_start": memory(), "retirement_history_bounded": false,
        "unsupported": {"actual_device_bytes": null, "application_request_bytes": null,
            "gc_component_peak_bytes": null, "live_bytes": null, "free_bytes": null,
            "resident_metadata_bytes": null, "actual_workload_copy_decode_counts": null,
            "reason": "this fixture measures times, GC public reports, numeric identities/counts and file allocation; not device traffic or component allocations"}}),
    )?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    let mut measurement_rows = 0usize;
    for case in ["compact", "sparse"] {
        if !cases.contains(&case) {
            continue;
        }
        let ids = if case == "compact" { [0, 1, 2] } else { sparse };
        let directory = match std::env::var_os(format!("{PREFIX}STORAGE_DIR")) {
            Some(path) => tempfile::tempdir_in(path)?,
            None => tempfile::tempdir()?,
        };
        let memory_path = directory.path().join("memory");
        let log = directory.path().join("log");
        let before = storage(directory.path())?;
        let start = Instant::now();
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory_path, &log, log_blocks)?;
        let mut instance = Instance::new(&mut store, &module, &[])?;
        let runtime = store
            .transaction_state()
            .shared_region_runtime
            .clone()
            .context("missing region runtime")?;
        ensure!(
            store.transaction_object_table().live_count() == 0,
            "unexpected object before seed"
        );
        for (index, &id) in ids.iter().enumerate() {
            runtime.observe_persistent_object_allocation_frontier(id)?;
            instance
                .get_typed_func::<i32, ()>(&mut store, &format!("seed{index}"))?
                .call(&mut store, (index as i32 + 1) * 10)?;
            let actual = store
                .transaction_object_table()
                .persistent_object_ids()?
                .into_iter()
                .map(|object| object.object_index)
                .collect::<Vec<_>>();
            ensure!(
                actual.as_slice() == &ids[..=index],
                "guest allocation did not use exact requested numeric IDs: {actual:?}"
            );
        }
        instance
            .get_typed_func::<(), ()>(&mut store, "link")?
            .call(&mut store, ())?;
        drop(runtime);
        let setup_ns = ns(start)?;
        let seeded = verify(&mut store, &instance, &ids)?;
        emit(
            &mut ledger,
            json!({"record": "setup", "case": case, "numeric_ids": ids,
            "store_create_seed_link_ns": setup_ns, "objects": seeded, "scan": scan(&store, &ids)?,
            "storage_before": before, "storage_after": storage(directory.path())?, "process_memory": memory()}),
        )?;
        for round in 0..rounds {
            let before_gc = verify(&mut store, &instance, &ids)?;
            let storage_before = storage(directory.path())?;
            let memory_before = memory();
            let mut calls = Vec::new();
            let mut elapsed_ns = 0u64;
            let mut finished = false;
            for _ in 0..100000 {
                let start = Instant::now();
                let report = store.transaction_persistent_gc(gc)?;
                let duration = ns(start)?;
                elapsed_ns = elapsed_ns
                    .checked_add(duration)
                    .context("GC elapsed overflow")?;
                let complete = report.complete;
                calls.push(json!({"epoch": report.epoch, "complete": complete, "elapsed_ns": duration,
                    "slices": report.slices, "durable_batches": report.durable_batches,
                    "durable_metadata_bytes": report.durable_metadata_bytes, "copied_bytes": report.copied_bytes,
                    "copied_objects": report.copied_objects, "reclaimed_chunks": report.reclaimed_chunks,
                    "marked_objects": report.marked_objects, "retained_oversize_chunks": report.retained_oversize_chunks,
                    "recovery_retraced": report.recovery_retraced}));
                if complete {
                    ensure!(
                        report.marked_objects == 3,
                        "GC did not mark the exact three-node sparse cycle"
                    );
                    finished = true;
                    break;
                }
            }
            ensure!(finished, "GC exceeded 100000 invocations");
            let after_gc = verify(&mut store, &instance, &ids)?;
            let memory_after_gc = memory();
            drop(store);
            store = Store::new(&engine, ());
            let start = Instant::now();
            store.open_transaction_storage(&module, &memory_path, &log)?;
            let reopen_ns = ns(start)?;
            instance = Instance::new(&mut store, &module, &[])?;
            let after_reopen = verify(&mut store, &instance, &ids)?;
            emit(
                &mut ledger,
                json!({"record": "measurement", "case": case, "round": round,
                "numeric_ids": ids, "live_objects": 3, "gc_elapsed_ns": elapsed_ns, "gc_calls": calls,
                "objects_before_gc": before_gc, "objects_after_gc": after_gc, "objects_after_reopen": after_reopen,
                "store_open_ns": reopen_ns, "scan": scan(&store, &ids)?,
                "storage_before_gc": storage_before, "storage_after_reopen": storage(directory.path())?,
                "process_memory_before_gc": memory_before, "process_memory_after_gc": memory_after_gc,
                "process_memory_after_reopen": memory(), "semantic_checks": {"exact_numeric_ids": true,
                    "fixed_live_count": true, "resident_candidates_independent_of_high_water": true,
                    "distinct_cycle_nodes": true, "cycle_closure": true, "values": true,
                    "root_aliases": true, "after_gc": true, "after_reopen": true}}),
            )?;
            measurement_rows += 1;
        }
        drop(store);
        emit(
            &mut ledger,
            json!({"record": "scenario_complete", "case": case, "numeric_ids": ids,
            "rounds": rounds, "storage_after": storage(directory.path())?, "process_memory": memory()}),
        )?;
    }
    emit(
        &mut ledger,
        json!({"record": "complete", "measurement_rows": measurement_rows,
        "scenario_summaries": cases.len(), "process_memory_at_end": memory()}),
    )?;
    Ok(())
}
