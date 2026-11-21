//! Ownership and fail-closed checks for the modeled host-unwind boundary.
//! Explicit publication-phase fixtures below exercise retention, not device I/O
//! or an invented durable LP. Allocations, snapshots and bindings use real APIs.
use super::*;

struct RestoreTls(Option<TransactionId>);
impl RestoreTls {
    fn cleared() -> Self {
        Self(replace_current_thread_transaction(None))
    }
}
impl Drop for RestoreTls {
    fn drop(&mut self) {
        replace_current_thread_transaction(self.0);
    }
}

fn allocate(
    state: &mut TransactionState,
    objects: &mut ObjectTable,
    value: i32,
) -> Result<ObjectId> {
    let object = objects.allocate_struct(vec![ObjectValue::I32(value)])?;
    assert!(state.record_allocated_object(object)?);
    Ok(object)
}
fn value(objects: &mut ObjectTable, object: ObjectId, expected: i32) -> Result<()> {
    assert_eq!(
        objects.payload(object)?,
        ObjectPayload::Struct(vec![ObjectValue::I32(expected)])
    );
    Ok(())
}

#[test]
fn outer_unwind_cleans_new_active_and_suspended_allocations() -> Result<()> {
    let _tls = RestoreTls::cleared();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let checkpoint = state.capture_unwind_checkpoint();
    let a = state.begin()?;
    let first = allocate(&mut state, &mut objects, 11)?;
    assert_eq!(state.suspend_active_workspace()?, Some(a));
    let b = state.begin()?;
    let second = allocate(&mut state, &mut objects, 22)?;
    state.cleanup_new_workspaces_after_unwind(&checkpoint, &mut objects)?;
    assert!(!state.transaction_is_open(a) && !state.transaction_is_open(b));
    assert!(state.active.is_none() && state.suspended.is_empty());
    assert!(objects.payload(first).is_err() && objects.payload(second).is_err());
    assert_eq!(current_thread_transaction(), None);
    assert!(!state.publication_requires_recovery());
    assert!(state.can_collect_volatile_objects());
    state.begin()?;
    state.abort()?;
    Ok(())
}

#[test]
fn nested_checkpoints_preserve_old_a_b_and_clean_only_their_new_children() -> Result<()> {
    let _tls = RestoreTls::cleared();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let a = state.begin()?;
    let object_a = allocate(&mut state, &mut objects, 11)?;
    state.scratch = vec![1];
    state.suspend_active_workspace()?;
    let b = state.begin()?;
    let object_b = allocate(&mut state, &mut objects, 22)?;
    state.scratch = vec![2];
    state.restore_transaction(Some(a))?;
    let outer = state.capture_unwind_checkpoint();
    assert_eq!(outer.preexisting_open, BTreeSet::from([a, b]));
    state.suspend_active_workspace()?;
    let c = state.begin()?;
    let object_c = allocate(&mut state, &mut objects, 33)?;
    let inner = state.capture_unwind_checkpoint();
    state.suspend_active_workspace()?;
    let d = state.begin()?;
    let object_d = allocate(&mut state, &mut objects, 44)?;
    state.cleanup_new_workspaces_after_unwind(&inner, &mut objects)?;
    assert_eq!(state.active, Some(c));
    assert!(!state.transaction_is_open(d));
    assert!(objects.payload(object_d).is_err());
    value(&mut objects, object_c, 33)?;
    state.cleanup_new_workspaces_after_unwind(&outer, &mut objects)?;
    assert_eq!(state.active, Some(a));
    assert_eq!(current_thread_transaction(), Some(a));
    assert_eq!(state.scratch, vec![1]);
    assert_eq!(state.allocated_objects, vec![object_a]);
    assert!(state.visibility_snapshot.is_some());
    assert_eq!(state.suspended.len(), 1);
    let old_b = state.suspended.get(&b).unwrap();
    assert_eq!(old_b.scratch, vec![2]);
    assert_eq!(old_b.allocated_objects, vec![object_b]);
    assert!(old_b.visibility_snapshot.is_some());
    value(&mut objects, object_a, 11)?;
    value(&mut objects, object_b, 22)?;
    assert!(objects.payload(object_c).is_err());
    assert!(!state.transaction_is_open(c));
    Ok(())
}

