use super::*;
use crate::runtime::transaction::gc_test_support::{GC_TEST_STALL_TIMEOUT, GcTestPollBudget};
use crate::runtime::transaction::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT;
use crate::{
    Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionPersistentGcSchedule, TransactionStorageConfig, TransactionStorageMode,
};
use std::cell::RefCell;
use std::time::{Duration, Instant};

/// Productive collector calls one wait below may observe: the bound on
/// progress, which load does not change. Measured alone on Selene: at most 29
/// (the automatic cycle; 5 to the overlap, 2 to E completion). Time bounds
/// only a stall (see `GcTestPollBudget`): a 10 s bound on a whole wait for the
/// markers failed on a loaded host.
const PARALLEL_PRODUCTIVE_LIMIT: u64 = 4096;

fn parallel_polls(context: &str) -> GcTestPollBudget {
    GcTestPollBudget::new(
        context.into(),
        PARALLEL_PRODUCTIVE_LIMIT,
        GC_TEST_STALL_TIMEOUT,
    )
}

#[test]
fn batch_final_publication_keeps_children_owned_and_wakes_sleepers() {
    let queue = MarkQueue::default();
    queue.publish_batch(&mut vec![1], false);
    assert_eq!(queue.claim(), Some(1));
    let (send, receive) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        let queue = &queue;
        scope.spawn(move || {
            let claimed = queue.claim();
            send.send(claimed).unwrap();
            if claimed.is_some() {
                queue.publish_batch(&mut vec![], true);
            }
        });
        assert!(receive.recv_timeout(Duration::from_millis(20)).is_err());
        queue.publish_batch(&mut vec![3, 2, 3, 2], true);
        assert_eq!(
            receive.recv_timeout(TRANSACTION_TEST_GATE_TIMEOUT).unwrap(),
            Some(2)
        );
    });
    assert_eq!(queue.claim(), Some(3));
    queue.publish_batch(&mut vec![], true);
    assert_eq!(queue.claim(), None);
    let state = queue.state.lock().unwrap();
    assert_eq!(state.seen, BTreeSet::from([1, 2, 3]));
    assert_eq!(state.active, 0);
}

#[test]
fn empty_final_batch_and_cancellation_wake_waiting_workers() {
    for cancel in [false, true] {
        let queue = MarkQueue::default();
        queue.publish_batch(&mut vec![1], false);
        assert_eq!(queue.claim(), Some(1));
        let (send, receive) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            let queue = &queue;
            scope.spawn(move || send.send(queue.claim()).unwrap());
            assert!(receive.recv_timeout(Duration::from_millis(20)).is_err());
            if cancel {
                queue.cancel();
            } else {
                queue.publish_batch(&mut vec![], true);
            }
            assert_eq!(
                receive.recv_timeout(TRANSACTION_TEST_GATE_TIMEOUT).unwrap(),
                None
            );
        });
    }
}

thread_local! {
    static PROBE: RefCell<Option<Arc<WorkerProbe>>> = const { RefCell::new(None) };
}

#[derive(Debug, Default)]
pub(super) struct WorkerProbe {
    active: Mutex<BTreeSet<u64>>,
    release: AtomicBool,
    wake: Condvar,
    /// Hold only these objects (default: every claim is held).
    hold_only: Mutex<Option<BTreeSet<u64>>>,
    /// Fail every claim instead (a worker error).
    fail: AtomicBool,
}

pub(super) fn take_probe() -> Option<Arc<WorkerProbe>> {
    PROBE.with(|slot| slot.borrow_mut().take())
}

impl WorkerProbe {
    pub(super) fn claimed(&self, queue: &MarkQueue, object: u64) -> Result<()> {
        if self.fail.load(Ordering::Acquire) {
            bail!("injected parallel GC worker failure at object {object}");
        }
        if let Some(only) = &*self.hold_only.lock().unwrap() {
            if !only.contains(&object) {
                return Ok(());
            }
        }
        let mut active = self.active.lock().unwrap();
        active.insert(object);
        self.wake.notify_all();
        while !self.release.load(Ordering::Acquire) && !queue.cancelled() {
            // Cancellation must also let Store teardown finish on a failed test.
            active = self
                .wake
                .wait_timeout(active, Duration::from_millis(10))
                .unwrap()
                .0;
        }
        Ok(())
    }

