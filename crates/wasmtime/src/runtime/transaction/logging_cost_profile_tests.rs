//! Measurement-only (logging cost model, 2026-11-27,
//! `docs/shisoft/2026-11-27-logging-cost-model.md`): object-write commits on
//! native Optane storage through the real commit driver
//! (`CommitDriver::commit`, single-version or MVCC as compiled), in every
//! logging scheme and addressing.
//!
//! One Store creates the storage and seeds `OBJECTS` persistent structs (two
//! `i32` fields, one root each). Each worker thread attaches its own Store to
//! the same region (`adopt_shared_runtime_for_test`) and runs host-side
//! read-modify-write transactions on its own `WASMTIME_TX_COST_OBJECTS`
//! disjoint objects, so workers never conflict. Only the commit call is
//! timed. With `WASMTIME_TX_COST_PROBE=1` the commit steps are profiled
//! (`cost_probe`); compare against a run without it for the probe's own
//! cost. No persistent GC runs.
//!
//! Environment: `WASMTIME_TX_PMEM_TEST_DIR` (fsdax directory, required),
//! `WASMTIME_TX_PROFILE_WORKERS` (default 1), `WASMTIME_TX_PROFILE_COMMITS`
//! (measured commits per worker, default 2000), `WASMTIME_TX_COST_WARMUP`
//! (default 200), `WASMTIME_TX_COST_OBJECTS` (objects per commit, default 1),
//! `WASMTIME_TX_COST_LOG_BLOCKS` (default 4096).
//!
//! Output: one `COSTJSON {...}` line per worker.

use super::cost_probe;
use super::region_runtime::TransactionRegionRuntime;
use super::{ObjectId, ObjectPayload, ObjectValue, TransactionId};
use super::clear_current_thread_transaction_on_drop_for_test;
use crate::prelude::*;
use crate::{
    AsContextMut, Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionStorageConfig, TransactionStorageMode,
};
use std::sync::{Arc, Barrier};
use std::time::Instant;

const OBJECTS: usize = 64;

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn program() -> String {
    let mut wat = String::from("(module\n  (type $N (tstruct (field (mut i32)) (field (mut i32))))\n");
    for index in 0..OBJECTS {
        wat.push_str(&format!(
            "  (pglobal $r{index} (mut (tref null $N)) (tref.null $N))\n"
        ));
    }
    wat.push_str("  (tfunc (export \"seed\") (param i32)\n");
    for index in 0..OBJECTS {
        wat.push_str(&format!(
            "    (tglobal.set $r{index} (tstruct.new $N (local.get 0) (local.get 0)))\n"
        ));
    }
    wat.push_str("  ))\n");
    wat
}

fn runtime(store: &Store<()>) -> TransactionRegionRuntime {
    store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .expect("a persistent Store has a shared runtime")
        .clone()
}

fn attach(engine: &Engine, module: &Module, store: &Store<()>) -> Result<(Store<()>, Instance)> {
    let mut other = Store::new(engine, ());
    other.adopt_shared_runtime_for_test(runtime(store))?;
    other
        .transaction_object_table_mut()
        .install_recovered_type_layouts(store.transaction_object_table().type_layouts())?;
    let _ = other.set_transaction_persistent_gc_schedule(None);
    let instance = Instance::new(&mut other, module, &[])?;
    Ok((other, instance))
}

fn begin_suspended(store: &mut Store<()>) -> Result<TransactionId> {
    let runtime = runtime(store);
    let id = store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)?;
    store.transaction_state_mut().restore_transaction(None)?;
    Ok(id)
}

fn write_in(store: &mut Store<()>, id: TransactionId, objects: &[ObjectId], value: i32) -> Result<()> {
    store.transaction_state_mut().restore_transaction(Some(id))?;
    let result = (|| -> Result<()> {
        let (state, table) = store.transaction_state_and_object_table_mut();
        for &object in objects {
            state.acquire_object_read(table, object)?;
            let _ = state.read_object_payload(table, object)?;
            state.acquire_object_write(table, object)?;
            state.stage_object_payload(
                table,
                object,
                ObjectPayload::Struct(vec![ObjectValue::I32(value), ObjectValue::I32(value)]),
            )?;
        }
        Ok(())
    })();
    if store.transaction_state().active_transaction().is_some() {
        store.transaction_state_mut().restore_transaction(None)?;
    }
    result
}

fn commit(store: &mut Store<()>, instance: &Instance, id: TransactionId) -> Result<()> {
    store.transaction_state_mut().restore_transaction(Some(id))?;
    let vm: &mut dyn crate::runtime::vm::VMStore = store.as_context_mut().0;
    let result = crate::runtime::vm::libcalls::transaction_commit_for_test(vm, instance.id());
    if store.transaction_state().active_transaction().is_some() {
        let _ = store.transaction_state_mut().abort();
    }
    result
}

