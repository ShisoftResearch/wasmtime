//! In-place homes under MVCC (steps 6a and 6b of
//! `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`), run under both
//! in-place schemes. Undo: MVCC snapshots read old versions of in-place
//! objects from the RAM pre-image store, the home holds the newest committed
//! or pending version. Redo: the home holds an installed base, committed
//! images wait in the store until no snapshot (or GC pin) needs the base, and
//! the store answers every version it holds. Where the schemes differ (what
//! the home holds, which fault points exist), the tests say so through
//! [`REDO`]; Redo-only rules are in `in_place_mvcc_redo_tests`.
//!
//! Most tests open a snapshot transaction from the host
//! (`begin_with_region_runtime`), suspend it, commit in place from guest
//! calls, and resume it, so the snapshot is older than the commits it must
//! not see.

use super::home_versions::{HomeIo, HomeLoc, HomeStoreCountersSnapshot};
use super::in_place_home_tests::{call, get, module, open};
use super::object_heap::decode_record_bytes;
use super::region_runtime::TransactionRegionRuntime;
use super::visibility::{CommitTimestamp, Visibility};
use super::{MvccCommitFaultPoint, MvccCommitTestHook, ObjectId, ObjectPayload, ObjectValue};
use super::{TransactionId, clear_current_thread_transaction_on_drop_for_test};
use crate::prelude::*;
use crate::{AsContextMut, Engine, Instance, Module, Store};
use std::sync::Arc;

/// Header (32 bytes, padded) plus two 20-byte value slots of the test object.
pub(super) const RECORD_LEN: u32 = 32 + 2 * 20;

/// The build installs homes after the commit point (Redo): a home lags while
/// a snapshot pins its base, and no home is written before the commit point.
pub(super) const REDO: bool =
    <super::SelectedLoggingScheme as super::LoggingScheme>::HOMES_AFTER_COMMIT;

/// The fault point right after a commit's in-place images are logged and,
/// under Undo, its homes written: the last pre-commit-point step either
/// scheme reaches.
pub(super) const LAST_IN_PLACE_FAULT: MvccCommitFaultPoint = if REDO {
    MvccCommitFaultPoint::AfterHomeImageLogged
} else {
    MvccCommitFaultPoint::AfterHomeInstall
};

/// What the durable home holds: `undo` under Undo (newest committed), `redo`
/// under Redo (the installed base).
pub(super) fn scheme_home(undo: (i32, i32), redo: (i32, i32)) -> (i32, i32) {
    if REDO { redo } else { undo }
}

pub(super) fn runtime(store: &Store<()>) -> TransactionRegionRuntime {
    store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .expect("a persistent Store has a shared runtime")
        .clone()
}

pub(super) fn counters(store: &Store<()>) -> HomeStoreCountersSnapshot {
    runtime(store)
        .home_store_counters()
        .expect("an in-place build has a home version store")
}

pub(super) fn root_id(store: &Store<()>) -> Result<ObjectId> {
    Ok(*store
        .transaction_state()
        .persistent_root_ids()?
        .iter()
        .next()
        .context("no persistent root")?)
}

pub(super) fn pair_of(payload: &ObjectPayload) -> Result<(i32, i32)> {
    let ObjectPayload::Struct(values) = payload else {
        bail!("the test object is a struct");
    };
    match values.as_slice() {
        [ObjectValue::I32(a), ObjectValue::I32(b)] => Ok((*a, *b)),
        other => bail!("unexpected test object fields {other:?}"),
    }
}

pub(super) fn home_loc(store: &Store<()>, id: ObjectId) -> Result<HomeLoc> {
    Ok(HomeLoc {
        data_record_offset: store
            .transaction_object_table()
            .mapped_record_offset_for_test(id)?
            .context("the object has no mapped home")?,
        record_len: RECORD_LEN,
        ..HomeLoc::default()
    })
}

/// The durable home, read directly (not through the version store).
pub(super) fn home_pair(store: &Store<()>) -> Result<(i32, i32)> {
    store.transaction_state().attach_home_store_source();
    let io = runtime(store).home_io().context("home io")?.clone();
    pair_of(&decode_record_bytes(&io.read_home(&home_loc(store, root_id(store)?)?)?)?)
}

/// A snapshot read of `id` through the MVCC runtime the way the Store's read
/// path does it, with the home (`current`) read through the region's mapped
/// source. `None` is "not visible at the snapshot".
pub(super) fn mvcc_read(
    runtime: &TransactionRegionRuntime,
    home: HomeLoc,
    snapshot: CommitTimestamp,
    id: ObjectId,
) -> Result<Option<(i32, i32)>> {
    let io = runtime.home_io().context("home io")?.clone();
    runtime
        .visibility()
        .runtime()
        .read_object(snapshot, id, || {
            Ok(Some(decode_record_bytes(&io.read_home(&home)?)?))
        })?
        .map(|payload| pair_of(&payload))
        .transpose()
}

/// Design D1 (`docs/shisoft/2026-11-20-inplace-offset-design.md` §2.2): the
/// addressing writes an existing object in place even in a commit that
/// promotes objects (offsets: an out-of-place version would be a chain
/// successor). The object table publishes such a commit's writes out of
/// place, which the out-of-place schedules below rely on.
pub(super) fn promotion_commits_stay_in_place() -> bool {
    <super::addressing::SelectedAddressing as super::addressing::HomeAddressing>::writes_home_in_place(true)
}

/// The home of `id` after a commit that promoted objects: a new record in
/// the object table build, the same home under D1.
pub(super) fn assert_promotion_placement(before: u64, after: u64, what: &str) {
    if promotion_commits_stay_in_place() {
        assert_eq!(after, before, "{what}: D1 keeps the home of a promotion commit's writes");
    } else {
        assert_ne!(after, before, "{what}: the fixture must publish out of place");
    }
}

pub(super) fn visible(store: &Store<()>) -> Result<CommitTimestamp> {
    runtime(store).visibility().visible_timestamp()
}

/// Begin a snapshot transaction and suspend it.
pub(super) fn begin_suspended(store: &mut Store<()>) -> Result<TransactionId> {
    let runtime = runtime(store);
    let id = store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)?;
    store.transaction_state_mut().restore_transaction(None)?;
    Ok(id)
}

/// Run `f` inside the suspended transaction `id`, then suspend it again.
pub(super) fn within<R>(
    store: &mut Store<()>,
    id: TransactionId,
    f: impl FnOnce(&mut Store<()>) -> Result<R>,
) -> Result<R> {
    store.transaction_state_mut().restore_transaction(Some(id))?;
    let result = f(store);
    if store.transaction_state().active_transaction().is_some() {
        store.transaction_state_mut().restore_transaction(None)?;
    }
    result
}

pub(super) fn snapshot_of(store: &mut Store<()>, id: TransactionId) -> Result<CommitTimestamp> {
    within(store, id, |store| {
        Ok(store
            .transaction_state()
            .active_visibility_read_context()?
            .snapshot)
    })
}

pub(super) fn read_in(store: &mut Store<()>, instance: &Instance, id: TransactionId) -> Result<(i32, i32)> {
    within(store, id, |store| get(store, instance))
}

/// End a read-only snapshot transaction (its snapshot is finished).
pub(super) fn finish(store: &mut Store<()>, id: TransactionId) -> Result<()> {
    store.transaction_state_mut().restore_transaction(Some(id))?;
    store.transaction_state_mut().abort()
}

/// Commit the suspended transaction `id`.
pub(super) fn commit(store: &mut Store<()>, instance: &Instance, id: TransactionId) -> Result<()> {
    store.transaction_state_mut().restore_transaction(Some(id))?;
    let vm: &mut dyn crate::runtime::vm::VMStore = store.as_context_mut().0;
    crate::runtime::vm::libcalls::transaction_commit_for_test(vm, instance.id())
}

pub(super) fn is_conflict(error: &str) -> bool {
    error.contains("transaction MVCC certification conflict")
        || error.contains("transaction write conflict")
        || error.contains("transaction conflict would wait")
        || error.contains("transaction was conflict-aborted by another transaction")
        // A conflict inside a `tfunc` body (timestamp ordering rejects the
        // late write before certification) reaches the host as the guest's
        // uncaught transaction failure, code 0.
        || error.contains("uncaught transaction failure with code 0")
}

