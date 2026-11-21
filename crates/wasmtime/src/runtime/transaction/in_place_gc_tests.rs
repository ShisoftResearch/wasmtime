//! Concurrent collectors over in-place homes (Undo, step 4; Redo, step 5 of
//! `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`).
//!
//! ParallelSnapshot and RetainedGraph mark while transactions commit, with no
//! read or write barrier. The marker reads each object's E version through the
//! home version store. Under Undo the store keeps the pre-image of the first
//! post-E overwrite while the cycle's E pin is held. Under Redo the home is not
//! overwritten while the pin is held: post-E commits stay in the store as
//! uninstalled images, and the E version is the home (or an image committed
//! before E that is not installed yet).
//!
//! The key schedule is the lost-object race. `a -> b` and `c` are roots, `c`
//! is scanned (null) before the mutator moves the only pointer to `b` from `a`
//! into `c` and commits in place, and `a` is scanned afterwards. A marker that
//! read `a`'s home would see null and lose `b`.

use crate::prelude::*;
use crate::runtime::transaction::home_versions::{HomeLoc, HomeStoreCountersSnapshot};
use crate::runtime::transaction::object_heap::decode_record_bytes;
use crate::runtime::transaction::region_runtime::TransactionRegionRuntime;
use crate::runtime::transaction::retained_view::EViewTrace;
use crate::runtime::transaction::{
    ObjectId, ObjectPayload, ObjectValue, TransactionPersistentCollector,
};
use crate::{
    Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionPersistentGcConfig, TransactionStorageConfig, TransactionStorageMode,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

mod nonmoving;

pub(crate) const RACE_PROGRAM: &str = r#"(module
  (type $N (tstruct (field $v (mut i32)) (field $next (mut (tref null $N)))))
  (pglobal $c (mut (tref null $N)) (tref.null $N))
  (pglobal $a (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed")
    (local $b (tref null $N))
    (local.set $b (tstruct.new $N (i32.const 7) (tref.null $N)))
    (tglobal.set $c (tstruct.new $N (i32.const 1) (tref.null $N)))
    (tglobal.set $a (tstruct.new $N (i32.const 2) (local.get $b))))
  (tfunc (export "move")
    (tstruct.set $N $next (tref.cast_write (tglobal.get $c))
      (tstruct.get $N $next (tref.cast_read (tglobal.get $a))))
    (tstruct.set $N $next (tref.cast_write (tglobal.get $a)) (tref.null $N)))
  (tfunc (export "set_a") (param i32)
    (tstruct.set $N $v (tref.cast_write (tglobal.get $a)) (local.get 0)))
  (tfunc (export "a") (result i32)
    (tstruct.get $N $v (tref.cast_read (tglobal.get $a))))
  (tfunc (export "b") (result i32)
    (tstruct.get $N $v (tref.cast_read
      (tstruct.get $N $next (tref.cast_read (tglobal.get $c)))))))"#;

/// Header (32 bytes, padded) plus two 20-byte value slots.
const RECORD_LEN: u32 = 32 + 2 * 20;

pub(crate) fn engine_and_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, RACE_PROGRAM)?;
    Ok((engine, module))
}

pub(crate) fn profile(
    directory: &Path,
    mode: TransactionStorageMode,
    collector: TransactionPersistentCollector,
) -> TransactionComponentConfig {
    let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode,
    });
    profile.persistent_collector = collector;
    profile
}

/// One slice per call, small budgets: the caller controls the schedule.
pub(crate) fn stepping() -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        interleave_transactions: true,
        slice_bytes: 256,
        slice_work: 1,
        slices_per_batch: 1,
        metadata_work: 64,
        max_slices: Some(1),
        ..Default::default()
    }
}

pub(crate) struct Race {
    pub(crate) store: Store<()>,
    pub(crate) instance: Instance,
    pub(crate) engine: Engine,
    pub(crate) module: Module,
    pub(crate) dir: PathBuf,
    pub(crate) a: ObjectId,
    pub(crate) b: ObjectId,
    pub(crate) c: ObjectId,
    pub(crate) _guard: tempfile::TempDir,
}

pub(crate) fn runtime(store: &Store<()>) -> TransactionRegionRuntime {
    store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .expect("a persistent Store has a shared runtime")
        .clone()
}

