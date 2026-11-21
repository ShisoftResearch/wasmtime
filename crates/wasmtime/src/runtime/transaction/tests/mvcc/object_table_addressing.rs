use super::*;

#[test]
fn mvcc_table_borrowed_historical_arc_reaches_warm_projection() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let baseline = ObjectPayload::Struct(vec![ObjectValue::I32(11)]);
    let object_id = objects
        .allocate_payload_with_persistence(baseline.clone(), true)
        .unwrap();
    state.begin_with_region_runtime(&runtime).unwrap();
    state.acquire_object_write(&mut objects, object_id).unwrap();
    state.set_mutator_enabled(true);
    mvcc_object_install_committed_payload(
        visibility.runtime(),
        &mut objects,
        object_id,
        Some(baseline),
        ObjectPayload::Struct(vec![ObjectValue::I32(22)]),
        1,
    );
    assert_eq!(
        state.read_struct_field(&mut objects, object_id, 0).unwrap(),
        ObjectValue::I32(11)
    );
    assert_eq!(
        state.read_struct_field(&mut objects, object_id, 0).unwrap(),
        ObjectValue::I32(11)
    );
    assert_eq!(state.table_mutator_warm_hits_for_test(), 1);
    state
        .stage_struct_field(&mut objects, object_id, 0, ObjectValue::I32(33))
        .unwrap();
    assert_eq!(
        state.read_struct_field(&mut objects, object_id, 0).unwrap(),
        ObjectValue::I32(33)
    );
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_table_borrowed_missing_old_snapshot_never_uses_current() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    let payload = ObjectPayload::Struct(vec![ObjectValue::I32(7)]);
    let object_id = objects
        .allocate_payload_with_persistence(payload.clone(), true)
        .unwrap();
    mvcc_object_install_committed_payload(
        visibility.runtime(),
        &mut objects,
        object_id,
        None,
        payload,
        1,
    );
    state.acquire_object_read(&mut objects, object_id).unwrap();
    state.set_mutator_enabled(true);
    let error = state
        .read_struct_field(&mut objects, object_id, 0)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("not visible at transaction snapshot")
    );
    assert_eq!(state.table_mutator_warm_hits_for_test(), 0);
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}