/// 1, 2 and 5 in-place overwrites after a snapshot: it reads its version from
/// the pre-image chain each time, while a new snapshot reads the home.
#[test]
fn old_snapshots_read_their_version_after_one_two_and_five_overwrites() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 2)?;

    let s2 = begin_suspended(&mut store)?;
    assert_eq!(read_in(&mut store, &instance, s2)?, (2, 2));
    let mut later = Vec::new();
    for (overwrites, value) in (1..=5).zip(3..) {
        call(&mut store, &instance, "set", value)?;
        assert_eq!(
            home_pair(&store)?,
            scheme_home((value, value), (2, 2)),
            "Undo updates the home in place; Redo holds it at the pinned base"
        );
        assert_eq!(get(&mut store, &instance)?, (value, value));
        if [1, 2, 5].contains(&overwrites) {
            assert_eq!(
                read_in(&mut store, &instance, s2)?,
                (2, 2),
                "the snapshot after {overwrites} overwrites"
            );
        }
        // A snapshot per version, each read again at the end.
        later.push((begin_suspended(&mut store)?, value));
    }
    for &(id, value) in &later {
        assert_eq!(read_in(&mut store, &instance, id)?, (value, value));
    }
    let c = counters(&store);
    // Six versions are pinned (2..=7, the newest in the home).
    assert_eq!(c.preimage_entries, 5, "{c:?}");
    assert!(c.old_read_walks > 0, "{c:?}");
    assert!(c.old_read_chain_len_max >= 6, "{c:?}");
    assert_eq!(c.chains_resident, 1, "{c:?}");

    // The same answers through the MVCC runtime directly.
    let runtime = runtime(&store);
    let id = root_id(&store)?;
    // R3: the mapped home is never lent out; a later in-place commit would
    // change the bytes under the borrow.
    assert!(
        store
            .transaction_object_table()
            .borrow_current_table_record(id)?
            .is_none(),
        "a mapped in-place home was borrowed under MVCC"
    );
    let home = home_loc(&store, id)?;
    let snapshot = snapshot_of(&mut store, s2)?;
    assert_eq!(mvcc_read(&runtime, home, snapshot, id)?, Some((2, 2)));
    assert_eq!(mvcc_read(&runtime, home, visible(&store)?, id)?, Some((7, 7)));

    finish(&mut store, s2)?;
    for (id, _) in later {
        finish(&mut store, id)?;
    }
    Ok(())
}

/// A commit's pending head is invisible: between its home write (and commit
/// point) and its publication, every snapshot, old or new, reads the
/// pre-image although the home already holds the new bytes.
#[test]
fn a_pending_writer_is_invisible_to_every_snapshot() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 8)?;
    let runtime = runtime(&store);
    let id = root_id(&store)?;
    let home = home_loc(&store, id)?;
    store.transaction_state().attach_home_store_source();
    let before = visible(&store)?;
    // A registered reader at `before`: without one, nothing pins version 8
    // once the writer publishes.
    let pinned = runtime.visibility().begin_snapshot()?;
    assert_eq!(pinned.timestamp(), before);

    let hook = Arc::new(MvccCommitTestHook::new(1));
    runtime
        .visibility()
        .runtime()
        .set_commit_hooks_for_test(Some(hook.clone()), None, None)?;
    let writer = std::thread::spawn(move || -> Result<(Store<()>, Instance)> {
        let _clear = clear_current_thread_transaction_on_drop_for_test();
        call(&mut store, &instance, "set", 9)?;
        Ok((store, instance))
    });
    // The writer runs a file-backed Wasm commit first; the bound only turns a
    // hang into a failure.
    assert!(
        hook.wait_until_reached(super::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT),
        "the writer did not reach its publication"
    );
    let io = runtime.home_io().context("home io")?.clone();
    let raw = pair_of(&decode_record_bytes(&io.read_home(&home)?)?)?;
    let pending_old = mvcc_read(&runtime, home, before, id);
    let fresh = runtime.visibility().begin_snapshot();
    let pending_new = fresh
        .as_ref()
        .map_err(|e| format_err!("{e:#}"))
        .and_then(|snapshot| mvcc_read(&runtime, home, snapshot.timestamp(), id));
    if let Ok(snapshot) = fresh {
        runtime.visibility().finish_snapshot(snapshot)?;
    }
    hook.release();
    let (mut store, instance) = writer.join().unwrap()?;
    runtime
        .visibility()
        .runtime()
        .set_commit_hooks_for_test(None, None, None)?;

    assert_eq!(
        raw,
        scheme_home((9, 9), (8, 8)),
        "Undo writes the home before the commit point, Redo after it"
    );
    assert_eq!(pending_old?, Some((8, 8)), "an old snapshot saw the pending head");
    assert_eq!(pending_new?, Some((8, 8)), "a new snapshot saw the pending head");
    let after = visible(&store)?;
    assert!(after > before);
    assert_eq!(mvcc_read(&runtime, home, after, id)?, Some((9, 9)));
    assert_eq!(mvcc_read(&runtime, home, before, id)?, Some((8, 8)));
    assert_eq!(get(&mut store, &instance)?, (9, 9));
    runtime.visibility().finish_snapshot(pinned)?;
    if REDO {
        // The snapshot finish only requests the install (it has no sink);
        // the next transaction of a Store installs.
        assert_eq!(home_pair(&store)?, (8, 8));
        assert_eq!(get(&mut store, &instance)?, (9, 9));
        assert_eq!(home_pair(&store)?, (9, 9));
    }
    assert_eq!(counters(&store).preimage_entries, 0);
    Ok(())
}

/// A failure after the home write and before the commit point rolls the
/// home back from the pre-image, then flips the entry; an old snapshot keeps
/// reading its version throughout and the next commit works.
#[test]
fn abort_restores_the_home_and_an_old_reader_stays_correct() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 2)?;
    let old = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 3)?;
    let before = counters(&store);

    let runtime = runtime(&store);
    runtime
        .visibility()
        .runtime()
        .fail_commit_once_for_test(LAST_IN_PLACE_FAULT)?;
    let error = format!("{:#}", call(&mut store, &instance, "set", 4).unwrap_err());
    assert!(
        error.contains(&format!("injected MVCC commit fault at {LAST_IN_PLACE_FAULT:?}")),
        "{error}"
    );
    assert_eq!(
        home_pair(&store)?,
        scheme_home((3, 3), (2, 2)),
        "the home was not restored"
    );
    assert_eq!(read_in(&mut store, &instance, old)?, (2, 2));
    assert_eq!(get(&mut store, &instance)?, (3, 3));
    let after = counters(&store);
    assert_eq!(after.preimage_registered, before.preimage_registered + 1);
    assert_eq!(
        after.preimage_entries, before.preimage_entries,
        "the aborted pre-image was not flipped back"
    );
    assert_eq!(
        runtime
            .visibility()
            .runtime()
            .last_commit_for_test()?
            .context("commit record")?
            .state(),
        super::CommitState::Aborted
    );

    call(&mut store, &instance, "set", 5)?;
    assert_eq!(get(&mut store, &instance)?, (5, 5));
    assert_eq!(home_pair(&store)?, scheme_home((5, 5), (2, 2)));
    assert_eq!(read_in(&mut store, &instance, old)?, (2, 2));
    finish(&mut store, old)?;
    assert_eq!(home_pair(&store)?, (5, 5));
    Ok(())
}

/// Faults at the new steps: after the undo images are logged (no home is
/// written: plain abort), and a failing rollback after the home was restored
/// (explicit retry: the entry stays pending, readers keep the pre-image, the
/// retry flips it).
#[test]
fn faults_at_the_in_place_steps_abort_or_retry_cleanly() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 2)?;
    let runtime = runtime(&store);
    let mvcc = runtime.visibility().runtime().clone();
    let id = root_id(&store)?;
    let home = home_loc(&store, id)?;

    mvcc.fail_commit_once_for_test(MvccCommitFaultPoint::AfterHomeImageLogged)?;
    let error = format!("{:#}", call(&mut store, &instance, "set", 3).unwrap_err());
    assert!(
        error.contains("injected MVCC commit fault at AfterHomeImageLogged"),
        "{error}"
    );
    assert_eq!(home_pair(&store)?, (2, 2));
    assert_eq!(get(&mut store, &instance)?, (2, 2));
    if REDO {
        // Redo writes no home before the commit point, so its rollback has
        // nothing to restore and no `AfterHomeInstall`/`DuringRollback`
        // point: the explicit-retry half below is Undo's.
        let _ = (runtime, id, home);
        return Ok(());
    }

    let old = begin_suspended(&mut store)?;
    let old_snapshot = snapshot_of(&mut store, old)?;
    mvcc.fail_commit_once_for_test(MvccCommitFaultPoint::AfterHomeInstall)?;
    mvcc.fail_commit_once_for_test(MvccCommitFaultPoint::DuringRollback)?;
    let error = format!("{:#}", call(&mut store, &instance, "set", 4).unwrap_err());
    assert!(
        error.contains("MVCC rollback requires an explicit retry")
            && error.contains("injected MVCC commit fault at DuringRollback"),
        "{error}"
    );
    assert!(store.transaction_state().has_mvcc_terminal_commit());
    // The home is restored; the aborted head is still in the chain and
    // invisible.
    assert_eq!(home_pair(&store)?, (2, 2));
    assert_eq!(mvcc_read(&runtime, home, old_snapshot, id)?, Some((2, 2)));
    assert_eq!(mvcc_read(&runtime, home, visible(&store)?, id)?, Some((2, 2)));
    // The next call retries the rollback and reports the original failure.
    let retry = format!("{:#}", get(&mut store, &instance).unwrap_err());
    assert!(
        retry.contains("injected MVCC commit fault at AfterHomeInstall"),
        "{retry}"
    );
    assert!(!store.transaction_state().has_mvcc_terminal_commit());
    assert_eq!(get(&mut store, &instance)?, (2, 2));
    call(&mut store, &instance, "set", 6)?;
    assert_eq!(get(&mut store, &instance)?, (6, 6));
    assert_eq!(read_in(&mut store, &instance, old)?, (2, 2));
    finish(&mut store, old)?;
    Ok(())
}

