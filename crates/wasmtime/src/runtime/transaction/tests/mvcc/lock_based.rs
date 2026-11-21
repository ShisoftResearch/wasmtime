use super::*;

#[test]
fn mvcc_unversioned_segment_reads_are_validated_before_commit() {
    for element in [false, true] {
        clear_current_thread_transaction_for_test();
        let mut state = TransactionState::default();
        let owner = Some(InstanceId::from_u32(9));
        let reader = TransactionId::from_raw(100_001);
        state.enter_transaction(reader).unwrap();
        let dropped = if element {
            state.acquire_telem_read_owned(owner, 2).unwrap()
        } else {
            state.acquire_tdata_read_owned(owner, 2).unwrap()
        };
        assert!(!dropped);
        state.restore_transaction(None).unwrap();
        state.enter_transaction(TransactionId::from_raw(1)).unwrap();
        if element {
            state.stage_telem_drop_owned(owner, 2).unwrap();
        } else {
            state.stage_tdata_drop_owned(owner, 2).unwrap();
        }
        state.complete_commit().unwrap();
        state.restore_transaction(Some(reader)).unwrap();
        let error = state.commit().unwrap_err();
        assert!(
            error.to_string().contains("transaction read conflict"),
            "{error:?}"
        );
        state.abort().unwrap();
        clear_current_thread_transaction_for_test();
    }
}
