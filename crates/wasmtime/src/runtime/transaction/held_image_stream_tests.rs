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

/// Install groups under Redo (`docs/shisoft/2026-11-28-redo-retirement.md`):
/// a deferred install keeps its commit's image chunks live until its owner
/// retires them, so it holds back exactly the blocks that closed after it was
/// born. Both orders are tested with two Stores and a GC pin that keeps the
/// installs deferred (under MVCC every install is deferred anyway; the pin
/// keeps the owner's own transaction end from installing it).
#[cfg(feature = "transaction-logging-redo")]
mod install_groups {
    use super::*;
    use crate::runtime::vm::block_region::persistence_sim::{Controller, Failure};
    use std::path::Path;

    /// The streams whose blocks `store` still keeps for retirement.
    fn retirable(store: &Store<()>) -> Vec<u32> {
        store.transaction_state().retirable_image_logs.keys().copied().collect()
    }

    fn deferred(store: &Store<()>) -> usize {
        store.transaction_state().deferred_redo_retirements.len()
    }

    /// A GC pin at the home store's clock, as a cycle's E cut takes it.
    fn pin(store: &Store<()>, epoch: u64) {
        let runtime = runtime(store);
        let e = runtime.home_versions().expect("Redo has a home store").clock_now();
        runtime.home_gc_pins().unwrap().pin(epoch, e);
    }

    /// Release the pin and install what it held back through `store`'s sink;
    /// `store` polls its own groups, no other Store does.
    fn release_and_service(store: &mut Store<()>, epoch: u64) -> Result<()> {
        let runtime = runtime(store);
        ensure!(runtime.home_gc_pins().unwrap().release(epoch));
        runtime.request_install_service();
        store.transaction_state_mut().service_home_installs()
    }

    struct Region {
        engine: Engine,
        module: Module,
        memory: std::path::PathBuf,
        log: std::path::PathBuf,
    }

    impl Region {
        fn new(directory: &Path) -> Result<Self> {
            let mut config = Config::new();
            config.wasm_gc(true).retain_wasm_bytecode(true);
            let engine = Engine::new(&config)?;
            let module = Module::new(&engine, PAIRS)?;
            Ok(Self {
                engine,
                module,
                memory: directory.join("memory"),
                log: directory.join("log"),
            })
        }

        /// The owner Store (seeded) and the two objects.
        fn create(&self) -> Result<(Store<()>, Vec<ObjectId>)> {
            let mut owner = Store::new(&self.engine, ());
            owner.create_transaction_storage(&self.module, &self.memory, &self.log, 256)?;
            let instance = Instance::new(&mut owner, &self.module, &[])?;
            instance
                .get_typed_func::<i32, ()>(&mut owner, "seed")?
                .call(&mut owner, 1)?;
            let ids: Vec<ObjectId> =
                owner.transaction_state().persistent_root_ids()?.into_iter().collect();
            ensure!(ids.len() == 2);
            Ok((owner, ids))
        }

        /// Reopen after the Stores are gone: both objects' recovered values.
        fn recovered(&self, ids: &[ObjectId]) -> Result<[(i32, i32); 2]> {
            let mut store = Store::new(&self.engine, ());
            store.open_transaction_storage(&self.module, &self.memory, &self.log)?;
            let _instance = Instance::new(&mut store, &self.module, &[])?;
            Ok([read(&mut store, ids[0])?, read(&mut store, ids[1])?])
        }
    }