pub(crate) fn counters(store: &Store<()>) -> HomeStoreCountersSnapshot {
    runtime(store)
        .home_store_counters()
        .expect("the Undo build has a home version store")
}

pub(crate) fn call0(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<()> {
    instance
        .get_typed_func::<(), ()>(&mut *store, name)?
        .call(&mut *store, ())
}

pub(crate) fn call_i(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, name)?
        .call(&mut *store, ())
}

fn home_value(store: &Store<()>, id: ObjectId) -> Result<i32> {
    store.transaction_state().attach_home_store_source();
    let io = runtime(store).home_io().context("home io")?.clone();
    let offset = store
        .transaction_object_table()
        .mapped_record_offset_for_test(id)?
        .context("no mapped record")?;
    let bytes = crate::runtime::transaction::home_versions::HomeIo::read_home(
        &*io,
        &HomeLoc {
            data_record_offset: offset,
            record_len: RECORD_LEN,
            ..HomeLoc::default()
        },
    )?;
    let ObjectPayload::Struct(values) = decode_record_bytes(&bytes)? else {
        bail!("a struct");
    };
    match values.first() {
        Some(ObjectValue::I32(v)) => Ok(*v),
        other => bail!("unexpected first field {other:?}"),
    }
}

/// Persistent roots by role: `a` has v = 2 and points at `b`; `c` has v = 1;
/// `b` is the one object that is not a root.
fn identify(store: &Store<()>) -> Result<(ObjectId, ObjectId, ObjectId)> {
    let roots = store.transaction_state().persistent_root_ids()?;
    ensure!(roots.len() == 2, "two roots expected, got {roots:?}");
    let (mut a, mut c) = (None, None);
    for id in roots {
        match home_value(store, id)? {
            2 => a = Some(id),
            1 => c = Some(id),
            other => bail!("unexpected root value {other}"),
        }
    }
    let (a, c) = (a.context("root a")?, c.context("root c")?);
    let mut all = None;
    store
        .transaction_state()
        .durable_log
        .with_recovered_region_snapshot(&mut |recovered, _| {
            all = Some(
                crate::runtime::vm::retained::current_inventory(recovered)?
                    .versions()
                    .keys()
                    .copied()
                    .collect::<Vec<u64>>(),
            );
            Ok(())
        })?;
    let all = all.context("inventory")?;
    ensure!(all.len() == 3, "three objects expected, got {all:?}");
    let b = all
        .into_iter()
        .find(|id| *id != a.object_index && *id != c.object_index)
        .context("object b")?;
    Ok((a, ObjectId { object_index: b }, c))
}

pub(crate) fn live_ids(store: &Store<()>) -> Result<Vec<u64>> {
    let mut all = None;
    store
        .transaction_state()
        .durable_log
        .with_recovered_region_snapshot(&mut |recovered, _| {
            all = Some(
                crate::runtime::vm::retained::current_inventory(recovered)?
                    .versions()
                    .keys()
                    .copied()
                    .collect::<Vec<u64>>(),
            );
            Ok(())
        })?;
    all.context("inventory")
}

pub(crate) fn create_race(collector: TransactionPersistentCollector) -> Result<Race> {
    let guard = tempfile::tempdir()?;
    let dir = guard.path().to_path_buf();
    let (engine, module) = engine_and_module()?;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(
            &dir,
            TransactionStorageMode::Create { log_blocks: 256 },
            collector,
        ),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    call0(&mut store, &instance, "seed")?;
    let (a, b, c) = identify(&store)?;
    Ok(Race {
        store,
        instance,
        engine,
        module,
        dir,
        a,
        b,
        c,
        _guard: guard,
    })
}

pub(crate) fn reopen(
    engine: &Engine,
    module: &Module,
    dir: &Path,
    collector: TransactionPersistentCollector,
) -> Result<(Store<()>, Instance)> {
    let mut store = Store::new(engine, ());
    store.configure_transaction_components(
        module,
        &profile(dir, TransactionStorageMode::Open, collector),
    )?;
    let instance = Instance::new(&mut store, module, &[])?;
    Ok((store, instance))
}

pub(crate) fn e_trace(store: &Store<()>) -> Option<Arc<EViewTrace>> {
    store
        .transaction_state()
        .gc_retained_view_for_test()
        .and_then(|view| view.e_trace_for_test())
}

