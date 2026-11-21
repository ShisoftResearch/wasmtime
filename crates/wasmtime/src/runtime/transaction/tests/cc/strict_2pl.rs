use super::*;

#[test]
fn strict_2pl_allows_multiple_readers_and_blocks_writer() {
    let mut policy = StrictTwoPhaseLocking::default();
    let first = TransactionId::from_raw(1);
    let second = TransactionId::from_raw(2);
    let writer = TransactionId::from_raw(3);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy.record_read_for_test(first, granule, 5).unwrap();
    policy.record_read_for_test(second, granule, 5).unwrap();

    let error = policy
        .acquire_write_result_for_test(writer, granule, 5)
        .unwrap_err();
    assert_eq!(
        error,
        StrictTwoPhaseLockingConflictKindForTest::WriteReadLockedByOther
    );
}

#[test]
fn strict_2pl_upgrades_only_for_sole_reader() {
    let mut policy = StrictTwoPhaseLocking::default();
    let transaction = TransactionId::from_raw(1);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy
        .record_read_for_test(transaction, granule, 5)
        .unwrap();
    policy
        .acquire_write_for_test(transaction, granule, 5)
        .unwrap();

    assert_eq!(policy.owner_for_test(granule), Some(transaction));
}

#[test]
fn strict_2pl_reader_conflicts_with_active_writer() {
    let mut policy = StrictTwoPhaseLocking::default();
    let writer = TransactionId::from_raw(1);
    let reader = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy.acquire_write_for_test(writer, granule, 5).unwrap();

    let error = policy
        .record_read_result_for_test(reader, granule, 5)
        .unwrap_err();
    assert_eq!(
        error,
        StrictTwoPhaseLockingConflictKindForTest::ReadOwnedByOther
    );
}

#[test]
fn selected_concurrency_control_uses_strict_2pl_semantics() {
    let mut policy =
        ConcurrencyControlState::for_config(TransactionConcurrencyPolicy::StrictTwoPhaseLocking).unwrap();
    let reader = TransactionId::from_raw(1);
    let writer = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy.acquire_granule_read(reader, granule, 0).unwrap();
    let err = policy
        .acquire_granule_write(writer, granule, 0)
        .unwrap_err();

    assert!(err.to_string().contains("read-locked"), "{err:?}");
    assert_eq!(policy.owner_for_granule(granule), None);
}