    /// The fix for the comparison matrix's F2. A deferred commit's block
    /// joins its Store's retirement queue when the owner's poll retires its
    /// chunks, with that moment as its close. A's group is born after B's
    /// first block closed and stays outstanding (a drain through B installed
    /// its image, A has not polled): B's first block still retires at B's
    /// next commit, which the old guard refused while any group of the
    /// region was outstanding; B's second block, which closed after A's
    /// group was born, stays until A polls.
    #[test]
    fn a_block_that_closed_before_a_group_was_born_retires_while_it_is_outstanding() -> Result<()> {
        let _clear = clear_current_thread_transaction_on_drop_for_test();
        let directory = tempfile::tempdir()?;
        let region = Region::new(directory.path())?;
        let ids = {
            let (owner, ids) = region.create()?;
            let (mut a, a_instance) = attach(&region.engine, &region.module, &owner)?;
            let (mut b, b_instance) = attach(&region.engine, &region.module, &owner)?;
            // Every stream ends at its first commit.
            let _capacity = image_stream_capacity_for_test(1);
            update(&mut b, &b_instance, ids[1], 2)?;
            let first = *retirable(&b).last().context("B queues its first block")?;
            pin(&a, 1);
            update(&mut a, &a_instance, ids[0], 3)?;
            ensure!(deferred(&a) == 1, "A's install is not deferred");
            release_and_service(&mut b, 1)?;
            ensure!(deferred(&a) == 1, "A polled");
            update(&mut b, &b_instance, ids[1], 4)?;
            let now = retirable(&b);
            ensure!(
                !now.contains(&first),
                "B's first block was held back by a group born after it closed: {now:?}"
            );
            let second = *now.last().context("B queues its second block")?;
            update(&mut b, &b_instance, ids[1], 5)?;
            let now = retirable(&b);
            ensure!(
                now.contains(&second),
                "B's second block retired while A's older group was outstanding: {now:?}"
            );
            // A's next transaction end polls its group.
            ensure!(read(&mut a, ids[0])? == (3, 3));
            ensure!(deferred(&a) == 0);
            update(&mut b, &b_instance, ids[1], 6)?;
            let now = retirable(&b);
            ensure!(!now.contains(&second), "B's second block never retired: {now:?}");
            ensure!(read(&mut b, ids[1])? == (6, 6));
            ids
        };
        let recovered = region.recovered(&ids)?;
        ensure!(recovered == [(3, 3), (6, 6)], "recovered {recovered:?}");
        Ok(())
    }

    /// The hazard the guard exists for. A commits object 0 under a pin (its
    /// group is born), B commits a newer image of object 0 and ends its
    /// stream. A drain through B installs B's image and supersedes A's, and
    /// B retires its chunks; A has not polled, so A's chunk with the older
    /// image is live. B's next commit (object 1) must keep B's block: without
    /// it, recovery would find A's older image the newest committed one of
    /// object 0 with a live body, and replay it. Once A polls, the block goes.
    fn hazard_steps(
        region: &Region,
        cut: Option<(&Path, usize, Failure)>,
    ) -> Result<(Vec<u32>, usize, Vec<bool>, Vec<ObjectId>)> {
        // A cut can leave this thread's transaction behind; recovery needs
        // none (as in `enumerate_object_update_cuts_with`).
        let _clear = clear_current_thread_transaction_on_drop_for_test();
        let (owner, ids) = region.create()?;
        let (mut a, a_instance) = attach(&region.engine, &region.module, &owner)?;
        let (mut b, b_instance) = attach(&region.engine, &region.module, &owner)?;
        let _capacity = image_stream_capacity_for_test(1);
        pin(&a, 1);
        update(&mut a, &a_instance, ids[0], 2)?;
        ensure!(deferred(&a) == 1, "A's install is not deferred");
        update(&mut b, &b_instance, ids[0], 3)?;
        ensure!(deferred(&b) == 1, "B's install is not deferred");
        // The drain installs B's image over A's; B's poll retires B's chunks
        // and queues its block (closed now, after A's group was born).
        release_and_service(&mut b, 1)?;
        ensure!(deferred(&b) == 0, "B's group did not retire");
        ensure!(deferred(&a) == 1, "A polled");
        let block = *retirable(&b).last().context("B queues its block")?;
        // SAFETY: this test owns the files and runs every Store on this thread.
        let shadow = match cut {
            Some((log, ..)) => Some(unsafe { Controller::attach(log)? }),
            None => None,
        };
        if let (Some(shadow), Some((_, event, failure))) = (&shadow, cut) {
            shadow.arm(event, failure);
        }
        // The steps a cut may interrupt; each runs only while the previous
        // one was acknowledged.
        let mut acknowledged = Vec::new();
        let mut held_after_b = Vec::new();
        let mut step = |run: &mut dyn FnMut() -> Result<()>| {
            let ok = acknowledged.iter().all(|&ok| ok) && run().is_ok();
            acknowledged.push(ok);
        };
        step(&mut || {
            update(&mut b, &b_instance, ids[1], 4)?;
            held_after_b = retirable(&b);
            Ok(())
        });
        // A's next transaction end polls its group: its chunks retire.
        step(&mut || read(&mut a, ids[0]).map(drop));
        step(&mut || update(&mut b, &b_instance, ids[1], 5));
        let mut events = 0;
        if let Some(shadow) = shadow {
            events = shadow.events();
            if cut.is_some() && !acknowledged.iter().all(|&ok| ok) && shadow.pending_words() > 0 {
                shadow.drain_word(0)?;
            }
            drop((a, b, owner));
            shadow.restore()?;
        } else {
            ensure!(
                held_after_b.contains(&block),
                "B's block was retired while A's older group held a live chunk: {held_after_b:?}"
            );
            ensure!(!retirable(&b).contains(&block), "B's block never retired");
            ensure!(deferred(&a) == 0);
        }
        Ok((held_after_b, events, acknowledged, ids))
    }

