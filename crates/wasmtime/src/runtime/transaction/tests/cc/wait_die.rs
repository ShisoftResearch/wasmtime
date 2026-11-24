use super::*;

#[test]
fn shared_runtime_wait_die_would_wait_does_not_conflict_abort_owner() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    runtime
        .acquire_granule_write_for_test(younger, granule, 0)
        .unwrap();
    let action = runtime
        .acquire_granule_write_for_test(older, granule, 0)
        .unwrap();

    assert_eq!(
        action,
        super::super::super::concurrency::TransactionConflictAction::WouldWait(younger)
    );
    assert!(
        !runtime
            .take_conflict_aborted_transaction_for_test(younger)
            .unwrap()
    );
}

#[test]
fn wait_die_older_requester_would_wait_for_younger_owner() {
    let mut policy = WaitDie::default();
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let granule = textbook_granule(7);

    policy.acquire_write_for_test(younger, granule, 3).unwrap();
    let action = policy.acquire_write(older, granule, 3).unwrap();

    assert_eq!(action, super::super::super::concurrency::TransactionConflictAction::WouldWait(younger));
    assert_eq!(policy.owner_for_test(granule), Some(younger));
}

#[test]
fn wait_die_younger_requester_dies_against_older_owner() {
    let mut policy = WaitDie::default();
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let granule = textbook_granule(7);

    policy.acquire_write_for_test(older, granule, 3).unwrap();
    assert_eq!(
        policy.acquire_write_result_for_test(younger, granule, 3),
        Err(WaitDieConflictKindForTest::WriteOwnedByOther)
    );
    assert_eq!(
        policy.record_read_result_for_test(younger, granule, 3),
        Err(WaitDieConflictKindForTest::ReadOwnedByOther)
    );
    assert_eq!(policy.owner_for_test(granule), Some(older));
}

#[test]
fn wait_die_writers_respect_read_locks() {
    let mut policy = WaitDie::default();
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let granule = textbook_granule(7);

    policy.record_read_for_test(older, granule, 3).unwrap();
    policy.record_read_for_test(younger, granule, 3).unwrap();
    // A younger writer dies against the older reader...
    assert_eq!(
        policy.acquire_write_result_for_test(younger, granule, 3),
        Err(WaitDieConflictKindForTest::WriteReadLockedByOther)
    );
    // ...and an older writer waits for the younger reader.
    assert_eq!(
        policy.acquire_write_result_for_test(older, granule, 3),
        Ok(super::super::super::concurrency::TransactionConflictAction::WouldWait(younger))
    );
    assert_eq!(policy.owner_for_test(granule), None);
}

#[test]
fn wait_die_restarted_transaction_keeps_its_priority() {
    let mut policy = WaitDie::default();
    let original = TransactionId::from_raw(1);
    let holder = TransactionId::from_raw(2);
    let restart = TransactionId::from_raw(3);
    let granule = textbook_granule(7);

    policy.acquire_write_for_test(holder, granule, 3).unwrap();
    // Without its original timestamp the restart is younger and dies...
    assert_eq!(
        policy.acquire_write_result_for_test(restart, granule, 3),
        Err(WaitDieConflictKindForTest::WriteOwnedByOther)
    );
    // ...with it, it is older and waits.
    policy.timestamps_for_test().register(restart, original);
    assert_eq!(
        policy.acquire_write_result_for_test(restart, granule, 3),
        Ok(super::super::super::concurrency::TransactionConflictAction::WouldWait(holder))
    );
}

#[test]
fn wait_die_rejects_write_after_stale_read_version() {
    let mut policy = WaitDie::default();
    let transaction = TransactionId::from_raw(1);
    let granule = textbook_granule(0);

    policy
        .record_read_for_test(transaction, granule, 7)
        .unwrap();
    assert_eq!(
        policy.acquire_write_result_for_test(transaction, granule, 8),
        Err(WaitDieConflictKindForTest::WriteVersionMismatch)
    );
}

