//! Step 7: persistent GC cycles that run while MVCC snapshots are open
//! (`gc_step.rs`, `tests/transaction_gc_tla/mvcc_snapshot_gc`).
//!
//! The snapshots here are bare registrations on the region's visibility
//! (readers outside this Store, which a GC call does not wait for); their
//! reads go through the visibility with this Store's object table as the
//! current state, between GC calls.
use super::*;
use crate::AsContextMut;
use crate::runtime::transaction::gc_step::RECLAIM_NEEDS_QUIESCENCE;
use crate::runtime::transaction::visibility::{
    CommitTimestamp, SelectedVisibility, Visibility,
};
use crate::runtime::transaction::{
    ObjectId, ObjectPayload, ObjectValue, SelectedLoggingScheme, LoggingScheme,
};
use crate::runtime::transaction::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT;
use std::collections::VecDeque;
use std::time::Duration;

/// ParallelSnapshot traces on worker threads, so a GC call may return with no
/// slice while the workers run; under load a fixed call count can run out
/// before marking ends. Bound productive calls instead, and time only a stall
/// (see `GcTestPollBudget`).
fn gc_polls(context: String) -> GcTestPollBudget {
    GcTestPollBudget::new(context, 20_000, TRANSACTION_TEST_GATE_TIMEOUT)
}

/// In-place homes: compaction (moving a home the version store names) waits
/// for the full barrier, so a cycle with something to compact finishes only
/// in a call with no snapshot open.
const IN_PLACE: bool = <SelectedLoggingScheme as LoggingScheme>::IN_PLACE_OBJECTS;

/// Offset builds read old persistent versions through the direct chain, not
/// the visibility's object read used here, so these tests check snapshot
/// reads only in object-table builds.
const OFFSET: bool = crate::runtime::transaction::addressing::SELECTED_IS_OFFSET;

fn collectors() -> impl Iterator<Item = TransactionPersistentCollector> {
    [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ]
    .into_iter()
    .filter(|collector| collector.is_available())
}

struct Fixture {
    _directory: tempfile::TempDir,
    directory: std::path::PathBuf,
    engine: Engine,
    module: Module,
    profile: TransactionComponentConfig,
    store: Store<()>,
    instance: Instance,
    visibility: SelectedVisibility,
}

fn fixture(collector: TransactionPersistentCollector) -> Result<Fixture> {
    let (engine, module) = engine()?;
    let directory = tempfile::tempdir()?;
    let mut profile = file_profile(
        directory.path(),
        TransactionStorageMode::Create { log_blocks: 128 },
    );
    profile.persistent_collector = collector;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(&module, &profile)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 64)?;
    let visibility = store
        .as_context_mut()
        .0
        .transaction_region_runtime()
        .visibility();
    Ok(Fixture {
        directory: directory.path().to_path_buf(),
        _directory: directory,
        engine,
        module,
        profile,
        store,
        instance,
        visibility,
    })
}