#[test]
fn completed_entry_is_not_recreated_or_restored_into_tls() -> Result<()> {
    let _tls = RestoreTls::cleared();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let entry = state.begin()?;
    let checkpoint = state.capture_unwind_checkpoint();
    state.commit()?;
    assert!(!state.transaction_is_open(entry));
    let child = state.begin()?;
    let object = allocate(&mut state, &mut objects, 7)?;
    state.cleanup_new_workspaces_after_unwind(&checkpoint, &mut objects)?;
    assert!(!state.transaction_is_open(entry) && !state.transaction_is_open(child));
    assert!(state.active.is_none() && state.suspended.is_empty());
    assert_eq!(current_thread_transaction(), None);
    assert!(objects.payload(object).is_err());
    assert!(state.can_collect_volatile_objects());
    Ok(())
}

#[test]
fn active_and_suspended_publication_outcomes_retain_exact_ownership() -> Result<()> {
    let _tls = RestoreTls::cleared();
    for suspended in [false, true] {
        for phase in [
            PublicationPhase::CommitAttempted,
            PublicationPhase::CommitAcknowledged,
            PublicationPhase::RecoveryRequired,
        ] {
            replace_current_thread_transaction(None);
            let mut state = TransactionState::default();
            let mut objects = ObjectTable::default();
            let caller = state.begin()?;
            let checkpoint = state.capture_unwind_checkpoint();
            state.suspend_active_workspace()?;
            let child = state.begin()?;
            let object = allocate(&mut state, &mut objects, 7)?;
            state.prepare_active_publication()?;
            let binding = state.active_publication.as_ref().unwrap().binding.clone();
            state.active_publication.as_mut().unwrap().phase = phase;
            if suspended {
                state.suspend_active_workspace()?;
            }
            state.cleanup_new_workspaces_after_unwind(&checkpoint, &mut objects)?;
            assert!(state.transaction_is_open(caller) && state.transaction_is_open(child));
            let retained = if suspended {
                assert_eq!(state.active, Some(caller));
                let workspace = state.suspended.get(&child).unwrap();
                assert_eq!(workspace.allocated_objects, vec![object]);
                assert!(workspace.visibility_snapshot.is_some());
                workspace.active_publication.as_ref().unwrap()
            } else {
                assert_eq!(
                    state.active,
                    Some(child),
                    "caller restoration must not displace protected current work"
                );
                assert_eq!(current_thread_transaction(), Some(child));
                assert_eq!(state.allocated_objects, vec![object]);
                assert!(state.visibility_snapshot.is_some());
                state.active_publication.as_ref().unwrap()
            };
            assert_eq!(retained.phase, phase);
            assert!(Arc::ptr_eq(&retained.binding, &binding));
            value(&mut objects, object, 7)?;
            assert!(!state.can_collect_volatile_objects());
        }
    }
    Ok(())
}