pub(crate) fn bypass_switch(store: &Store<()>) -> Option<Arc<core::sync::atomic::AtomicBool>> {
    store
        .transaction_state()
        .gc_retained_view_for_test()
        .and_then(|view| view.home_store_bypass_for_test())
}

/// Step the cycle until transactions are admitted between increments.
pub(crate) fn open_marking(store: &mut Store<()>) -> Result<()> {
    for _ in 0..100_000 {
        let report = store.transaction_persistent_gc(stepping())?;
        ensure!(!report.complete, "the cycle ended before an open interval");
        if report.transactions_allowed {
            return Ok(());
        }
    }
    bail!("marking never admitted transactions")
}

/// What survived: the cycle completed, `b` is reachable through `c`, and its
/// record still exists.
pub(crate) struct Outcome {
    pub(crate) completed: bool,
    pub(crate) b_value: Option<i32>,
    pub(crate) b_exists: bool,
    pub(crate) error: Option<String>,
}

impl Outcome {
    pub(crate) fn survived(&self) -> bool {
        self.completed && self.b_value == Some(7) && self.b_exists
    }
}

/// Run the cycle to completion with transactions admitted, then check `b`.
pub(crate) fn finish_and_inspect(
    race: &mut Race,
    config: TransactionPersistentGcConfig,
) -> Result<Outcome> {
    let mut completed = false;
    let mut error = None;
    for _ in 0..100_000 {
        match race.store.transaction_persistent_gc(config) {
            Ok(report) => {
                if report.complete {
                    completed = true;
                    break;
                }
            }
            Err(e) => {
                error = Some(format!("{e:#}"));
                break;
            }
        }
    }
    let b_value = call_i(&mut race.store, &race.instance, "b").ok();
    let b_exists = live_ids(&race.store)
        .map(|ids| ids.contains(&race.b.object_index))
        .unwrap_or(false);
    Ok(Outcome {
        completed,
        b_value,
        b_exists,
        error,
    })
}

/// The retained-graph schedule: `c` fully scanned, `a` untouched, the move
/// commits, the marker resumes. With `bypass` the marker reads homes.
fn retained_graph_race(bypass: bool) -> Result<(Outcome, HomeStoreCountersSnapshot)> {
    let mut race = create_race(TransactionPersistentCollector::RetainedGraph)?;
    open_marking(&mut race.store)?;
    let trace = e_trace(&race.store).context("the cycle's view reads E through the store")?;
    if bypass {
        bypass_switch(&race.store)
            .context("bypass switch")?
            .store(true, Ordering::Release);
    }
    let c = race.c.object_index;
    let a = race.a.object_index;
    for _ in 0..100_000 {
        if trace.scanned.lock().unwrap().contains(&c) {
            break;
        }
        ensure!(
            !trace.touched.lock().unwrap().contains(&a),
            "the marker reached a before finishing c: the schedule needs another root order"
        );
        let report = race.store.transaction_persistent_gc(stepping())?;
        ensure!(!report.complete && report.transactions_allowed);
    }
    ensure!(trace.scanned.lock().unwrap().contains(&c), "c was never scanned");
    ensure!(
        !trace.touched.lock().unwrap().contains(&a),
        "a was touched before the move"
    );
    call0(&mut race.store, &race.instance, "move")?;
    assert_eq!(call_i(&mut race.store, &race.instance, "b")?, 7);
    let outcome = finish_and_inspect(&mut race, stepping())?;
    let counters = counters(&race.store);
    Ok((outcome, counters))
}

#[test]
fn retained_graph_marker_keeps_the_object_moved_under_it() -> Result<()> {
    let (outcome, counters) = retained_graph_race(false)?;
    ensure!(outcome.error.is_none(), "cycle failed: {:?}", outcome.error);
    ensure!(
        outcome.survived(),
        "b lost: completed={} value={:?} exists={}",
        outcome.completed,
        outcome.b_value,
        outcome.b_exists
    );
    assert_moved_under_pin_counters(&counters);
    // The pin ended with the cycle and the store drained.
    assert_eq!(counters.chains_resident, 0);
    assert_eq!(counters.preimage_entries, 0);
    assert_eq!(counters.preimage_bytes_held, 0);
    assert!(counters.gc_pin_duration_ns > 0);
    Ok(())
}

