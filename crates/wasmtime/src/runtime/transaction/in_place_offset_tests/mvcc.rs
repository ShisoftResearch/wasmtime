//! MVCC over offset homes (`docs/shisoft/2026-11-20-inplace-offset-design.md`,
//! phase 3), Undo and Redo.
//!
//! An offset object's versions are its one home record (whose aux metadata
//! holds its birth stamp) and the home version store's chain, keyed by the
//! home. The RAM domains hold no version of a persistent payload. A snapshot
//! read of a word checks the home's birth first, then asks the store for its
//! version at the snapshot, else reads the home
//! (`direct_chain_read::read_in_place_home`). The tests here are what that
//! layout adds to the shared `in_place_mvcc_tests` (which run on offsets
//! too): reads through several aliases of one home, promotion commits under
//! a snapshot, a snapshot older than a promoted object holding its word, and
//! reclamation beside a snapshot at or after E (the derived
//! `SNAPSHOT_HISTORY_IN_RECORDS` is false: superseded records hold no history
//! here).

use super::assert_singleton_home;
use crate::prelude::*;
use crate::runtime::transaction::in_place_gc_tests::{live_ids, open_marking, profile, stepping};
use crate::runtime::transaction::in_place_home_tests::{call, get, link_module, open};
use crate::runtime::transaction::in_place_mvcc_tests::{
    begin_suspended, finish, pair_of, read_in, root_id, runtime, within,
};
use crate::runtime::transaction::object_heap::decode_record_bytes;
use crate::runtime::transaction::visibility::{CommitTimestamp, SelectedVisibility, Visibility};
use crate::runtime::transaction::{
    ObjectId, ObjectPayload, ObjectValue, TransactionId, TransactionPersistentCollector,
    clear_current_thread_transaction_on_drop_for_test,
};
use crate::{Config, Engine, Instance, Module, Store, TransactionStorageMode};
use std::collections::BTreeMap;
use std::path::Path;

#[cfg(feature = "transaction-logging-redo")]
mod redo;

/// One child referenced from two roots.
const ALIAS_PROGRAM: &str = r#"(module
  (rec (type $N (tstruct (field (mut i32)) (field (mut (tref null $N))))))
  (pglobal $a (mut (tref null $N)) (tref.null $N))
  (pglobal $b (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (param i32)
    (local $c (tref null $N))
    (local.set $c (tstruct.new $N (local.get 0) (tref.null $N)))
    (tglobal.set $a (tstruct.new $N (i32.const 10) (local.get $c)))
    (tglobal.set $b (tstruct.new $N (i32.const 20) (local.get $c))))
  (tfunc (export "set_child") (param i32)
    (tstruct.set $N 0
      (tref.cast_write (tstruct.get $N 1 (tref.cast_read (tglobal.get $a))))
      (local.get 0)))
  (tfunc (export "via_a") (result i32)
    (tstruct.get $N 0 (tref.cast_read (tstruct.get $N 1 (tref.cast_read (tglobal.get $a))))))
  (tfunc (export "via_b") (result i32)
    (tstruct.get $N 0 (tref.cast_read (tstruct.get $N 1 (tref.cast_read (tglobal.get $b)))))))"#;

fn alias_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, ALIAS_PROGRAM)?;
    Ok((engine, module))
}

/// A snapshot read of `id` the way a guest read in the suspended
/// transaction `txn` takes it on offsets: the direct read of the object's
/// word (birth stamp of its home first, then the home version store,
/// `direct_chain_read::read_selected_direct_request`). `None` is "not
/// visible at the snapshot". (`in_place_mvcc_tests::mvcc_read` is the
/// object table's path, whose RAM history holds the object from its
/// creation; on offsets that history never holds a persistent payload.)
fn direct_snapshot_read(
    store: &mut Store<()>,
    txn: TransactionId,
    id: ObjectId,
) -> Result<Option<(i32, i32)>> {
    direct_snapshot_payload(store, txn, id)?
        .map(|payload| pair_of(&payload))
        .transpose()
}