#[test]
fn global_terminal_recovery_and_shared_cleanup_holds_are_not_aborted() -> Result<()> {
    let _tls = RestoreTls::cleared();
    for hold in ["terminal", "recovery", "shared-cleanup"] {
        replace_current_thread_transaction(None);
        let mut state = TransactionState::default();
        let mut objects = ObjectTable::default();
        let checkpoint = state.capture_unwind_checkpoint();
        let child = state.begin()?;
        let object = allocate(&mut state, &mut objects, 7)?;
        match hold {
            "terminal" => {
                state.begin_terminal_commit()?;
                #[cfg(feature = "transaction-mvcc")]
                assert!(
                    state.visibility_state.terminal_commit.is_none(),
                    "global flag must protect a temporarily taken terminal"
                );
            }
            "recovery" => state.publication_recovery_required = true,
            "shared-cleanup" => {
                let shared = objects.allocate_struct(vec![ObjectValue::I32(9)])?;
                state
                    .pending_conflict_aborted_allocated_objects
                    .push(shared);
            }
            _ => unreachable!(),
        }
        state.cleanup_new_workspaces_after_unwind(&checkpoint, &mut objects)?;
        assert_eq!(state.active, Some(child));
        assert_eq!(state.allocated_objects, vec![object]);
        assert!(state.visibility_snapshot.is_some());
        value(&mut objects, object, 7)?;
        if hold == "terminal" {
            assert!(state.terminal_commit_active);
        }
        if hold == "recovery" {
            assert!(state.publication_requires_recovery());
        }
        if hold == "shared-cleanup" {
            assert_eq!(state.pending_conflict_aborted_allocated_objects.len(), 1);
        }
        assert!(
            state.active_publication.is_none(),
            "cleanup cannot synthesize publication authority"
        );
    }
    Ok(())
}

#[test]
fn cleanup_error_poison_blocks_begin_enter_restore_and_further_collection() -> Result<()> {
    let _tls = RestoreTls::cleared();
    let runtime = TransactionRegionRuntime::default();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let checkpoint = state.capture_unwind_checkpoint();
    let suspended = state.begin_with_region_runtime(&runtime)?;
    let retained_object = allocate(&mut state, &mut objects, 11)?;
    state.suspend_active_workspace()?;
    let active = state.begin_with_region_runtime(&runtime)?;
    let freed_object = allocate(&mut state, &mut objects, 22)?;
    runtime.fail_release_transaction_once_for_test();
    let error = state
        .cleanup_new_workspaces_after_unwind(&checkpoint, &mut objects)
        .unwrap_err();
    assert!(format!("{error:#}").contains("injected release transaction failure"));
    assert!(state.publication_requires_recovery());
    assert!(!state.can_collect_volatile_objects());
    assert!(objects.payload(freed_object).is_err());
    value(&mut objects, retained_object, 11)?;
    assert!(
        state.suspended.contains_key(&suspended),
        "cleanup must stop after the first error"
    );
    assert!(!state.transaction_is_open(active));
    let next_id = state.next_id;
    let open = state.suspended.keys().copied().collect::<Vec<_>>();
    assert!(state.begin().is_err());
    assert!(state.enter_transaction(active).is_err());
    assert!(state.restore_transaction(Some(active)).is_err());
    assert_eq!(state.next_id, next_id);
    assert!(state.active.is_none());
    assert_eq!(state.suspended.keys().copied().collect::<Vec<_>>(), open);
    assert!(
        !state.transaction_is_open(active),
        "poison must not resurrect the already closed transaction"
    );
    state.cleanup_new_workspaces_after_unwind(&checkpoint, &mut objects)?;
    value(&mut objects, retained_object, 11)?;
    assert!(state.active_publication.is_none());
    Ok(())
}

#[test]
fn foreign_store_tls_is_restored_without_touching_foreign_workspace() -> Result<()> {
    let _tls = RestoreTls::cleared();
    let runtime = TransactionRegionRuntime::default();
    let mut foreign = TransactionState::default();
    let foreign_id = foreign.begin_with_region_runtime(&runtime)?;
    let mut foreign_objects = ObjectTable::default();
    let foreign_object = allocate(&mut foreign, &mut foreign_objects, 91)?;
    let mut local = TransactionState::default();
    let checkpoint = local.capture_unwind_checkpoint();
    assert_eq!(checkpoint.entry_active, None);
    assert_eq!(checkpoint.entry_thread_transaction, Some(foreign_id));
    let mut local_objects = ObjectTable::default();
    let child = local.begin_with_region_runtime(&runtime)?;
    assert_ne!(child, foreign_id);
    let child_object = allocate(&mut local, &mut local_objects, 17)?;
    local.cleanup_new_workspaces_after_unwind(&checkpoint, &mut local_objects)?;
    assert!(local.active.is_none() && local.suspended.is_empty());
    assert!(!local.transaction_is_open(child));
    assert!(local_objects.payload(child_object).is_err());
    assert_eq!(current_thread_transaction(), Some(foreign_id));
    assert_eq!(foreign.active, Some(foreign_id));
    assert_eq!(foreign.allocated_objects, vec![foreign_object]);
    assert!(foreign.visibility_snapshot.is_some());
    foreign.ensure_active()?;
    value(&mut foreign_objects, foreign_object, 91)?;
    Ok(())
}

