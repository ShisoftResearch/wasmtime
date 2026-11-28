//! Bisect probe (gc-slowdown 2026-11-28, scratch, not committed): object
//! commits on one Store before and after persistent GC calls. Prints one
//! GCBISECT line per phase: mean/p50 commit ns and allocator refreshes.
use super::{ObjectId, ObjectPayload, ObjectValue, TransactionId};
use super::clear_current_thread_transaction_on_drop_for_test;
use crate::prelude::*;
use crate::{
    AsContextMut, Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionStorageConfig, TransactionStorageMode,
};
use std::time::Instant;

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[test]
#[ignore = "bisect probe"]
fn gcs_bisect_probe() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let commits = env_u64("WASMTIME_TX_PROFILE_COMMITS", 2000);
    let phases = env_u64("WASMTIME_TX_GC_PHASES", 2);
    let root = std::path::PathBuf::from(std::env::var_os("WASMTIME_TX_PMEM_TEST_DIR").context("dir")?);
    let directory = tempfile::tempdir_in(root)?;
    let mut wat = String::from("(module\n  (type $N (tstruct (field (mut i32)) (field (mut i32))))\n");
    for i in 0..64 { wat.push_str(&format!("  (pglobal $r{i} (mut (tref null $N)) (tref.null $N))\n")); }
    wat.push_str("  (tfunc (export \"seed\") (param i32)\n");
    for i in 0..64 { wat.push_str(&format!("    (tglobal.set $r{i} (tstruct.new $N (local.get 0) (local.get 0)))\n")); }
    wat.push_str("  ))\n");
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, wat)?;
    let mut components = TransactionComponentConfig::new(TransactionStorageConfig::OptanePmem {
        memory_path: directory.path().join("memory"),
        log_path: directory.path().join("log"),
        mode: TransactionStorageMode::Create { log_blocks: 4096 },
    });
    components.automatic_gc = None;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(&module, &components)?;
    store.set_transaction_persistent_gc_schedule(None)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance.get_typed_func::<i32, ()>(&mut store, "seed")?.call(&mut store, 1)?;
    let ids: Vec<ObjectId> = store.transaction_state().persistent_root_ids()?.into_iter().collect();
    crate::runtime::vm::block_region::image_refresh_counter::measure_without_checks();
    let mut value = 2;
    for phase in 0..=phases {
        let _ = crate::runtime::vm::block_region::image_refresh_counter::take();
        let mut lat = Vec::new();
        for _ in 0..commits {
            value += 1;
            let runtime = store.transaction_state().shared_region_runtime_for_publication().unwrap().clone();
            let id: TransactionId = store.transaction_state_mut().begin_with_region_runtime(&runtime)?;
            store.transaction_state_mut().restore_transaction(None)?;
            store.transaction_state_mut().restore_transaction(Some(id))?;
            {
                let (state, table) = store.transaction_state_and_object_table_mut();
                state.acquire_object_read(table, ids[0])?;
                let _ = state.read_object_payload(table, ids[0])?;
                state.acquire_object_write(table, ids[0])?;
                state.stage_object_payload(table, ids[0], ObjectPayload::Struct(vec![ObjectValue::I32(value), ObjectValue::I32(value)]))?;
            }
            let started = Instant::now();
            let vm: &mut dyn crate::runtime::vm::VMStore = store.as_context_mut().0;
            crate::runtime::vm::libcalls::transaction_commit_for_test(vm, instance.id())?;
            lat.push(started.elapsed().as_nanos() as u64);
        }
        let (skipped, rebuilt) = crate::runtime::vm::block_region::image_refresh_counter::take();
        lat.sort_unstable();
        let mean = lat.iter().sum::<u64>() / lat.len().max(1) as u64;
        println!("GCBISECT phase={phase} commits={commits} mean_ns={mean} p50_ns={} p99_ns={} refresh_skipped={skipped} refresh_rebuilt={rebuilt}", lat[lat.len() / 2], lat[lat.len() * 99 / 100]);
        if phase < phases {
            let started = Instant::now();
            store.transaction_persistent_gc(crate::TransactionPersistentGcConfig::default())?;
            println!("GCBISECT gc phase={phase} ns={}", started.elapsed().as_nanos());
        }
    }
    Ok(())
}