/// [`direct_snapshot_read`], the whole payload.
fn direct_snapshot_payload(
    store: &mut Store<()>,
    txn: TransactionId,
    id: ObjectId,
) -> Result<Option<ObjectPayload>> {
    within(store, txn, |store| {
        let (state, objects) = store.transaction_state_and_object_table_mut();
        let raw = state
            .direct_persistent_reference_for_object(objects, id)?
            .context("the object has a direct word")?;
        state.acquire_object_read(objects, id)?;
        match state.read_payload_from_direct_reference(objects, raw.into()) {
            Ok(payload) => Ok(Some(payload)),
            Err(error) if format!("{error:#}").contains("not visible at transaction snapshot") => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    })
}

/// The first field of `id` as the suspended transaction `txn` reads it
/// through its word; `None` when it is not visible at the snapshot.
fn first_field_at(store: &mut Store<()>, txn: TransactionId, id: ObjectId) -> Result<Option<i32>> {
    Ok(match direct_snapshot_payload(store, txn, id)? {
        None => None,
        Some(ObjectPayload::Struct(values)) => match values.first() {
            Some(ObjectValue::I32(value)) => Some(*value),
            other => bail!("unexpected first field {other:?}"),
        },
        Some(other) => bail!("a struct, not {other:?}"),
    })
}

fn value(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, name)?
        .call(&mut *store, ())
}

/// Every persistent object's home record offset.
pub(super) fn homes(store: &Store<()>) -> Result<BTreeMap<ObjectId, u64>> {
    let objects = store.transaction_object_table();
    let mut homes = BTreeMap::new();
    for id in objects.persistent_object_ids()? {
        if let Some(offset) = objects.mapped_record_offset_for_test(id)? {
            homes.insert(id, offset);
        }
    }
    Ok(homes)
}

/// Snapshots of three ages read a child through both of its parents' words
/// after in-place commits of it: each reads its own version through either
/// alias. No home moves, and every record stays a singleton chain (no
/// forward cell is set by any commit).
#[test]
fn every_alias_reads_the_snapshot_version_of_one_home() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = alias_module()?;
    let directory = tempfile::tempdir()?;
    let before;
    let after;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        before = homes(&store)?;
        assert_eq!(before.len(), 3, "two roots and the child");
        let oldest = begin_suspended(&mut store)?;
        call(&mut store, &instance, "set_child", 2)?;
        let middle = begin_suspended(&mut store)?;
        call(&mut store, &instance, "set_child", 3)?;
        call(&mut store, &instance, "set_child", 4)?;
        for (txn, expected) in [(oldest, 1), (middle, 2)] {
            for alias in ["via_a", "via_b"] {
                let read = within(&mut store, txn, |store| value(store, &instance, alias))?;
                assert_eq!(read, expected, "{alias} at the snapshot of version {expected}");
            }
        }
        assert_eq!(value(&mut store, &instance, "via_a")?, 4);
        assert_eq!(value(&mut store, &instance, "via_b")?, 4);
        finish(&mut store, middle)?;
        finish(&mut store, oldest)?;
        after = homes(&store)?;
        assert_eq!(after, before, "an in-place commit moved a home");
        let held = runtime(&store).home_store_counters().context("counters")?;
        assert_eq!(held.preimage_entries, 0, "{held:?}");
    }
    for &home in after.values() {
        assert_singleton_home(&directory.path().join("log"), home)?;
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(value(&mut store, &instance, "via_a")?, 4);
    assert_eq!(value(&mut store, &instance, "via_b")?, 4);
    assert_eq!(homes(&store)?, before, "reopen selected another home");
    Ok(())
}