/// The pre-image a new chain starts with is stamped with the object's newest
/// committed stamp, not 0: a snapshot older than the object's creation finds
/// no version after the object is updated in place.
#[test]
fn a_snapshot_older_than_the_object_sees_no_version_after_an_in_place_update() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    let ancient = begin_suspended(&mut store)?;
    let ancient_snapshot = snapshot_of(&mut store, ancient)?;
    call(&mut store, &instance, "seed", 1)?;
    let created = visible(&store)?;
    let runtime = runtime(&store);
    let id = root_id(&store)?;
    if promotion_commits_stay_in_place() {
        // Offsets: the MVCC runtime's object read below (`mvcc_read`) is the
        // object table's path, whose RAM history holds the object from its
        // creation; on offsets that history holds no persistent payload and
        // the Store's read checks the home's birth instead. The same schedule
        // through that read is
        // `in_place_offset_tests::mvcc::a_snapshot_older_than_the_object_never_reads_its_pre_image`.
        finish(&mut store, ancient)?;
        return Ok(());
    }
    let home = home_loc(&store, id)?;
    store.transaction_state().attach_home_store_source();
    assert_eq!(mvcc_read(&runtime, home, ancient_snapshot, id)?, None);

    call(&mut store, &instance, "set", 2)?;
    let store_ref = runtime.home_versions().unwrap();
    assert_eq!(store_ref.chain_len(id), 2, "pre-image kept for the ancient snapshot");
    assert_eq!(
        mvcc_read(&runtime, home, ancient_snapshot, id)?,
        None,
        "a snapshot older than the object's creation saw the pre-image"
    );
    assert_eq!(mvcc_read(&runtime, home, created, id)?, Some((1, 1)));
    assert_eq!(mvcc_read(&runtime, home, visible(&store)?, id)?, Some((2, 2)));
    finish(&mut store, ancient)?;
    Ok(())
}

/// Read your own writes: the transaction's staged value before it commits,
/// the committed value after; an older snapshot is unaffected.
#[test]
fn a_transaction_reads_its_own_in_place_writes() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    let old = begin_suspended(&mut store)?;
    let writer = begin_suspended(&mut store)?;
    within(&mut store, writer, |store| {
        assert_eq!(get(store, &instance)?, (1, 1));
        call(store, &instance, "set", 7)?;
        assert_eq!(get(store, &instance)?, (7, 7), "own staged write");
        Ok(())
    })?;
    assert_eq!(home_pair(&store)?, (1, 1), "nothing reaches the home before commit");
    assert_eq!(read_in(&mut store, &instance, old)?, (1, 1));
    commit(&mut store, &instance, writer)?;
    assert_eq!(get(&mut store, &instance)?, (7, 7));
    assert_eq!(home_pair(&store)?, scheme_home((7, 7), (1, 1)));
    assert_eq!(read_in(&mut store, &instance, old)?, (1, 1));
    finish(&mut store, old)?;
    assert_eq!(home_pair(&store)?, (7, 7));
    Ok(())
}

/// Lost update on an in-place object: the second committer read a version
/// another transaction has since overwritten in place, and is rejected.
#[test]
fn first_committer_wins_on_an_in_place_object() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    let late = begin_suspended(&mut store)?;
    assert_eq!(read_in(&mut store, &instance, late)?, (1, 1));
    call(&mut store, &instance, "set", 2)?;
    let result = within(&mut store, late, |store| call(store, &instance, "set", 9))
        .and_then(|()| commit(&mut store, &instance, late));
    let error = format!("{:#}", result.unwrap_err());
    assert!(is_conflict(&error), "{error}");
    if store.transaction_state().active_transaction().is_some()
        || store.transaction_state().transaction_is_open(late)
    {
        let _ = finish(&mut store, late);
    }
    assert_eq!(get(&mut store, &instance)?, (2, 2), "the lost update committed");
    Ok(())
}

const SKEW_PROGRAM: &str = r#"(module
  (type $N (tstruct (field $v (mut i32))))
  (pglobal $x (mut (tref null $N)) (tref.null $N))
  (pglobal $y (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed")
    (tglobal.set $x (tstruct.new $N (i32.const 1)))
    (tglobal.set $y (tstruct.new $N (i32.const 1))))
  (tfunc (export "x") (result i32)
    (tstruct.get $N $v (tref.cast_read (tglobal.get $x))))
  (tfunc (export "y") (result i32)
    (tstruct.get $N $v (tref.cast_read (tglobal.get $y))))
  (tfunc (export "set_x") (param i32)
    (tstruct.set $N $v (tref.cast_write (tglobal.get $x)) (local.get 0)))
  (tfunc (export "set_y") (param i32)
    (tstruct.set $N $v (tref.cast_write (tglobal.get $y)) (local.get 0)))
  (tfunc (export "x_from_y")
    (tstruct.set $N $v (tref.cast_write (tglobal.get $x))
      (i32.add (tstruct.get $N $v (tref.cast_read (tglobal.get $y))) (i32.const 10)))))"#;

pub(super) fn call_i(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, name)?
        .call(&mut *store, ())
}

/// Write skew across two in-place objects: T1 reads x and writes y, T2 reads
/// y and writes x, both from the same snapshot. Neither writes what the other
/// writes, so only certification of T1's read of x (whose newest stamp lives
/// in the home version store) rejects the second committer.
#[test]
fn write_skew_over_in_place_objects_is_rejected() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, SKEW_PROGRAM)?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    // Make both objects in-place homes with a resident chain.
    call(&mut store, &instance, "set_x", 1)?;
    call(&mut store, &instance, "set_y", 1)?;

    let t1 = begin_suspended(&mut store)?;
    let x = within(&mut store, t1, |store| call_i(store, &instance, "x"))?;
    assert_eq!(x, 1);
    // T2 commits first: reads y, writes x in place.
    instance
        .get_typed_func::<(), ()>(&mut store, "x_from_y")?
        .call(&mut store, ())?;
    assert_eq!(call_i(&mut store, &instance, "x")?, 11);
    let result = within(&mut store, t1, |store| call(store, &instance, "set_y", x + 10))
        .and_then(|()| commit(&mut store, &instance, t1));
    let error = format!("{:#}", result.unwrap_err());
    assert!(
        error.contains("transaction MVCC certification conflict"),
        "write skew was not rejected by certification: {error}"
    );
    assert_eq!(call_i(&mut store, &instance, "y")?, 1, "the skewed write committed");
    assert_eq!(call_i(&mut store, &instance, "x")?, 11);
    Ok(())
}

/// Retention: pre-images held for a snapshot drop when it ends; the chain
/// itself stays for certification until a full GC rebase releases it.
///
/// Offsets (D1): the RAM domains hold no chain for a persistent payload,
/// so the release rule (`MvccRuntime::release_collapsed_in_place_chains`:
/// the only entry is committed, in the home and at or below the snapshot
/// horizon, and no domains chain describes the object) lets a collapsed
/// chain go as soon as a release runs, which a Redo install does;
/// certification then answers from the coordinator baseline, which every
/// snapshot at or above the horizon reads as "no conflict" just as it
/// would the released stamp.
#[test]
fn pre_images_drop_when_the_snapshot_ends_and_chains_at_the_rebase() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 2)?;
    // No other snapshot: the pre-image went when the writer's own snapshot
    // ended, right after its publication (which it pinned).
    let c = counters(&store);
    assert_eq!(c.preimage_entries, 0, "{c:?}");
    if REDO {
        assert_eq!(c.installs, 1, "the image installs when the snapshot ends: {c:?}");
    } else {
        assert_eq!(c.preimage_dropped, 1, "{c:?}");
    }
    let id = root_id(&store)?;
    let chain_len = |store: &Store<()>| runtime(store).home_versions().unwrap().chain_len(id);
    if promotion_commits_stay_in_place() {
        assert!(c.chains_resident <= 1, "{c:?}");
        assert_eq!(c.chains_resident, chain_len(&store) as u64, "{c:?}");
    } else {
        assert_eq!(c.chains_resident, 1, "the chain stays for certification: {c:?}");
    }

    let old = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 3)?;
    call(&mut store, &instance, "set", 4)?;
    let held = counters(&store);
    assert_eq!(held.preimage_entries, 2, "{held:?}");
    assert!(held.preimage_bytes_held >= 2 * u64::from(RECORD_LEN), "{held:?}");
    assert_eq!(read_in(&mut store, &instance, old)?, (2, 2));

    finish(&mut store, old)?;
    let released = counters(&store);
    assert_eq!(released.preimage_entries, 0, "{released:?}");
    assert_eq!(released.preimage_bytes_held, 0, "{released:?}");
    if promotion_commits_stay_in_place() {
        assert!(released.chains_resident <= 1, "{released:?}");
        assert_eq!(chain_len(&store) as u64, released.chains_resident, "{released:?}");
    } else {
        assert_eq!(released.chains_resident, 1, "{released:?}");
        assert_eq!(chain_len(&store), 1);
    }

    // A full collection rebases MVCC history and releases the chain.
    let report = store.transaction_persistent_gc(Default::default())?;
    assert!(report.complete, "{report:?}");
    let rebased = counters(&store);
    assert_eq!(rebased.chains_resident, 0, "{rebased:?}");
    assert!(runtime(&store).home_versions().unwrap().is_drained());
    assert_eq!(get(&mut store, &instance)?, (4, 4));
    call(&mut store, &instance, "set", 5)?;
    assert_eq!(get(&mut store, &instance)?, (5, 5));
    if promotion_commits_stay_in_place() {
        // After a release the next in-place commit starts a new chain, whose
        // stamp certification reads: a snapshot older than it still loses.
        let late = begin_suspended(&mut store)?;
        assert_eq!(read_in(&mut store, &instance, late)?, (5, 5));
        call(&mut store, &instance, "set", 6)?;
        let result = within(&mut store, late, |store| call(store, &instance, "set", 9))
            .and_then(|()| commit(&mut store, &instance, late));
        let error = format!("{:#}", result.unwrap_err());
        assert!(is_conflict(&error), "{error}");
        if store.transaction_state().active_transaction().is_some()
            || store.transaction_state().transaction_is_open(late)
        {
            let _ = finish(&mut store, late);
        }
        assert_eq!(get(&mut store, &instance)?, (6, 6), "the lost update committed");
    }
    Ok(())
}

