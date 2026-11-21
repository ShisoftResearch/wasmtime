use super::*;

#[test]
fn mvcc_gc_policy_non_mvcc_dispatch_is_direct_and_never_constructs_a_view() {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let policy = Arc::new(RecordingPersistentGc {
        mode: GcMvccMode::MvccCompliant,
        panic_on_mvcc_mode_query: true,
        calls: calls.clone(),
        hook: Some(Arc::new(|_call, mvcc, _state, _objects| {
            assert!(mvcc.is_none());
            Ok(())
        })),
    });
    let mut state = TransactionState::default();
    state.set_persistent_gc_policy_for_test(policy);
    let mut objects = ObjectTable::default();

    invoke_all_persistent_gc_policy_entries(&mut state, &mut objects);

    assert_eq!(*calls.lock().unwrap(), all_persistent_gc_policy_calls());
}

#[test]
fn single_version_workspace_acquisition_retains_execution_time_cc_access() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    runtime.poison_lock_authority_for_test();

    let error = state
        .acquire_granule_read(global_granule_id(None, 1), 0)
        .unwrap_err();
    assert!(error.to_string().contains("lock poisoned"), "{error:?}");

    let _ = state.clear_active();
    clear_current_thread_transaction_for_test();
}

#[test]
fn commit_rejects_changed_optimistic_read_version() {
    let mut state = TransactionState::default();
    let transaction = state.begin().unwrap();
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 0,
    };
    state
        .concurrency
        .acquire_granule_read(transaction, granule, 1)
        .unwrap();

    let error = state.commit().unwrap_err();

    assert!(error.to_string().contains("transaction read conflict"));
    assert_eq!(state.active_transaction(), Some(transaction));
}

#[test]
fn commit_validates_optimistic_read_versions_before_clearing() {
    let mut state = TransactionState::default();
    let transaction = state.begin().unwrap();
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 0,
    };
    state
        .concurrency
        .acquire_granule_read(transaction, granule, 1)
        .unwrap();

    let error = state
        .commit_with_read_validation(|_| Ok(2), |_| Ok(()))
        .unwrap_err();

    assert!(error.to_string().contains("transaction read conflict"));
    assert_eq!(state.active_transaction(), Some(transaction));
}

#[test]
fn commit_validates_reads_before_apply_callback() {
    let mut state = TransactionState::default();
    let transaction = state.begin().unwrap();
    let granule = GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index: 0,
    };
    state.stage_global(3, GlobalSnapshot::I32(7)).unwrap();
    state
        .concurrency
        .acquire_granule_read(transaction, granule, 1)
        .unwrap();
    let mut applied = false;

    let error = state
        .commit_with_read_validation(
            |_| Ok(2),
            |_| {
                applied = true;
                Ok(())
            },
        )
        .unwrap_err();

    assert!(error.to_string().contains("transaction read conflict"));
    assert!(!applied);
    assert_eq!(state.active_transaction(), Some(transaction));
}

#[test]
fn commit_validates_writes_before_apply_callback() {
    let transaction = TransactionId::from_raw(77);
    let mut state = TransactionState::new_for_test(transaction);
    let granule = GranuleId::TGlobal {
        volatile_owner: None,
        instance: None,
        global_index: 3,
    };

    state.stage_global(3, GlobalSnapshot::I32(7)).unwrap();
    assert_eq!(state.active_write_granules().unwrap(), vec![granule]);
    let removed_owner = state.concurrency.remove_owner_for_granule_for_test(granule);
    let current_version = if transaction_cc_is_ownerless_multiwriter() {
        assert_eq!(removed_owner, None);
        1
    } else {
        assert_eq!(removed_owner, Some(transaction));
        0
    };
    state.commit_transaction_authority(transaction).unwrap();

    let mut applied = false;
    let error = state
        .commit_with_read_validation(
            |_| Ok(current_version),
            |_| {
                applied = true;
                Ok(())
            },
        )
        .unwrap_err();

    assert!(error.to_string().contains("transaction write conflict"));
    assert!(!applied);
    assert_eq!(state.active_transaction(), Some(transaction));
}

