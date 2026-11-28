//! Reads of objects whose newest version came from a graph commit: a birth
//! (a new object linked from a persistent one) or a promotion (a volatile
//! object linked from a persistent one, written in the same commit). Every
//! build: object table and offsets, every logging scheme, single-version and
//! MVCC (2026-11-28, follow-up of matrix finding F3,
//! `docs/shisoft/2026-11-28-zero-offset-gate.md` section 8).
//!
//! Why these need their own tests: under Undo/Redo an update of an existing
//! object goes in place, and its versions live in the home version store,
//! but a graph commit writes the new object's first persistent version as a
//! record of its own (on offsets a chain record; the MVCC domains drop it,
//! `stage_native_commit_history`). A read by identity (the host path) and a
//! read of the object's word (the Wasm path) select that version in
//! different code, so both must give the version at the reader's snapshot:
//! not visible before the graph commit, its version after it, and later
//! in-place versions after those (a snapshot older than a promotion finds
//! no version of the promoted object: see the test). Before the
//! fix (`TransactionState::in_place_identity_read_needs_word`) MVCC Undo/Redo on offsets
//! returned, by identity, a born object's first pre-image to a snapshot
//! older than the birth, and a later version of the promoted object to a
//! snapshot older than the promotion.

use super::visibility::{SelectedVisibility, Visibility};
use super::{
    ObjectId, ObjectPayload, ObjectValue, TransactionId, clear_current_thread_transaction_on_drop_for_test,
};
use crate::prelude::*;
use crate::{AsContextMut, Config, Engine, Instance, Module, Store};
use std::collections::BTreeSet;
use std::path::Path;

const MVCC: bool = <SelectedVisibility as Visibility>::MULTIVERSION;

/// `$root` links one child; `birth` links a new child, `promote` writes the
/// volatile object and links it, `set_child` updates the linked child.
const PROGRAM: &str = r#"(module
  (rec (type $N (tstruct (field (mut i32)) (field (mut (tref null $N))))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (tglobal $volatile (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (param i32)
    (tglobal.set $root
      (tstruct.new $N (local.get 0) (tstruct.new $N (local.get 0) (tref.null $N)))))
  (tfunc (export "birth") (param i32)
    (tstruct.set $N 1 (tref.cast_write (tglobal.get $root))
      (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "make_volatile") (param i32)
    (tglobal.set $volatile (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "set_volatile") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $volatile)) (local.get 0)))
  (tfunc (export "promote") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $volatile)) (local.get 0))
    (tstruct.set $N 1 (tref.cast_write (tglobal.get $root)) (tglobal.get $volatile)))
  (tfunc (export "set_child") (param i32)
    (tstruct.set $N 0
      (tref.cast_write (tstruct.get $N 1 (tref.cast_read (tglobal.get $root))))
      (local.get 0)))
  (tfunc (export "child") (result i32)
    (tstruct.get $N 0
      (tref.cast_read (tstruct.get $N 1 (tref.cast_read (tglobal.get $root)))))))"#;

fn module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, PROGRAM)?;
    Ok((engine, module))
}

fn open(engine: &Engine, module: &Module, directory: &Path, create: bool) -> Result<(Store<()>, Instance)> {
    let (memory, log) = (directory.join("memory"), directory.join("log"));
    let mut store = Store::new(engine, ());
    if create {
        store.create_transaction_storage(module, &memory, &log, 1024)?;
    } else {
        store.open_transaction_storage(module, &memory, &log)?;
    }
    let _ = store.set_transaction_persistent_gc_schedule(None);
    let instance = Instance::new(&mut store, module, &[])?;
    Ok((store, instance))
}

fn call(store: &mut Store<()>, instance: &Instance, name: &str, value: i32) -> Result<()> {
    instance
        .get_typed_func::<i32, ()>(&mut *store, name)?
        .call(&mut *store, value)
}

/// The linked child's value through the root's word (the Wasm path).
fn child(store: &mut Store<()>, instance: &Instance) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, "child")?
        .call(&mut *store, ())
}

fn begin(store: &mut Store<()>) -> Result<TransactionId> {
    let runtime = store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .context("a persistent Store has a shared runtime")?
        .clone();
    store.transaction_state_mut().begin_with_region_runtime(&runtime)
}

/// Begin a snapshot transaction and suspend it.
fn begin_suspended(store: &mut Store<()>) -> Result<TransactionId> {
    let id = begin(store)?;
    store.transaction_state_mut().restore_transaction(None)?;
    Ok(id)
}

