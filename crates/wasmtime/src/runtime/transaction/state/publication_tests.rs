//! State lifecycle tests use actual backend preparation. They do not fabricate
//! selected control authority or replace persistence with expected outcomes.
use super::*;

#[test]
fn bound_publication_durable_without_runtime_rejects_before_effects() -> Result<()> {
    clear_current_thread_transaction_for_test();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("unbound");
    let mut state = TransactionState::default();
    state.durable_log = TxDurableLog::create_file_backed(&path, 32)?;
    state.begin()?;
    let before = std::fs::read(&path)?;
    let error = state.durable_publication_ids().unwrap_err();
    assert!(
        format!("{error:#}").contains("shared region runtime"),
        "{error:#}"
    );
    assert!(state.active_publication.is_none());
    assert_eq!(std::fs::read(&path)?, before);
    state.abort()?;
    Ok(())
}

#[test]
fn bound_publication_retains_route_lease_and_admission_through_workspace_and_effects() -> Result<()>
{
    clear_current_thread_transaction_for_test();
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::default();
    let mut state = TransactionState::default();
    state.durable_log = TxDurableLog::create_file_backed(&directory.path().join("bound"), 32)?;
    state.begin_with_region_runtime(&runtime)?;
    let ids = state.durable_publication_ids()?;
    let publication = state.active_publication.as_ref().unwrap();
    assert_eq!(publication.binding.scope().unwrap().region, 0);
    let identity = Arc::as_ptr(&publication.binding);
    let next = runtime.next_durable_stream_id_for_test()?;
    assert!(
        runtime.begin_persistent_gc().is_err(),
        "binding must retain real admission"
    );
    let workspace = state.take_workspace();
    assert!(state.active_publication.is_none());
    state.install_workspace(workspace);
    assert_eq!(state.durable_publication_ids()?, ids);
    assert_eq!(
        Arc::as_ptr(&state.active_publication.as_ref().unwrap().binding),
        identity
    );
    let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0042, 1, vec![1, 2, 3, 4]);
    state.publish_tmemory_undo_before_in_place_write(ids.0, ids.1, &undo)?;
    assert_eq!(
        state.active_publication.as_ref().unwrap().phase,
        PublicationPhase::EffectsStarted
    );
    assert_eq!(
        state.durable_publication_ids()?,
        ids,
        "dirty publication must not rebind"
    );
    assert_eq!(runtime.next_durable_stream_id_for_test()?, next);
    let before = std::fs::read(directory.path().join("bound"))?;
    assert!(
        state
            .publish_tmemory_undo_before_in_place_write(ids.0 + 1, ids.1, &undo)
            .is_err()
    );
    assert_eq!(std::fs::read(directory.path().join("bound"))?, before);
    // No in-place bytes were changed: this is a completed abort of provisional
    // undo publication, rather than an uncertain LP recovery shortcut.
    state.abort()?;
    assert!(state.active_publication.is_none());
    drop(runtime.begin_persistent_gc()?);
    Ok(())
}

#[test]
fn bound_publication_recovery_state_blocks_abort_clear_rebind_and_suspended_abort() -> Result<()> {
    clear_current_thread_transaction_for_test();
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::default();
    let mut state = TransactionState::default();
    state.durable_log =
        TxDurableLog::create_file_backed(&directory.path().join("quarantined"), 32)?;
    let transaction = state.begin_with_region_runtime(&runtime)?;
    state.durable_publication_ids()?;
    // Explicit state-machine coverage; actual uncertain persistence injection
    // belongs to the sink/receipt tests. This does not claim a failed device I/O.
    let publication = state.active_publication.as_mut().unwrap();
    publication.phase = PublicationPhase::RecoveryRequired;
    publication.binding.mark_recovery_required()?;
    assert!(state.publication_requires_recovery());
    assert!(state.abort().is_err());
    assert!(state.clear_active().is_err());
    assert!(state.durable_publication_ids().is_err());
    assert_eq!(state.active_transaction(), Some(transaction));
    state.suspend_active_workspace()?;
    assert!(state.abort_transaction(transaction).is_err());
    assert!(state.suspended.contains_key(&transaction));
    assert!(runtime.begin_persistent_gc().is_err());
    drop(state);
    clear_current_thread_transaction_for_test();
    Ok(())
}
