use super::*;

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn mvcc_table_borrowed_current_record_reaches_warm_projection() -> Result<()> {
    clear_current_thread_transaction_for_test();
    let temp = tempfile::tempdir()?;
    let object_id = ObjectId { object_index: 45 };
    let entry = mvcc_object_mapped_directory_entry(
        &temp.path().join("table-borrowed.bin"),
        object_id,
        1,
        29,
    )?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let owner = runtime.storage_execution_owner()?;
    let mapping = crate::runtime::vm::block_region::FileBackedMapping::open_existing_path_with_execution_owner(
        temp.path().join("table-borrowed.bin"), Some(owner.clone()),
    )?;
    owner.claim(vec![mapping.backing_lifetime_pin()?])?;
    runtime.install_persistent_object_directory_entries([entry])?;
    let mut objects = ObjectTable::default();
    objects.set_shared_region_runtime(Some(runtime.clone()));
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime)?;
    state.acquire_granule_read(
        GranuleId::Object { object_id },
        runtime.persistent_object_directory_version(object_id)?,
    )?;
    state.set_mutator_enabled(true);
    assert_eq!(
        state.read_struct_field(&mut objects, object_id, 0)?,
        ObjectValue::I32(29)
    );
    assert_eq!(
        state.read_struct_field(&mut objects, object_id, 0)?,
        ObjectValue::I32(29)
    );
    assert_eq!(state.table_mutator_warm_hits_for_test(), 1);
    state.abort()?;
    clear_current_thread_transaction_for_test();
    Ok(())
}