    fn release(&self) {
        let _active = self.active.lock().unwrap();
        self.release.store(true, Ordering::Release);
        self.wake.notify_all();
    }
}

fn setup(mode: TransactionStorageMode, directory: &std::path::Path) -> TransactionComponentConfig {
    let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode,
    });
    profile.persistent_collector = TransactionPersistentCollector::ParallelSnapshot;
    profile
}

#[test]
fn parallel_gc_workers_overlap_commits_and_recover_the_latest_graph() -> Result<()> {
    verify_overlapping_workers(TraceEnd::Apply)
}

#[test]
fn parallel_gc_held_workers_allow_more_than_ten_thousand_zero_work_polls() -> Result<()> {
    verify_overlapping_workers(TraceEnd::HeldPolls)
}

#[test]
fn parallel_gc_dropping_store_joins_workers_before_reopen() -> Result<()> {
    verify_overlapping_workers(TraceEnd::Drop)
}

#[test]
fn parallel_gc_rejects_prepared_marks_from_another_manifest() -> Result<()> {
    verify_overlapping_workers(TraceEnd::Stale)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum TraceEnd {
    Apply,
    HeldPolls,
    Drop,
    Stale,
}

fn verify_overlapping_workers(end: TraceEnd) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(
        &engine,
        r#"(module
        (type $N (tstruct (field $value (mut i32)) (field $next (mut (tref null $N)))))
        (pglobal $a (mut (tref null $N)) (tref.null $N))
        (pglobal $b (mut (tref null $N)) (tref.null $N))
        (tfunc (export "seed")
            (tglobal.set $a (tstruct.new $N (i32.const 10)
                (tstruct.new $N (i32.const 4) (tref.null $N))))
            (tglobal.set $b (tstruct.new $N (i32.const 20) (tglobal.get $a))))
        (tfunc (export "replace")
            (tglobal.set $a (tstruct.new $N (i32.const 30) (tglobal.get $b))))
        (tfunc (export "abort")
            (tstruct.set $N $value (tref.cast_write (tglobal.get $b)) (i32.const 99))
            unreachable)
        (tfunc (export "sum") (result i32)
            (i32.add
                (tstruct.get $N $value (tref.cast_read (tglobal.get $a)))
                (tstruct.get $N $value (tref.cast_read
                    (tstruct.get $N $next (tref.cast_read (tglobal.get $a))))))))"#,
    )?;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &setup(
            TransactionStorageMode::Create { log_blocks: 128 },
            dir.path(),
        ),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;

    let probe = Arc::new(WorkerProbe::default());
    PROBE.with(|slot| *slot.borrow_mut() = Some(probe.clone()));
    let mut gc = TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(1),
        ..Default::default()
    };
    let mut polls = parallel_polls("two marker jobs overlap");
    while probe.active.lock().unwrap().len() < 2 {
        let progress = store.transaction_persistent_gc(gc)?;
        polls
            .observe(progress.clone())
            .context("two marker jobs never overlapped")?;
        assert!(!progress.complete);
        thread::yield_now();
    }
    if end == TraceEnd::HeldPolls {
        let expected_epoch = store
            .transaction_state()
            .paged_gc
            .as_ref()
            .unwrap()
            .collector
            .epoch();
        // The poll count is the test's; load slows each poll, so time bounds
        // only one poll's wait (a 30 s bound on all of them could fail).
        let mut last_poll = Instant::now();
        for poll in 0..10001 {
            let progress = store.transaction_persistent_gc(gc)?;
            ensure!(
                last_poll.elapsed() < GC_TEST_STALL_TIMEOUT,
                "held worker poll {poll} stalled"
            );
            last_poll = Instant::now();
            assert_eq!(
                progress.epoch, expected_epoch,
                "held worker changed cycle at poll {poll}"
            );
            assert!(!progress.complete, "held worker completed at poll {poll}");
            assert_eq!(
                progress.slices, 0,
                "held worker spent slices at poll {poll}"
            );
            assert_eq!(progress.durable_batches, 0);
            assert!(progress.transactions_allowed);
            assert!(
                store
                    .transaction_state()
                    .parallel_trace_waiting_report(gc)
                    .is_some()
            );
            assert!(
                store
                    .transaction_state()
                    .shared_region_runtime_for_publication()
                    .unwrap()
                    .begin_user_transaction_region()
                    .is_ok()
            );
            thread::yield_now();
        }
    }
    let progress = store.transaction_persistent_gc(gc)?;
    assert!(progress.transactions_allowed);
    assert_eq!(progress.slices, 0);
    assert_eq!(progress.durable_batches, 0);
    instance
        .get_typed_func::<(), ()>(&mut store, "replace")?
        .call(&mut store, ())?;
    assert!(
        instance
            .get_typed_func::<(), ()>(&mut store, "abort")?
            .call(&mut store, ())
            .is_err()
    );
    let sum = instance.get_typed_func::<(), i32>(&mut store, "sum")?;
    assert_eq!(sum.call(&mut store, ())?, 50);
    if end != TraceEnd::Drop {
        probe.release();
        let mut polls = parallel_polls("E completion");
        loop {
            let progress = store.transaction_persistent_gc(gc)?;
            polls
                .observe(progress.clone())
                .context("E completion stalled")?;
            assert!(!progress.complete);
            let cycle = store.transaction_state_mut().paged_gc.as_mut().unwrap();
            if cycle.collector.complete() {
                assert!(cycle.closing.is_none());
                let selected = cycle.collector.manifest_ref().unwrap();
                let trace = cycle.parallel_trace.as_mut().unwrap();
                assert_eq!(trace.completed_e, Some(selected));
                if end == TraceEnd::Stale {
                    trace.completed_e.as_mut().unwrap().sequence = selected.sequence + 1;
                }
                break;
            }
            thread::yield_now();
        }
        assert!(!store.transaction_persistent_gc(gc)?.complete);
        let cycle = store.transaction_state().paged_gc.as_ref().unwrap();
        assert!(cycle.parallel_trace.is_none());
        assert_eq!(
            cycle
                .closing
                .as_ref()
                .unwrap()
                .gathering_from_storage_for_test(),
            end == TraceEnd::Stale,
        );
        gc.max_slices = None;
        let done = store.transaction_persistent_gc(gc)?;
        assert!(done.complete);
        // Offset-moving: the completed interleaved cycle ends with the moving
        // epoch (`MOVING_EPOCH`), after commits overlapped the markers.
        // Plain offsets certify survivors in place and copy nothing.
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            assert_eq!(
                done.copied_objects > 0,
                TransactionPersistentCollector::ParallelSnapshot.runs_moving_epoch(),
                "{done:?}"
            );
        }
        assert_eq!(sum.call(&mut store, ())?, 50);
    }
    // In the cancellation case the probe never opens. Dropping the Store must
    // cancel and join both claimed jobs before releasing the storage owner.
    drop(store);

    let mut store = Store::new(&engine, ());
    if TransactionPersistentCollector::RetainedGraph.is_available() {
        let mut wrong = setup(TransactionStorageMode::Open, dir.path());
        wrong.persistent_collector = TransactionPersistentCollector::RetainedGraph;
        let error = store
            .configure_transaction_components(&module, &wrong)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("persistent GC recovery format mismatch")
        );
    }
    store.configure_transaction_components(
        &module,
        &setup(TransactionStorageMode::Open, dir.path()),
    )?;
    if end == TraceEnd::Drop {
        gc.max_slices = None;
        assert!(store.transaction_persistent_gc(gc)?.complete);
    }
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "sum")?
            .call(&mut store, ())?,
        50
    );
    store.set_transaction_persistent_gc_schedule(Some(TransactionPersistentGcSchedule {
        gc: TransactionPersistentGcConfig {
            interleave_transactions: true,
            max_slices: Some(8),
            ..Default::default()
        },
        interval_calls: 0,
        ..Default::default()
    }))?;
    store.request_transaction_persistent_gc()?;
    let mut polls = parallel_polls("parallel automatic collection");
    let mut maintenance = None;
    loop {
        let status = store.poll_transaction_persistent_gc()?;
        ensure!(status.last_error.is_none(), "{status:?}");
        if status.completed_cycles == 1 {
            break;
        }
        // Only a new maintenance call's report is this poll's progress.
        let report = (maintenance != Some(status.maintenance_calls))
            .then(|| status.last_report.clone())
            .flatten()
            .unwrap_or_default();
        maintenance = Some(status.maintenance_calls);
        polls
            .observe(report)
            .context("parallel automatic collection stalled")?;
        thread::yield_now();
    }
    Ok(())
}

