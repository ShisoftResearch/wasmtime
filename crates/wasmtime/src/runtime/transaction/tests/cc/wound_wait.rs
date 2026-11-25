use super::*;
// These tests call `ConcurrencyControl` members on the policy type itself.
use crate::runtime::transaction::concurrency::ConcurrencyControl;

#[test]
fn wound_wait_older_writer_wounds_younger_owner() {
    let mut policy = WoundWait::default();
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let granule = textbook_granule(7);

    policy.acquire_write_for_test(younger, granule, 3).unwrap();
    let action = policy.acquire_write(older, granule, 3).unwrap();

    assert_eq!(action, super::super::super::concurrency::TransactionConflictAction::AbortOther(younger));
    assert_eq!(policy.owner_for_test(granule), Some(older));
}

#[test]
fn wound_wait_older_reader_wounds_younger_writer() {
    let mut policy = WoundWait::default();
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let granule = textbook_granule(7);

    policy.acquire_write_for_test(younger, granule, 3).unwrap();
    let action = policy.record_read(older, granule, 3).unwrap();

    assert_eq!(action, super::super::super::concurrency::TransactionConflictAction::AbortOther(younger));
    assert_eq!(policy.owner_for_test(granule), None);
    assert_eq!(policy.read_granules_for_transaction(older), vec![granule]);
}

#[test]
fn wound_wait_younger_requester_waits_for_older_holder() {
    let mut policy = WoundWait::default();
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let granule = textbook_granule(7);

    policy.acquire_write_for_test(older, granule, 3).unwrap();
    assert_eq!(
        policy.record_read_result_for_test(younger, granule, 3),
        Ok(super::super::super::concurrency::TransactionConflictAction::WouldWait(older))
    );
    assert_eq!(
        policy.acquire_write_result_for_test(younger, granule, 3),
        Ok(super::super::super::concurrency::TransactionConflictAction::WouldWait(older))
    );
    assert_eq!(policy.owner_for_test(granule), Some(older));
    assert!(policy.read_granules_for_transaction(younger).is_empty());
}

#[test]
fn wound_wait_readers_share_and_writers_respect_read_locks() {
    let mut policy = WoundWait::default();
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let granule = textbook_granule(7);

    policy.record_read_for_test(older, granule, 3).unwrap();
    policy.record_read_for_test(younger, granule, 3).unwrap();
    // A younger writer waits for the older reader...
    assert_eq!(
        policy.acquire_write_result_for_test(younger, granule, 3),
        Ok(super::super::super::concurrency::TransactionConflictAction::WouldWait(older))
    );
    // ...and an older writer wounds the younger reader.
    assert_eq!(
        policy.acquire_write_result_for_test(older, granule, 3),
        Ok(super::super::super::concurrency::TransactionConflictAction::AbortOther(younger))
    );
    assert_eq!(policy.owner_for_test(granule), Some(older));
}

#[test]
fn wound_wait_wounds_every_younger_holder_before_granting() {
    let mut policy = WoundWait::default();
    let older = TransactionId::from_raw(1);
    let (first, second) = (TransactionId::from_raw(2), TransactionId::from_raw(3));
    let granule = textbook_granule(7);

    policy.record_read_for_test(first, granule, 3).unwrap();
    policy.record_read_for_test(second, granule, 3).unwrap();
    assert_eq!(
        policy.acquire_write_result_for_test(older, granule, 3),
        Ok(super::super::super::concurrency::TransactionConflictAction::AbortOther(first))
    );
    assert_eq!(policy.owner_for_test(granule), None, "not granted while a holder remains");
    assert_eq!(
        policy.acquire_write_result_for_test(older, granule, 3),
        Ok(super::super::super::concurrency::TransactionConflictAction::AbortOther(second))
    );
    assert_eq!(policy.owner_for_test(granule), Some(older));
}

#[test]
fn wound_wait_restarted_transaction_keeps_its_priority() {
    let mut policy = WoundWait::default();
    let original = TransactionId::from_raw(1);
    let holder = TransactionId::from_raw(2);
    let restart = TransactionId::from_raw(3);
    let granule = textbook_granule(7);

    policy.acquire_write_for_test(holder, granule, 3).unwrap();
    // Without its original timestamp the restart is younger and waits.
    assert_eq!(
        policy.acquire_write_result_for_test(restart, granule, 3),
        Ok(super::super::super::concurrency::TransactionConflictAction::WouldWait(holder))
    );
    policy.timestamps_for_test().register(restart, original);
    assert_eq!(
        policy.acquire_write_result_for_test(restart, granule, 3),
        Ok(super::super::super::concurrency::TransactionConflictAction::AbortOther(holder))
    );
}