/// Run `f` inside the suspended transaction `id`, then suspend it again.
fn within<R>(store: &mut Store<()>, id: TransactionId, f: impl FnOnce(&mut Store<()>) -> Result<R>) -> Result<R> {
    store.transaction_state_mut().restore_transaction(Some(id))?;
    let result = f(store);
    if store.transaction_state().active_transaction().is_some() {
        store.transaction_state_mut().restore_transaction(None)?;
    }
    result
}

fn finish(store: &mut Store<()>, id: TransactionId) -> Result<()> {
    store.transaction_state_mut().restore_transaction(Some(id))?;
    store.transaction_state_mut().abort()
}

/// The payload of `object` read by identity in the active transaction (the
/// host path); `None` when it is not visible at the snapshot.
fn host_payload(store: &mut Store<()>, object: ObjectId) -> Result<Option<Vec<ObjectValue>>> {
    let (state, table) = store.transaction_state_and_object_table_mut();
    state.acquire_object_read(table, object)?;
    match state.read_object_payload(table, object) {
        Ok(ObjectPayload::Struct(fields)) => Ok(Some(fields)),
        Ok(other) => bail!("{object:?} is not a struct: {other:?}"),
        Err(error) if format!("{error:#}").contains("not visible at transaction snapshot") => Ok(None),
        Err(error) => Err(error),
    }
}

/// Field 0 of `object` by identity; `None` when not visible.
fn host_value(store: &mut Store<()>, object: ObjectId) -> Result<Option<i32>> {
    Ok(match host_payload(store, object)? {
        None => None,
        Some(fields) => match fields.first() {
            Some(ObjectValue::I32(value)) => Some(*value),
            other => bail!("{object:?}: unexpected field 0 {other:?}"),
        },
    })
}

/// Field 1 of `object` by identity: the object it links.
fn host_link(store: &mut Store<()>, object: ObjectId) -> Result<Option<ObjectId>> {
    match host_payload(store, object)?.as_deref() {
        Some([_, ObjectValue::Ref(target)]) => Ok(*target),
        other => bail!("{object:?}: unexpected payload {other:?}"),
    }
}

/// `f` in a fresh transaction, aborted afterwards (a current read).
fn current<R>(store: &mut Store<()>, f: impl FnOnce(&mut Store<()>) -> Result<R>) -> Result<R> {
    let id = begin(store)?;
    let result = f(store);
    if store.transaction_state().active_transaction() == Some(id) {
        store.transaction_state_mut().abort()?;
    }
    result
}

fn persistent_ids(store: &Store<()>) -> Result<BTreeSet<ObjectId>> {
    store.transaction_object_table().persistent_object_ids()
}

/// The one object `step` made persistent.
fn made_persistent(store: &mut Store<()>, step: impl FnOnce(&mut Store<()>) -> Result<()>) -> Result<ObjectId> {
    let before = persistent_ids(store)?;
    step(store)?;
    let new: Vec<_> = persistent_ids(store)?.difference(&before).copied().collect();
    match new.as_slice() {
        [object] => Ok(*object),
        other => bail!("the step made {other:?} persistent"),
    }
}