#[cfg(feature = "transaction-gc-offset-moving")]
mod offset_moving;

/// The lost-object race under ParallelSnapshot: a worker is held after
/// claiming `a`, another scans `c` (null), the mutator moves the only pointer
/// to `b` from `a` into `c` and commits in place, and the held worker resumes.
#[cfg(all(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    not(feature = "transaction-gc-offset-moving")
))]
mod in_place_race {
    use super::*;
    use crate::runtime::transaction::in_place_gc_tests::*;
    use std::sync::atomic::Ordering;

    fn race(bypass: bool) -> Result<(Outcome, crate::runtime::transaction::home_versions::HomeStoreCountersSnapshot)> {
        let mut race = create_race(TransactionPersistentCollector::ParallelSnapshot)?;
        let probe = Arc::new(WorkerProbe::default());
        *probe.hold_only.lock().unwrap() = Some(BTreeSet::from([race.a.object_index]));
        PROBE.with(|slot| *slot.borrow_mut() = Some(probe.clone()));
        let gc = TransactionPersistentGcConfig {
            interleave_transactions: true,
            max_slices: Some(1),
            ..Default::default()
        };
        let mut polls = parallel_polls("the race reaches the move");
        while !probe.active.lock().unwrap().contains(&race.a.object_index) {
            let report = race.store.transaction_persistent_gc(gc)?;
            polls
                .observe(report.clone())
                .context("a worker never claimed a")?;
            assert!(!report.complete);
            thread::yield_now();
        }
        let trace = e_trace(&race.store).context("the cycle's view reads E through the store")?;
        if bypass {
            bypass_switch(&race.store)
                .context("bypass switch")?
                .store(true, Ordering::Release);
        }
        while !trace.scanned.lock().unwrap().contains(&race.c.object_index) {
            let report = race.store.transaction_persistent_gc(gc)?;
            polls
                .observe(report.clone())
                .context("c was never scanned")?;
            assert!(!report.complete && report.transactions_allowed);
            thread::yield_now();
        }
        ensure!(
            !trace.touched.lock().unwrap().contains(&race.a.object_index),
            "a was scanned before the move"
        );
        call0(&mut race.store, &race.instance, "move")?;
        probe.release();
        let outcome = finish_and_inspect(&mut race, gc)?;
        let counters = counters(&race.store);
        Ok((outcome, counters))
    }