#[test]
fn wound_wait_rejects_write_after_stale_read_version() {
    let mut policy = WoundWait::default();
    let transaction = TransactionId::from_raw(1);
    let granule = textbook_granule(0);

    policy
        .record_read_for_test(transaction, granule, 7)
        .unwrap();
    assert_eq!(
        policy.acquire_write_result_for_test(transaction, granule, 8),
        Err(WoundWaitConflictKindForTest::WriteVersionMismatch)
    );
}

#[test]
fn wound_wait_stale_read_does_not_wound() {
    let mut policy = WoundWait::default();
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let granule = textbook_granule(0);

    policy.record_read_for_test(older, granule, 7).unwrap();
    policy.record_read_for_test(younger, granule, 7).unwrap();
    assert_eq!(
        policy.acquire_write_result_for_test(older, granule, 8),
        Err(WoundWaitConflictKindForTest::WriteVersionMismatch)
    );
    assert_eq!(policy.read_granules_for_transaction(younger), vec![granule]);
}

#[test]
fn wound_wait_refreshes_read_version_after_wounding_owner() {
    let mut policy = WoundWait::default();
    let (older, younger) = (TransactionId::from_raw(1), TransactionId::from_raw(2));
    let granule = textbook_granule(0);

    policy.acquire_write_for_test(younger, granule, 7).unwrap();
    assert_eq!(
        policy.record_read(older, granule, 7).unwrap(),
        super::super::super::concurrency::TransactionConflictAction::AbortOther(younger)
    );
    policy.refresh_read_version(older, granule, 8);
    policy.validate_read_for_test(older, granule, 8).unwrap();
}

#[test]
fn selected_concurrency_control_uses_wound_wait_semantics() {
    let mut policy = ConcurrencyControlState::for_config(TransactionConcurrencyPolicy::WoundWait).unwrap();
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy.acquire_granule_write(younger, granule, 0).unwrap();
    let action = policy.acquire_granule_write(older, granule, 0).unwrap();

    assert_eq!(action.aborted_transaction(), Some(younger));
    assert_eq!(policy.owner_for_granule(granule), Some(older));
}

// ---- Liveness: ungranted requests are queued (2026-11-23) ----
//
// Without the queue, an older writer wounding younger readers one by one
// could be overtaken forever: a wounded reader restarts and reads again
// before the writer's next attempt (TLA+ `wait_die_shared_lock_liveness`,
// case `ww_unqueued`).

#[test]
fn wound_wait_younger_requester_waits_behind_queued_older_writer() {
    use super::super::super::concurrency::TransactionConflictAction::{
        AbortOther, Continue, WouldWait,
    };
    let mut policy = WoundWait::default();
    let (older, first, second, newcomer) = (
        TransactionId::from_raw(1),
        TransactionId::from_raw(2),
        TransactionId::from_raw(3),
        TransactionId::from_raw(4),
    );
    let granule = textbook_granule(7);

    policy.record_read_for_test(first, granule, 3).unwrap();
    policy.record_read_for_test(second, granule, 3).unwrap();
    // The wound leaves a holder, so the writer is queued and retries.
    assert_eq!(
        policy.acquire_write_result_for_test(older, granule, 3),
        Ok(AbortOther(first))
    );
    assert_eq!(policy.queued_for_test(granule), vec![(older, true)]);
    // A younger reader waits behind the queued writer instead of being
    // granted, and is queued itself.
    assert_eq!(
        policy.record_read_result_for_test(newcomer, granule, 3),
        Ok(WouldWait(older))
    );
    // Repeating a held read lock is not a new grant.
    assert_eq!(
        policy.record_read_result_for_test(second, granule, 3),
        Ok(Continue)
    );
    // The writer's retry wounds the last holder and is granted.
    assert_eq!(
        policy.acquire_write_result_for_test(older, granule, 3),
        Ok(AbortOther(second))
    );
    assert_eq!(policy.owner_for_test(granule), Some(older));
    assert_eq!(policy.queued_for_test(granule), vec![(newcomer, false)]);
}

