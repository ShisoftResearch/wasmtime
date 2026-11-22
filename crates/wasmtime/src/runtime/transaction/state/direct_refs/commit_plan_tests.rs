use super::*;

#[test]
fn native_linear_commit_plan_admits_two_stores_without_relocation() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::default();
    // begin_with_region_runtime attaches the committing State itself.
    let _other_store = runtime.attach_store();
    let mut state = TransactionState::default();
    state.durable_log = TxDurableLog::create_file_backed_for_execution(
        &directory.path().join("log"),
        32,
        None,
        runtime.storage_execution_owner()?,
    )?;
    state.begin_with_region_runtime(&runtime)?;
    state.stage_memory_size(0, 2)?;
    let objects = ObjectTable::default();
    let plan = state.prepare_direct_commit(&objects)?;
    assert_eq!(plan.mode, DirectCommitMode::NativeNoMove);
    assert!(plan.acquire(&state, &runtime)?.is_none());
    plan.validate_pending(&state, &objects)?;
    plan.validate(
        &state,
        &state.tmemory_size_publications()?,
        &PersistentRootDelta::default(),
    )?;
    assert!(runtime.begin_direct_reference_relocation().is_err());
    assert!(runtime.persistent_root_publication_snapshot()?.is_empty());
    Ok(())
}

#[test]
fn no_move_plan_rejects_late_null_root_before_installation() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::default();
    // begin_with_region_runtime attaches the committing State itself.
    let _other_store = runtime.attach_store();
    let mut state = TransactionState::default();
    state.durable_log = TxDurableLog::create_file_backed_for_execution(
        &directory.path().join("log"),
        32,
        None,
        runtime.storage_execution_owner()?,
    )?;
    state.begin_with_region_runtime(&runtime)?;
    let objects = ObjectTable::default();
    let plan = state.prepare_direct_commit(&objects)?;
    state.stage_global(0, GlobalSnapshot::TxnRef(0))?;
    assert!(plan.validate_pending(&state, &objects).is_err());
    let roots = state.staged_persistent_root_delta(&objects)?;
    assert_eq!(
        roots.roots.len(),
        1,
        "null root still replaces durable authority"
    );
    assert!(plan.validate(&state, &[], &roots).is_err());
    let graph = state.prepare_direct_commit(&objects)?;
    assert_eq!(graph.mode, DirectCommitMode::NativeGraph);
    assert!(!graph.rewrites_local_handles());
    let admission = graph.acquire(&state, &runtime)?;
    assert!(admission.is_some());
    graph.validate(&state, &[], &roots)?;
    assert!(runtime.persistent_root_publication_snapshot()?.is_empty());
    Ok(())
}

#[test]
fn prepared_plan_rejects_backend_instance_drift_even_with_same_capability() -> Result<()> {
    let mut state = TransactionState::default();
    state.begin()?;
    let objects = ObjectTable::default();
    let plan = state.prepare_direct_commit(&objects)?;
    assert_eq!(plan.mode, DirectCommitMode::Volatile);
    state.durable_log = TxDurableLog::default();
    assert!(plan.validate_pending(&state, &objects).is_err());
    Ok(())
}

#[test]
fn volatile_append_receipts_never_become_physical_relocation_targets() -> Result<()> {
    let mut state = TransactionState::default();
    state.begin()?;
    let mut objects = ObjectTable::default();
    let object =
        objects.allocate_persistent_struct_for_gc_ref(0x710, vec![ObjectValue::I32(69)])?;
    let handle =
        state.transaction_ref_handle_for_object_id_avoiding(&mut objects, object, |_| false)?;
    assert!(matches!(DirectRef::decode(handle)?, DirectRef::Volatile(_)));
    let publication = objects
        .persistent_object_pending_publication_from_payload(object, &objects.payload(object)?)?;
    let publications = vec![publication];
    let roots = PersistentRootDelta::default();
    let plan = state.prepare_direct_commit(&objects)?;
    plan.validate(&state, &publications, &roots)?;
    assert_eq!(publications.len(), 1);
    assert!(roots.roots.is_empty());
    let markers = {
        let mut sink = state.durable_log.stream_sink(7);
        let mut publisher = StreamPublisher::new(&mut sink, 7, 1);
        let markers =
            publisher.publish_object_publications_before_commit_with_markers(&publications)?;
        publisher.publish_commit_lp(markers[0])?;
        markers
    };
    assert!(
        state
            .direct_publication_targets(&publications, &markers)?
            .is_empty()
    );
    state.install_committed_mapped_object_publications(&mut objects, &publications, &markers)?;
    assert!(objects.persistent_record_source(object)?.is_none());
    assert_eq!(
        objects.payload(object)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(69)])
    );
    assert_eq!(
        state.transaction_ref_handle_for_object_id_avoiding(&mut objects, object, |_| false)?,
        handle
    );
    assert_eq!(
        state.object_id_for_transaction_ref_handle(&mut objects, handle)?,
        object
    );
    Ok(())
}

#[test]
fn relocation_keeps_a_volatile_word_whose_handle_mapping_is_gone() -> Result<()> {
    // A host root can keep the handle of an aborted or freed object alive. The
    // relocation pass must keep that word instead of failing the publication.
    let state = TransactionState::default();
    let objects = ObjectTable::default();
    let targets = BTreeMap::new();
    let stale = SelectedAddressing::encode_volatile(6)?.bits();
    assert_eq!(
        state.relocate_direct_reference(&objects, stale, &targets)?,
        stale
    );
    Ok(())
}