#[cfg(feature = "transaction-mvcc")]
fn terminal(
    state: &mut TransactionState,
    _objects: &ObjectTable,
) -> Result<SelectedMvccTerminalCommitState> {
    // Empty pending terminal state is sufficient for the retention gate; it is
    // not an acknowledged publication and does not fabricate a log marker.
    Ok(SelectedMvccTerminalCommitState {
        prepared_commit: SelectedCommitStaging::prepare_commit(state, _objects)?,
        commit_admission: None,
        instance: InstanceId::from_u32(0),
        stream_id: 0,
        txid: u32::try_from(state.active.unwrap().as_raw())?,
        commit: Arc::new(mvcc::CommitRecord::pending()),
        pending: None,
        certification: None,
        user_region_permit: None,
        prepared: PreparedDomainValues::default(),
        installed: InstalledDomainKeys::default(),
        image_logged: BTreeSet::new(),
        durable_publications: Vec::new(),
        durable_publication_markers: Vec::new(),
        durable_publications_installed: BTreeSet::new(),
        root_delta: PersistentRootDelta::default(),
        persistent_gc_delta: PersistentGcCommitDelta::default(),
        volatile_objects: Vec::new(),
        homes: Default::default(),
        final_marker: None,
        lp_published: false,
        decision: MvccTerminalDecision::Abortable,
        root_applied: false,
        version_bumps_applied: false,
        completion_error: None,
        inside_install_hook_ran: false,
        before_publish_hook_ran: false,
        after_publish_hook_ran: false,
    })
}

#[cfg(feature = "transaction-mvcc")]
mod mvcc_cases {
    use super::*;

    #[test]
    fn retained_and_temporarily_taken_mvcc_terminals_keep_allocations_and_snapshots() -> Result<()>
    {
        let _tls = RestoreTls::cleared();
        for suspended in [false, true] {
            replace_current_thread_transaction(None);
            let mut state = TransactionState::default();
            let mut objects = ObjectTable::default();
            let checkpoint = state.capture_unwind_checkpoint();
            let id = state.begin()?;
            let object = allocate(&mut state, &mut objects, 7)?;
            let retained = terminal(&mut state, &objects)?;
            let commit = retained.commit.clone();
            state.install_mvcc_terminal_commit(retained)?;
            if suspended {
                state.suspend_active_workspace()?;
            }
            state.cleanup_new_workspaces_after_unwind(&checkpoint, &mut objects)?;
            assert!(state.transaction_is_open(id));
            let kept = if suspended {
                let workspace = state.suspended.get(&id).unwrap();
                assert_eq!(workspace.allocated_objects, vec![object]);
                assert!(workspace.visibility_snapshot.is_some());
                workspace.visibility_state.terminal_commit.as_ref().unwrap()
            } else {
                assert_eq!(state.active, Some(id));
                assert_eq!(state.allocated_objects, vec![object]);
                assert!(state.visibility_snapshot.is_some());
                state.visibility_state.terminal_commit.as_ref().unwrap()
            };
            assert!(Arc::ptr_eq(&kept.commit, &commit));
            assert_eq!(kept.commit.state(), mvcc::CommitState::Pending);
            assert!(!kept.lp_published && kept.final_marker.is_none());
            value(&mut objects, object, 7)?;
        }
        replace_current_thread_transaction(None);
        let mut state = TransactionState::default();
        let mut objects = ObjectTable::default();
        let checkpoint = state.capture_unwind_checkpoint();
        let id = state.begin()?;
        let object = allocate(&mut state, &mut objects, 9)?;
        state.begin_terminal_commit()?;
        let prepared = terminal(&mut state, &objects)?;
        state.install_mvcc_terminal_commit(prepared)?;
        let taken = state.take_mvcc_terminal_commit().unwrap();
        state.cleanup_new_workspaces_after_unwind(&checkpoint, &mut objects)?;
        assert!(state.terminal_commit_active && state.visibility_state.terminal_commit.is_none());
        assert_eq!(state.active, Some(id));
        assert_eq!(state.allocated_objects, vec![object]);
        assert!(state.visibility_snapshot.is_some());
        value(&mut objects, object, 9)?;
        assert_eq!(taken.commit.state(), mvcc::CommitState::Pending);
        Ok(())
    }

