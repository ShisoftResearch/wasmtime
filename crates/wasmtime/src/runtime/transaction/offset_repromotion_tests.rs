//! Rule B on persistent offsets (Zero, Undo, Redo; with and without MVCC):
//! an aborted birth is garbage, not history (design 2026-11-20, Phase 3c
//! notes; model `tests/transaction_gc_tla/aborted_births`).
//!
//! A commit that promotes an object and fails after the object's birth
//! record is durable aborts in-process. The direct-chain registry forgets
//! that birth (`DirectChain::forget_aborted_births`), so promoting the same
//! object again is a new root; recovery drops every uncommitted root without
//! a successor (`direct_chain_recovery`), whether or not the object has
//! another root; a GC cycle does not keep the body. Before rule B the second
//! promotion was refused ("direct append predecessor is not the certified
//! tail") after writing a second durable root, and a reopen then failed
//! ("forked chain: multiple physical roots for one object").
//!
//! The registry counts both halves in every scheme
//! (`direct_chain::DirectChainCounters`): the first two tests assert the
//! counts in every build that compiles this module. The failure is the
//! commit pipelines' shared one, after the durable publication and before
//! the commit point (`fail_next_commit_before_lp_for_test`: the MVCC commit
//! and the single-version commit); the last test drives the MVCC fault
//! points.

use super::direct_chain::DirectChainCountersSnapshot;
use super::in_place_home_tests::call;
use super::region_runtime::TransactionRegionRuntime;
use super::visibility::{SelectedVisibility, Visibility};
use super::{LoggingScheme, ObjectId, SelectedLoggingScheme, TransactionPersistentCollector};
use crate::prelude::*;
use crate::{
    Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionPersistentGcConfig, TransactionStorageConfig, TransactionStorageMode,
};
use std::path::Path;

/// `$root` is persistent from the seed; `$volatile` holds a volatile object
/// that `set_and_promote` promotes (in place: it keeps its id) in the same
/// commit that writes `$root`.
const PROGRAM: &str = r#"(module
  (type $N (tstruct (field (mut i32)) (field (mut (tref null $N)))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $promoted (mut (tref null $N)) (tref.null $N))
  (tglobal $volatile (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (param i32)
    (tglobal.set $root (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "make_volatile") (param i32)
    (tglobal.set $volatile (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "set_and_promote") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tglobal.set $promoted (tglobal.get $volatile)))
  (tfunc (export "promote")
    (tglobal.set $promoted (tglobal.get $volatile)))
  (tfunc (export "set") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "get") (result i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root))))
  (tfunc (export "promoted") (result i32)
    (if (result i32) (tref.is_null (tglobal.get $promoted))
      (then (i32.const -1))
      (else (tstruct.get $N 0 (tref.cast_read (tglobal.get $promoted)))))))"#;

fn module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, PROGRAM)?;
    Ok((engine, module))
}

fn open(engine: &Engine, module: &Module, directory: &Path, create: bool) -> Result<(Store<()>, Instance)> {
    let mode = if create {
        TransactionStorageMode::Create { log_blocks: 256 }
    } else {
        TransactionStorageMode::Open
    };
    let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode,
    });
    profile.persistent_collector = TransactionPersistentCollector::RetainedGraph;
    let mut store = Store::new(engine, ());
    store.configure_transaction_components(module, &profile)?;
    let instance = Instance::new(&mut store, module, &[])?;
    Ok((store, instance))
}

fn read(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, name)?
        .call(&mut *store, ())
}

/// `$root`'s field and `$promoted`'s field (-1: null).
fn values(store: &mut Store<()>, instance: &Instance) -> Result<(i32, i32)> {
    Ok((read(store, instance, "get")?, read(store, instance, "promoted")?))
}

fn runtime(store: &Store<()>) -> TransactionRegionRuntime {
    store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .expect("a persistent Store has a shared runtime")
        .clone()
}

/// Fail the next commit after its durable publication (the promoted
/// object's birth is durable), before its commit point.
fn fail_after_durable_publication(store: &mut Store<()>) {
    store
        .transaction_state_mut()
        .fail_next_commit_before_lp_for_test();
}

const FAILED_BEFORE_COMMIT_POINT: &str = "transaction test failure before commit LP";

/// Single-version Undo writes its homes before the commit point and cannot
/// restore them in RAM, so a failure there quarantines the Store for
/// recovery (`CommitRollback::mark_irreversible_install`) instead of
/// aborting in-process. There the failing commits promote without writing
/// `$root`'s home, so they abort in-process as in every other scheme (MVCC
/// Undo restores the homes it wrote and aborts).
const PRE_COMMIT_POINT_HOMES_QUARANTINE: bool =
    <SelectedLoggingScheme as LoggingScheme>::IN_PLACE_OBJECTS
        && !<SelectedLoggingScheme as LoggingScheme>::HOMES_AFTER_COMMIT
        && !<SelectedVisibility as Visibility>::MULTIVERSION;