#[test]
fn unchanged_materialized_publication_preserves_suspended_reader_version() -> Result<()> {
    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir.path().join("unchanged-materialized-publication.bin");
    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64)?;
    let runtime = TransactionRegionRuntime::default();
    let owner = TransactionId::from_raw(51);
    let observer = TransactionId::from_raw(52);
    let mut objects = ObjectTable::default();
    objects.set_shared_region_runtime(Some(runtime.clone()));
    let mut state = TransactionState::new_for_test_with_durable_log(owner, durable_log);
    state.set_shared_region_runtime(Some(runtime.clone()));

    let local = state.allocate_transaction_local_struct(vec![ObjectValue::I32(9)], None)?;
    let handle =
        state.transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)?;
    state.materialize_transaction_local_objects_for_workspace_switch(&mut objects)?;
    let shared =
        objects.object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))?;
    let granule = objects.granule_id(shared)?;
    let payload_version = state.current_object_version_for_granule(granule, &objects)?;
    assert_eq!(runtime.persistent_object_directory_version(shared)?, 0);
    state.restore_transaction(None)?;

    state.enter_transaction(observer)?;
    state.acquire_tref_read_for_transaction_ref_handle(&mut objects, handle)?;
    assert_eq!(
        state.read_struct_field(&mut objects, shared, 0)?,
        ObjectValue::I32(9)
    );
    state.restore_transaction(None)?;

    state.restore_transaction(Some(owner))?;
    state.stage_global_owned(None, 0, GlobalSnapshot::TxnRef(handle))?;
    commit_active_file_backed_publications_for_test(51, &mut objects, &mut state)?;
    assert!(objects.is_persistent(shared)?);
    assert!(runtime.persistent_object_directory_version(shared)? > 0);
    assert_eq!(
        state.current_object_version_for_granule(granule, &objects)?,
        payload_version,
        "unchanged promotion advances directory metadata, not the payload version"
    );

    state.restore_transaction(Some(observer))?;
    state.validate_active_object_reads(&objects)?;
    state.complete_commit()?;

    // Once the reader releases its authority, a real payload write must advance
    // the same version, including under strict 2PL.
    state.enter_transaction(TransactionId::from_raw(59))?;
    state.acquire_tref_write_for_transaction_ref_handle(&mut objects, handle)?;
    state.stage_struct_field(&mut objects, shared, 0, ObjectValue::I32(17))?;
    commit_active_file_backed_publications_for_test(59, &mut objects, &mut state)?;
    assert!(state.current_object_version_for_granule(granule, &objects)? > payload_version);
    assert_eq!(
        objects.payload(shared)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(17)])
    );
    clear_current_thread_transaction_for_test();
    Ok(())
}

#[test]
fn unchanged_local_materialized_publication_preserves_suspended_reader_version() -> Result<()> {
    clear_current_thread_transaction_for_test();
    let owner = TransactionId::from_raw(53);
    let observer = TransactionId::from_raw(54);
    let mut objects = ObjectTable::default();
    let mut state = TransactionState::new_for_test(owner);

    let local = state.allocate_transaction_local_struct(vec![ObjectValue::I32(9)], None)?;
    let handle =
        state.transaction_ref_handle_for_object_id_avoiding(&mut objects, local, |_| false)?;
    state.materialize_transaction_local_objects_for_workspace_switch(&mut objects)?;
    let shared =
        objects.object_id_for_transaction_ref_handle(native_volatile_handle_for_test(handle))?;
    state.restore_transaction(None)?;

    state.enter_transaction(observer)?;
    state.acquire_tref_read_for_transaction_ref_handle(&mut objects, handle)?;
    state.restore_transaction(None)?;

    state.restore_transaction(Some(owner))?;
    state.stage_global_owned(None, 0, GlobalSnapshot::TxnRef(handle))?;
    state.promote_persistent_references_before_commit(&mut objects)?;
    state.commit_object_payloads(&mut objects)?;
    let root_delta = state.staged_persistent_root_delta_for_test(&objects)?;
    state.complete_commit_with_persistent_root_delta_for_test(root_delta)?;
    assert!(objects.is_persistent(shared)?);

    state.restore_transaction(Some(observer))?;
    state.validate_active_object_reads(&objects)?;
    state.complete_commit()?;
    clear_current_thread_transaction_for_test();
    Ok(())
}