#[test]
fn wound_wait_older_requester_ignores_younger_queue_and_wounds_dequeue() {
    use super::super::super::concurrency::TransactionConflictAction::{AbortOther, WouldWait};
    let mut policy = WoundWait::default();
    let (oldest, holder, waiter) = (
        TransactionId::from_raw(1),
        TransactionId::from_raw(2),
        TransactionId::from_raw(3),
    );
    let granule = textbook_granule(8);

    policy.acquire_write_for_test(holder, granule, 0).unwrap();
    // `waiter` is younger than `holder`: it waits and is queued.
    assert_eq!(
        policy.acquire_write_result_for_test(waiter, granule, 0),
        Ok(WouldWait(holder))
    );
    assert_eq!(policy.queued_for_test(granule), vec![(waiter, true)]);
    // The oldest ignores the younger queued request and wounds the holder;
    // with no holder left it is granted at once.
    assert_eq!(
        policy.acquire_write_result_for_test(oldest, granule, 0),
        Ok(AbortOther(holder))
    );
    assert_eq!(policy.owner_for_test(granule), Some(oldest));
    // `waiter` stays queued until it is granted, wounded or released.
    assert_eq!(policy.queued_for_test(granule), vec![(waiter, true)]);
    policy.abort_for_test(waiter);
    assert!(policy.queued_for_test(granule).is_empty());
}

#[test]
fn wound_wait_wound_drops_the_victims_queued_request() {
    use super::super::super::concurrency::TransactionConflictAction::{AbortOther, WouldWait};
    let mut policy = WoundWait::default();
    let (oldest, holder, victim) = (
        TransactionId::from_raw(1),
        TransactionId::from_raw(2),
        TransactionId::from_raw(3),
    );
    let (held, other) = (textbook_granule(9), textbook_granule(10));

    // `victim` holds `other` and waits (queued) for `held`.
    policy.acquire_write_for_test(holder, held, 0).unwrap();
    policy.acquire_write_for_test(victim, other, 0).unwrap();
    assert_eq!(
        policy.acquire_write_result_for_test(victim, held, 0),
        Ok(WouldWait(holder))
    );
    assert_eq!(policy.queued_for_test(held), vec![(victim, true)]);
    // The oldest wounds `victim` for `other`: the wound drops its queued
    // request on `held` too.
    assert_eq!(
        policy.acquire_write_result_for_test(oldest, other, 0),
        Ok(AbortOther(victim))
    );
    assert!(policy.queued_for_test(held).is_empty());
}

/// The starvation schedule replayed through the shared region runtime (the
/// sharded CC authority): the oldest writer wounds one younger reader, which
/// restarts with its timestamp and reads again before the writer's retry.
/// It must wait behind the writer, so the retry wounds the last holder and is
/// granted. Without the queue the restarted reader was granted and the retry
/// wounded it again: the cycle could repeat forever.
#[test]
fn shared_runtime_wound_wait_restarted_reader_waits_behind_wounding_writer() {
    use super::super::super::concurrency::TransactionConflictAction::{
        AbortOther, Continue, WouldWait,
    };
    let runtime = TransactionRegionRuntime::new_for_test();
    let older = TransactionId::from_raw(1);
    let first = TransactionId::from_raw(2);
    let second = TransactionId::from_raw(3);
    let restart = TransactionId::from_raw(4);
    let granule = textbook_granule(11);

    for reader in [older, first, second] {
        assert_eq!(
            runtime
                .acquire_granule_read_for_test(reader, granule, 0)
                .unwrap(),
            Continue
        );
    }
    assert_eq!(
        runtime
            .acquire_granule_write_for_test(older, granule, 0)
            .unwrap(),
        AbortOther(first)
    );
    runtime.release_transaction_for_test(first).unwrap();
    // The wounded reader restarts with its timestamp and reads again.
    runtime.register_transaction_timestamp(restart, first);
    assert_eq!(
        runtime
            .acquire_granule_read_for_test(restart, granule, 0)
            .unwrap(),
        WouldWait(older)
    );
    // The writer's retry wounds the last holder and gets the lock.
    assert_eq!(
        runtime
            .acquire_granule_write_for_test(older, granule, 0)
            .unwrap(),
        AbortOther(second)
    );
    assert_eq!(
        runtime
            .selected_policy_write_granules_for_test(older)
            .unwrap(),
        vec![granule]
    );
    for transaction in [second, restart, older] {
        runtime.release_transaction_for_test(transaction).unwrap();
    }
}