/// A snapshot older than an object does not see it, before or after an
/// in-place update: the update's pre-image is stamped with the coordinator
/// baseline (the RAM domains hold no newer stamp for a persistent offset
/// payload), so only the home's birth, which the read checks before it asks
/// the store, rules it out (model `bad_store_first_low_predecessor_undo`,
/// `bad_no_birth_check_*`). Snapshots at and after the creation read their
/// versions. (The object-table form of this test is
/// `in_place_mvcc_tests::a_snapshot_older_than_the_object_sees_no_version_after_an_in_place_update`.)
#[test]
fn a_snapshot_older_than_the_object_never_reads_its_pre_image() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = crate::runtime::transaction::in_place_home_tests::module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    let ancient = begin_suspended(&mut store)?;
    call(&mut store, &instance, "seed", 1)?;
    let id = root_id(&store)?;
    let at_creation = begin_suspended(&mut store)?;
    assert_eq!(direct_snapshot_read(&mut store, ancient, id)?, None);
    call(&mut store, &instance, "set", 2)?;
    let chain = runtime(&store).home_versions().context("a store")?.chain_len(id);
    assert_eq!(chain, 2, "pre-image kept for the older snapshots");
    assert_eq!(
        direct_snapshot_read(&mut store, ancient, id)?,
        None,
        "a snapshot older than the object's creation saw the pre-image"
    );
    assert_eq!(direct_snapshot_read(&mut store, at_creation, id)?, Some((1, 1)));
    let now = begin_suspended(&mut store)?;
    assert_eq!(direct_snapshot_read(&mut store, now, id)?, Some((2, 2)));
    for txn in [now, at_creation, ancient] {
        finish(&mut store, txn)?;
    }
    Ok(())
}

/// A commit that promotes a child and links it from the root (in place, D1)
/// under an older snapshot: the snapshot reads the root's pre-image, which
/// names the old child, while newer snapshots and current reads follow the
/// root's home to the promoted record. The older snapshot, given the
/// promoted child's word, does not see it (its home was born after the
/// snapshot), although the store holds no chain for it and its home holds
/// a committed value. A reopen keeps the values and the homes.
#[test]
fn a_promotion_commit_under_a_snapshot_keeps_the_home_and_hides_the_child() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = link_module()?;
    let directory = tempfile::tempdir()?;
    let root_home;
    let promoted;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        let seeded = homes(&store)?;
        let old = begin_suspended(&mut store)?;
        call(&mut store, &instance, "link", 2)?;
        let linked = homes(&store)?;
        let new: Vec<_> = linked.keys().filter(|id| !seeded.contains_key(id)).copied().collect();
        let [child] = new.as_slice() else {
            bail!("the link commit promoted {new:?}");
        };
        promoted = *child;
        for (id, offset) in &seeded {
            if let Some(now) = linked.get(id) {
                assert_eq!(now, offset, "the promotion commit moved {id:?}");
            }
        }
        root_home = super::root_record_offset(&store)?;
        assert_eq!(read_in(&mut store, &instance, old)?, (1, 1), "the old snapshot's root");
        let newer = begin_suspended(&mut store)?;
        call(&mut store, &instance, "set_child", 7)?;
        assert_eq!(read_in(&mut store, &instance, newer)?, (2, 102));
        assert_eq!(get(&mut store, &instance)?, (2, 7));
        assert_eq!(first_field_at(&mut store, old, promoted)?, None, "born after the snapshot");
        assert_eq!(first_field_at(&mut store, newer, promoted)?, Some(102));
        finish(&mut store, newer)?;
        finish(&mut store, old)?;
    }
    let log = directory.path().join("log");
    assert_singleton_home(&log, root_home)?;
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (2, 7));
    assert_eq!(super::root_record_offset(&store)?, root_home);
    let child_home = homes(&store)?.get(&promoted).copied().context("the child's home")?;
    drop((store, instance));
    assert_singleton_home(&log, child_home)?;
    Ok(())
}

pub(super) fn gc_open(directory: &Path, create: bool) -> Result<(Store<()>, Instance)> {
    let (engine, module) = link_module()?;
    let mode = if create {
        TransactionStorageMode::Create { log_blocks: 256 }
    } else {
        TransactionStorageMode::Open
    };
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(directory, mode, TransactionPersistentCollector::RetainedGraph),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    Ok((store, instance))
}