/// The failing promotion commit: `set_and_promote` (also overwrites `$root`)
/// where its failure aborts in-process, else `promote`.
fn fail_promotion(store: &mut Store<()>, instance: &Instance, value: i32) -> Result<()> {
    fail_after_durable_publication(store);
    let result = if PRE_COMMIT_POINT_HOMES_QUARANTINE {
        instance
            .get_typed_func::<(), ()>(&mut *store, "promote")?
            .call(&mut *store, ())
    } else {
        call(store, instance, "set_and_promote", value)
    };
    let error = result.err().context("the injected failure did not fire")?;
    ensure!(
        format!("{error:#}").contains(FAILED_BEFORE_COMMIT_POINT),
        "{error:#}"
    );
    Ok(())
}

/// Rule B's counters: every build that compiles this module applies it.
fn rule_b(store: &Store<()>) -> Result<DirectChainCountersSnapshot> {
    runtime(store)
        .direct_chain()
        .counters()
        .context("rule B applies on persistent offsets in every logging scheme")
}

/// The seeded `$root` object (the Store's only persistent root after `seed`).
fn root_id(store: &Store<()>) -> Result<ObjectId> {
    let roots = store.transaction_state().persistent_root_ids()?;
    match roots.iter().collect::<Vec<_>>().as_slice() {
        [id] => Ok(**id),
        other => bail!("expected one root object, found {other:?}"),
    }
}

/// The persistent object `$promoted` names: the root object other than `root`.
fn promoted_id(store: &Store<()>, root: ObjectId) -> Result<ObjectId> {
    let roots = store.transaction_state().persistent_root_ids()?;
    match roots.iter().filter(|id| **id != root).collect::<Vec<_>>().as_slice() {
        [id] => Ok(**id),
        other => bail!("expected one promoted object, found {other:?}"),
    }
}

fn collect(store: &mut Store<()>) -> Result<()> {
    for _ in 0..100_000 {
        if store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())?
            .complete
        {
            return Ok(());
        }
    }
    bail!("the GC cycle did not complete")
}

/// The probe of the Phase 3b notes, then on: the failed promotion's birth is
/// durable and aborted; promoting the same object again commits in the same
/// Store, the registry holds only the new birth, a GC cycle completes, and
/// every reopen recovers the committed values.
#[test]
fn repromoting_after_a_failed_durable_promotion_commits_and_recovers() -> Result<()> {
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let root;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        root = root_id(&store)?;
        call(&mut store, &instance, "make_volatile", 9)?;
        assert_eq!(rule_b(&store)?, DirectChainCountersSnapshot::default());
        fail_promotion(&mut store, &instance, 4)?;
        assert_eq!(values(&mut store, &instance)?, (1, -1), "the failed commit is invisible");
        assert_eq!(rule_b(&store)?.aborted_births_forgotten, 1);
        // A second failure after the durable publication leaves a second
        // orphan birth of the same object.
        fail_promotion(&mut store, &instance, 5)?;
        assert_eq!(values(&mut store, &instance)?, (1, -1));
        // Every scheme counts rule B (Zero has no home version store).
        let counters = rule_b(&store)?;
        assert_eq!(counters.aborted_births_forgotten, 2, "{counters:?}");
        assert_eq!(counters.orphan_births_dropped, 0, "{counters:?}");
        call(&mut store, &instance, "set_and_promote", 6)?;
        assert_eq!(values(&mut store, &instance)?, (6, 9));
        let child = promoted_id(&store, root)?;
        assert_eq!(
            runtime(&store).direct_chain().object_member_count_for_test(child)?,
            1,
            "the registry kept an aborted birth of the re-promoted object"
        );
        call(&mut store, &instance, "set_and_promote", 7)?;
        assert_eq!(values(&mut store, &instance)?, (7, 9));
    }
    // A reopen after two orphan births and the committed one.
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        assert_eq!(values(&mut store, &instance)?, (7, 9));
        let child = promoted_id(&store, root)?;
        assert!(
            runtime(&store).direct_chain().object_member_count_for_test(child)? <= 1,
            "recovery kept an orphan birth"
        );
        let counters = rule_b(&store)?;
        assert_eq!(counters.orphan_births_dropped, 2, "{counters:?}");
        assert_eq!(counters.aborted_births_forgotten, 0, "{counters:?}");
        collect(&mut store)?;
        assert_eq!(values(&mut store, &instance)?, (7, 9));
        call(&mut store, &instance, "set", 8)?;
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(values(&mut store, &instance)?, (8, 9));
    Ok(())
}