#[test]
fn wait_die_validates_read_versions_at_commit() {
    let mut policy = WaitDie::default();
    let reader = TransactionId::from_raw(1);
    let granule = textbook_granule(0);

    policy.record_read_for_test(reader, granule, 7).unwrap();
    assert_eq!(
        policy.validate_read_result_for_test(reader, granule, 8),
        Err(WaitDieConflictKindForTest::ReadVersionMismatch)
    );
}

#[test]
fn selected_concurrency_control_uses_wait_die_would_wait_semantics() {
    let mut policy = ConcurrencyControlState::for_config(TransactionConcurrencyPolicy::WaitDie).unwrap();
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy.acquire_granule_write(younger, granule, 0).unwrap();
    let action = policy.acquire_granule_write(older, granule, 0).unwrap();

    assert_eq!(
        action,
        super::super::super::concurrency::TransactionConflictAction::WouldWait(younger)
    );
    assert_eq!(policy.owner_for_granule(granule), Some(younger));
}

// ---- Liveness: a waiting request is queued (2026-11-23) ----
//
// Without the queue, an older writer waiting for younger readers to drain
// never got the lock while younger transactions kept taking read locks: a
// younger reader dies when it tries to write, restarts, and reads again
// before the woken older writer retries (TLA+ `wait_die_shared_lock_liveness`,
// case `wd_unqueued`). The cc-bench file-backed hot-key cell starved that way.

#[test]
fn wait_die_queued_older_writer_refuses_younger_new_readers() {
    use super::super::super::concurrency::TransactionConflictAction::{Continue, WouldWait};
    let mut policy = WaitDie::default();
    let (older, younger, newcomer) = (
        TransactionId::from_raw(1),
        TransactionId::from_raw(2),
        TransactionId::from_raw(3),
    );
    let granule = textbook_granule(7);

    policy.record_read_for_test(older, granule, 3).unwrap();
    policy.record_read_for_test(younger, granule, 3).unwrap();
    assert_eq!(
        policy.acquire_write_result_for_test(older, granule, 3),
        Ok(WouldWait(younger))
    );
    assert_eq!(policy.queued_for_test(granule), vec![(older, true)]);

    // A new younger reader dies against the queued older writer instead of
    // joining the read set the writer waits to drain.
    assert_eq!(
        policy.record_read_result_for_test(newcomer, granule, 3),
        Err(WaitDieConflictKindForTest::ReadQueuedBehindOlder)
    );
    // Repeating a read lock already held is not a new grant.
    assert_eq!(
        policy.record_read_result_for_test(younger, granule, 3),
        Ok(Continue)
    );
    // The younger holder dies when it tries to write, as before.
    assert_eq!(
        policy.acquire_write_result_for_test(younger, granule, 3),
        Err(WaitDieConflictKindForTest::WriteReadLockedByOther)
    );
    policy.abort_for_test(younger);

    // The read set has drained: the older writer's retry is granted and
    // leaves the queue.
    assert_eq!(
        policy.acquire_write_result_for_test(older, granule, 3),
        Ok(Continue)
    );
    assert_eq!(policy.owner_for_test(granule), Some(older));
    assert!(policy.queued_for_test(granule).is_empty());
}

#[test]
fn wait_die_queued_writer_refuses_younger_writers_but_not_older_requesters() {
    use super::super::super::concurrency::TransactionConflictAction::{Continue, WouldWait};
    let mut policy = WaitDie::default();
    let (oldest, middle, holder, youngest) = (
        TransactionId::from_raw(1),
        TransactionId::from_raw(2),
        TransactionId::from_raw(3),
        TransactionId::from_raw(4),
    );
    let granule = textbook_granule(8);

    // `middle` waits to write a granule `holder` (younger) owns.
    policy.acquire_write_for_test(holder, granule, 0).unwrap();
    assert_eq!(
        policy.acquire_write_result_for_test(middle, granule, 0),
        Ok(WouldWait(holder))
    );
    policy.abort_for_test(holder);
    // Before `middle` retries, a younger writer dies against its queued
    // request although nobody holds the granule...
    assert_eq!(
        policy.acquire_write_result_for_test(youngest, granule, 0),
        Err(WaitDieConflictKindForTest::WriteQueuedBehindOlder)
    );
    assert_eq!(
        policy.record_read_result_for_test(youngest, granule, 0),
        Err(WaitDieConflictKindForTest::ReadQueuedBehindOlder)
    );
    // ...but an older one is not refused by a younger waiter.
    assert_eq!(
        policy.record_read_result_for_test(oldest, granule, 0),
        Ok(Continue)
    );
    // `middle` now has an older holder and dies; that also dequeues it.
    assert_eq!(
        policy.acquire_write_result_for_test(middle, granule, 0),
        Err(WaitDieConflictKindForTest::WriteReadLockedByOther)
    );
    assert!(policy.queued_for_test(granule).is_empty());
}