    #[cfg(feature = "transaction-address-offset")]
    mod offset {
        use super::*;

        #[test]
        fn quarantined_mvcc_terminal_retains_bound_owner_after_tls_clear() -> Result<()> {
            let _tls = RestoreTls::cleared();
            let directory = tempfile::tempdir()?;
            let runtime = TransactionRegionRuntime::default();
            let mut state = TransactionState::default();
            state.durable_log =
                TxDurableLog::create_file_backed(&directory.path().join("terminal-owner"), 32)?;
            let checkpoint = state.capture_unwind_checkpoint();
            let transaction = state.begin_with_region_runtime(&runtime)?;
            let mut objects = ObjectTable::default();
            let object = allocate(&mut state, &mut objects, 42)?;
            let (stream_id, txid) = state.durable_publication_ids()?;
            let binding = state.active_publication.as_ref().unwrap().binding.clone();
            let (visibility, snapshot, _, reads, _) = state.active_mvcc_commit_context()?;
            let writes = BTreeSet::from([GranuleId::TMemorySize {
                instance: Some(0),
                memory_index: 0,
            }]);
            let mut retained = terminal(&mut state, &objects)?;
            retained.stream_id = stream_id;
            retained.txid = txid;
            let (commit, mut pending) = visibility.begin_pending_commit()?;
            pending.reserve_timestamp()?;
            retained.commit = commit.clone();
            retained.pending = Some(pending);
            retained.certification = Some(runtime.acquire_mvcc_certification(
                transaction,
                &reads,
                &writes,
                snapshot,
                &visibility,
            )?);
            retained.user_region_permit = Some(runtime.begin_user_transaction_region()?);
            assert_eq!(visibility.commit_lifecycle_counts_for_test()?, (1, 0, 0));
            assert_eq!(runtime.mvcc_certification_counts_for_test()?, (1, 1));

            // The production quarantine transition clears TLS; no durable LP or failed
            // I/O is fabricated. This test covers the subsequent retention bookkeeping.
            state.quarantine_active_publication_for_recovery()?;
            assert_eq!(current_thread_transaction(), None);
            state.install_mvcc_terminal_commit(retained)?;
            state.cleanup_new_workspaces_after_unwind(&checkpoint, &mut objects)?;
            assert_eq!(state.active, Some(transaction));
            assert_eq!(state.allocated_objects, vec![object]);
            assert!(state.visibility_snapshot.is_some());
            assert!(Arc::ptr_eq(
                &state.active_publication.as_ref().unwrap().binding,
                &binding
            ));
            let kept = state.visibility_state.terminal_commit.as_ref().unwrap();
            assert!(Arc::ptr_eq(&kept.commit, &commit));
            assert_eq!(kept.commit.state(), mvcc::CommitState::Pending);
            assert!(kept.pending.is_some());
            assert!(kept.certification.is_some());
            assert!(kept.user_region_permit.is_some());
            assert!(!kept.lp_published && kept.final_marker.is_none());
            assert_eq!(visibility.commit_lifecycle_counts_for_test()?, (1, 0, 0));
            assert_eq!(runtime.mvcc_certification_counts_for_test()?, (1, 1));
            value(&mut objects, object, 42)?;
            assert!(state.ensure_active().is_err());
            assert!(state.durable_publication_ids().is_err());
            assert!(state.abort().is_err());
            assert!(state.clear_active().is_err());
            assert!(runtime.begin_user_transaction_region().is_err());
            assert_eq!(state.active, Some(transaction));
            assert!(state.has_mvcc_terminal_commit());
            assert_eq!(visibility.commit_lifecycle_counts_for_test()?, (1, 0, 0));
            assert_eq!(runtime.mvcc_certification_counts_for_test()?, (1, 1));
            assert_eq!(current_thread_transaction(), None);
            Ok(())
        }