/// How a's E version was produced while the move committed under the pin.
pub(crate) fn assert_moved_under_pin_counters(counters: &HomeStoreCountersSnapshot) {
    if cfg!(feature = "transaction-logging-undo") {
        // a's E version came from the pre-image the move registered.
        assert!(counters.gc_e_overlay_hits > 0, "{counters:?}");
    } else {
        // Redo: the move stayed out of the home while E was pinned, so a's E
        // version is the home itself, and the images were installed after
        // the pin ended.
        assert!(counters.gc_e_home_reads > 0, "{counters:?}");
        assert!(counters.installs_blocked_by_gc_pin > 0, "{counters:?}");
        assert!(counters.installs > 0, "{counters:?}");
        assert_eq!(counters.redo_groups_retained, 0, "{counters:?}");
    }
}

#[cfg(feature = "transaction-logging-undo")]
#[test]
fn retained_graph_marker_reading_homes_loses_the_object() -> Result<()> {
    // The negative control: the lazy view of the earlier design.
    let (outcome, _) = retained_graph_race(true)?;
    ensure!(
        !outcome.survived(),
        "the bypassed marker should lose b under this schedule (or be caught)"
    );
    eprintln!(
        "retained-graph bypass: completed={} b_value={:?} b_exists={} error={:?}",
        outcome.completed, outcome.b_value, outcome.b_exists, outcome.error
    );
    Ok(())
}


fn assert_no_pin_and_drained(store: &Store<()>) {
    let runtime = runtime(store);
    assert_eq!(runtime.gc_e_pin_stamp(), None, "a GC pin leaked");
    let c = counters(store);
    assert_eq!(c.chains_resident, 0, "{c:?}");
    assert_eq!(c.preimage_entries, 0, "{c:?}");
    assert_eq!(c.preimage_bytes_held, 0, "{c:?}");
    #[cfg(all(
        feature = "transaction-logging-redo",
        not(feature = "transaction-mvcc")
    ))]
    {
        assert_eq!(c.redo_groups_retained, 0, "{c:?}");
        assert!(
            store.transaction_state().deferred_redo_retirements.is_empty(),
            "a redo commit's chunks are still waiting for an install"
        );
    }
}

#[test]
fn in_place_logging_admits_the_concurrent_collectors_and_defaults_to_reference() {
    assert_eq!(
        TransactionPersistentCollector::default(),
        TransactionPersistentCollector::Reference
    );
    let interleaved = TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(1),
        ..Default::default()
    };
    // The reference collector never overlaps a transaction.
    assert!(TransactionPersistentCollector::Reference.validate_gc(interleaved).is_err());
    for collector in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if collector.is_available() {
            collector.validate_gc(interleaved).unwrap();
        }
    }
}

/// An error return drops the cycle without an exit hook. The pin is still
/// held until the next call, which finds the manifest, abandons the unfinished
/// in-place cycle (counted), recaptures a fresh E (replacing the pin) and
/// completes without losing the moved object.
#[test]
fn a_dropped_cycle_is_abandoned_recaptured_and_leaks_no_pin() -> Result<()> {
    let mut race = create_race(TransactionPersistentCollector::RetainedGraph)?;
    open_marking(&mut race.store)?;
    let first_pin = runtime(&race.store).gc_e_pin_stamp().context("the cycle pins E")?;
    call0(&mut race.store, &race.instance, "move")?;
    assert!(counters(&race.store).preimage_entries > 0);
    assert!(race.store.transaction_state_mut().drop_gc_cycle_for_test());
    // Leak window: still pinned, nothing released it yet.
    assert_eq!(runtime(&race.store).gc_e_pin_stamp(), Some(first_pin));
    let report = race.store.transaction_persistent_gc(stepping())?;
    assert!(!report.complete);
    let c = counters(&race.store);
    assert_eq!(c.gc_progress_lost_on_crash, 1, "{c:?}");
    // The old pin was released by the abandon and a new one taken at the
    // recapture: E moved up past the move's commit, and the store drained to
    // the new pin only.
    let second_pin = runtime(&race.store).gc_e_pin_stamp();
    assert!(second_pin.is_some_and(|e| e > first_pin), "{second_pin:?} vs {first_pin}");
    let outcome = finish_and_inspect(&mut race, stepping())?;
    ensure!(outcome.survived(), "b lost after recapture");
    assert_no_pin_and_drained(&race.store);
    Ok(())
}

