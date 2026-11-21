use super::*;

#[test]
fn lower_transaction_id_reader_records_version_after_aborting_writer() {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();
    let higher = TransactionId::from_raw(100_001);
    let lower = TransactionId::from_raw(1);

    state.enter_transaction(higher).unwrap();
    state.stage_global(0, GlobalSnapshot::I32(100)).unwrap();
    state.restore_transaction(None).unwrap();

    state.enter_transaction(lower).unwrap();
    state.acquire_global_read_owned(None, 0).unwrap();
    assert!(!state.transaction_is_open(higher));
    state
        .validate_active_read(
            global_granule_id(None, 0),
            state.versioned_granule_version(global_granule_id(None, 0)),
        )
        .unwrap();
}