/// Readers at random snapshots in other Stores against an Undo writer: every
/// read is untorn (both fields equal) and is exactly the value of the newest
/// commit at or below its snapshot.
#[test]
fn concurrent_snapshot_readers_against_an_in_place_writer() -> Result<()> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    const WRITES: i32 = 200;
    const READERS: usize = 3;

    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 0)?;
    let runtime = runtime(&store);
    let id = root_id(&store)?;
    let history = Arc::new(Mutex::new(vec![(visible(&store)?, 0)]));
    let done = Arc::new(AtomicBool::new(false));

    let mut readers = Vec::new();
    for reader in 0..READERS {
        let mut other = Store::new(&engine, ());
        other.adopt_shared_runtime_for_test(runtime.clone())?;
        other
            .transaction_object_table_mut()
            .install_recovered_type_layouts(store.transaction_object_table().type_layouts())?;
        let (runtime, done) = (runtime.clone(), done.clone());
        readers.push(std::thread::spawn(move || -> Result<Vec<(CommitTimestamp, i32)>> {
            let _clear = clear_current_thread_transaction_on_drop_for_test();
            let mut samples = Vec::new();
            let mut held = Vec::new();
            let mut round = 0usize;
            while !done.load(Ordering::Acquire) || samples.len() < 20 {
                round += 1;
                let (state, table) = other.transaction_state_and_object_table_mut();
                state.begin_with_region_runtime(&runtime)?;
                let snapshot = state.active_visibility_read_context()?.snapshot;
                state.acquire_object_read(table, id)?;
                let (a, b) = pair_of(&state.read_object_payload(table, id)?)?;
                ensure!(a == b, "torn read at snapshot {snapshot}: ({a}, {b})");
                samples.push((snapshot, a));
                // Keep some snapshots open across later commits, then reread
                // them: old snapshots at varying distances.
                if (round + reader) % 3 == 0 {
                    let transaction = state.active_transaction().context("active")?;
                    state.restore_transaction(None)?;
                    held.push((transaction, snapshot));
                } else {
                    state.abort()?;
                }
                if held.len() > 4 {
                    let (transaction, snapshot) = held.remove(0);
                    let (state, table) = other.transaction_state_and_object_table_mut();
                    state.restore_transaction(Some(transaction))?;
                    let (a, b) = pair_of(&state.read_object_payload(table, id)?)?;
                    ensure!(a == b, "torn reread at snapshot {snapshot}: ({a}, {b})");
                    samples.push((snapshot, a));
                    state.abort()?;
                }
            }
            for (transaction, _) in held {
                let state = other.transaction_state_mut();
                state.restore_transaction(Some(transaction))?;
                state.abort()?;
            }
            Ok(samples)
        }));
    }
    for value in 1..=WRITES {
        call(&mut store, &instance, "set", value)?;
        history.lock().unwrap().push((visible(&store)?, value));
    }
    done.store(true, Ordering::Release);
    let history = history.lock().unwrap().clone();
    let mut checked = 0;
    for reader in readers {
        for (snapshot, value) in reader.join().unwrap()? {
            let expected = history
                .iter()
                .rev()
                .find(|(stamp, _)| *stamp <= snapshot)
                .map(|(_, value)| *value)
                .context("a snapshot older than the seed")?;
            ensure!(
                value == expected,
                "snapshot {snapshot} read {value}, expected {expected}"
            );
            checked += 1;
        }
    }
    assert!(checked >= READERS * 20);
    assert_eq!(get(&mut store, &instance)?, (WRITES, WRITES));
    if REDO {
        // A reader Store's snapshot may have been the last to end; this
        // transaction end installs what it held back.
        assert_eq!(get(&mut store, &instance)?, (WRITES, WRITES));
        assert_eq!(home_pair(&store)?, (WRITES, WRITES));
    }
    let c = counters(&store);
    assert_eq!(c.preimage_entries, 0, "every snapshot ended: {c:?}");
    eprintln!("concurrent in-place MVCC readers: {checked} reads, {c:?}");
    Ok(())
}

#[cfg(feature = "transaction-logging-undo")]
const CRASH_CHILD: &str =
    "runtime::transaction::in_place_mvcc_tests::crash_with_active_snapshots_child";
#[cfg(feature = "transaction-logging-undo")]
const CRASH_DIRECTORY: &str = "WASMTIME_INPLACE_MVCC_CRASH_DIRECTORY";

/// Runs inside a child process only: an open snapshot pins pre-images, then
/// the process dies after an in-place home write and before its commit point.
#[cfg(feature = "transaction-logging-undo")]
#[test]
#[ignore = "child process for the in-place MVCC crash test"]
fn crash_with_active_snapshots_child() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let directory = std::path::PathBuf::from(std::env::var_os(CRASH_DIRECTORY).context("directory")?);
    let (engine, module) = module()?;
    let (mut store, instance) = open(&engine, &module, &directory, true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 2)?;
    let _old = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 3)?;
    ensure!(counters(&store).preimage_entries == 1);
    crate::runtime::vm::libcalls::crash_at_next_commit_lp_for_test();
    call(&mut store, &instance, "set", 4)?;
    bail!("the child did not stop at its commit point")
}

#[cfg(feature = "transaction-logging-undo")]
fn run_crash_child(directory: &std::path::Path) -> Result<std::process::Output> {
    Ok(std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            CRASH_CHILD,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CRASH_DIRECTORY, directory)
        .env_remove("WASMTIME_TX_CRASH_BEFORE_COMMIT_LP")
        .env_remove("WASMTIME_TX_CRASH_AFTER_COMMIT_LP")
        .output()?)
}

/// Recovery after a crash with active snapshots: the RAM store starts empty,
/// the uncommitted in-place write is rolled back from the undo log, and the
/// recovered Store serves snapshots and commits again.
#[cfg(feature = "transaction-logging-undo")]
#[test]
fn recovery_after_a_crash_with_active_snapshots() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let output = run_crash_child(directory.path())?;
    ensure!(
        output.status.code() == Some(77),
        "the child did not crash at its commit point: {:?}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(home_pair(&store)?, (3, 3), "the uncommitted home write survived");
    assert_eq!(get(&mut store, &instance)?, (3, 3));
    let c = counters(&store);
    assert_eq!(c.store_resets, 1, "{c:?}");
    assert_eq!(
        (c.chains_resident, c.preimage_entries, c.preimage_bytes_held, c.preimage_registered),
        (0, 0, 0, 0),
        "the recovered store must start empty: {c:?}"
    );
    let old = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 5)?;
    assert_eq!(read_in(&mut store, &instance, old)?, (3, 3));
    assert_eq!(get(&mut store, &instance)?, (5, 5));
    finish(&mut store, old)?;
    Ok(())
}

/// Coverage of one in-place model schedule.
#[derive(Debug, Default)]
struct InPlaceModelCoverage {
    conflicts: usize,
    read_only: usize,
    own_writes: usize,
    committed: usize,
}

/// The model harness's homes as the region's mapped source: a home record is
/// keyed by its `data_record_offset` (the object index), so the store reads
/// homes (`HomeIo::read_home`) the way it does over a mapped region.
#[derive(Debug)]
struct ModelHomes(Arc<std::sync::Mutex<alloc::collections::BTreeMap<ObjectId, Vec<u8>>>>);

