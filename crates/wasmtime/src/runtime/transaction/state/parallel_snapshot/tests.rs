use super::*;
use crate::{
    Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionPersistentGcSchedule, TransactionStorageConfig, TransactionStorageMode,
};
use std::cell::RefCell;
use std::time::{Duration, Instant};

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
            receive.recv_timeout(Duration::from_secs(5)).unwrap(),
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
        queue.discover(1);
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
            assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap(), None);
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
}

pub(super) fn take_probe() -> Option<Arc<WorkerProbe>> {
    PROBE.with(|slot| slot.borrow_mut().take())
}

impl WorkerProbe {
    pub(super) fn claimed(&self, queue: &MarkQueue, object: u64) {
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
#[cfg(not(feature = "transaction-gc-offset-moving"))]
fn parallel_gc_workers_overlap_commits_and_recover_the_latest_graph() -> Result<()> {
    verify_overlapping_workers(TraceEnd::Apply)
}

#[test]
#[cfg(not(feature = "transaction-gc-offset-moving"))]
fn parallel_gc_held_workers_allow_more_than_ten_thousand_zero_work_polls() -> Result<()> {
    verify_overlapping_workers(TraceEnd::HeldPolls)
}

#[test]
#[cfg(not(feature = "transaction-gc-offset-moving"))]
fn parallel_gc_dropping_store_joins_workers_before_reopen() -> Result<()> {
    verify_overlapping_workers(TraceEnd::Drop)
}

#[test]
#[cfg(not(feature = "transaction-gc-offset-moving"))]
fn parallel_gc_rejects_prepared_marks_from_another_manifest() -> Result<()> {
    verify_overlapping_workers(TraceEnd::Stale)
}

#[cfg(not(feature = "transaction-gc-offset-moving"))]
#[derive(Clone, Copy, Eq, PartialEq)]
enum TraceEnd {
    Apply,
    HeldPolls,
    Drop,
    Stale,
}

#[cfg(not(feature = "transaction-gc-offset-moving"))]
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
    let deadline = Instant::now() + Duration::from_secs(10);
    while probe.active.lock().unwrap().len() < 2 {
        let progress = store.transaction_persistent_gc(gc)?;
        assert!(!progress.complete);
        ensure!(
            Instant::now() < deadline,
            "two marker jobs never overlapped"
        );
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
        let deadline = Instant::now() + Duration::from_secs(30);
        for poll in 0..10001 {
            let progress = store.transaction_persistent_gc(gc)?;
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
            ensure!(
                Instant::now() < deadline,
                "held worker poll deadline at {poll}"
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
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let progress = store.transaction_persistent_gc(gc)?;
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
            ensure!(Instant::now() < deadline, "E completion stalled");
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
        assert!(store.transaction_persistent_gc(gc)?.complete);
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
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = store.poll_transaction_persistent_gc()?;
        ensure!(status.last_error.is_none(), "{status:?}");
        if status.completed_cycles == 1 {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "parallel automatic collection stalled"
        );
        thread::yield_now();
    }
    Ok(())
}