/// A birth, an in-place update of the born object, a promotion that writes
/// the promoted object, and an update of it. Snapshots taken between the
/// steps read, by identity and through the root's word, the version at their
/// snapshot (MVCC); current reads, before and after a reopen, read the newest
/// one (every build).
#[test]
fn snapshots_read_the_versions_of_born_and_promoted_objects_by_identity_and_word() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let promoted;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        let root = *store
            .transaction_state()
            .persistent_root_ids()?
            .iter()
            .next()
            .context("no persistent root")?;
        let first = current(&mut store, |store| host_link(store, root))?.context("seeded child")?;
        let mut snapshots = Vec::new();
        if MVCC {
            snapshots.push(begin_suspended(&mut store)?);
        }
        let mut wrong = Vec::new();
        let born = made_persistent(&mut store, |store| call(store, &instance, "birth", 5))?;
        // Right after the graph commit, before any in-place update (no home
        // version store chain yet): current and older-snapshot reads.
        let now = current(&mut store, |store| host_value(store, born)).context("current read of the born child after the birth")?;
        if now != Some(5) {
            wrong.push(format!("current read of the born child after the birth: {now:?}, not Some(5)"));
        }
        if let Some(&before) = snapshots.first() {
            let old = within(&mut store, before, |store| host_value(store, born)).context("snapshot 0 read of the born child after the birth")?;
            if old.is_some() {
                wrong.push(format!("snapshot 0 read the born child before its update: {old:?}, not None"));
            }
        }
        if MVCC {
            snapshots.push(begin_suspended(&mut store)?);
        }
        call(&mut store, &instance, "set_child", 6)?;
        if MVCC {
            snapshots.push(begin_suspended(&mut store)?);
        }
        call(&mut store, &instance, "make_volatile", 9)?;
        // A committed update of the volatile object before its promotion.
        call(&mut store, &instance, "set_volatile", 8)?;
        if MVCC {
            snapshots.push(begin_suspended(&mut store)?);
        }
        promoted = made_persistent(&mut store, |store| call(store, &instance, "promote", 10))?;
        let now = current(&mut store, |store| host_value(store, promoted)).context("current read of the promoted object after the promotion")?;
        if now != Some(10) {
            wrong.push(format!("current read of the promoted object after the promotion: {now:?}, not Some(10)"));
        }
        // A snapshot older than the promotion finds no version of the
        // promoted object, although before the promotion it read the
        // volatile object (as it currently is): no committed volatile
        // version is reachable at the snapshot once the object is
        // persistent, by either path, in every MVCC build. This pins the
        // current behaviour; it is open in the report (section 8, "What is
        // left"), not a requirement.
        if let Some(&volatile) = snapshots.last() {
            let old = within(&mut store, volatile, |store| host_value(store, promoted)).context("snapshot 3 read of the promoted object after the promotion")?;
            if old.is_some() {
                wrong.push(format!("snapshot 3 read the promoted object before its update: {old:?}, not None"));
            }
        }
        if MVCC {
            snapshots.push(begin_suspended(&mut store)?);
        }
        call(&mut store, &instance, "set_child", 11)?;

        // Per snapshot (before the birth, after it, after its update, after
        // the volatile object's update, after the promotion): the child the
        // root links (Wasm), and by identity the root's link, the first
        // child, the born child and the promoted object.
        let expected: [(i32, ObjectId, Option<i32>, Option<i32>); 5] = [
            (1, first, None, None),
            (5, born, Some(5), None),
            (6, born, Some(6), None),
            (6, born, Some(6), None),
            (10, promoted, Some(6), Some(10)),
        ];
        for (index, (&snapshot, &(wasm, link, born_value, promoted_value))) in
            snapshots.iter().zip(&expected).enumerate()
        {
            let read = within(&mut store, snapshot, |store| {
                Ok((
                    child(store, &instance)?,
                    host_link(store, root)?,
                    host_value(store, first)?,
                    host_value(store, born)?,
                    host_value(store, promoted)?,
                ))
            })
            .with_context(|| format!("reads at snapshot {index}"))?;
            let want = (wasm, Some(link), Some(1), born_value, promoted_value);
            if read != want {
                wrong.push(format!(
                    "snapshot {index} (Wasm child, root link, first, born, promoted): {read:?}, not {want:?}"
                ));
            }
        }
        for snapshot in snapshots {
            finish(&mut store, snapshot)?;
        }
        // The born child is unlinked now and no snapshot is left that sees
        // it: it is garbage, and whether its slot is still live is not part
        // of the contract.
        let newest = current(&mut store, |store| {
            Ok((child(store, &instance)?, host_link(store, root)?, host_value(store, promoted)?))
        })
        .context("current reads at the end")?;
        if newest != (11, Some(promoted), Some(11)) {
            wrong.push(format!("current reads at the end: {newest:?}"));
        }
        assert!(wrong.is_empty(), "{} wrong reads:\n{}", wrong.len(), wrong.join("\n"));
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    let reopened = current(&mut store, |store| Ok((child(store, &instance)?, host_value(store, promoted)?)))
        .context("current reads after a reopen")?;
    assert_eq!(reopened, (11, Some(11)), "after a reopen");
    Ok(())
}