impl crate::runtime::vm::block_region::MappedRegionSource for ModelHomes {
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let index = offset
            .checked_sub(core::mem::size_of::<crate::runtime::vm::block_region::GcDataRecordHeader>())
            .context("model home read before its record")?;
        let homes = self.0.lock().unwrap();
        let bytes = homes
            .get(&ObjectId {
                object_index: u64::try_from(index)?,
            })
            .context("no model home")?;
        f(bytes.get(..len).context("model home read past its record")?)
    }
}

/// One generated `SerializableMvccModel` schedule over in-place homes: each
/// model granule is an object whose home is overwritten in place, reads go
/// through `MvccRuntime::read_object` (the store, else the home), and commits
/// follow the in-place MVCC sequence of the build's scheme. Undo: certify,
/// register pre-images under the prepare guard, write the home, publish the
/// record, publish in the store. Redo: certify, register after-images, publish
/// the record, publish in the store (installing what the pins allow); every
/// snapshot finish requests the installs, which the harness performs as a
/// Store's service point would. Every read and every commit outcome must
/// match the model.
fn run_in_place_model_schedule(
    operations: &[super::mvcc::ModelOperation],
) -> Result<InPlaceModelCoverage> {
    use super::GranuleId;
    use super::mvcc::{ModelCommitOutcome, ModelOperation, SerializableMvccModel};
    use alloc::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;

    let object = |granule: GranuleId| -> Result<ObjectId> {
        match granule {
            GranuleId::TMemory { granule_index, .. } => Ok(ObjectId {
                object_index: 100 + granule_index,
            }),
            other => bail!("unexpected model granule {other:?}"),
        }
    };
    let record = |id: ObjectId, value: i64| -> Result<Vec<u8>> {
        super::encode_object_record_for_test(
            id.object_index,
            1,
            0,
            &ObjectPayload::Struct(vec![ObjectValue::I64(value)]),
        )
    };
    let value_of = |payload: &ObjectPayload| -> Result<i64> {
        match payload {
            ObjectPayload::Struct(values) => match values.as_slice() {
                [ObjectValue::I64(value)] => Ok(*value),
                other => bail!("unexpected model object {other:?}"),
            },
            other => bail!("unexpected model payload {other:?}"),
        }
    };

    let granules = operations
        .iter()
        .filter_map(|operation| match operation {
            ModelOperation::Read { granule, .. } | ModelOperation::Write { granule, .. } => {
                Some(*granule)
            }
            ModelOperation::Begin { .. } | ModelOperation::Commit { .. } => None,
        })
        .collect::<BTreeSet<_>>();
    let baseline = granules
        .iter()
        .enumerate()
        .map(|(index, granule)| (*granule, i64::try_from(index).unwrap() + 10))
        .collect::<BTreeMap<_, _>>();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility();
    let mvcc = visibility.runtime().clone();
    let store = runtime
        .home_versions()
        .context("an in-place build has a home version store")?
        .clone();
    let homes = Arc::new(Mutex::new(BTreeMap::new()));
    for (granule, value) in &baseline {
        let id = object(*granule)?;
        homes.lock().unwrap().insert(id, record(id, *value)?);
    }
    runtime
        .home_io()
        .context("home io")?
        .attach_reader(Arc::new(ModelHomes(homes.clone())));
    // Redo installs, through this "sink"; and the service point every
    // snapshot finish asks for.
    let install = |home: &HomeLoc, bytes: &[u8]| -> Result<()> {
        homes.lock().unwrap().insert(
            ObjectId {
                object_index: home.data_record_offset,
            },
            bytes.to_vec(),
        );
        Ok(())
    };
    let service = || -> Result<()> {
        if store.take_install_service_request() {
            store
                .drain_installs_with(&mut |home, bytes| install(home, bytes), crate::runtime::transaction::home_versions::SweepWait::Every)
                .map_err(|error| format_err!("{error}"))?;
        }
        Ok(())
    };
    let read_home = |id: ObjectId| -> Result<Option<ObjectPayload>> {
        let bytes = homes.lock().unwrap().get(&id).cloned().context("no home")?;
        Ok(Some(decode_record_bytes(&bytes)?))
    };

    struct Real {
        id: TransactionId,
        snapshot: CommitTimestamp,
        registration: super::mvcc::SnapshotRegistration,
        reads: BTreeSet<GranuleId>,
        writes: BTreeMap<GranuleId, i64>,
    }
    let count = operations
        .iter()
        .map(|operation| match operation {
            ModelOperation::Begin { transaction }
            | ModelOperation::Read { transaction, .. }
            | ModelOperation::Write { transaction, .. }
            | ModelOperation::Commit { transaction } => *transaction,
        })
        .max()
        .context("empty schedule")?
        + 1;
    let mut model = SerializableMvccModel::with_values(baseline.clone());
    let mut model_transactions = (0..count).map(|_| None).collect::<Vec<_>>();
    let mut real_transactions: Vec<Option<Real>> = (0..count).map(|_| None).collect();
    let mut coverage = InPlaceModelCoverage::default();

    for operation in operations {
        match *operation {
            ModelOperation::Begin { transaction } => {
                let model_transaction = model.begin();
                let registration = visibility.begin_snapshot()?;
                let snapshot = registration.timestamp();
                ensure!(model_transaction.snapshot() == snapshot);
                model_transactions[transaction] = Some(model_transaction);
                real_transactions[transaction] = Some(Real {
                    id: runtime.allocate_transaction_id_for_test()?,
                    snapshot,
                    registration,
                    reads: BTreeSet::new(),
                    writes: BTreeMap::new(),
                });
            }
            ModelOperation::Read {
                transaction,
                granule,
            } => {
                let expected = model.read(
                    model_transactions[transaction].as_mut().context("model")?,
                    granule,
                );
                let real = real_transactions[transaction].as_mut().context("real")?;
                real.reads.insert(granule);
                let value = match real.writes.get(&granule) {
                    Some(value) => {
                        coverage.own_writes += 1;
                        *value
                    }
                    None => {
                        let id = object(granule)?;
                        let payload = mvcc
                            .read_object(real.snapshot, id, || read_home(id))?
                            .context("a model object is not visible")?;
                        value_of(&payload)?
                    }
                };
                ensure!(
                    value == expected,
                    "read of {granule:?} by {transaction}: model {expected}, in-place {value}"
                );
            }
            ModelOperation::Write {
                transaction,
                granule,
                value,
            } => {
                model.write(
                    model_transactions[transaction].as_mut().context("model")?,
                    granule,
                    value,
                );
                real_transactions[transaction]
                    .as_mut()
                    .context("real")?
                    .writes
                    .insert(granule, value);
            }
            ModelOperation::Commit { transaction } => {
                let expected =
                    model.commit(model_transactions[transaction].take().context("model")?);
                let real = real_transactions[transaction].take().context("real")?;
                let outcome = if real.writes.is_empty() {
                    visibility.finish_snapshot(real.registration)?;
                    service()?;
                    coverage.read_only += 1;
                    ModelCommitOutcome::Committed(None)
                } else {
                    let to_objects = |granules: &mut dyn Iterator<Item = GranuleId>| {
                        granules
                            .map(|granule| object(granule).map(|object_id| GranuleId::Object { object_id }))
                            .collect::<Result<BTreeSet<_>>>()
                    };
                    let reads = to_objects(&mut real.reads.iter().copied())?;
                    let writes = to_objects(&mut real.writes.keys().copied())?;
                    match runtime.acquire_mvcc_certification(
                        real.id,
                        &reads,
                        &writes,
                        real.snapshot,
                        &mvcc,
                    ) {
                        Ok(permit) => {
                            let (commit, mut pending) = mvcc.begin_pending_commit()?;
                            let mut registrations = Vec::new();
                            for (granule, value) in &real.writes {
                                let id = object(*granule)?;
                                // Undo registers the record the home holds,
                                // Redo the record it will hold.
                                let image = if REDO {
                                    record(id, *value)?
                                } else {
                                    homes.lock().unwrap().get(&id).cloned().context("home")?
                                };
                                registrations.push(super::mvcc::InPlaceRegistration {
                                    id,
                                    home: HomeLoc {
                                        data_record_offset: id.object_index,
                                        record_len: u32::try_from(image.len())?,
                                        ..HomeLoc::default()
                                    },
                                    image: Arc::<[u8]>::from(image.as_slice()),
                                    out_of_place: false,
                                });
                            }
                            let group = REDO.then(|| {
                                super::home_versions::InstallGroup::new(
                                    u32::try_from(registrations.len()).unwrap(),
                                )
                            });
                            let mut prepare = mvcc.begin_prepare(commit.clone())?;
                            prepare.register_in_place_homes(&store, &registrations, group.as_ref())?;
                            drop(prepare);
                            if !REDO {
                                // The in-place home writes, before the commit point.
                                for (granule, value) in &real.writes {
                                    let id = object(*granule)?;
                                    homes.lock().unwrap().insert(id, record(id, *value)?);
                                }
                            }
                            let timestamp = pending.publish()?;
                            for registration in &registrations {
                                if REDO {
                                    store
                                        .publish_object_with(registration.id, &mut |home, bytes| {
                                            install(home, bytes)
                                        })
                                        .map_err(|error| format_err!("{error}"))?;
                                } else {
                                    store
                                        .publish_object(registration.id)
                                        .map_err(|error| format_err!("{error}"))?;
                                }
                            }
                            drop(permit);
                            visibility.finish_snapshot(real.registration)?;
                            service()?;
                            coverage.committed += 1;
                            ModelCommitOutcome::Committed(Some(timestamp))
                        }
                        Err(error)
                            if error
                                .to_string()
                                .contains("transaction MVCC certification conflict") =>
                        {
                            visibility.finish_snapshot(real.registration)?;
                            service()?;
                            coverage.conflicts += 1;
                            ModelCommitOutcome::Conflict
                        }
                        Err(error) => return Err(error),
                    }
                };
                ensure!(
                    outcome == expected,
                    "commit of {transaction}: model {expected:?}, in-place {outcome:?}"
                );
            }
        }
    }
    let visible = visibility.visible_timestamp()?;
    ensure!(visible == model.visible_timestamp());
    // Every snapshot ended; Redo's last service point installed the rest.
    service()?;
    for granule in &granules {
        let id = object(*granule)?;
        let payload = mvcc
            .read_object(visible, id, || read_home(id))?
            .context("final read")?;
        ensure!(value_of(&payload)? == model.visible_value(*granule));
        ensure!(
            value_of(&read_home(id)?.context("home")?)? == model.visible_value(*granule),
            "the home does not hold the newest committed version"
        );
    }
    let c = store.snapshot();
    ensure!(
        c.preimage_entries == 0 && c.preimage_bytes_held == 0,
        "pre-images outlived every snapshot: {c:?}"
    );
    Ok(coverage)
}