#[test]
#[ignore = "profiling aid; needs WASMTIME_TX_PMEM_TEST_DIR on fsdax"]
fn logging_cost_object_commit_profile() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let workers = usize::try_from(env_u64("WASMTIME_TX_PROFILE_WORKERS", 1))?;
    let commits = env_u64("WASMTIME_TX_PROFILE_COMMITS", 2000);
    let warmup = env_u64("WASMTIME_TX_COST_WARMUP", 200);
    let per_commit = usize::try_from(env_u64("WASMTIME_TX_COST_OBJECTS", 1))?;
    let log_blocks = u32::try_from(env_u64("WASMTIME_TX_COST_LOG_BLOCKS", 4096))?;
    ensure!(workers * per_commit <= OBJECTS, "at most {OBJECTS} objects");
    let probe = std::env::var_os("WASMTIME_TX_COST_PROBE").is_some();
    let root = std::path::PathBuf::from(
        std::env::var_os("WASMTIME_TX_PMEM_TEST_DIR").context("set WASMTIME_TX_PMEM_TEST_DIR")?,
    );
    let directory = tempfile::tempdir_in(root)?;

    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, program())?;
    let mut components = TransactionComponentConfig::new(TransactionStorageConfig::OptanePmem {
        memory_path: directory.path().join("memory"),
        log_path: directory.path().join("log"),
        mode: TransactionStorageMode::Create { log_blocks },
    });
    components.automatic_gc = None;
    let mut owner = Store::new(&engine, ());
    owner.configure_transaction_components(&module, &components)?;
    owner.set_transaction_persistent_gc_schedule(None)?;
    let owner_instance = Instance::new(&mut owner, &module, &[])?;
    owner_instance
        .get_typed_func::<i32, ()>(&mut owner, "seed")?
        .call(&mut owner, 1)?;
    let ids: Vec<ObjectId> = owner.transaction_state().persistent_root_ids()?.into_iter().collect();
    ensure!(ids.len() == OBJECTS, "seeded {} roots", ids.len());
    if probe {
        cost_probe::enable();
    }
    // `WASMTIME_TX_PROFILE_WAITS=1`: also time shared locks and persistence
    // calls (`block_region::wait_timer`), as the multi-worker profile does.
    let waits = std::env::var_os("WASMTIME_TX_PROFILE_WAITS").is_some();
    if waits {
        crate::runtime::vm::block_region::wait_timer::enable();
    }
    crate::runtime::vm::block_region::image_refresh_counter::measure_without_checks();

    let stores = (0..workers)
        .map(|_| attach(&engine, &module, &owner))
        .collect::<Result<Vec<_>>>()?;
    let barrier = Arc::new(Barrier::new(workers));
    let label = cost_probe::build_label();
    let lines = std::thread::scope(|scope| {
        let handles = stores
            .into_iter()
            .enumerate()
            .map(|(worker, (mut store, instance))| {
                let barrier = barrier.clone();
                let objects = ids[worker * per_commit..(worker + 1) * per_commit].to_vec();
                let label = label.clone();
                scope.spawn(move || -> Result<String> {
                    let _clear = clear_current_thread_transaction_on_drop_for_test();
                    let mut latencies = Vec::with_capacity(usize::try_from(commits)?);
                    let mut value = 2;
                    let mut run = |store: &mut Store<()>, latencies: Option<&mut Vec<u64>>| -> Result<()> {
                        value += 1;
                        let id = begin_suspended(store)?;
                        write_in(store, id, &objects, value)?;
                        let started = Instant::now();
                        commit(store, &instance, id)?;
                        if let Some(latencies) = latencies {
                            latencies.push(u64::try_from(started.elapsed().as_nanos())?);
                        }
                        Ok(())
                    };
                    for _ in 0..warmup {
                        run(&mut store, None)?;
                    }
                    barrier.wait();
                    let _ = cost_probe::take();
                    let _ = crate::runtime::vm::block_region::wait_timer::take();
                    let _ = crate::runtime::vm::block_region::image_refresh_counter::take();
                    let _ = crate::runtime::vm::block_region::image_refresh_counter::take_costs();
                    let started = Instant::now();
                    for _ in 0..commits {
                        run(&mut store, Some(&mut latencies))?;
                    }
                    let wall = started.elapsed();
                    let (begun, steps, events) = cost_probe::take();
                    let (skipped, rebuilt) =
                        crate::runtime::vm::block_region::image_refresh_counter::take();
                    let (rebuild_ns, scans, scan_ns) =
                        crate::runtime::vm::block_region::image_refresh_counter::take_costs();
                    let waits = crate::runtime::vm::block_region::wait_timer::take()
                        .into_iter()
                        .map(|(what, calls, nanos)| format!("\"{what}\":[{calls},{nanos}]"))
                        .collect::<Vec<_>>()
                        .join(",");
                    Ok(format!(
                        "COSTJSON {{\"kind\":\"object\",{label},\"workers\":{workers},\"worker\":{worker},\"objects_per_commit\":{per_commit},\"commits\":{commits},\"wall_ns_per_commit\":{},{},\"refresh\":{{\"skipped\":{skipped},\"rebuilt\":{rebuilt},\"rebuild_ns\":{rebuild_ns},\"unsealed_scans\":{scans},\"scan_ns\":{scan_ns}}},\"waits\":{{{waits}}},\"probe\":{}}}",
                        wall.as_nanos() / u128::from(commits.max(1)),
                        cost_probe::latency_json(&mut latencies),
                        if probe { cost_probe::json_steps(begun, &steps, &events) } else { "null".to_string() }
                    ))
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("worker panicked"))
            .collect::<Result<Vec<_>>>()
    })?;
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// Measurement-only (2026-11-28, `docs/shisoft/2026-11-28-gc-after-commit-slowdown.md`):
/// the same object commits on one Store, before and after a persistent GC.
/// Environment as above, plus `WASMTIME_TX_GC_PHASES` (GC calls, default 2).
/// Output: one `GCCOSTJSON {...}` line per phase.
#[test]
#[ignore = "profiling aid; needs WASMTIME_TX_PMEM_TEST_DIR on fsdax"]
fn gc_after_commit_profile() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let commits = env_u64("WASMTIME_TX_PROFILE_COMMITS", 2000);
    let warmup = env_u64("WASMTIME_TX_COST_WARMUP", 200);
    let log_blocks = u32::try_from(env_u64("WASMTIME_TX_COST_LOG_BLOCKS", 4096))?;
    let phases = env_u64("WASMTIME_TX_GC_PHASES", 2);
    let probe = std::env::var_os("WASMTIME_TX_COST_PROBE").is_some();
    let root = std::path::PathBuf::from(
        std::env::var_os("WASMTIME_TX_PMEM_TEST_DIR").context("set WASMTIME_TX_PMEM_TEST_DIR")?,
    );
    let directory = tempfile::tempdir_in(root)?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, program())?;
    let mut components = TransactionComponentConfig::new(TransactionStorageConfig::OptanePmem {
        memory_path: directory.path().join("memory"),
        log_path: directory.path().join("log"),
        mode: TransactionStorageMode::Create { log_blocks },
    });
    components.automatic_gc = None;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(&module, &components)?;
    store.set_transaction_persistent_gc_schedule(None)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 1)?;
    let ids: Vec<ObjectId> = store.transaction_state().persistent_root_ids()?.into_iter().collect();
    if probe {
        cost_probe::enable();
    }
    if std::env::var_os("WASMTIME_TX_PROFILE_WAITS").is_some() {
        crate::runtime::vm::block_region::wait_timer::enable();
    }
    crate::runtime::vm::block_region::image_refresh_counter::measure_without_checks();
    let label = cost_probe::build_label();
    let mut value = 2;
    for phase in 0..=phases {
        for _ in 0..warmup {
            value += 1;
            let id = begin_suspended(&mut store)?;
            write_in(&mut store, id, &ids[..1], value)?;
            commit(&mut store, &instance, id)?;
        }
        let _ = cost_probe::take();
        let _ = crate::runtime::vm::block_region::wait_timer::take();
        let _ = crate::runtime::vm::block_region::image_refresh_counter::take();
        let _ = crate::runtime::vm::block_region::image_refresh_counter::take_costs();
        let mut latencies = Vec::with_capacity(usize::try_from(commits)?);
        let started = Instant::now();
        for _ in 0..commits {
            value += 1;
            let id = begin_suspended(&mut store)?;
            write_in(&mut store, id, &ids[..1], value)?;
            let started = Instant::now();
            commit(&mut store, &instance, id)?;
            latencies.push(u64::try_from(started.elapsed().as_nanos())?);
        }
        let wall = started.elapsed();
        let (begun, steps, events) = cost_probe::take();
        let (skipped, rebuilt) = crate::runtime::vm::block_region::image_refresh_counter::take();
        let (rebuild_ns, scans, scan_ns) =
            crate::runtime::vm::block_region::image_refresh_counter::take_costs();
        let waits = crate::runtime::vm::block_region::wait_timer::take()
            .into_iter()
            .map(|(what, calls, nanos)| format!("\"{what}\":[{calls},{nanos}]"))
            .collect::<Vec<_>>()
            .join(",");
        println!(
            "GCCOSTJSON {{{label},\"phase\":{phase},\"commits\":{commits},\"wall_ns_per_commit\":{},{},\"refresh\":{{\"skipped\":{skipped},\"rebuilt\":{rebuilt},\"rebuild_ns\":{rebuild_ns},\"unsealed_scans\":{scans},\"scan_ns\":{scan_ns}}},\"waits\":{{{waits}}},\"probe\":{}}}",
            wall.as_nanos() / u128::from(commits.max(1)),
            cost_probe::latency_json(&mut latencies),
            if probe { cost_probe::json_steps(begun, &steps, &events) } else { "null".to_string() }
        );
        if phase < phases {
            let started = Instant::now();
            store.transaction_persistent_gc(crate::TransactionPersistentGcConfig::default())?;
            println!("GCCALL phase={phase} ns={}", started.elapsed().as_nanos());
        }
    }
    Ok(())
}
