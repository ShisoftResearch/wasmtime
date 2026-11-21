use super::*;

#[test]
fn offset_gc_policy_rejects_object_table_compaction_without_callback_or_admission_leak() {
    for mode in [GcMvccMode::CurrentStateOnly, GcMvccMode::MvccCompliant] {
        for shared in [false, true] {
            let (policy, calls) = RecordingPersistentGc::new(mode);
            let runtime = TransactionRegionRuntime::default();
            let mut state = TransactionState::default();
            if shared {
                runtime.set_persistent_gc_policy_for_test(policy).unwrap();
                state.set_shared_region_runtime(Some(runtime.clone()));
            } else {
                state.set_persistent_gc_policy_for_test(policy);
            }
            let mut objects = ObjectTable::default();
            let error = invoke_persistent_gc_policy_entry(
                MvccGcPolicyCall::Compaction,
                &mut state,
                &mut objects,
            )
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("explicit object-table compaction is unsupported")
            );
            assert!(calls.lock().unwrap().is_empty());
            // Rejection must not strand either shared GC admission or the
            // MVCC barrier; ordinary transactions and the supported callback
            // entries remain usable immediately afterward.
            let user = runtime.begin_user_transaction_region().unwrap();
            drop(user);
            invoke_all_persistent_gc_policy_entries(&mut state, &mut objects);
            assert_eq!(*calls.lock().unwrap(), all_persistent_gc_policy_calls());
        }
    }
}

#[test]
fn fixture_publication_admits_fallback_owner_before_reader_capture() -> Result<()> {
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("fixture-owner.bin");
    let log = TxDurableLog::create_file_backed(&path, 32)?;
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(701), log);
    let before = state.active_visibility_read_context()?;
    assert!(state.shared_region_runtime_for_publication().is_none());

    let ids = state.prepare_publication_for_test()?;
    let runtime = state
        .shared_region_runtime_for_publication()
        .unwrap()
        .clone();
    assert!(runtime.has_attached_stores()?);
    // Construct the real native reader immediately, before any publication.
    // Its execution-owner validation must already succeed on the first bind.
    state.durable_log.direct_address_space(runtime.clone())?;
    assert_eq!(state.prepare_publication_for_test()?, ids);
    let after = state.active_visibility_read_context()?;
    assert_eq!(before.snapshot, after.snapshot);
    #[cfg(feature = "transaction-mvcc")]
    assert!(Arc::ptr_eq(
        before.visibility.runtime(),
        after.visibility.runtime()
    ));

    let owner = runtime.storage_execution_owner()?;
    state.abort()?;
    state.begin()?;
    state.prepare_publication_for_test()?;
    let next_runtime = state.shared_region_runtime_for_publication().unwrap();
    assert!(Arc::ptr_eq(
        &owner,
        &next_runtime.storage_execution_owner()?
    ));
    state
        .durable_log
        .direct_address_space(next_runtime.clone())?;
    state.abort()?;
    Ok(())
}

#[test]
fn fixture_publication_attaches_explicit_shared_runtime_before_reader_capture() -> Result<()> {
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("shared-fixture-owner.bin");
    let log = TxDurableLog::create_file_backed(&path, 32)?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut state =
        TransactionState::new_for_test_with_durable_log(TransactionId::from_raw(702), log);
    // Existing shared-State fixtures assigned the runtime directly, leaving
    // no Store attachment for allocator bootstrap to recognize as execution.
    state.shared_region_runtime = Some(runtime.clone());
    assert!(!runtime.has_attached_stores()?);
    state.prepare_publication_for_test()?;
    assert!(runtime.has_attached_stores()?);
    assert!(state.fixture_publication_runtime_for_test().is_none());
    state.durable_log.direct_address_space(runtime.clone())?;
    state.abort()?;
    Ok(())
}

#[test]
fn fixture_native_constructor_preserves_supplied_owner_and_rejects_foreign_reader() -> Result<()> {
    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("supplied-fixture-owner.bin");
    let runtime = TransactionRegionRuntime::new_for_test();
    let owner = runtime.storage_execution_owner()?;
    let mut state = file_backed_fixture_state_for_test(
        &path,
        32,
        TransactionId::from_raw(705),
        Some(runtime.clone()),
    )?;
    let selected = state.shared_region_runtime_for_publication().unwrap();
    assert!(Arc::ptr_eq(&owner, &selected.storage_execution_owner()?));
    assert!(state.fixture_publication_runtime_for_test().is_none());
    state.durable_log.direct_address_space(runtime.clone())?;

    // Fixture migration must not relax the real reader's execution-owner gate.
    let foreign = TransactionRegionRuntime::new_for_test();
    let error = state.durable_log.direct_address_space(foreign).unwrap_err();
    assert!(error.to_string().contains("storage execution ownership"));
    state.durable_log.direct_address_space(runtime)?;
    state.abort()?;
    Ok(())
}

#[test]
fn fixture_layout_harness_binds_owner_before_prepare_callback() -> Result<()> {
    let (object, recovered) =
        inspect_file_backed_object_layout_case_for_test(703, |objects, state| {
            let runtime = state
                .shared_region_runtime_for_publication()
                .context("layout callback requires an admitted native runtime")?;
            state.durable_log.direct_address_space(runtime.clone())?;
            let object =
                objects.allocate_persistent_struct_for_gc_ref(0x703, vec![ObjectValue::I32(1)])?;
            state.acquire_object_write(objects, object)?;
            state.stage_struct_field(objects, object, 0, ObjectValue::I32(42))?;
            Ok(object)
        })?;
    assert_eq!(
        recovered.rebuilt.payload(object)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(42)])
    );
    Ok(())
}

#[test]
fn fixture_commit_harness_binds_owner_before_prepare_callback() -> Result<()> {
    let (object, recovered, winners) =
        commit_file_backed_publications_for_test(704, |objects, state| {
            let runtime = state
                .shared_region_runtime_for_publication()
                .context("commit callback requires an admitted native runtime")?;
            state.durable_log.direct_address_space(runtime.clone())?;
            let object =
                objects.allocate_persistent_struct_for_gc_ref(0x704, vec![ObjectValue::I32(1)])?;
            state.acquire_object_write(objects, object)?;
            state.stage_struct_field(objects, object, 0, ObjectValue::I32(43))?;
            state.stage_global(0, GlobalSnapshot::GcRef(0x704))?;
            Ok(object)
        })?;
    assert_eq!(recovered.root_object_ids, vec![object.object_index]);
    assert!(
        winners
            .iter()
            .any(|winner| winner.object_id == object.object_index)
    );
    Ok(())
}
