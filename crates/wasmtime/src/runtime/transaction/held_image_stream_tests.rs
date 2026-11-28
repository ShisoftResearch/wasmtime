//! Held image streams (G1/G2 of `docs/shisoft/2026-11-27-logging-cost-model.md`):
//! a Store whose commits log only undo or redo images keeps its stream, and
//! the stream's image chunks stay live until it ends
//! (`TransactionState::finish_commit_lp_cleanup`). Models:
//! `docs/shisoft/logging-retirement-model/held_streams.py` and
//! `tests/transaction_gc_tla/worker_stream_lease`.

use super::in_place_home_tests::{call, get, module, open};
use super::region_runtime::TransactionRegionRuntime;
use super::state::image_stream_capacity_for_test;
use super::{ObjectId, ObjectPayload, ObjectValue, TransactionId};
use super::clear_current_thread_transaction_on_drop_for_test;
use crate::prelude::*;
use crate::{AsContextMut, Config, Engine, Instance, Module, Store};

fn runtime(store: &Store<()>) -> TransactionRegionRuntime {
    store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .expect("a persistent Store has a shared runtime")
        .clone()
}

/// (stream, birth, busy, chunks) of every held image stream of the region.
fn held(store: &Store<()>) -> Result<Vec<(u32, u64, bool, usize)>> {
    runtime(store).held_image_streams_for_test()
}

/// Redo under MVCC installs a commit's images only after its own snapshot
/// ends, so every commit defers its install and ends its stream.
fn installs_are_deferred() -> bool {
    use super::logging::{LoggingScheme, SelectedLoggingScheme};
    use super::visibility::{SelectedVisibility, Visibility};
    <SelectedLoggingScheme as LoggingScheme>::HOMES_AFTER_COMMIT
        && <SelectedVisibility as Visibility>::MULTIVERSION
}

/// Updates of one object, each logging only its image, continue one held
/// stream: one registration, idle between transactions, the same stream
/// throughout, and the log does not grow by a block per commit. The value
/// survives a reopen.
#[test]
fn image_only_commits_continue_one_held_stream() -> Result<()> {
    if installs_are_deferred() {
        eprintln!("skipping: every Redo install is deferred under MVCC");
        return Ok(());
    }
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        call(&mut store, &instance, "set", 2)?;
        let first = held(&store)?;
        ensure!(first.len() == 1, "one held stream after an image-only commit: {first:?}");
        let blocks = store.transaction_state().live_log_blocks_for_test();
        for value in 3..20 {
            call(&mut store, &instance, "set", value)?;
            let now = held(&store)?;
            ensure!(
                now.len() == 1 && now[0].0 == first[0].0 && now[0].1 == first[0].1 && !now[0].2,
                "the held stream changed or stayed busy: {first:?} -> {now:?}"
            );
        }
        let after = store.transaction_state().live_log_blocks_for_test();
        ensure!(after == blocks, "the log grew from {blocks} to {after} blocks");
        ensure!(get(&mut store, &instance)? == (19, 19));
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    ensure!(get(&mut store, &instance)? == (19, 19));
    Ok(())
}

/// A held stream ends once its log block is half full: its chunks are
/// retired, the next commit starts a new stream, and the ended stream's
/// block is retired once a later stream commits, so the log stays bounded.
#[test]
fn a_held_stream_ends_when_its_block_is_half_full() -> Result<()> {
    if installs_are_deferred() {
        eprintln!("skipping: every Redo install is deferred under MVCC");
        return Ok(());
    }
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        // Each update logs one entry: a stream ends after a few of them.
        let _capacity = image_stream_capacity_for_test(16);
        let mut streams = Vec::new();
        let mut live = Vec::new();
        for value in 2..60 {
            call(&mut store, &instance, "set", value)?;
            let now = held(&store)?;
            ensure!(now.len() <= 1, "more than one held stream: {now:?}");
            if let Some(&(stream, ..)) = now.first() {
                if streams.last() != Some(&stream) {
                    streams.push(stream);
                }
            }
            live.push(store.transaction_state().live_log_blocks_for_test());
        }
        ensure!(streams.len() >= 3, "the stream never ended: {streams:?}");
        let steady = &live[live.len() / 2..];
        let (low, high) = (steady.iter().min().unwrap(), steady.iter().max().unwrap());
        ensure!(high - low <= 1, "log blocks kept growing: {live:?}");
        ensure!(get(&mut store, &instance)? == (59, 59));
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    ensure!(get(&mut store, &instance)? == (59, 59));
    Ok(())
}

const PAIRS: &str = r#"(module
  (type $N (tstruct (field (mut i32)) (field (mut i32))))
  (pglobal $a (mut (tref null $N)) (tref.null $N))
  (pglobal $b (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (param i32)
    (tglobal.set $a (tstruct.new $N (local.get 0) (local.get 0)))
    (tglobal.set $b (tstruct.new $N (local.get 0) (local.get 0)))))"#;