/// The lonely orphan: a reopen right after the failed promotion (its birth
/// is the object's only root) recovers, drops the orphan, and a new object
/// (which may take the orphan's id again: the allocation frontier counts
/// committed records only) is promoted and recovered.
#[test]
fn a_reopen_after_a_failed_durable_promotion_drops_the_orphan() -> Result<()> {
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let root;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        root = root_id(&store)?;
        call(&mut store, &instance, "make_volatile", 9)?;
        fail_promotion(&mut store, &instance, 4)?;
        assert_eq!(rule_b(&store)?.aborted_births_forgotten, 1);
    }
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        assert_eq!(values(&mut store, &instance)?, (1, -1));
        let counters = rule_b(&store)?;
        assert_eq!(counters.orphan_births_dropped, 1, "{counters:?}");
        assert_eq!(counters.aborted_births_forgotten, 0, "{counters:?}");
        call(&mut store, &instance, "make_volatile", 11)?;
        call(&mut store, &instance, "set_and_promote", 5)?;
        assert_eq!(values(&mut store, &instance)?, (5, 11));
        let child = promoted_id(&store, root)?;
        assert_eq!(runtime(&store).direct_chain().object_member_count_for_test(child)?, 1);
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(values(&mut store, &instance)?, (5, 11));
    collect(&mut store)?;
    drop((store, instance));
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(values(&mut store, &instance)?, (5, 11));
    Ok(())
}

/// Every MVCC commit fault point of a promotion commit, each followed by a
/// crash (a reopen): recovery succeeds and reads either the old values or the
/// committed ones, never a mix. If the Store stays usable after the fault,
/// the same object is promoted again in-process before the crash; after the
/// reopen a new object is promoted, and a second reopen keeps it. MVCC
/// builds: the fault points are the MVCC commit's.
#[cfg(feature = "transaction-mvcc")]
#[test]
fn a_promotion_fault_at_every_point_then_a_crash_recovers() -> Result<()> {
    use super::MvccCommitFaultPoint::{self, *};
    let fail_next_commit = |store: &Store<()>, point: MvccCommitFaultPoint| {
        runtime(store).visibility().runtime().fail_commit_once_for_test(point)
    };
    let (engine, module) = module()?;
    let points = [
        AfterCertification,
        AfterPreparation,
        AfterGlobalInstall,
        AfterObjectInstall,
        AfterHomeImageLogged,
        AfterHomeInstall,
        AfterDurablePublication,
        AfterDurableLp,
        BeforeRecordPublication,
        AfterRecordTransition,
        DuringRootApply,
        DuringCleanup,
    ];
    let mut report = Vec::new();
    for point in points {
        let directory = tempfile::tempdir()?;
        let first;
        let mut again = None;
        {
            let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
            call(&mut store, &instance, "seed", 1)?;
            call(&mut store, &instance, "make_volatile", 9)?;
            fail_next_commit(&store, point)?;
            first = call(&mut store, &instance, "set_and_promote", 4).map_err(|e| format!("{e:#}"));
            if first.is_err() {
                // The fault may leave the Store needing recovery; otherwise
                // the same object is promoted again in-process.
                if let Ok(seen) = values(&mut store, &instance) {
                    ensure!(
                        seen == (1, -1) || seen == (4, 9),
                        "{point:?}: a mixed state after the fault: {seen:?}"
                    );
                    if seen == (1, -1) {
                        // In-process abort: the same object is promoted again
                        // (refused before rule B).
                        let result = call(&mut store, &instance, "set_and_promote", 5)
                            .map_err(|e| format!("{e:#}"));
                        ensure!(result.is_ok(), "{point:?}: the re-promotion failed: {result:?}");
                        again = Some(result);
                    }
                }
            }
        }
        let expected = {
            let (mut store, instance) = open(&engine, &module, directory.path(), false)
                .with_context(|| format!("{point:?}: reopen after the fault ({first:?}, {again:?})"))?;
            let seen = values(&mut store, &instance)?;
            let allowed: &[(i32, i32)] = match (&first, &again) {
                (Ok(()), _) => &[(4, 9)],
                (Err(_), Some(Ok(()))) => &[(5, 9)],
                _ => &[(1, -1), (4, 9), (5, 9)],
            };
            ensure!(
                allowed.contains(&seen),
                "{point:?}: recovered {seen:?} ({first:?}, {again:?})"
            );
            if seen.1 == -1 {
                call(&mut store, &instance, "make_volatile", 11)?;
                call(&mut store, &instance, "set_and_promote", 6)?;
                (6, 11)
            } else {
                seen
            }
        };
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        ensure!(
            values(&mut store, &instance)? == expected,
            "{point:?}: the second reopen lost the values"
        );
        report.push(format!("{point:?}: first {first:?}, again {again:?} -> {expected:?}"));
    }
    eprintln!("{}", report.join("\n"));
    Ok(())
}