    #[test]
    fn parallel_snapshot_marker_keeps_the_object_moved_under_it() -> Result<()> {
        let (outcome, counters) = race(false)?;
        ensure!(outcome.error.is_none(), "cycle failed: {:?}", outcome.error);
        ensure!(
            outcome.survived(),
            "b lost: completed={} value={:?} exists={}",
            outcome.completed,
            outcome.b_value,
            outcome.b_exists
        );
        assert_moved_under_pin_counters(&counters);
        assert_eq!(counters.chains_resident, 0);
        assert_eq!(counters.preimage_entries, 0);
        assert_eq!(counters.preimage_bytes_held, 0);
        Ok(())
    }

    /// Redo: the move committed before E, half installed when the held worker
    /// resumes (see `in_place_gc_tests::redo`).
    #[cfg(all(
        feature = "transaction-logging-redo",
        not(feature = "transaction-mvcc")
    ))]
    fn pre_e_race(bypass: bool) -> Result<Outcome> {
        let mut race = create_race(TransactionPersistentCollector::ParallelSnapshot)?;
        redo::early_pin_and_move(&mut race)?;
        let probe = Arc::new(WorkerProbe::default());
        // Both a and c are held after being claimed, so neither body is read
        // before the homes are in their half-installed state.
        *probe.hold_only.lock().unwrap() =
            Some(BTreeSet::from([race.a.object_index, race.c.object_index]));
        PROBE.with(|slot| *slot.borrow_mut() = Some(probe.clone()));
        let gc = TransactionPersistentGcConfig {
            interleave_transactions: true,
            max_slices: Some(1),
            ..Default::default()
        };
        let mut polls = parallel_polls("workers claim a and c");
        while {
            let active = probe.active.lock().unwrap();
            !(active.contains(&race.a.object_index) && active.contains(&race.c.object_index))
        } {
            let report = race.store.transaction_persistent_gc(gc)?;
            polls
                .observe(report.clone())
                .context("workers never claimed a and c")?;
            assert!(!report.complete);
            thread::yield_now();
        }
        if bypass {
            bypass_switch(&race.store)
                .context("bypass switch")?
                .store(true, Ordering::Release);
        }
        let a = race.a;
        redo::release_early_pin_and_install_only(&mut race, a)?;
        probe.release();
        finish_and_inspect(&mut race, gc)
    }

    #[cfg(all(
        feature = "transaction-logging-redo",
        not(feature = "transaction-mvcc")
    ))]
    #[test]
    fn parallel_snapshot_marker_sees_the_image_committed_before_e() -> Result<()> {
        let outcome = pre_e_race(false)?;
        ensure!(outcome.error.is_none(), "cycle failed: {:?}", outcome.error);
        ensure!(outcome.survived(), "b lost: {:?}", outcome.b_value);
        Ok(())
    }

    #[cfg(all(
        feature = "transaction-logging-redo",
        not(feature = "transaction-mvcc")
    ))]
    #[test]
    fn parallel_snapshot_marker_reading_homes_loses_the_pre_e_image() -> Result<()> {
        let outcome = pre_e_race(true)?;
        eprintln!(
            "redo parallel bypass: completed={} b_value={:?} b_exists={} error={:?}",
            outcome.completed, outcome.b_value, outcome.b_exists, outcome.error
        );
        ensure!(
            !outcome.survived(),
            "the bypassed marker should lose b under this schedule (or be caught)"
        );
        Ok(())
    }

    #[cfg(feature = "transaction-logging-undo")]
    #[test]
    fn parallel_snapshot_marker_reading_homes_loses_the_object() -> Result<()> {
        let (outcome, _) = race(true)?;
        ensure!(
            !outcome.survived(),
            "the bypassed marker should lose b under this schedule (or be caught)"
        );
        eprintln!(
            "parallel bypass: completed={} b_value={:?} b_exists={} error={:?}",
            outcome.completed, outcome.b_value, outcome.b_exists, outcome.error
        );
        Ok(())
    }

    /// Crash while workers are marking: the E versions lived in the discarded
    /// RAM store, so reopen abandons the cycle (counted) and a fresh one
    /// completes with every live object.
    #[test]
    fn parallel_snapshot_crash_mid_marking_reopen_abandons_the_cycle() -> Result<()> {
        let collector = TransactionPersistentCollector::ParallelSnapshot;
        let mut race = create_race(collector)?;
        let probe = Arc::new(WorkerProbe::default());
        PROBE.with(|slot| *slot.borrow_mut() = Some(probe.clone()));
        let gc = TransactionPersistentGcConfig {
            interleave_transactions: true,
            max_slices: Some(1),
            ..Default::default()
        };
        let mut polls = parallel_polls("a worker claims an object");
        while probe.active.lock().unwrap().is_empty() {
            let report = race.store.transaction_persistent_gc(gc)?;
            polls
                .observe(report.clone())
                .context("no worker claimed an object")?;
            assert!(!report.complete);
            thread::yield_now();
        }
        call0(&mut race.store, &race.instance, "move")?;
        let Race { store, engine, module, dir, b, instance, _guard, .. } = race;
        // Dropping the Store cancels and joins the held workers.
        drop((store, instance));
        let (mut store, instance) = reopen(&engine, &module, &dir, collector)?;
        let c = counters(&store);
        assert_eq!(c.gc_progress_lost_on_crash, 1, "{c:?}");
        let mut polls = parallel_polls("the fresh cycle");
        loop {
            let report = store.transaction_persistent_gc(gc)?;
            polls
                .observe(report.clone())
                .context("the fresh cycle never completed")?;
            if report.complete {
                break;
            }
            thread::yield_now();
        }
        assert_eq!(call_i(&mut store, &instance, "b")?, 7);
        assert!(live_ids(&store)?.contains(&b.object_index));
        assert_eq!(runtime(&store).gc_e_pin_stamp(), None);
        Ok(())
    }
}

