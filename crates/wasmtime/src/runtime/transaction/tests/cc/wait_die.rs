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
