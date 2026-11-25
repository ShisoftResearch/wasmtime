use super::*;
// These tests call `ConcurrencyControl` members on the policy type itself.
use crate::runtime::transaction::concurrency::ConcurrencyControl;

#[test]
fn optimistic_validation_records_writes_without_ownership() {
    let mut policy = OptimisticValidation::default();
    let transaction = TransactionId::from_raw(1);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy.acquire_write(transaction, granule, 5).unwrap();

    assert_eq!(policy.owner_for_granule(granule), None);
    assert_eq!(
        policy.write_granules_for_transaction(transaction),
        vec![granule]
    );
    policy.validate_write(transaction, granule, 5).unwrap();
}

#[test]
fn optimistic_validation_rejects_changed_write_version() {
    let mut policy = OptimisticValidation::default();
    let transaction = TransactionId::from_raw(1);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy.acquire_write(transaction, granule, 5).unwrap();

    let error = policy
        .validate_write_result_for_test(transaction, granule, 6)
        .unwrap_err();
    assert_eq!(
        error,
        OptimisticValidationConflictKindForTest::WriteVersionMismatch
    );
}

/// The ownerless policies defer the read-version check of a write to commit
/// (`ConcurrencyControl::acquire_granule_write`): a write of a granule whose
/// version changed since the transaction read it is admitted, and
/// `validate_read` refuses the read at commit.
#[test]
fn optimistic_validation_defers_changed_read_version_of_write_to_commit() {
    let mut policy = OptimisticValidation::default();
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

#[test]
fn selected_concurrency_control_uses_optimistic_validation_semantics() {
    let mut policy =
        ConcurrencyControlState::for_config(TransactionConcurrencyPolicy::OptimisticValidation).unwrap();
    let first = TransactionId::from_raw(1);
    let second = TransactionId::from_raw(2);
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 7,
    };

    policy.acquire_granule_write(first, granule, 5).unwrap();
    policy.acquire_granule_write(second, granule, 5).unwrap();

    assert_eq!(policy.owner_for_granule(granule), None);
    policy.validate_write(first, granule, 5).unwrap();
    policy.validate_write(second, granule, 5).unwrap();
}
