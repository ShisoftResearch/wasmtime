use super::*;

#[test]
fn mvcc_eager_conflict_policy_rejects_second_writer_and_releases_owner() {
    let runtime = TransactionRegionRuntime::default();
    let granule = global_granule_id(None, 0);
    let first = TransactionId::from_raw(1);
    let second = TransactionId::from_raw(2);

    assert_eq!(
        runtime
            .acquire_mvcc_granule_write(first, granule, 0)
            .unwrap(),
        super::super::super::concurrency::TransactionConflictAction::Continue
    );
    let error = runtime
        .acquire_mvcc_granule_write(second, granule, 0)
        .unwrap_err();
    assert!(error.to_string().contains("transaction write conflict"));
    assert_eq!(
        runtime
            .selected_policy_write_granules_for_test(second)
            .unwrap(),
        Vec::<GranuleId>::new()
    );

    runtime.release_transaction_for_test(first).unwrap();
    assert_eq!(
        runtime
            .acquire_mvcc_granule_write(second, granule, 0)
            .unwrap(),
        super::super::super::concurrency::TransactionConflictAction::Continue
    );
    runtime.release_transaction_for_test(second).unwrap();
    assert_eq!(
        runtime
            .selected_policy_write_granules_for_test(second)
            .unwrap(),
        Vec::<GranuleId>::new()
    );
}
