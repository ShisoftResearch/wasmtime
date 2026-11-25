use super::*;
// These tests call `ConcurrencyControl` members on the policy type itself.
use crate::runtime::transaction::concurrency::ConcurrencyControl;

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

/// The ownerless policies defer the read-version check of a write to commit
/// (`ConcurrencyControl::acquire_granule_write`): a write of a granule whose
/// version changed since the transaction read it is admitted, and
/// `validate_read` refuses the read at commit.
#[test]
fn timestamp_ordering_defers_changed_read_version_of_write_to_commit() {
    let mut policy = TimestampOrdering::default();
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
        .acquire_write_for_test(transaction, granule, 6)
        .unwrap();

    let error = policy.validate_read(transaction, granule, 6).unwrap_err();
    assert!(error.to_string().contains("read conflict"), "{error:?}");
    policy.validate_write(transaction, granule, 6).unwrap();
}

/// `acquire_granule_read` records nothing on `Err`: a read whose version
/// differs from the transaction's recorded one is refused before the
/// granule's read timestamp is raised. The state is built directly, a read
/// version without the timestamp its read raised. Through the API that
/// first read has already raised the timestamp to the reader's own, so the
/// old order's leftover raise was a no-op there; this state shows the order.
#[test]
fn timestamp_ordering_refused_read_leaves_no_trace() {
    let mut policy = TimestampOrdering::default();
    let transaction = TransactionId::from_raw(7);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };
    policy.read_versions.insert((transaction, granule), 5);

    let error = policy.record_read(transaction, granule, 6).unwrap_err();

    assert!(
        error.to_string().contains("read version changed"),
        "{error:?}"
    );
    assert!(policy.read_timestamps.is_empty());
    assert_eq!(policy.read_versions.len(), 1);
    assert_eq!(policy.read_versions.get(&(transaction, granule)), Some(&5));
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