    #[test]
    fn a_group_born_before_a_block_closed_holds_it_back_until_its_chunks_retire() -> Result<()> {
        let _clear = clear_current_thread_transaction_on_drop_for_test();
        let directory = tempfile::tempdir()?;
        let region = Region::new(directory.path())?;
        let (_, _, acknowledged, ids) = hazard_steps(&region, None)?;
        ensure!(acknowledged == [true, true, true]);
        let recovered = region.recovered(&ids)?;
        ensure!(recovered == [(3, 3), (5, 5)], "recovered {recovered:?}");
        Ok(())
    }

    /// Every flush and fence of the three steps above cut, with unflushed
    /// writes dropped: object 0 always recovers B's value (never A's older
    /// one), and object 1 a committed value no older than the last
    /// acknowledged step.
    #[test]
    fn a_group_born_before_a_block_closed_holds_it_back_under_every_cut() -> Result<()> {
        let _clear = clear_current_thread_transaction_on_drop_for_test();
        let count = {
            let directory = tempfile::tempdir()?;
            let region = Region::new(directory.path())?;
            let (_, events, acknowledged, _) =
                hazard_steps(&region, Some((region.log.as_path(), usize::MAX, Failure::Before)))?;
            ensure!(acknowledged == [true, true, true], "uncut run: {acknowledged:?}");
            events
        };
        ensure!(count > 0, "no persistence events in the cut window");
        let mut violations = Vec::new();
        for event in 1..=count {
            for failure in [Failure::Before, Failure::After] {
                let directory = tempfile::tempdir()?;
                let region = Region::new(directory.path())?;
                let (_, _, acknowledged, ids) =
                    hazard_steps(&region, Some((region.log.as_path(), event, failure)))
                        .with_context(|| format!("cut {event}/{count} {failure:?}"))?;
                let recovered = region.recovered(&ids)?;
                let one = match acknowledged.as_slice() {
                    [true, _, true] => vec![(5, 5)],
                    [true, ..] => vec![(4, 4), (5, 5)],
                    _ => vec![(1, 1), (4, 4)],
                };
                if recovered[0] != (3, 3) || !one.contains(&recovered[1]) {
                    violations.push(format!(
                        "{event}/{count} {failure:?} acknowledged={acknowledged:?} -> {recovered:?}"
                    ));
                }
            }
        }
        eprintln!(
            "install-group cuts: {} cuts, {} violations {violations:?}",
            count * 2,
            violations.len()
        );
        ensure!(violations.is_empty(), "stale or lost values: {violations:?}");
        Ok(())
    }
}