        #[test]
        fn quarantined_mvcc_terminal_rejects_unproven_publication_ownership() -> Result<()> {
            let _tls = RestoreTls::cleared();
            for case in [
                "global flag only",
                "effects started",
                "commit attempted",
                "commit acknowledged",
                "missing publication",
                "foreign publication transaction",
                "foreign stream",
                "foreign durable txid",
                "foreign TLS",
                "missing active transaction",
            ] {
                let directory = tempfile::tempdir()?;
                let runtime = TransactionRegionRuntime::default();
                let mut state = TransactionState::default();
                state.durable_log = TxDurableLog::create_file_backed(
                    &directory.path().join("terminal-reject"),
                    32,
                )?;
                let transaction = state.begin_with_region_runtime(&runtime)?;
                let (stream_id, txid) = state.durable_publication_ids()?;
                let mut retained = terminal(&mut state, &ObjectTable::default())?;
                retained.stream_id = stream_id;
                retained.txid = txid;
                state.quarantine_active_publication_for_recovery()?;
                let foreign = TransactionId::from_raw(transaction.as_raw() + 1);
                // Explicit ownership-proof counterexamples, not alternative publication
                // transitions or permission to resume an uncertain transaction.
                match case {
                    "global flag only" => {
                        state.active_publication.as_mut().unwrap().phase =
                            PublicationPhase::Prepared;
                    }
                    "effects started" => {
                        state.active_publication.as_mut().unwrap().phase =
                            PublicationPhase::EffectsStarted;
                    }
                    "commit attempted" => {
                        state.active_publication.as_mut().unwrap().phase =
                            PublicationPhase::CommitAttempted;
                    }
                    "commit acknowledged" => {
                        state.active_publication.as_mut().unwrap().phase =
                            PublicationPhase::CommitAcknowledged;
                    }
                    "missing publication" => state.active_publication = None,
                    "foreign publication transaction" => {
                        state.active_publication.as_mut().unwrap().transaction = Some(foreign);
                    }
                    "foreign stream" => retained.stream_id ^= 1,
                    "foreign durable txid" => retained.txid ^= 1,
                    "foreign TLS" => {
                        replace_current_thread_transaction(Some(foreign));
                    }
                    "missing active transaction" => state.active = None,
                    _ => unreachable!(),
                }
                let error = state.install_mvcc_terminal_commit(retained).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("requires its active transaction"),
                    "{case}: {error:#}"
                );
                assert!(!state.has_mvcc_terminal_commit(), "{case}");
                assert!(state.publication_requires_recovery(), "{case}");
                assert!(state.visibility_snapshot.is_some(), "{case}");
                if case != "missing active transaction" {
                    assert_eq!(state.active, Some(transaction), "{case}");
                }
                replace_current_thread_transaction(None);
            }
            Ok(())
        }
    }
}