/// A worker error ends the trace, not the cycle. Joining the workers for a
/// relocation (`PersistentCollector::quiesce_for_relocation`) reports the
/// error and drops the failed trace, so the next call traces again from the
/// same roots and completes; a kept trace has no job and no marks, and the
/// next call would fail with "parallel GC result missing".
#[test]
fn parallel_gc_worker_error_leaves_no_dead_trace() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(
        &engine,
        r#"(module
        (type $N (tstruct (field $value (mut i32)) (field $next (mut (tref null $N)))))
        (pglobal $a (mut (tref null $N)) (tref.null $N))
        (tfunc (export "seed")
            (tglobal.set $a (tstruct.new $N (i32.const 10)
                (tstruct.new $N (i32.const 4) (tref.null $N)))))
        (tfunc (export "sum") (result i32)
            (i32.add
                (tstruct.get $N $value (tref.cast_read (tglobal.get $a)))
                (tstruct.get $N $value (tref.cast_read
                    (tstruct.get $N $next (tref.cast_read (tglobal.get $a))))))))"#,
    )?;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &setup(
            TransactionStorageMode::Create { log_blocks: 128 },
            dir.path(),
        ),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;

    let probe = Arc::new(WorkerProbe::default());
    probe.fail.store(true, Ordering::Release);
    PROBE.with(|slot| *slot.borrow_mut() = Some(probe.clone()));
    let mut gc = TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(1),
        ..Default::default()
    };
    let started = |store: &Store<()>| {
        store
            .transaction_state()
            .paged_gc
            .as_ref()
            .is_some_and(|cycle| cycle.parallel_trace.is_some())
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !started(&store) {
        assert!(!store.transaction_persistent_gc(gc)?.complete);
        ensure!(
            Instant::now() < deadline,
            "the parallel trace never started"
        );
    }
    // `ParallelSnapshot::quiesce_for_relocation`'s body.
    let error = store
        .transaction_state_mut()
        .paged_gc
        .as_mut()
        .unwrap()
        .join_parallel_trace_for_relocation()
        .expect_err("the workers failed");
    assert!(
        format!("{error:?}").contains("injected parallel GC worker failure"),
        "{error:?}"
    );
    assert!(
        store.transaction_state().paged_gc.is_some(),
        "the cycle outlives its trace"
    );
    assert!(!started(&store), "the failed trace was kept");

    gc.max_slices = None;
    let done = store.transaction_persistent_gc(gc)?;
    assert!(done.complete, "{done:?}");
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "sum")?
            .call(&mut store, ())?,
        14
    );
    Ok(())
}
