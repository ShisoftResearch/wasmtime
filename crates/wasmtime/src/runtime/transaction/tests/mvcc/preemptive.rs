use super::*;

#[test]
fn mvcc_preemptive_policy_displaces_younger_writer() {
    let runtime = TransactionRegionRuntime::default();
    let granule = global_granule_id(None, 0);
    let older = TransactionId::from_raw(1);
    let younger = TransactionId::from_raw(2);

    runtime
        .acquire_mvcc_granule_write(younger, granule, 0)
        .unwrap();
    assert_eq!(
        runtime
            .acquire_mvcc_granule_write(older, granule, 0)
            .unwrap(),
        super::super::super::concurrency::TransactionConflictAction::AbortOther(younger)
    );
    assert_eq!(
        runtime
            .selected_policy_write_granules_for_test(younger)
            .unwrap(),
        Vec::<GranuleId>::new()
    );
    assert_eq!(
        runtime
            .selected_policy_write_granules_for_test(older)
            .unwrap(),
        vec![granule]
    );
    runtime.release_transaction_for_test(older).unwrap();
    assert_eq!(
        runtime
            .selected_policy_write_granules_for_test(older)
            .unwrap(),
        Vec::<GranuleId>::new()
    );
}