fn attach(engine: &Engine, module: &Module, store: &Store<()>) -> Result<(Store<()>, Instance)> {
    let mut other = Store::new(engine, ());
    other.adopt_shared_runtime_for_test(runtime(store))?;
    other
        .transaction_object_table_mut()
        .install_recovered_type_layouts(store.transaction_object_table().type_layouts())?;
    let instance = Instance::new(&mut other, module, &[])?;
    Ok((other, instance))
}

/// A host-side read-modify-write of `object` to `value`, committed through
/// the real commit driver.
fn update(store: &mut Store<()>, instance: &Instance, object: ObjectId, value: i32) -> Result<()> {
    let runtime = runtime(store);
    let _id: TransactionId = store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)?;
    let staged = (|| -> Result<()> {
        let (state, table) = store.transaction_state_and_object_table_mut();
        state.acquire_object_read(table, object)?;
        let _ = state.read_object_payload(table, object)?;
        state.acquire_object_write(table, object)?;
        state.stage_object_payload(
            table,
            object,
            ObjectPayload::Struct(vec![ObjectValue::I32(value), ObjectValue::I32(value)]),
        )?;
        Ok(())
    })();
    if let Err(error) = staged {
        let _ = store.transaction_state_mut().abort();
        return Err(error);
    }
    let vm: &mut dyn crate::runtime::vm::VMStore = store.as_context_mut().0;
    let result = crate::runtime::vm::libcalls::transaction_commit_for_test(vm, instance.id());
    if store.transaction_state().active_transaction().is_some() {
        let _ = store.transaction_state_mut().abort();
    }
    result
}

fn read(store: &mut Store<()>, object: ObjectId) -> Result<(i32, i32)> {
    let runtime = runtime(store);
    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)?;
    let payload = (|| {
        let (state, table) = store.transaction_state_and_object_table_mut();
        state.acquire_object_read(table, object)?;
        state.read_object_payload(table, object)
    })();
    let _ = store.transaction_state_mut().abort();
    match payload? {
        ObjectPayload::Struct(values) => match values.as_slice() {
            [ObjectValue::I32(a), ObjectValue::I32(b)] => Ok((*a, *b)),
            other => bail!("unexpected fields {other:?}"),
        },
        other => bail!("unexpected payload {other:?}"),
    }
}

/// Store A holds a stream and goes idle. Store B's streams end at every
/// commit; retiring B's first block must wait for A's stream, born before
/// it closed (Redo would otherwise replay A's older image of a granule whose
/// newer image is gone with the block), so B takes A's idle chunks. A then
/// continues its stream with a fresh chunk. Every value survives a reopen.
#[test]
fn an_idle_held_stream_is_taken_when_it_holds_back_retirement() -> Result<()> {
    if installs_are_deferred() {
        eprintln!("skipping: every Redo install is deferred under MVCC");
        return Ok(());
    }
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, PAIRS)?;
    let directory = tempfile::tempdir()?;
    let (memory, log) = (directory.path().join("memory"), directory.path().join("log"));
    {
        let mut owner = Store::new(&engine, ());
        owner.create_transaction_storage(&module, &memory, &log, 256)?;
        let owner_instance = Instance::new(&mut owner, &module, &[])?;
        owner_instance
            .get_typed_func::<i32, ()>(&mut owner, "seed")?
            .call(&mut owner, 1)?;
        let ids: Vec<ObjectId> = owner.transaction_state().persistent_root_ids()?.into_iter().collect();
        ensure!(ids.len() == 2);
        let (mut a, a_instance) = attach(&engine, &module, &owner)?;
        let (mut b, b_instance) = attach(&engine, &module, &owner)?;

        update(&mut a, &a_instance, ids[0], 2)?;
        let a_held = held(&a)?;
        ensure!(a_held.len() == 1, "A holds one stream: {a_held:?}");
        let a_stream = a_held[0].0;
        {
            // Every B stream ends at its first commit.
            let _capacity = image_stream_capacity_for_test(1);
            update(&mut b, &b_instance, ids[1], 3)?;
            update(&mut b, &b_instance, ids[1], 4)?;
        }
        let now = held(&a)?;
        ensure!(
            !now.iter().any(|&(stream, ..)| stream == a_stream),
            "A's idle stream was not taken: {now:?}"
        );
        // A continues: its next image opens a fresh chunk and holds again.
        update(&mut a, &a_instance, ids[0], 5)?;
        let now = held(&a)?;
        ensure!(
            now.iter().any(|&(stream, ..)| stream == a_stream),
            "A's stream did not continue: {now:?}"
        );
        ensure!(read(&mut a, ids[0])? == (5, 5));
        ensure!(read(&mut b, ids[1])? == (4, 4));
    }
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(&module, &memory, &log)?;
    let _instance = Instance::new(&mut store, &module, &[])?;
    let ids: Vec<ObjectId> = store.transaction_state().persistent_root_ids()?.into_iter().collect();
    let mut values = vec![read(&mut store, ids[0])?, read(&mut store, ids[1])?];
    values.sort();
    ensure!(values == [(4, 4), (5, 5)], "recovered {values:?}");
    Ok(())
}
