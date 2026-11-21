use super::*;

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
