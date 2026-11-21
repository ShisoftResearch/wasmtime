use super::*;

#[test]
fn mvcc_deferred_policy_records_both_colliding_writers() {
    let runtime = TransactionRegionRuntime::default();
    let granule = global_granule_id(None, 0);
    let first = TransactionId::from_raw(1);
    let second = TransactionId::from_raw(2);

    for transaction in [first, second] {
        assert_eq!(
            runtime
                .acquire_mvcc_granule_write(transaction, granule, 0)
                .unwrap(),
            super::super::super::concurrency::TransactionConflictAction::Continue
        );
        assert_eq!(
            runtime
                .selected_policy_write_granules_for_test(transaction)
                .unwrap(),
            vec![granule]
        );
    }
    runtime.release_transaction_for_test(first).unwrap();
    runtime.release_transaction_for_test(second).unwrap();
}

#[test]
fn mvcc_selected_policy_write_validation_rejects_changed_version() {
    let runtime = TransactionRegionRuntime::default();
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    let granule = global_granule_id(None, 0);

    state.acquire_granule_write(granule, 0).unwrap();
    runtime.bump_versioned_granules([granule]).unwrap();
    let error = state.validate_active_write(granule, 0).unwrap_err();
    assert!(error.to_string().contains("transaction write conflict"));
    state.abort().unwrap();
}