#[test]
fn object_payload_commit_validates_object_read_versions() {
    let mut objects = ObjectTable::default();
    let object = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    state.acquire_object_read(&mut objects, object).unwrap();
    state.read_object_payload(&mut objects, object).unwrap();
    objects
        .update_payload(object, ObjectPayload::Struct(vec![ObjectValue::I32(2)]))
        .unwrap();

    let error = state.commit_object_payloads(&mut objects).unwrap_err();

    assert!(
        error
            .to_string()
            .contains(transaction_cc_read_version_conflict_message())
    );
}

#[test]
fn transaction_object_read_validation_uses_object_table_versions() {
    let mut objects = ObjectTable::default();
    let object = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    let mut state = TransactionState::default();

    state.begin().unwrap();
    state.acquire_object_read(&mut objects, object).unwrap();

    state.validate_active_object_reads(&objects).unwrap();

    objects
        .update_payload(object, ObjectPayload::Struct(vec![ObjectValue::I32(2)]))
        .unwrap();

    let error = state.validate_active_object_reads(&objects).unwrap_err();
    assert!(
        error
            .to_string()
            .contains(transaction_cc_read_version_conflict_message())
    );
}

#[test]
fn transaction_object_read_validation_uses_shared_runtime_versions() {
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x713, vec![ObjectValue::I32(1)])
        .unwrap();
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(712));
    state.shared_region_runtime = Some(runtime.clone());

    runtime
        .install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
            object_id: object,
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: 1,
            type_layout_id: TypeLayoutId::DEFAULT_STRUCT.get(),
            runtime_type_index: None,
            record_source: None,
        }])
        .unwrap();

    state.acquire_object_read(&mut objects, object).unwrap();
    state.validate_active_object_reads(&objects).unwrap();

    runtime
        .install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
            object_id: object,
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: 2,
            type_layout_id: TypeLayoutId::DEFAULT_STRUCT.get(),
            runtime_type_index: None,
            record_source: None,
        }])
        .unwrap();

    let error = state.validate_active_object_reads(&objects).unwrap_err();
    assert!(
        error
            .to_string()
            .contains(transaction_cc_read_version_conflict_message())
    );
}