fn call(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<()> {
    instance
        .get_typed_func::<(), ()>(&mut *store, name)?
        .call(store, ())
}

fn set(store: &mut Store<()>, instance: &Instance, value: i32) -> Result<()> {
    instance
        .get_typed_func::<i32, ()>(&mut *store, "set")?
        .call(store, value)
}

/// The persistent struct whose first field is `I32(first)`.
fn find_struct(store: &mut Store<()>, first: i32) -> Result<ObjectId> {
    let objects = store.transaction_object_table_mut();
    for id in objects.persistent_object_ids()? {
        if let Some(ObjectPayload::Struct(fields)) = objects.current_payload_snapshot(id)? {
            if fields.first() == Some(&ObjectValue::I32(first)) {
                return Ok(id);
            }
        }
    }
    bail!("no persistent struct with first field {first}")
}

/// `object`'s first field as the snapshot at `ts` reads it.
fn first_at(
    store: &mut Store<()>,
    visibility: &SelectedVisibility,
    ts: CommitTimestamp,
    object: ObjectId,
) -> Result<Option<i32>> {
    let objects = store.transaction_object_table_mut();
    let payload = visibility.read_object(ts, object, || objects.current_payload_snapshot(object))?;
    Ok(match payload {
        Some(ObjectPayload::Struct(fields)) => match fields.first() {
            Some(ObjectValue::I32(value)) => Some(*value),
            _ => None,
        },
        _ => None,
    })
}

fn present(store: &mut Store<()>, object: ObjectId) -> Result<bool> {
    Ok(store
        .transaction_object_table_mut()
        .current_payload_snapshot(object)?
        .is_some())
}

/// Finish one bare snapshot after checking that it still reads `left` as
/// it did when it began.
fn finish_checked(
    store: &mut Store<()>,
    visibility: &SelectedVisibility,
    left: ObjectId,
    (snapshot, expected): (crate::runtime::transaction::visibility::SelectedVisibilitySnapshot, i32),
) -> Result<()> {
    let ts = SelectedVisibility::snapshot_timestamp(&snapshot);
    if !OFFSET {
        assert_eq!(first_at(store, visibility, ts, left)?, Some(expected), "snapshot {ts}");
    }
    visibility.finish_snapshot(snapshot)
}

/// The starvation test: a continuous stream of overlapping snapshots (at
/// every GC call at least one is open, and the oldest is often older than
/// the cycle's E) and commits between calls. The cycle completes within a
/// bound without any call seeing a moment with no snapshot; under in-place
/// homes it may stop only at a compaction that has something to move, which
/// then completes in the first call without snapshots. Every snapshot reads
/// its own version of `left` until it ends; no live object is lost; the
/// collected object's MVCC history went with it, so the first quiescent call
/// afterwards rebases.
#[test]
fn interleaved_gc_completes_under_overlapping_snapshots() -> Result<()> {
    for collector in collectors() {
        let mut f = fixture(collector)?;
        let visibility = f.visibility.clone();
        let runtime = visibility.runtime().clone();
        set(&mut f.store, &f.instance, 1)?;
        let left = find_struct(&mut f.store, 1)?;
        // Garbage with MVCC history: a node created, then unlinked.
        call(&mut f.store, &f.instance, "extra")?;
        let dead = find_struct(&mut f.store, 123)?;
        call(&mut f.store, &f.instance, "clear_extra")?;
        // The garbage's MVCC history in the RAM domains. Offsets keep none
        // of a persistent payload (in-place homes, design 2026-11-20 §2.9):
        // its versions are its home and the home version store's chain,
        // which it lacks too (it was never overwritten).
        let dead_history = runtime.object_version_count_for_test(dead)?;
        let baseline = runtime.coordinator_metadata_for_test()?.baseline_timestamp;
        let before = visibility.gc_snapshot_counters()?;

        let mut value = 1;
        let mut open = VecDeque::new();
        open.push_back((visibility.begin_snapshot()?, value));
        let mut completed = false;
        let mut calls = 0u64;
        let started = Instant::now();
        while calls < 50_000 {
            // Overlap: the next snapshot begins before the oldest ends.
            open.push_back((visibility.begin_snapshot()?, value));
            if open.len() > 2 {
                let oldest = open.pop_front().unwrap();
                finish_checked(&mut f.store, &visibility, left, oldest)?;
            }
            let report = f.store.transaction_persistent_gc(increments())?;
            calls += 1;
            // No rebase beside open snapshots.
            assert_eq!(
                runtime.coordinator_metadata_for_test()?.baseline_timestamp,
                baseline,
                "{collector:?}"
            );
            if report.complete {
                completed = true;
                break;
            }
            if report.transactions_allowed {
                value += 1;
                set(&mut f.store, &f.instance, value)?;
            }
            if (IN_PLACE || RECLAIM_NEEDS_QUIESCENCE)
                && f.store.transaction_state().durable_gc_phase() == "reclaim"
                && visibility.gc_snapshot_counters()?.steps_deferred
                    > before.steps_deferred + 16
            {
                // Waiting for the full barrier (compaction, or reclamation
                // over physical snapshot history): stop the stream.
                if IN_PLACE {
                    assert_eq!(
                        f.store.transaction_state().gc_postmark_for_test().as_deref(),
                        Some("InPlaceCompact"),
                        "{collector:?}: only compaction waits for the full barrier"
                    );
                }
                break;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(900),
                "{collector:?}: cycle stalled under snapshots"
            );
        }
        let under_snapshots = completed;
        if !IN_PLACE && !RECLAIM_NEEDS_QUIESCENCE {
            assert!(completed, "{collector:?}: no completion within {calls} calls");
        }
        while let Some(oldest) = open.pop_front() {
            finish_checked(&mut f.store, &visibility, left, oldest)?;
        }
        if !completed {
            for _ in 0..10_000 {
                if f.store.transaction_persistent_gc(increments())?.complete {
                    completed = true;
                    break;
                }
            }
            assert!(completed, "{collector:?}: no completion after the snapshots ended");
        }
        eprintln!(
            "{collector:?}: completed {} snapshots after {calls} calls",
            if under_snapshots { "under" } else { "after" }
        );

        let counters = visibility.gc_snapshot_counters()?;
        assert!(counters.trace_admissions_with_snapshots > before.trace_admissions_with_snapshots);
        assert!(counters.trace_slices > before.trace_slices);
        assert!(!present(&mut f.store, dead)?, "{collector:?}: garbage survived");
        if !RECLAIM_NEEDS_QUIESCENCE && OFFSET {
            // In-place offsets (Zero offsets need quiescence): collected
            // under the trace admission with no history to drop.
            assert_eq!(dead_history, 0, "{collector:?}: RAM history of a persistent offset payload");
            let homes = f.store.as_context_mut().0.transaction_region_runtime().home_versions().cloned();
            assert_eq!(homes.map_or(0, |homes| homes.chain_len(dead)), 0, "{collector:?}");
        } else if !RECLAIM_NEEDS_QUIESCENCE {
            // Collected under the trace admission, without a rebase. (Zero
            // offsets: collected under the full barrier, whose rebase
            // cleared it.)
            assert!(
                counters.collected_histories_dropped > before.collected_histories_dropped,
                "{collector:?}: {counters:?}"
            );
        }
        assert_eq!(result(&mut f.store, &f.instance, "value")?, value);
        assert_eq!(result(&mut f.store, &f.instance, "alias")?, 1);
        if !OFFSET {
            assert_eq!(first_at(&mut f.store, &visibility, u64::MAX - 1, left)?, Some(value));
        }

        // Quiescent now: a full admission rebases (it validates that every
        // object with history is live) and a whole cycle completes.
        let report = f.store.transaction_persistent_gc(TransactionPersistentGcConfig {
            interleave_transactions: true,
            ..Default::default()
        })?;
        assert!(report.complete, "{collector:?}");
        assert!(runtime.coordinator_metadata_for_test()?.baseline_timestamp > baseline);
        assert_eq!(result(&mut f.store, &f.instance, "value")?, value);
    }
    Ok(())
}

/// Rule `Reclaim`: a snapshot older than E keeps every reclaiming step
/// waiting; snapshots at or after E do not. The old snapshot can still read
/// an object that is garbage at E, and the object is still present, until
/// it ends.
#[test]
fn interleaved_gc_reclamation_waits_for_snapshots_older_than_e() -> Result<()> {
    for collector in collectors() {
        let mut f = fixture(collector)?;
        let visibility = f.visibility.clone();
        call(&mut f.store, &f.instance, "extra")?;
        let node = find_struct(&mut f.store, 123)?;
        // The old snapshot reaches `node`; E (the first call's cut) does not.
        let old = visibility.begin_snapshot()?;
        let old_ts = SelectedVisibility::snapshot_timestamp(&old);
        call(&mut f.store, &f.instance, "clear_extra")?;
        set(&mut f.store, &f.instance, 5)?;

        let mut newer = None;
        let mut deferred_polls = 0;
        let mut polls = gc_polls(format!("{collector:?}: reclamation waits"));
        loop {
            // A snapshot at or after E, rotated: never blocks reclamation.
            if let Some(snapshot) = newer.take() {
                visibility.finish_snapshot(snapshot)?;
            }
            newer = Some(visibility.begin_snapshot()?);
            let deferred = visibility.gc_snapshot_counters()?.steps_deferred;
            let report = f.store.transaction_persistent_gc(increments())?;
            polls.observe(report.clone())?;
            assert!(!report.complete, "{collector:?}: reclaimed beside a pre-E snapshot");
            if visibility.gc_snapshot_counters()?.steps_deferred > deferred {
                deferred_polls += 1;
                assert_eq!(f.store.transaction_state().durable_gc_phase(), "reclaim");
                if deferred_polls == 8 {
                    break;
                }
            }
            polls.pending()?;
        }
        assert_eq!(deferred_polls, 8, "{collector:?}: reclamation never waited");
        assert!(present(&mut f.store, node)?, "{collector:?}");
        if !OFFSET {
            assert_eq!(first_at(&mut f.store, &visibility, old_ts, node)?, Some(123));
        }
        visibility.finish_snapshot(old)?;

        let mut completed = false;
        for _ in 0..20_000 {
            if f.store.transaction_persistent_gc(increments())?.complete {
                completed = true;
                break;
            }
        }
        if let Some(snapshot) = newer.take() {
            visibility.finish_snapshot(snapshot)?;
        }
        if !completed {
            // In-place compaction (or physical snapshot history) waits for
            // the newer snapshot too.
            assert!(IN_PLACE || RECLAIM_NEEDS_QUIESCENCE, "{collector:?}");
            for _ in 0..20_000 {
                if f.store.transaction_persistent_gc(increments())?.complete {
                    completed = true;
                    break;
                }
            }
        }
        assert!(completed, "{collector:?}");
        assert!(!present(&mut f.store, node)?, "{collector:?}");
        assert_eq!(result(&mut f.store, &f.instance, "value")?, 5);
        assert_eq!(result(&mut f.store, &f.instance, "alias")?, 1);
    }
    Ok(())
}

/// Rule `Capture`: an E cut needs no pending commit. A cycle does not start
/// beside one; marking that already started continues beside one; a trace
/// admission keeps new commits out for the call but lets snapshots begin.
#[test]
fn interleaved_gc_capture_waits_for_pending_commits() -> Result<()> {
    let collector = collectors().next().context("no interleaved collector")?;
    let mut f = fixture(collector)?;
    let runtime = f.visibility.runtime().clone();
    let snapshot = f.visibility.begin_snapshot()?;
    let (_commit, mut pending) = runtime.begin_pending_commit()?;
    let error = f.store.transaction_persistent_gc(increments()).unwrap_err();
    assert!(format!("{error:#}").contains("MVCC commits are pending"), "{error:#}");
    assert_eq!(f.store.transaction_state().durable_gc_phase(), "idle");
    pending.abort()?;
    drive_open(&mut f.store)?;
    let (_commit, mut pending) = runtime.begin_pending_commit()?;
    let report = f.store.transaction_persistent_gc(increments())?;
    assert!(!report.complete);
    pending.abort()?;
    f.visibility.finish_snapshot(snapshot)?;
    for _ in 0..20_000 {
        if f.store.transaction_persistent_gc(increments())?.complete {
            return Ok(());
        }
    }
    bail!("cycle did not complete")
}

/// A crash in the middle of a cycle that ran with a snapshot open: once
/// during marking, once while reclamation waited for a pre-E snapshot. No
/// snapshot survives the reopen; the recovered or recaptured cycle completes
/// and nothing live is lost.
#[test]
fn interleaved_gc_with_open_snapshot_survives_reopen() -> Result<()> {
    for collector in collectors() {
        for stop_at in ["mark", "reclaim"] {
            let mut f = fixture(collector)?;
            let visibility = f.visibility.clone();
            call(&mut f.store, &f.instance, "extra")?;
            let old = visibility.begin_snapshot()?;
            call(&mut f.store, &f.instance, "clear_extra")?;
            set(&mut f.store, &f.instance, 9)?;
            let mut reached = false;
            let mut polls = gc_polls(format!("{collector:?}: drive to {stop_at}"));
            loop {
                let report = f.store.transaction_persistent_gc(increments())?;
                polls.observe(report.clone())?;
                if f.store.transaction_state().durable_gc_phase() == stop_at {
                    reached = true;
                    break;
                }
                if report.complete {
                    break;
                }
                polls.pending()?;
            }
            assert!(reached, "{collector:?}: never reached {stop_at}");
            // The process dies with the snapshot open.
            drop(old);
            drop(f.store);

            let mut profile = f.profile;
            profile.storage = file_profile(&f.directory, TransactionStorageMode::Open).storage;
            let mut store = Store::new(&f.engine, ());
            store.configure_transaction_components(&f.module, &profile)?;
            // The interrupted cycle must finish before the module can mutate;
            // the poll budget fails the test if it stalls.
            let mut polls = gc_polls(format!("{collector:?} {stop_at}: recovered cycle"));
            loop {
                let report = store.transaction_persistent_gc(increments())?;
                polls.observe(report.clone())?;
                if report.complete {
                    break;
                }
                polls.pending()?;
            }
            let instance = Instance::new(&mut store, &f.module, &[])?;
            assert_eq!(result(&mut store, &instance, "value")?, 9);
            assert_eq!(result(&mut store, &instance, "alias")?, 1);
        }
    }
    Ok(())
}