#[test]
fn wait_die_release_drops_queued_requests_and_queued_reads_admit_readers() {
    use super::super::super::concurrency::TransactionConflictAction::{Continue, WouldWait};
    let mut policy = WaitDie::default();
    let (older, writer, reader) = (
        TransactionId::from_raw(1),
        TransactionId::from_raw(2),
        TransactionId::from_raw(3),
    );
    let granule = textbook_granule(9);

    policy.acquire_write_for_test(writer, granule, 0).unwrap();
    assert_eq!(
        policy.record_read_result_for_test(older, granule, 0),
        Ok(WouldWait(writer))
    );
    assert_eq!(policy.queued_for_test(granule), vec![(older, false)]);
    policy.abort_for_test(writer);
    // A queued read conflicts only with writers.
    assert_eq!(
        policy.record_read_result_for_test(reader, granule, 0),
        Ok(Continue)
    );
    policy.abort_for_test(reader);
    assert_eq!(
        policy.acquire_write_result_for_test(reader, granule, 0),
        Err(WaitDieConflictKindForTest::WriteQueuedBehindOlder)
    );
    // An abort (release) drops the waiter's queued requests.
    policy.abort_for_test(older);
    assert!(policy.queued_for_test(granule).is_empty());
    assert_eq!(
        policy.acquire_write_result_for_test(reader, granule, 0),
        Ok(Continue)
    );
}

/// The starvation schedule of the cc-bench hot-key cell, replayed step by
/// step through the shared region runtime (the sharded CC authority): the
/// younger transaction dies, restarts with its timestamp and reads again
/// before the woken older writer retries. It must not overtake the writer.
#[test]
fn shared_runtime_wait_die_restarted_reader_cannot_overtake_woken_older_writer() {
    use super::super::super::concurrency::TransactionConflictAction::{Continue, WouldWait};
    let runtime = TransactionRegionRuntime::new_for_test();
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);
    let restart = TransactionId::from_raw(3);
    let granule = textbook_granule(11);

    assert_eq!(
        runtime
            .acquire_granule_read_for_test(older, granule, 0)
            .unwrap(),
        Continue
    );
    assert_eq!(
        runtime
            .acquire_granule_read_for_test(younger, granule, 0)
            .unwrap(),
        Continue
    );
    // The older writer waits for the younger reader.
    assert_eq!(
        runtime
            .acquire_granule_write_for_test(older, granule, 0)
            .unwrap(),
        WouldWait(younger)
    );
    // The younger one tries to write, dies and releases (this wakes the
    // older writer).
    let error = runtime
        .acquire_granule_write_for_test(younger, granule, 0)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("transaction write conflict"),
        "{error:#}"
    );
    runtime.release_transaction_for_test(younger).unwrap();
    // It restarts with its timestamp and reads before the older writer
    // retries. Without the queue this read was granted, and the retry below
    // returned `WouldWait(restart)`: the cycle repeated forever.
    runtime.register_transaction_timestamp(restart, younger);
    let error = runtime
        .acquire_granule_read_for_test(restart, granule, 0)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("an older transaction waits to write the granule"),
        "{error:#}"
    );
    assert_eq!(
        runtime
            .acquire_granule_write_for_test(older, granule, 0)
            .unwrap(),
        Continue
    );
    runtime.release_transaction_for_test(restart).unwrap();
    runtime.release_transaction_for_test(older).unwrap();
}

