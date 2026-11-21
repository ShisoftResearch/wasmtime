use super::*;

#[test]
fn mvcc_wait_die_preserves_older_waits_younger_dies_ordering() {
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
        super::super::super::concurrency::TransactionConflictAction::WouldWait(younger)
    );
    runtime.release_transaction_for_test(younger).unwrap();

    runtime
        .acquire_mvcc_granule_write(older, granule, 0)
        .unwrap();
    let error = runtime
        .acquire_mvcc_granule_write(younger, granule, 0)
        .unwrap_err();
    assert!(error.to_string().contains("transaction write conflict"));
    runtime.release_transaction_for_test(older).unwrap();
}
