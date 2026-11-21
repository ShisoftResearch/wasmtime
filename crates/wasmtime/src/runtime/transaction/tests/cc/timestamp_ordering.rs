use super::*;

#[test]
fn timestamp_ordering_rejects_write_older_than_read_timestamp() {
    let mut policy = TimestampOrdering::default();
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy.record_read_for_test(younger, granule, 5).unwrap();

    let error = policy
        .acquire_write_result_for_test(older, granule, 5)
        .unwrap_err();
    assert_eq!(
        error,
        TimestampOrderingConflictKindForTest::WriteReadTimestampTooNew
    );
}

#[test]
fn timestamp_ordering_committed_write_advances_write_timestamp() {
    let mut policy = TimestampOrdering::default();
    let transaction = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy
        .acquire_write_for_test(transaction, granule, 5)
        .unwrap();
    policy.commit_transaction_result(transaction).unwrap();

    assert_eq!(policy.write_timestamp_for_test(granule), Some(transaction));
}

#[test]
fn timestamp_ordering_aborted_write_does_not_advance_write_timestamp() {
    let mut policy = TimestampOrdering::default();
    let transaction = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy
        .acquire_write_for_test(transaction, granule, 5)
        .unwrap();
    policy.release_transaction(transaction);

    assert_eq!(policy.write_timestamp_for_test(granule), None);
}

#[test]
fn selected_concurrency_control_uses_timestamp_ordering_semantics() {
    let mut policy =
        ConcurrencyControlState::for_config(TransactionConcurrencyPolicy::TimestampOrdering).unwrap();
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy.acquire_granule_read(younger, granule, 5).unwrap();
    let err = policy.acquire_granule_write(older, granule, 5).unwrap_err();

    assert!(err.to_string().contains("timestamp"), "{err:?}");
}