/// Crash mid-marking, reopen: the interleaved cycle over in-place homes is
/// abandoned (its E versions were RAM state and the homes changed), counted,
/// recaptured, and no live object is lost.
#[test]
fn crash_mid_marking_reopen_abandons_the_cycle_and_a_fresh_one_completes() -> Result<()> {
    let collector = TransactionPersistentCollector::RetainedGraph;
    let mut race = create_race(collector)?;
    open_marking(&mut race.store)?;
    assert_eq!(race.store.transaction_state().gc_cycle_progress_for_test(), Some((false, false)));
    call0(&mut race.store, &race.instance, "move")?;
    let Race { store, engine, module, dir, b, _guard, instance, .. } = race;
    drop((store, instance));
    let (mut store, instance) = reopen(&engine, &module, &dir, collector)?;
    let c = counters(&store);
    assert_eq!(c.gc_progress_lost_on_crash, 1, "{c:?}");
    assert_eq!(call_i(&mut store, &instance, "b")?, 7);
    // A fresh cycle completes (interleaved, so it also pins and releases E).
    let mut done = false;
    for _ in 0..100_000 {
        if store.transaction_persistent_gc(stepping())?.complete {
            done = true;
            break;
        }
    }
    ensure!(done, "the fresh cycle never completed");
    assert_no_pin_and_drained(&store);
    assert_eq!(call_i(&mut store, &instance, "b")?, 7);
    assert!(live_ids(&store)?.contains(&b.object_index));
    drop((store, instance));
    let (mut store, instance) = reopen(&engine, &module, &dir, collector)?;
    assert_eq!(call_i(&mut store, &instance, "b")?, 7);
    assert_eq!(counters(&store).gc_progress_lost_on_crash, 0);
    drop(_guard);
    Ok(())
}

/// E marking complete, F not sealed: the marks are durable and only record
/// versions are read from here on, so recovery resumes instead of abandoning.
#[test]
fn crash_after_complete_e_marking_resumes_closing() -> Result<()> {
    let collector = TransactionPersistentCollector::RetainedGraph;
    let mut race = create_race(collector)?;
    open_marking(&mut race.store)?;
    call0(&mut race.store, &race.instance, "move")?;
    let mut reached = false;
    for _ in 0..100_000 {
        match race.store.transaction_state().gc_cycle_progress_for_test() {
            Some((true, false)) => {
                reached = true;
                break;
            }
            Some((_, true)) | None => break,
            _ => {}
        }
        let report = race.store.transaction_persistent_gc(stepping())?;
        ensure!(!report.complete);
    }
    ensure!(reached, "never saw complete-but-unsealed");
    let Race { store, engine, module, dir, b, _guard, instance, .. } = race;
    drop((store, instance));
    // The resumed cycle keeps application admission closed, so no instance
    // can be created until it completes.
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(&dir, TransactionStorageMode::Open, collector),
    )?;
    let c = counters(&store);
    assert_eq!(c.gc_progress_lost_on_crash, 0, "complete marks resume: {c:?}");
    let mut done = false;
    for _ in 0..100_000 {
        if store.transaction_persistent_gc(stepping())?.complete {
            done = true;
            break;
        }
    }
    ensure!(done, "the resumed cycle never completed");
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_no_pin_and_drained(&store);
    assert_eq!(call_i(&mut store, &instance, "b")?, 7);
    assert!(live_ids(&store)?.contains(&b.object_index));
    drop(_guard);
    Ok(())
}