/// Wait-die liveness under shared read locks (2026-11-23): the oldest
/// transaction holds a read lock and waits to upgrade it while younger
/// transactions spin read, write (die), restart with their timestamp,
/// read again, with no back-off. Each holds its read lock for
/// `READ_TO_WRITE` before it writes, which stands for the file-backed
/// access between the benchmark's read and write. The oldest must get the write lock in
/// bounded time. Before waiting requests were queued, the younger readers
/// kept the read set non-empty at every retry of the woken writer, and the
/// writer never got the lock (the cc-bench file-backed hot-key cell).
/// Bounded: if the writer is not granted within `LIMIT`, the spinners are
/// stopped, which lets it finish, and the test fails.
#[test]
fn wait_die_oldest_upgrader_is_not_starved_by_restarting_readers() {
    // Under MVCC persistent and TMemory reads take no read lock, so the
    // read-then-upgrade starvation cannot arise and the test has no premise.
    if matches!(
        crate::TransactionBuildComponents::compiled().visibility,
        crate::TransactionVisibilityMode::Mvcc
    ) {
        return;
    }
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier, mpsc};
    use std::time::{Duration, Instant};
    const SPINNERS: usize = 8;
    const LIMIT: Duration = Duration::from_secs(10);
    const READ_TO_WRITE: Duration = Duration::from_micros(200);
    let runtime = TransactionRegionRuntime::default();
    let hot = textbook_granule(21);
    let stop = Arc::new(AtomicBool::new(false));
    let reading = Arc::new(Barrier::new(SPINNERS + 1));
    let (older_begun_tx, older_begun_rx) = mpsc::channel();
    let (granted_tx, granted_rx) = mpsc::channel();

    let older = {
        let runtime = runtime.clone();
        let reading = reading.clone();
        std::thread::spawn(move || -> Result<()> {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut state = TransactionState::default();
            state.begin_with_region_runtime(&runtime)?;
            state.acquire_granule_read(hot, 0)?;
            older_begun_tx.send(()).unwrap();
            // Every spinner has a younger read lock on `hot` now.
            reading.wait();
            let start = Instant::now();
            state.acquire_granule_write(hot, 0)?;
            assert!(state.owns_granule_write(hot));
            granted_tx.send(start.elapsed()).unwrap();
            state.abort()
        })
    };
    older_begun_rx.recv().unwrap();
    let spinners = (0..SPINNERS)
        .map(|_| {
            let runtime = runtime.clone();
            let reading = reading.clone();
            let stop = stop.clone();
            std::thread::spawn(move || -> Result<u64> {
                let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                let mut state = TransactionState::default();
                state.begin_with_region_runtime(&runtime)?;
                state.acquire_granule_read(hot, 0)?;
                reading.wait();
                let mut deaths = 0u64;
                while !stop.load(Ordering::Acquire) {
                    let result = state.acquire_granule_read(hot, 0).and_then(|_| {
                        std::thread::sleep(READ_TO_WRITE);
                        state.acquire_granule_write(hot, 0)
                    });
                    match result {
                        Err(error)
                            if crate::runtime::transaction::transaction_error_is_conflict(
                                &error,
                            ) =>
                        {
                            deaths += 1;
                            state.note_conflict_restart();
                            state.abort()?;
                            state.begin_with_region_runtime(&runtime)?;
                        }
                        Err(error) => return Err(error),
                        // Granted after the older one finished: start over.
                        Ok(_) => {
                            state.abort()?;
                            state.begin_with_region_runtime(&runtime)?;
                        }
                    }
                }
                state.abort()?;
                Ok(deaths)
            })
        })
        .collect::<Vec<_>>();

    let granted = granted_rx.recv_timeout(LIMIT);
    stop.store(true, Ordering::Release);
    let deaths: u64 = spinners
        .into_iter()
        .map(|spinner| spinner.join().unwrap().unwrap())
        .sum();
    older.join().unwrap().unwrap();
    let waited = granted.unwrap_or_else(|_| {
        panic!("the oldest writer was starved for {LIMIT:?} ({deaths} younger deaths)")
    });
    eprintln!("oldest writer granted after {waited:?} ({deaths} younger deaths)");
    assert!(waited < LIMIT, "{waited:?}");
    assert_eq!(runtime.registered_timestamps_for_test(), 0);
}