#[test]
fn serializable_model_schedules_match_in_place_homes() -> Result<()> {
    use super::mvcc::generate_model_schedules;
    let mut total = InPlaceModelCoverage::default();
    for seed in [0x5eed_cafe_d00d_f00d_u64, 0xc001_d00d_1234_5678] {
        for (case, operations) in generate_model_schedules(seed, 24).into_iter().enumerate() {
            let coverage = run_in_place_model_schedule(&operations).with_context(|| {
                format!("seed={seed:#x} case={case} operations={operations:#?}")
            })?;
            total.conflicts += coverage.conflicts;
            total.read_only += coverage.read_only;
            total.own_writes += coverage.own_writes;
            total.committed += coverage.committed;
        }
    }
    assert!(
        total.conflicts > 0 && total.read_only > 0 && total.own_writes > 0 && total.committed > 0,
        "the schedules missed required coverage: {total:?}"
    );
    Ok(())
}

/// Undo + MVCC with a concurrent collector: in-place commits between marking
/// slices keep their pre-images for the E pin and for MVCC snapshots in one
/// `PinSet`. Since step 7 a marking slice runs beside an open snapshot (a
/// trace admission) and moves no pin; the cycle completes once the snapshot
/// ends. (Before step 7 the slice was refused with "MVCC snapshots are
/// active".)
#[test]
fn concurrent_collectors_run_alongside_in_place_mvcc_commits() -> Result<()> {
    use super::TransactionPersistentCollector;
    use super::in_place_gc_tests::{create_race, finish_and_inspect, open_marking, stepping};
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    for collector in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if !collector.is_available() {
            // ParallelSnapshot needs `transaction-gc-parallel`.
            continue;
        }
        let mut race = create_race(collector)?;
        open_marking(&mut race.store)?;
        let runtime = runtime(&race.store);
        let e = runtime.gc_e_pin_stamp().context("the cycle pins E")?;
        assert_eq!(e, visible(&race.store)?, "{collector:?}: E is the MVCC visible stamp");

        call(&mut race.store, &race.instance, "set_a", 40)?;
        assert_eq!(call_i(&mut race.store, &race.instance, "a")?, 40);
        let held = counters(&race.store);
        assert!(held.preimage_entries >= 1, "{collector:?}: E keeps a's pre-image: {held:?}");

        // An MVCC snapshot transaction reads its version while the cycle is
        // open and the home moves on.
        let snapshot = begin_suspended(&mut race.store)?;
        call(&mut race.store, &race.instance, "set_a", 41)?;
        let instance = race.instance;
        assert_eq!(
            within(&mut race.store, snapshot, |store| call_i(store, &instance, "a"))?,
            40
        );
        finish(&mut race.store, snapshot)?;

        // A live snapshot registration no longer closes the MVCC GC barrier
        // for marking: the slice is admitted and leaves the E pin alone.
        let visibility = runtime.visibility();
        let registration = visibility.begin_snapshot()?;
        race.store.transaction_persistent_gc(stepping())?;
        if race.store.transaction_state().durable_gc_phase() == "mark" {
            assert_eq!(runtime.gc_e_pin_stamp(), Some(e), "{collector:?}: the slice moved the pin");
        }
        assert!(visibility.gc_snapshot_counters()?.trace_admissions_with_snapshots >= 1);
        visibility.finish_snapshot(registration)?;

        let outcome = finish_and_inspect(&mut race, stepping())?;
        ensure!(outcome.error.is_none(), "{collector:?}: {:?}", outcome.error);
        ensure!(
            outcome.completed && outcome.b_exists,
            "{collector:?}: the cycle did not complete or lost b (reachable from a)"
        );
        assert_eq!(runtime.gc_e_pin_stamp(), None, "{collector:?}: a GC pin leaked");
        let done = counters(&race.store);
        assert_eq!(done.preimage_entries, 0, "{collector:?}: {done:?}");
        assert_eq!(done.preimage_bytes_held, 0, "{collector:?}: {done:?}");
        if REDO {
            // The E version of `a` was the installed home (its post-E images
            // were held back by the E pin), so the marker read the home
            // through the store.
            assert!(done.gc_e_home_reads > 0, "{collector:?}: {done:?}");
        } else {
            assert!(done.gc_e_overlay_hits > 0, "{collector:?}: {done:?}");
        }
        assert_eq!(call_i(&mut race.store, &race.instance, "a")?, 41);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Two-source findings of `tests/transaction_gc_tla/inplace_version_store/
// InPlaceMvcc.tla` (README "Two sources (Undo + MVCC)"). Each test replays
// the model's minimal trace on the real commit path.

/// `set_and_promote` updates the root while it promotes a volatile object in
/// place, which publishes every object of the transaction out of place.
const OOP_PROGRAM: &str = r#"(module
  (type $N (tstruct (field $v (mut i32)) (field $next (mut (tref null $N)))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $promoted (mut (tref null $N)) (tref.null $N))
  (tglobal $volatile (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (param i32)
    (tglobal.set $root (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "make_volatile") (param i32)
    (tglobal.set $volatile (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "set") (param i32)
    (tstruct.set $N $v (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "set_and_promote") (param i32)
    (tstruct.set $N $v (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tglobal.set $promoted (tglobal.get $volatile)))
  (tfunc (export "get") (result i32)
    (tstruct.get $N $v (tref.cast_read (tglobal.get $root)))))"#;

pub(super) fn oop_module() -> Result<(Engine, Module)> {
    let mut config = crate::Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, OOP_PROGRAM)?;
    Ok((engine, module))
}

/// The root of `OOP_PROGRAM` (the first persistent root is `$root` once
/// `$promoted` is still null).
pub(super) fn oop_root(store: &Store<()>) -> Result<ObjectId> {
    root_id(store)
}

pub(super) fn root_offset(store: &Store<()>, id: ObjectId) -> Result<u64> {
    store
        .transaction_object_table()
        .mapped_record_offset_for_test(id)?
        .context("the root has no mapped record")
}

/// An aborted in-place prepare leaves a store chain `[(c, InHome)]`; then the
/// root is published out of place at stamp `t`. Returns the root and `t`.
/// Under D1 (offsets) no out-of-place version exists: the promotion commit
/// writes the root in place at `t`, over the same store chain, and the
/// tests that use this fixture check that their property holds for that
/// in-place commit.
fn abort_in_place_then_publish_out_of_place(
    store: &mut Store<()>,
    instance: &Instance,
) -> Result<(ObjectId, CommitTimestamp)> {
    call(store, instance, "seed", 1)?;
    let id = oop_root(store)?;
    let runtime = runtime(store);
    runtime
        .visibility()
        .runtime()
        .fail_commit_once_for_test(LAST_IN_PLACE_FAULT)?;
    assert!(call(store, instance, "set", 2).is_err());
    let home_store = runtime.home_versions().unwrap().clone();
    assert_eq!(home_store.chain_len(id), 1, "the aborted prepare leaves the chain");
    call(store, instance, "make_volatile", 9)?;
    let before = root_offset(store, id)?;
    call(store, instance, "set_and_promote", 3)?;
    assert_promotion_placement(before, root_offset(store, id)?, "the root");
    Ok((id, visible(store)?))
}

/// The full MVCC rebase a full GC admission performs
/// (`gc_admission_mvcc.rs`): under the GC barrier, validate, clear the
/// domains, move the baseline, then drain the home version store. Without
/// the collection itself, whose in-place compaction needs an empty store.
pub(super) fn full_rebase(store: &mut Store<()>) -> Result<()> {
    let visibility = runtime(store).visibility();
    let permit = visibility.begin_gc_barrier_for_test()?;
    let rebase = visibility.runtime().prepare_full_rebase(&permit)?;
    let validated = rebase.validate_current_objects(store.transaction_object_table_mut())?;
    visibility.runtime().complete_full_rebase(&permit, validated)?;
    visibility.runtime().drain_in_place()?;
    drop(permit);
    Ok(())
}

pub(super) fn call_get(store: &mut Store<()>, instance: &Instance) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, "get")?
        .call(&mut *store, ())
}

/// Finding 1 (`mvcc_code_rebase_stale_read`): after an out-of-place commit of
/// a store-chained object and a full rebase, a new snapshot reads the newest
/// version, not the store's older entry.
#[test]
fn a_full_rebase_after_an_out_of_place_commit_keeps_the_newest_version() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = oop_module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    let (id, _) = abort_in_place_then_publish_out_of_place(&mut store, &instance)?;
    assert_eq!(call_get(&mut store, &instance)?, 3);
    // Full rebase: the MVCC domains are cleared, the baseline moves.
    full_rebase(&mut store)?;
    let snapshot = begin_suspended(&mut store)?;
    let read = within(&mut store, snapshot, |store| call_get(store, &instance))?;
    finish(&mut store, snapshot)?;
    assert_eq!(read, 3, "a snapshot after the rebase read an older version of {id:?}");
    assert_eq!(call_get(&mut store, &instance)?, 3);
    // A full collection (rebase, then in-place compaction, which needs an
    // empty store) completes.
    let report = store.transaction_persistent_gc(Default::default())?;
    assert!(report.complete);
    assert_eq!(call_get(&mut store, &instance)?, 3);
    Ok(())
}

/// Finding 3 (`mvcc_code_gc_marker_stale`): the GC marker's E read through
/// the store alone, after an out-of-place commit of a store-chained object,
/// returns the E version (the newest), not an older store entry.
#[test]
fn the_gc_marker_reads_the_e_version_after_an_out_of_place_commit() -> Result<()> {
    use super::home_versions::BytesRead;
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = oop_module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    let (id, e) = abort_in_place_then_publish_out_of_place(&mut store, &instance)?;
    store.transaction_state().attach_home_store_source();
    let runtime = runtime(&store);
    let home_store = runtime.home_versions().unwrap().clone();
    runtime.home_gc_pins().unwrap().pin(1, e);
    let first = |bytes: &[u8]| -> Result<i32> {
        let ObjectPayload::Struct(values) = decode_record_bytes(bytes)? else {
            bail!("a struct");
        };
        match values.first() {
            Some(ObjectValue::I32(v)) => Ok(*v),
            other => bail!("unexpected first field {other:?}"),
        }
    };
    let value = match home_store.read_bytes(id, e).map_err(|e| format_err!("{e}"))? {
        BytesRead::Overlay(bytes) => first(&bytes)?,
        BytesRead::Home(bytes) => first(&bytes)?,
        BytesRead::NoChain => {
            // No chain: the marker reads the current record.
            call_get(&mut store, &instance)?
        }
        BytesRead::NotVisible => bail!("the object is not visible at E"),
    };
    assert!(runtime.home_gc_pins().unwrap().release(1));
    assert_eq!(value, 3, "the marker's E read returned an older version");
    Ok(())
}

/// Finding 2 (`mvcc_code_domain_baseline_stale_read`): a store chain with an
/// entry stamped below the rebase baseline survives the rebase (a GC E pin
/// keeps it); an in-place commit after a snapshot at the baseline, then an
/// out-of-place commit, must not let the new domains chain's baseline entry
/// (stamped with the coordinator baseline) serve the newer in-place version
/// to that snapshot.
#[test]
fn a_new_domains_baseline_does_not_hide_an_older_in_place_version() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = oop_module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 2)?;
    let id = oop_root(&store)?;
    let runtime = runtime(&store);
    let home_store = runtime.home_versions().unwrap().clone();
    // A GC E pin at version 2 keeps its pre-image across the rebase.
    let e = visible(&store)?;
    runtime.home_gc_pins().unwrap().pin(7, e);
    call(&mut store, &instance, "set", 3)?;
    call(&mut store, &instance, "make_volatile", 9)?;
    assert!(home_store.chain_len(id) >= 2);
    full_rebase(&mut store)?;
    assert!(home_store.chain_len(id) >= 2, "the pinned chain survives the rebase");
    let baseline = visible(&store)?;

    // A snapshot at the new baseline sees version 3.
    let snapshot = begin_suspended(&mut store)?;
    assert_eq!(snapshot_of(&mut store, snapshot)?, baseline);
    assert_eq!(within(&mut store, snapshot, |s| call_get(s, &instance))?, 3);
    call(&mut store, &instance, "set", 5)?;
    let before = root_offset(&store, id)?;
    call(&mut store, &instance, "set_and_promote", 6)?;
    // Under D1 (offsets) no domains chain is created for the root: the
    // snapshot's version is the store's pre-image of the in-place commits.
    assert_promotion_placement(before, root_offset(&store, id)?, "the root");
    let read = within(&mut store, snapshot, |s| call_get(s, &instance))?;
    finish(&mut store, snapshot)?;
    assert!(runtime.home_gc_pins().unwrap().release(7));
    assert_eq!(read, 3, "the snapshot at the baseline read a later in-place version");
    assert_eq!(call_get(&mut store, &instance)?, 6);
    Ok(())
}