/// In-place compaction after a concurrent cycle: the cycle pinned E and
/// registered pre-images for the commits made while marking; at `Finalized`
/// the pin ended and the store drained, so the compaction step (which moves
/// the root's home) is admitted, and later updates go in place at the new home.
#[test]
fn in_place_compaction_runs_after_a_concurrent_cycle() -> Result<()> {
    // In-place compaction moves homes: object table only
    // (`IN_PLACE_COMPACTION`; offsets move homes only in the moving epoch).
    if !crate::runtime::transaction::components::derived::IN_PLACE_COMPACTION {
        return Ok(());
    }
    use super::in_place_home_tests::GC_PROGRAM;
    let collector = TransactionPersistentCollector::RetainedGraph;
    let guard = tempfile::tempdir()?;
    let dir = guard.path();
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GC_PROGRAM)?;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(dir, TransactionStorageMode::Create { log_blocks: 256 }, collector),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let call = |store: &mut Store<()>, name: &str, v: i32| -> Result<()> {
        instance.get_typed_func::<i32, ()>(&mut *store, name)?.call(&mut *store, v)
    };
    let get = |store: &mut Store<()>| -> Result<(i32, i32)> {
        instance
            .get_typed_func::<(), (i32, i32)>(&mut *store, "get")?
            .call(&mut *store, ())
    };
    call(&mut store, "seed", 41)?;
    for round in 0..3 {
        call(&mut store, "fill", round)?;
    }
    call(&mut store, "set", 42)?;
    call(&mut store, "prune", 0)?;
    let root = *store.transaction_state().persistent_root_ids()?.iter().next().unwrap();
    let before = store.transaction_object_table().mapped_record_offset_for_test(root)?;
    let config = TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(16),
        ..Default::default()
    };
    let mut copied = 0;
    let mut writes = 0;
    let mut done = false;
    let mut pinned_peak = false;
    for _ in 0..100_000 {
        let report = store.transaction_persistent_gc(config)?;
        copied += report.copied_objects;
        if report.complete {
            done = true;
            break;
        }
        if report.transactions_allowed {
            // A commit while marking overwrites the root in place under the pin.
            call(&mut store, "set", 100 + writes)?;
            writes += 1;
            pinned_peak |= counters(&store).preimage_entries > 0;
        }
    }
    ensure!(done, "the concurrent cycle never completed");
    ensure!(writes > 0, "no commit ran while marking");
    ensure!(pinned_peak, "no pre-image was held under the pin");
    ensure!(copied > 0, "the mixed chunk was not compacted");
    assert_no_pin_and_drained(&store);
    let after = store.transaction_object_table().mapped_record_offset_for_test(root)?;
    assert_ne!(before, after, "the root's home did not move");
    let expected = 100 + writes - 1;
    assert_eq!(get(&mut store)?, (expected, expected));
    call(&mut store, "set", 7)?;
    assert_eq!(
        store.transaction_object_table().mapped_record_offset_for_test(root)?,
        after,
        "an update after compaction left the new home"
    );
    drop((store, instance));
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(dir, TransactionStorageMode::Open, collector),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance.get_typed_func::<(), (i32, i32)>(&mut store, "get")?.call(&mut store, ())?,
        (7, 7)
    );
    Ok(())
}

/// Redo (step 5): the delayed install and the schedules the model fixed.
#[cfg(all(
    feature = "transaction-logging-redo",
    not(feature = "transaction-mvcc")
))]
pub(crate) mod redo {
    use super::*;

    /// An earlier pin (standing in for the MVCC snapshot pin of step 6) holds
    /// the move's two images out of the homes; the move commits before E.
    pub(crate) fn early_pin_and_move(race: &mut Race) -> Result<()> {
        let rt = runtime(&race.store);
        let e0 = rt.home_versions().unwrap().clock_now();
        rt.home_gc_pins().unwrap().pin(777, e0);
        call0(&mut race.store, &race.instance, "move")?;
        let c = counters(&race.store);
        ensure!(c.preimage_entries == 2, "both images wait in the store: {c:?}");
        Ok(())
    }

    /// The early pin ends and only `id`'s image is installed (the install of
    /// the other is still pending): the homes are now a mixture of old and new
    /// versions, which only a marker reading through the store sees past.
    pub(crate) fn release_early_pin_and_install_only(race: &mut Race, id: ObjectId) -> Result<()> {
        let rt = runtime(&race.store);
        ensure!(rt.home_gc_pins().unwrap().release(777));
        let home_store = rt.home_versions().unwrap().clone();
        race.store.transaction_state().attach_home_store_source();
        let state = race.store.transaction_state_mut();
        let installed = home_store
            .advance_object_with(id, &mut |home, record| state.install_home_image(home, record))
            .map_err(|e| format_err!("{e}"))?;
        ensure!(installed.len() == 1, "one image installed: {installed:?}");
        Ok(())
    }