/// The bank of `audits_over_born_accounts_see_one_snapshot`, one export per
/// account pair (the list is walked by unrolled reads, no helper calls):
/// `move_{f}_{t}` updates both accounts in place, `reborn_{f}_{t}` links a
/// new copy of account `f` (one less) in place of it and updates `t`.
fn bank_program(accounts: i32) -> String {
    // The object that links account `index` (the root for 0), as an
    // expression, and account `index` itself.
    let holder = |index: i32| {
        let mut expression = String::from("(tglobal.get $root)");
        for _ in 0..index {
            expression = format!("(tstruct.get $N 1 (tref.cast_read {expression}))");
        }
        expression
    };
    let account = |index: i32| format!("(tstruct.get $N 1 (tref.cast_read {}))", holder(index));
    let mut wat = format!(
        r#"(module
  (rec (type $N (tstruct (field (mut i32)) (field (mut (tref null $N))))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (param i32)
    (local $list (tref null $N)) (local $i i32)
    (loop $more
      (local.set $list (tstruct.new $N (local.get 0) (local.get $list)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $more (i32.lt_u (local.get $i) (i32.const {accounts}))))
    (tglobal.set $root (tstruct.new $N (i32.mul (local.get 0) (i32.const {accounts})) (local.get $list))))
"#
    );
    let add = |index: i32, delta: i32| {
        format!(
            "    (tstruct.set $N 0 (tref.cast_write {a}) (i32.add (tstruct.get $N 0 (tref.cast_read {a})) (i32.const {delta})))\n",
            a = account(index)
        )
    };
    for from in 0..accounts {
        for to in (0..accounts).filter(|&to| to != from) {
            wat.push_str(&format!("  (tfunc (export \"move_{from}_{to}\")\n"));
            wat.push_str(&add(from, -1));
            wat.push_str(&add(to, 1));
            wat.push_str("  )\n");
            wat.push_str(&format!(
                "  (tfunc (export \"reborn_{from}_{to}\")\n    (tstruct.set $N 1 (tref.cast_write {h})\n      (tstruct.new $N (i32.sub (tstruct.get $N 0 (tref.cast_read {a})) (i32.const 1)) (tstruct.get $N 1 (tref.cast_read {a}))))\n",
                h = holder(from),
                a = account(from)
            ));
            wat.push_str(&add(to, 1));
            wat.push_str("  )\n");
        }
    }
    wat.push_str(")\n");
    wat
}

/// Accounts are the objects of a list `root -> a0 -> a1 -> ...`, the root
/// holding the bank's total. A transfer moves 1 between two accounts; every
/// third one replaces the source account by a newly born copy (a graph
/// commit: the predecessor's link changes, the copy's first version is a
/// record of its own), the others update both in place. Audit snapshots are
/// opened between the transfers, all audited after the last one: each walks
/// the list by identity (host path) and sums it, and must see the total of
/// its snapshot. (One Store: a graph commit that relocates local handles
/// needs exactly one attached Store, so the interleaving is by suspended
/// snapshots, not threads.)
#[test]
fn audits_over_born_accounts_see_one_snapshot() -> Result<()> {
    const ACCOUNTS: i32 = 6;
    const TRANSFERS: usize = 24;
    let program = bank_program(ACCOUNTS);
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, program)?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 100)?;
    let root = *store
        .transaction_state()
        .persistent_root_ids()?
        .iter()
        .next()
        .context("no persistent root")?;
    // Walk the list by identity and return (accounts, the root's total).
    let audit = |store: &mut Store<()>| -> Result<(Vec<i32>, i32)> {
        let total = host_value(store, root)?.context("the root is not visible")?;
        let mut accounts = Vec::new();
        let mut next = host_link(store, root)?;
        while let Some(object) = next {
            accounts.push(host_value(store, object)?.with_context(|| format!("{object:?} is not visible"))?);
            next = host_link(store, object)?;
        }
        Ok((accounts, total))
    };
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move |bound: i32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        i32::try_from(seed % u64::try_from(bound).unwrap()).unwrap()
    };
    let mut audits = Vec::new();
    let mut births = 0;
    for transfer in 0..TRANSFERS {
        if MVCC && transfer % 2 == 0 {
            audits.push(begin_suspended(&mut store)?);
        }
        let from = random(ACCOUNTS);
        let to = (from + 1 + random(ACCOUNTS - 1)) % ACCOUNTS;
        if transfer % 3 == 0 {
            let before = persistent_ids(&store)?;
            instance
                .get_typed_func::<(), ()>(&mut store, &format!("reborn_{from}_{to}"))?
                .call(&mut store, ())?;
            births += persistent_ids(&store)?.difference(&before).count();
        } else {
            instance
                .get_typed_func::<(), ()>(&mut store, &format!("move_{from}_{to}"))?
                .call(&mut store, ())?;
        }
        // Every transfer is checked at once, by identity, in a new snapshot.
        let (accounts, total) = current(&mut store, audit)?;
        assert_eq!(accounts.len(), usize::try_from(ACCOUNTS)?, "after transfer {transfer}");
        assert_eq!(accounts.iter().sum::<i32>(), total, "after transfer {transfer}: {accounts:?}");
    }
    assert_eq!(births, TRANSFERS.div_ceil(3), "every reborn transfer made one account persistent");
    for (index, snapshot) in audits.into_iter().enumerate() {
        let (accounts, total) = within(&mut store, snapshot, audit)?;
        finish(&mut store, snapshot)?;
        assert_eq!(
            accounts.iter().sum::<i32>(),
            total,
            "audit {index} saw part of a transfer: {accounts:?}"
        );
    }
    drop((store, instance));
    let (mut store, _instance) = open(&engine, &module, directory.path(), false)?;
    let (accounts, total) = current(&mut store, audit)?;
    assert_eq!(accounts.iter().sum::<i32>(), total, "after a reopen: {accounts:?}");
    Ok(())
}