/// Finding from the Redo + MVCC model (`redo_mvcc_code_marker_not_visible`),
/// which applies to Undo + MVCC: E is pinned; the object is then published
/// out of place (no store chain yet, so the domains hold it), and an in-place
/// write starts a store chain stamped with that publication. The marker's E
/// read finds no store entry at E, although the E record (the object's record
/// before the publication) holds the E version: it must read that record, not
/// fail the cycle.
#[test]
fn the_marker_reads_the_e_record_when_the_store_chain_starts_after_e() -> Result<()> {
    use super::TransactionPersistentCollector;
    use super::in_place_gc_tests::{e_trace, open_marking, profile, stepping};
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let collector = TransactionPersistentCollector::RetainedGraph;
    let (engine, module) = oop_module()?;
    let directory = tempfile::tempdir()?;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(
            directory.path(),
            crate::TransactionStorageMode::Create { log_blocks: 256 },
            collector,
        ),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "make_volatile", 9)?;
    let id = oop_root(&store)?;
    open_marking(&mut store)?;
    let runtime = runtime(&store);
    let home_store = runtime.home_versions().unwrap().clone();
    let e = runtime.gc_e_pin_stamp().context("the cycle pins E")?;
    let trace = e_trace(&store).context("the cycle's view reads E through the store")?;
    ensure!(
        !trace.touched.lock().unwrap().contains(&id.object_index),
        "the marker read the root before the schedule"
    );
    assert_eq!(home_store.chain_len(id), 0);
    let before = root_offset(&store, id)?;
    call(&mut store, &instance, "set_and_promote", 3)?;
    assert_promotion_placement(before, root_offset(&store, id)?, "the root");
    call(&mut store, &instance, "set", 4)?;
    assert!(home_store.chain_len(id) >= 2, "the in-place write started a chain");
    let at_e = home_store.read_bytes(id, e).map_err(|e| format_err!("{e}"))?;
    if promotion_commits_stay_in_place() {
        // D1: the promotion commit wrote the root in place, so the chain
        // starts with the pre-image of the root's version at E; a chain
        // that starts after E cannot exist for an object live at E (its
        // home was born at or before E, and every version since is in the
        // store). The marker's E read is that pre-image (Undo) or the
        // installed base the E pin holds (Redo).
        use super::home_versions::BytesRead;
        let value = |bytes: &[u8]| -> Result<Option<ObjectValue>> {
            let ObjectPayload::Struct(values) = decode_record_bytes(bytes)? else {
                bail!("a struct");
            };
            Ok(values.first().cloned())
        };
        let first = match &at_e {
            BytesRead::Overlay(bytes) => value(bytes)?,
            BytesRead::Home(bytes) => value(bytes)?,
            other => bail!("D1: the store does not answer E: {other:?}"),
        };
        assert_eq!(first, Some(ObjectValue::I32(1)), "the store's E version is not the seed");
    } else {
        assert!(
            matches!(at_e, super::home_versions::BytesRead::NotVisible),
            "the schedule needs a store chain that starts after E"
        );
    }
    let mut completed = false;
    for _ in 0..100_000 {
        let report = store.transaction_persistent_gc(stepping())?;
        if report.complete {
            completed = true;
            break;
        }
    }
    ensure!(completed, "the cycle did not complete");
    assert!(
        trace.touched.lock().unwrap().contains(&id.object_index),
        "the marker never read the root"
    );
    assert_eq!(runtime.gc_e_pin_stamp(), None);
    assert_eq!(call_get(&mut store, &instance)?, 4);
    Ok(())
}