/// The first field of `id`'s version at `ts`, as the home version store
/// answers a snapshot or the GC marker there (`HomeVersionStore::read_bytes`:
/// the store's entry, else the home read under the shard lock; the object
/// must have a chain, which a commit after `ts` starts). A GC call
/// admits no transaction of its own Store, so the snapshots of the GC tests
/// are bare registrations on the region's visibility (readers outside this
/// Store, as in `snapshot_gc`), and what they would read is checked here.
pub(super) fn version_at(store: &Store<()>, id: ObjectId, ts: CommitTimestamp) -> Result<i32> {
    use crate::runtime::transaction::home_versions::BytesRead;
    let first = |bytes: &[u8]| -> Result<i32> {
        match decode_record_bytes(bytes)? {
            ObjectPayload::Struct(values) => match values.first() {
                Some(ObjectValue::I32(value)) => Ok(*value),
                other => bail!("unexpected first field {other:?}"),
            },
            other => bail!("a struct, not {other:?}"),
        }
    };
    store.transaction_state().attach_home_store_source();
    let homes = runtime(store).home_versions().context("a home version store")?.clone();
    match homes.read_bytes(id, ts).map_err(|error| format_err!("{error}"))? {
        BytesRead::Overlay(bytes) => first(&bytes),
        BytesRead::Home(bytes) => first(&bytes),
        BytesRead::NoChain => bail!("{id:?} has no store chain"),
        BytesRead::NotVisible => bail!("{id:?} is not visible at {ts}"),
    }
}

/// Step 7 over offset homes: reclamation runs beside a snapshot at or after
/// E (the version store, not superseded records, holds the history a
/// snapshot reads). The child unlinked before E is collected while the
/// snapshot is open, no reclaiming step waits for it, and the store keeps the
/// snapshot's version across a later commit; the homes stay and a reopen
/// agrees. (The snapshot begins after the cycle's commit: under Redo a commit
/// after it waits for it to install, and so does the control seal,
/// `mvcc::redo`.)
#[test]
fn reclamation_runs_beside_a_snapshot_at_or_after_e() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = gc_open(directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        let root = root_id(&store)?;
        let seeded = homes(&store)?;
        call(&mut store, &instance, "link", 2)?;
        let dead: Vec<_> = seeded.keys().filter(|id| **id != root).copied().collect();
        let [dead] = dead.as_slice() else {
            bail!("the seed has one child: {dead:?}");
        };
        let linked = homes(&store)?;
        let child: Vec<_> = linked.keys().filter(|id| !seeded.contains_key(id)).copied().collect();
        let [child] = child.as_slice() else {
            bail!("the link promoted one child: {child:?}");
        };
        let root_home = super::root_record_offset(&store)?;
        open_marking(&mut store)?;
        let e = runtime(&store).gc_e_pin_stamp().context("the cycle pins E")?;
        call(&mut store, &instance, "set_child", 7)?;
        let visibility = runtime(&store).visibility();
        let deferred = visibility.gc_snapshot_counters()?.steps_deferred;
        let snapshot = visibility.begin_snapshot()?;
        let ts = SelectedVisibility::snapshot_timestamp(&snapshot);
        assert!(ts >= e, "the snapshot is at or after E");
        let mut completed = false;
        for _ in 0..100_000 {
            if store.transaction_persistent_gc(stepping())?.complete {
                completed = true;
                break;
            }
        }
        ensure!(completed, "the cycle did not complete beside the snapshot");
        assert_eq!(
            visibility.gc_snapshot_counters()?.steps_deferred,
            deferred,
            "a reclaiming step waited for a snapshot at or after E"
        );
        assert!(
            !live_ids(&store)?.contains(&dead.object_index),
            "the child unlinked before E survived"
        );
        call(&mut store, &instance, "set_child", 9)?;
        assert_eq!(version_at(&store, *child, ts)?, 7, "the snapshot's version");
        assert_eq!(get(&mut store, &instance)?, (2, 9));
        visibility.finish_snapshot(snapshot)?;
        assert_eq!(get(&mut store, &instance)?, (2, 9));
        assert_eq!(super::root_record_offset(&store)?, root_home);
        assert_eq!(homes(&store)?.get(child), linked.get(child), "the child's home moved");
    }
    let (mut store, instance) = gc_open(directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (2, 9));
    Ok(())
}