#[test]
fn shared_runtime_deref_rejects_refreshed_payload_under_stale_read_authority() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let tx_log_path = dir.path().join("tx-log.bin");
    let durable_log = TxDurableLog::create_file_backed(&tx_log_path, 64)?;
    let runtime = TransactionRegionRuntime::new_for_test();
    // Publisher and concurrent inspection intentionally share one execution
    // owner. The initial create above only prepared the metadata fixture.
    drop(durable_log);
    let durable_log = TxDurableLog::open_file_backed_for_execution(
        &tx_log_path,
        runtime.storage_execution_owner()?,
    )?;
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();

    let mut publisher_objects = ObjectTable::default();
    let object = publisher_objects
        .allocate_persistent_struct_for_gc_ref(0x7151, vec![ObjectValue::I32(1)])?;
    let mut publisher_state = TransactionState::new_for_test_with_durable_log(
        TransactionId::from_raw(0x716),
        durable_log,
    );
    publisher_state.shared_region_runtime = Some(runtime.clone());

    let install_latest_runtime_entry = || -> Result<()> {
        let log = TxDurableLog::open_file_backed_for_execution(
            &tx_log_path,
            runtime.storage_execution_owner()?,
        )?;
        let recovered = log
            .recover_region_snapshot()?
            .context("shared-owner inspection has no recovered region")?;
        let winners = recovered.committed_object_winners()?;
        let winner = recovered_object_winner_by_id_for_test(&winners, object);
        runtime.install_persistent_object_directory_entries([PersistentObjectDirectoryEntry {
            object_id: object,
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: winner.version,
            type_layout_id: winner.type_layout_id,
            runtime_type_index: None,
            record_source: Some(PersistentObjectRecordSource {
                mapped_source: recovered_mapped_source_for_test(&recovered),
                location: PersistentObjectRecordLocation {
                    data_block: winner.data_block,
                    data_offset: winner.data_offset,
                    data_record_offset: u64::try_from(winner.data_record_offset)?,
                    record_len: winner.record_len,
                },
            }),
        }])?;
        Ok(())
    };

    publisher_state.stage_global(0, GlobalSnapshot::GcRef(0x7151))?;
    publisher_state.acquire_object_write(&mut publisher_objects, object)?;
    publisher_state.stage_struct_field(&mut publisher_objects, object, 0, ObjectValue::I32(11))?;
    commit_active_file_backed_publications_for_test(
        0x716,
        &mut publisher_objects,
        &mut publisher_state,
    )?;
    install_latest_runtime_entry()?;

    let mut observer_objects = ObjectTable::default();
    observer_objects.set_shared_region_runtime(Some(runtime.clone()));
    assert!(observer_objects.refresh_persistent_object_from_shared_directory(object)?);

    let mut observer_state = TransactionState::default();
    let observer_tx = observer_state.begin_with_region_runtime(&runtime)?;
    observer_state.acquire_object_read(&mut observer_objects, object)?;
    assert_eq!(
        observer_objects.payload(object)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(11)])
    );
    observer_state.restore_transaction(None)?;

    let second_tx = publisher_state.begin_with_region_runtime(&runtime)?;
    let publisher_write = publisher_state.acquire_object_write(&mut publisher_objects, object);
    #[cfg(any(
        feature = "transaction-cc-strict-2pl",
        feature = "transaction-cc-wait-die",
        feature = "transaction-cc-wound-wait"
    ))]
    {
        // The suspended observer's read lock blocks the publisher: strict 2PL
        // and a dying wait-die requester report it; a waiter on this thread
        // aborts instead of blocking.
        let _ = second_tx;
        let error = publisher_write.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("granule is read-locked by another transaction")
                || error.to_string().contains("transaction conflict would wait"),
            "{error:?}"
        );
        publisher_state.abort()?;
        observer_state.restore_transaction(Some(observer_tx))?;
        observer_state.abort()?;
    }
    #[cfg(not(any(
        feature = "transaction-cc-strict-2pl",
        feature = "transaction-cc-wait-die",
        feature = "transaction-cc-wound-wait"
    )))]
    {
        publisher_write?;
        publisher_state.stage_struct_field(
            &mut publisher_objects,
            object,
            0,
            ObjectValue::I32(22),
        )?;
        commit_active_file_backed_publications_for_test(
            u32::try_from(second_tx.as_raw())?,
            &mut publisher_objects,
            &mut publisher_state,
        )?;
        install_latest_runtime_entry()?;

        observer_state.restore_transaction(Some(observer_tx))?;
        let error = observer_state
            .read_object_payload(&mut observer_objects, object)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(transaction_cc_read_version_conflict_message()),
            "{error:?}"
        );
        assert_eq!(
            observer_objects.payload(object)?,
            ObjectPayload::Struct(vec![ObjectValue::I32(22)])
        );
        observer_state.abort()?;
    }
    Ok(())
}

#[cfg(not(feature = "transaction-cc-strict-2pl"))]
mod certification;
#[cfg(feature = "transaction-cc-lockbased")]
mod lock_based;