// ---------------------------------------------------------------------------
// No full MVCC rebase while a GC E pin is held (`InPlaceMvccGuard.tla`, README
// "Relocation and the marker fallback guard"; design doc "Step 7 rules").

/// The lost-object race of `in_place_gc_tests`, plus a volatile object to
/// promote (which publishes `a` out of place) and a commit that only moves
/// the clock.
const GUARD_PROGRAM: &str = r#"(module
  (type $N (tstruct (field $v (mut i32)) (field $next (mut (tref null $N)))))
  (pglobal $c (mut (tref null $N)) (tref.null $N))
  (pglobal $a (mut (tref null $N)) (tref.null $N))
  (pglobal $promoted (mut (tref null $N)) (tref.null $N))
  (tglobal $volatile (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed")
    (local $b (tref null $N))
    (local.set $b (tstruct.new $N (i32.const 7) (tref.null $N)))
    (tglobal.set $c (tstruct.new $N (i32.const 1) (tref.null $N)))
    (tglobal.set $a (tstruct.new $N (i32.const 2) (local.get $b))))
  (tfunc (export "make_volatile")
    (tglobal.set $volatile (tstruct.new $N (i32.const 9) (tref.null $N))))
  (tfunc (export "link_c")
    (tstruct.set $N $next (tref.cast_write (tglobal.get $c))
      (tstruct.get $N $next (tref.cast_read (tglobal.get $a)))))
  (tfunc (export "cut_a")
    (tstruct.set $N $next (tref.cast_write (tglobal.get $a)) (tref.null $N)))
  (tfunc (export "touch_a_and_promote")
    (tstruct.set $N $v (tref.cast_write (tglobal.get $a)) (i32.const 3))
    (tglobal.set $promoted (tglobal.get $volatile)))
  (tfunc (export "b") (result i32)
    (tstruct.get $N $v (tref.cast_read
      (tstruct.get $N $next (tref.cast_read (tglobal.get $c)))))))"#;

/// The value field of `id`'s current mapped record.
fn first_value(store: &Store<()>, id: ObjectId) -> Result<i32> {
    store.transaction_state().attach_home_store_source();
    let io = runtime(store).home_io().context("home io")?.clone();
    let ObjectPayload::Struct(values) = decode_record_bytes(&io.read_home(&home_loc(store, id)?)?)?
    else {
        bail!("a struct");
    };
    match values.first() {
        Some(ObjectValue::I32(v)) => Ok(*v),
        other => bail!("unexpected first field {other:?}"),
    }
}

struct GuardRace {
    store: Store<()>,
    instance: Instance,
    a: ObjectId,
    b: ObjectId,
    c: ObjectId,
    _directory: tempfile::TempDir,
}

fn guard_race() -> Result<GuardRace> {
    use super::TransactionPersistentCollector;
    use super::in_place_gc_tests::{live_ids, profile};
    let mut config = crate::Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GUARD_PROGRAM)?;
    let directory = tempfile::tempdir()?;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(
            directory.path(),
            crate::TransactionStorageMode::Create { log_blocks: 256 },
            TransactionPersistentCollector::RetainedGraph,
        ),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    let roots = store.transaction_state().persistent_root_ids()?;
    let (mut a, mut c) = (None, None);
    for &id in &roots {
        match first_value(&store, id)? {
            2 => a = Some(id),
            1 => c = Some(id),
            other => bail!("unexpected root value {other}"),
        }
    }
    let (a, c) = (a.context("a")?, c.context("c")?);
    let b = live_ids(&store)?
        .into_iter()
        .find(|id| *id != a.object_index && *id != c.object_index)
        .map(|object_index| ObjectId { object_index })
        .context("b")?;
    Ok(GuardRace {
        store,
        instance,
        a,
        b,
        c,
        _directory: directory,
    })
}

fn call0(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<()> {
    instance
        .get_typed_func::<(), ()>(&mut *store, name)?
        .call(&mut *store, ())
}

/// One full-admission call (the rebase decision of a `Durable` call with
/// `max_slices = None`, or a multi-slice preparation call) that returns
/// before the cycle completes.
fn full_admission(store: &mut Store<()>, exclusive: bool) -> Result<()> {
    let (state, objects) = store.transaction_state_and_object_table_mut();
    state.persistent_gc_admission_for_test(objects, exclusive)
}

/// `guard_code_rebase_while_pinned_reads`: E is pinned and `c` is scanned;
/// `link_c` moves the edge to `b` into `c` in place (its chain starts at or
/// below E); the clock moves; a full admission rebases (baseline above E);
/// `cut_a` commits in place (the chain of `a` starts above E, over E's record
/// of `a`); `a` is published out of place and relocated; the marker's E read
/// of `a` passes the `home_location` guard and reads E's record of `a`, which
/// now holds the cut (null) edge. `b`, reachable through `c` (scanned before
/// the link), must survive the cycle.
#[test]
fn a_full_admission_under_a_gc_e_pin_does_not_lose_a_live_object() -> Result<()> {
    use super::in_place_gc_tests::{e_trace, live_ids, open_marking, stepping};
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let mut race = guard_race()?;
    open_marking(&mut race.store)?;
    let runtime = runtime(&race.store);
    let e = runtime.gc_e_pin_stamp().context("the cycle pins E")?;
    let trace = e_trace(&race.store).context("the cycle's view reads E through the store")?;
    for _ in 0..100_000 {
        if trace.scanned.lock().unwrap().contains(&race.c.object_index) {
            break;
        }
        ensure!(
            !trace.touched.lock().unwrap().contains(&race.a.object_index),
            "the marker reached a before finishing c"
        );
        let report = race.store.transaction_persistent_gc(stepping())?;
        ensure!(!report.complete && report.transactions_allowed);
    }
    ensure!(trace.scanned.lock().unwrap().contains(&race.c.object_index));
    ensure!(!trace.touched.lock().unwrap().contains(&race.a.object_index));

    let instance = race.instance;
    call0(&mut race.store, &instance, "link_c")?;
    call0(&mut race.store, &instance, "make_volatile")?;
    assert!(visible(&race.store)? > e, "the clock moved past E");
    full_admission(&mut race.store, false)?;
    call0(&mut race.store, &instance, "cut_a")?;
    let before = root_offset(&race.store, race.a)?;
    call0(&mut race.store, &instance, "touch_a_and_promote")?;
    // Under D1 (offsets) `a` stays in its home: the marker's E read of `a`
    // is the store's pre-image (the edge to `b` before the cut).
    assert_promotion_placement(before, root_offset(&race.store, race.a)?, "a");
    assert_eq!(call_i(&mut race.store, &instance, "b")?, 7);

    let mut completed = false;
    let mut error = None;
    for _ in 0..100_000 {
        match race.store.transaction_persistent_gc(stepping()) {
            Ok(report) if report.complete => {
                completed = true;
                break;
            }
            Ok(_) => {}
            Err(failure) => {
                error = Some(format!("{failure:#}"));
                break;
            }
        }
    }
    let b_value = call_i(&mut race.store, &instance, "b").ok();
    let b_exists = live_ids(&race.store)?.contains(&race.b.object_index);
    ensure!(
        error.is_none() && completed && b_value == Some(7) && b_exists,
        "a live object was lost or the cycle failed: completed={completed} b={b_value:?} \
         exists={b_exists} error={error:?}"
    );
    Ok(())
}

/// The step-7 rule at the MVCC admission: a full (`Durable` or `Exclusive`)
/// admission while a GC E pin is held keeps the MVCC history and baseline;
/// once the pin is gone, the next full admission rebases.
#[test]
fn a_full_admission_skips_the_rebase_while_a_gc_e_pin_is_held() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    for exclusive in [false, true] {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        let runtime = runtime(&store);
        let mvcc = runtime.visibility().runtime().clone();
        let e = visible(&store)?;
        runtime.home_gc_pins().unwrap().pin(11, e);
        call(&mut store, &instance, "set", 2)?;
        let before = mvcc.coordinator_metadata_for_test()?;
        let history = mvcc.total_version_count_for_test()?;
        assert!(before.visible_timestamp > before.baseline_timestamp);
        full_admission(&mut store, exclusive)?;
        assert_eq!(
            mvcc.coordinator_metadata_for_test()?.baseline_timestamp,
            before.baseline_timestamp,
            "exclusive={exclusive}: rebased while a GC E pin was held"
        );
        assert_eq!(mvcc.total_version_count_for_test()?, history);
        assert!(runtime.home_gc_pins().unwrap().release(11));
        full_admission(&mut store, exclusive)?;
        let after = mvcc.coordinator_metadata_for_test()?;
        assert_eq!(after.baseline_timestamp, after.visible_timestamp, "exclusive={exclusive}");
        assert_eq!(get(&mut store, &instance)?, (2, 2));
    }
    Ok(())
}