    /// The model-correction schedule (`bad_redo_marker_reads_home`): the move
    /// committed before E and is only half installed when the marker runs.
    /// `a`'s home is new (null) and `c`'s is old (null), so a marker reading
    /// homes finds no path to `b`; E reaches `b` through `c`'s committed image.
    fn retained_graph_pre_e_race(bypass: bool) -> Result<(Outcome, HomeStoreCountersSnapshot)> {
        let mut race = create_race(TransactionPersistentCollector::RetainedGraph)?;
        if crate::runtime::transaction::derived::MOVE_NEEDS_DRAINED_HOMES {
            // The moving epoch's control is bootstrapped by the first GC
            // call, which waits while the early pin holds images out of
            // their homes (its seal would make recovery skip them,
            // `DirectMoveDeferral`): bootstrap (one whole cycle) first.
            ensure!(
                race.store
                    .transaction_persistent_gc(crate::TransactionPersistentGcConfig::default())?
                    .complete
            );
        }
        early_pin_and_move(&mut race)?;
        open_marking(&mut race.store)?;
        if bypass {
            bypass_switch(&race.store)
                .context("bypass switch")?
                .store(true, Ordering::Release);
        }
        let a = race.a;
        release_early_pin_and_install_only(&mut race, a)?;
        let outcome = finish_and_inspect(&mut race, stepping())?;
        let counters = counters(&race.store);
        assert_no_pin_and_drained(&race.store);
        Ok((outcome, counters))
    }

    #[test]
    fn retained_graph_marker_sees_the_image_committed_before_e() -> Result<()> {
        let (outcome, counters) = retained_graph_pre_e_race(false)?;
        ensure!(outcome.error.is_none(), "cycle failed: {:?}", outcome.error);
        ensure!(outcome.survived(), "b lost: {:?} {counters:?}", outcome.b_value);
        // c's E version is its committed, uninstalled image.
        ensure!(counters.gc_e_overlay_hits > 0, "{counters:?}");
        Ok(())
    }

    #[test]
    fn retained_graph_marker_reading_homes_loses_the_pre_e_image() -> Result<()> {
        let (outcome, _) = retained_graph_pre_e_race(true)?;
        ensure!(
            !outcome.survived(),
            "the bypassed marker should lose b under this schedule (or be caught)"
        );
        eprintln!(
            "redo retained-graph bypass: completed={} b_value={:?} b_exists={} error={:?}",
            outcome.completed, outcome.b_value, outcome.b_exists, outcome.error
        );
        Ok(())
    }

    /// A commit while marking stays out of the home until the cycle ends; every
    /// current read sees it meanwhile, and the end of the cycle installs it
    /// and retires its chunks.
    #[test]
    fn a_commit_while_marking_installs_when_the_cycle_ends() -> Result<()> {
        let mut race = create_race(TransactionPersistentCollector::RetainedGraph)?;
        open_marking(&mut race.store)?;
        let a = race.a;
        call_set_a(&mut race, 55)?;
        let c = counters(&race.store);
        ensure!(c.preimage_entries == 1, "{c:?}");
        assert_eq!(home_value(&race.store, a)?, 2, "the home is still the E version");
        assert_eq!(call_i(&mut race.store, &race.instance, "a")?, 55);
        assert_eq!(race.store.transaction_state().deferred_redo_retirements.len(), 1);
        let outcome = finish_and_inspect(&mut race, stepping())?;
        ensure!(outcome.completed && outcome.b_exists && outcome.error.is_none());
        assert_eq!(home_value(&race.store, a)?, 55, "installed at the end of the cycle");
        assert_eq!(call_i(&mut race.store, &race.instance, "a")?, 55);
        assert_no_pin_and_drained(&race.store);
        Ok(())
    }

    fn call_set_a(race: &mut Race, value: i32) -> Result<()> {
        race.instance
            .get_typed_func::<i32, ()>(&mut race.store, "set_a")?
            .call(&mut race.store, value)
    }

    /// With no pin the Redo commit installs immediately and the store is empty
    /// between commits, as before.
    #[test]
    fn without_a_cycle_commits_install_immediately() -> Result<()> {
        let mut race = create_race(TransactionPersistentCollector::RetainedGraph)?;
        let a = race.a;
        call_set_a(&mut race, 9)?;
        assert_eq!(home_value(&race.store, a)?, 9);
        assert_no_pin_and_drained(&race.store);
        Ok(())
    }
}
