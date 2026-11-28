//! The MVCC commit driver (`CommitDriver` for the MVCC visibility): the
//! terminal commit, its certification, the durable record, the current-value
//! installs and their rollback. `transaction.commit` reaches it only through
//! `<SelectedVisibility as CommitDriver>`; the in-place home steps that differ
//! by logging scheme are the hooks of `MvccCommitSequence`.
use super::*;
use crate::runtime::transaction::logging::mvcc::MvccLoggingScheme;
use crate::runtime::transaction::{
    DomainShardSet, InstalledDomainKeys, MvccRuntime, MvccTerminalDecision,
    SelectedMvccTerminalCommitState,
    PreparedDomainValues, PreparedObjectValue, PreparedValue, TMEMORY_GRANULE_SIZE,
};
use alloc::collections::BTreeSet;
use alloc::sync::Arc;

mod mvcc_commit_sequence;

/// The MVCC commit driver: `CommitDriver` for `MvccVisibility`, compiled
/// only with `transaction-mvcc`. Unlike the single-version driver
/// (`single_version_commit.rs`), a commit can outlive the call that began
/// it: its `MvccTerminalCommitState` stays in `MvccState` and the next
/// commit call, or `finish_terminal_commit` at the next begin or entry,
/// drives it on.
impl CommitDriver for SelectedVisibility {
    /// Drives a pending terminal commit if there is one. Otherwise: promote,
    /// prepare with admission, revalidate the unversioned reads and every
    /// write with the policy, then take the MVCC certification permit
    /// (first-committer-wins on reads and writes against the snapshot) and
    /// drive the new terminal commit. A read-only commit returns before
    /// certification and publication.
    fn commit(store: &mut dyn VMStore, instance: InstanceId) -> Result<()> {
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::begin();
        let result = transaction_commit_mvcc_impl(store, instance);
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::end("mv.epilogue");
        result
    }

    /// Whether the transaction state holds an MVCC terminal commit
    /// (`has_mvcc_terminal_commit`).
    fn terminal_commit_pending(store: &mut dyn VMStore) -> bool {
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .has_mvcc_terminal_commit()
    }
}

fn validate_mvcc_unversioned_reads(
    store: &mut dyn VMStore,
    instance: InstanceId,
    reads: &BTreeSet<GranuleId>,
) -> Result<()> {
    {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        state.validate_active_object_reads(object_table)?;
    }
    for granule in reads.iter().copied() {
        if matches!(granule, GranuleId::TData { .. } | GranuleId::TElem { .. }) {
            let version = current_granule_version(store, instance, granule)?;
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .validate_active_read(granule, version)?;
        }
    }
    Ok(())
}

fn transaction_commit_mvcc_impl(store: &mut dyn VMStore, instance: InstanceId) -> Result<()> {
    if store
        .store_opaque_mut()
        .transaction_state_mut()
        .has_mvcc_terminal_commit()
    {
        return drive_mvcc_terminal_commit(store);
    }

    preserve_transaction_commit_references(store)?;
    {
        let store = store.store_opaque_mut();
        let (engine, gc_store, durable_refs, state, object_table) =
            store.transaction_promotion_context_mut();
        let mut adapter =
            StoreBackedOrdinaryGcPromotionAdapter::new(engine, gc_store, durable_refs);
        state
            .promote_persistent_references_before_commit_with_adapter(object_table, &mut adapter)?;
        state.finalize_transaction_local_objects_after_promotion(object_table)?;
    }
    validate_staged_extern_leaves(store, instance)?;
    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.promote");

    let (prepared_commit, commit_admission) = prepare_commit_with_admission(store)?;
    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.admission_prepare");

    let (records, visibility, snapshot, transaction, reads, writes) = {
        let state = store.store_opaque_mut().transaction_state_mut();
        let (visibility, snapshot, transaction, reads, writes) =
            state.active_mvcc_commit_context()?;
        (
            state.staged_records()?,
            visibility,
            snapshot,
            transaction,
            reads,
            writes,
        )
    };
    let staged_objects = {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        state.staged_object_payloads_for_commit(&*object_table)?
    };

    // A read-only commit emits no publication and needs no allocator/binding
    // bootstrap. Revalidating the complete durable control inventory here made
    // N independent reads after GC repeatedly scan the same N-object baseline.
    // Publication paths still bootstrap before taking their outer commit permit.
    let read_only = writes.is_empty()
        && staged_objects.is_empty()
        && !store
            .store_opaque()
            .transaction_state()
            .has_staged_object_payloads();
    if !read_only {
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .ensure_publication_allocator_initialized()?;
    }

    let user_transaction_region_permit = {
        let state = store.store_opaque_mut().transaction_state_mut();
        if let Some(runtime) = state.shared_region_runtime_for_publication() {
            Some(runtime.begin_user_transaction_region()?)
        } else {
            None
        }
    };

    validate_mvcc_unversioned_reads(store, instance, &reads)?;
    if read_only {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        state.begin_terminal_commit_with_object_cleanup(object_table)?;
        return state.complete_commit();
    }

    for granule in writes.iter().copied() {
        let current_version = current_granule_version(store, instance, granule)?;
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .validate_active_write(granule, current_version)?;
    }

    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.validate");
    let certification = store
        .store_opaque_mut()
        .transaction_state_mut()
        .acquire_active_mvcc_certification(&visibility, snapshot, transaction, &reads, &writes)?;
    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.certification");

    validate_mvcc_unversioned_reads(store, instance, &reads)?;
    let (commit, mut pending) = visibility.begin_pending_commit()?;
    #[cfg(test)]
    visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterCertification)?;
    let mut physical_values = PreparedDomainValues::default();
    let mut table_granules = BTreeSet::new();
    for record in &records {
        match record {
            StagedRecord::MemoryGranule {
                owner_instance,
                memory_index,
                granule_index,
                bytes,
            } => {
                let owner = owner_instance.unwrap_or(instance);
                let granule = GranuleId::TMemory {
                    instance: owner_instance.map(InstanceId::as_u32),
                    memory_index: *memory_index,
                    granule_index: *granule_index,
                };
                let current = current_tmemory_granule(
                    store,
                    owner,
                    *memory_index,
                    *granule_index,
                    bytes.len(),
                )?;
                ensure!(
                    physical_values
                        .memories
                        .insert(
                            granule,
                            PreparedValue {
                                predecessor: current,
                                value: bytes.clone(),
                            },
                        )
                        .is_none(),
                    "memory granule was prepared more than once"
                );
            }
            StagedRecord::MemorySize {
                owner_instance,
                memory_index,
                new_pages,
            } => {
                let owner = owner_instance.unwrap_or(instance);
                let granule = GranuleId::TMemorySize {
                    instance: owner_instance.map(InstanceId::as_u32),
                    memory_index: *memory_index,
                };
                let current =
                    current_tmemory_pages(store, owner, TMemoryIndex::from_u32(*memory_index))?;
                ensure!(
                    physical_values
                        .memory_sizes
                        .insert(
                            granule,
                            PreparedValue {
                                predecessor: current,
                                value: *new_pages,
                            },
                        )
                        .is_none(),
                    "memory size was prepared more than once"
                );
            }
            StagedRecord::Global {
                owner_instance,
                global_index,
                value,
            } => {
                let owner = owner_instance.unwrap_or(instance);
                let granule = store
                    .store_opaque()
                    .transaction_state()
                    .global_granule_id(Some(owner), *global_index);
                let current = read_global_snapshot_like(
                    store,
                    owner,
                    TGlobalIndex::from_u32(*global_index),
                    *value,
                )?;
                let current =
                    semantic_transaction_global_snapshot(store.store_opaque_mut(), current)?;
                let value = semantic_transaction_global_snapshot(store.store_opaque_mut(), *value)?;
                ensure!(
                    physical_values
                        .globals
                        .insert(
                            granule,
                            PreparedValue {
                                predecessor: current,
                                value,
                            },
                        )
                        .is_none(),
                    "global was prepared more than once"
                );
            }
            StagedRecord::TableSize {
                owner_instance,
                table_index,
                new_elements,
            } => {
                let owner = owner_instance.unwrap_or(instance);
                let granule = GranuleId::TTableSize {
                    instance: owner_instance.map(InstanceId::as_u32),
                    table_index: *table_index,
                };
                let current = u64::try_from(defined_table_size(store, owner, *table_index)?)
                    .context("defined table size does not fit u64")?;
                ensure!(
                    physical_values
                        .table_sizes
                        .insert(
                            granule,
                            PreparedValue {
                                predecessor: current,
                                value: *new_elements,
                            },
                        )
                        .is_none(),
                    "table size was prepared more than once"
                );
            }
            StagedRecord::TableElement {
                owner_instance,
                table_index,
                element_index,
                ..
            } => {
                table_granules.insert((
                    owner_instance.map(InstanceId::as_u32),
                    *table_index,
                    element_index / TableGranuleSnapshot::ELEMENT_CAPACITY,
                ));
            }
        }
    }

    for (owner_instance, table_index, granule_index) in table_granules {
        let owner_instance = owner_instance.map(InstanceId::from_u32);
        let owner = owner_instance.unwrap_or(instance);
        let physical_size = u64::try_from(defined_table_size(store, owner, table_index)?)
            .context("defined table size does not fit u64")?;
        let final_size = store
            .store_opaque_mut()
            .transaction_state_mut()
            .staged_table_size_owned(owner_instance, table_index)
            .unwrap_or(physical_size);
        let predecessor =
            collect_current_table_granule(store, owner, table_index, granule_index, physical_size)?;
        let mut elements = predecessor.elements().to_vec();
        let granule_start = granule_index
            .checked_mul(TableGranuleSnapshot::ELEMENT_CAPACITY)
            .context("ttable granule start overflow")?;
        let final_len = final_size
            .saturating_sub(granule_start)
            .min(TableGranuleSnapshot::ELEMENT_CAPACITY);
        let null = records
            .iter()
            .find_map(|record| match record {
                StagedRecord::TableElement {
                    owner_instance: staged_owner,
                    table_index: staged_table,
                    element_index,
                    value,
                } if *staged_owner == owner_instance
                    && *staged_table == table_index
                    && *element_index / TableGranuleSnapshot::ELEMENT_CAPACITY == granule_index =>
                {
                    Some(match value {
                        TableElementSnapshot::FuncRef(_) => TableElementSnapshot::FuncRef(0),
                        TableElementSnapshot::GcRef(_) => TableElementSnapshot::GcRef(0),
                        TableElementSnapshot::TxnRef(_) => TableElementSnapshot::TxnRef(0),
                        TableElementSnapshot::PersistentObjectRef(_) => {
                            TableElementSnapshot::TxnRef(0)
                        }
                        TableElementSnapshot::NativeExternRef(_) => TableElementSnapshot::GcRef(0),
                        TableElementSnapshot::SelectedExternRef(_) => {
                            TableElementSnapshot::TxnRef(0)
                        }
                        TableElementSnapshot::RootedExtern { .. }
                        | TableElementSnapshot::ExternalizedObjectRoot { .. } => {
                            TableElementSnapshot::GcRef(0)
                        }
                    })
                }
                _ => None,
            })
            .context("staged table granule has no element value")?;
        elements.resize(
            usize::try_from(final_len).context("ttable granule length does not fit usize")?,
            null,
        );
        for record in &records {
            let StagedRecord::TableElement {
                owner_instance: staged_owner,
                table_index: staged_table,
                element_index,
                value,
            } = record
            else {
                continue;
            };
            if *staged_owner != owner_instance
                || *staged_table != table_index
                || *element_index / TableGranuleSnapshot::ELEMENT_CAPACITY != granule_index
            {
                continue;
            }
            let offset = usize::try_from(*element_index - granule_start)
                .context("ttable granule offset does not fit usize")?;
            elements[offset] = *value;
        }
        let predecessor =
            semantic_transaction_table_granule(store.store_opaque_mut(), predecessor)?;
        let value = semantic_transaction_table_granule(
            store.store_opaque_mut(),
            TableGranuleSnapshot::new(elements)?,
        )?;
        let granule = GranuleId::TTable {
            instance: owner_instance.map(InstanceId::as_u32),
            table_index,
            granule_index,
        };
        ensure!(
            physical_values
                .tables
                .insert(granule, PreparedValue { predecessor, value })
                .is_none(),
            "table granule was prepared more than once"
        );
    }

    for (object, value) in staged_objects {
        let newly_allocated = store
            .store_opaque_mut()
            .transaction_state_mut()
            .object_is_newly_allocated_for_commit(object)?;
        let predecessor = if newly_allocated {
            None
        } else {
            let store = store.store_opaque_mut();
            let (_state, object_table) = store.transaction_state_and_object_table_mut();
            object_table.current_payload_snapshot(object)?
        };
        ensure!(
            physical_values
                .objects
                .insert(object, PreparedObjectValue { predecessor, value })
                .is_none(),
            "object was prepared more than once"
        );
    }
    #[cfg(test)]
    visibility.run_predecessor_collected_hook_for_test()?;

    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.stage_values");
    let (stream_id, txid) = store
        .store_opaque_mut()
        .transaction_state_mut()
        .durable_publication_ids()?;
    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.publication_ids");

    {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        state.begin_terminal_commit_with_object_cleanup(object_table)?;
    }

    let (durable_publications, root_delta, persistent_gc_delta, volatile_objects, homes) = {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        let (mut object_publications, volatile_objects, homes) =
            state.prepare_mvcc_object_payload_publications(object_table)?;
        let root_delta = state.staged_persistent_root_delta(&*object_table)?;
        SelectedCommitStaging::validate_commit(
            &prepared_commit,
            state,
            &object_publications,
            &root_delta,
        )?;
        let root_publications = state.persistent_root_publications(&root_delta)?;
        let tmemory_size_publications = state.tmemory_size_publications()?;
        let mut persistent_gc_delta =
            state.persistent_gc_commit_delta(&*object_table, &object_publications)?;
        // In-place reference changes produce no publication, so they must
        // invalidate the reachability cache explicitly.
        persistent_gc_delta.invalidates_reachable_cache |= homes.has_updates();
        object_publications.extend(root_publications);
        object_publications.extend(tmemory_size_publications);
        (
            object_publications,
            root_delta,
            persistent_gc_delta,
            volatile_objects,
            homes,
        )
    };
    // An object overwritten in place keeps its versions in the home version
    // store, not in the MVCC domains.
    physical_values
        .objects
        .retain(|object, _| !homes.updates_object(*object));
    let mut homes = homes;
    SelectedCommitStaging::stage_native_commit_history(
        store.store_opaque_mut().transaction_state_mut(),
        &mut pending,
        stream_id,
        txid,
        &commit,
        &durable_publications,
        &mut physical_values,
    )?;
    // Lock the domains shards of every key this commit appends or registers,
    // and only those: commits on keys in other shards prepare in parallel.
    let mut shards = DomainShardSet::of_values(&physical_values);
    if let Some(homes) = homes.homes.as_ref() {
        homes.add_domain_shards(&mut shards);
    }
    let mut prepare = visibility.begin_prepare_in(commit.clone(), shards)?;
    prepare.append_prepared_values(physical_values)?;
    // In-place entries in the same domains-shard window as the pending
    // versions (no snapshot reader of these objects can interleave with
    // either).
    if let Some(homes) = homes.homes.as_mut() {
        homes.register(&mut prepare)?;
    }
    let prepared_values = prepare.into_values();
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .install_mvcc_terminal_commit(SelectedMvccTerminalCommitState {
            prepared_commit,
            commit_admission,
            instance,
            stream_id,
            txid,
            commit,
            pending: Some(pending),
            certification: Some(certification),
            user_region_permit: user_transaction_region_permit,
            prepared: prepared_values,
            installed: InstalledDomainKeys::default(),
            image_logged: BTreeSet::new(),
            durable_publications,
            durable_publication_markers: Vec::new(),
            durable_publications_installed: BTreeSet::new(),
            root_delta,
            persistent_gc_delta,
            volatile_objects,
            homes,
            final_marker: None,
            lp_published: false,
            decision: MvccTerminalDecision::Abortable,
            root_applied: false,
            version_bumps_applied: false,
            completion_error: None,
            #[cfg(test)]
            inside_install_hook_ran: false,
            #[cfg(test)]
            before_publish_hook_ran: false,
            #[cfg(test)]
            after_publish_hook_ran: false,
        })?;
    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.prepare");
    drive_mvcc_terminal_commit(store)
}

fn drive_mvcc_terminal_commit(store: &mut dyn VMStore) -> Result<()> {
    ensure!(
        !store
            .store_opaque_mut()
            .transaction_state_mut()
            .publication_requires_recovery(),
        "durable publication outcome requires recovery; terminal retry is blocked"
    );
    let mut terminal = store
        .store_opaque_mut()
        .transaction_state_mut()
        .take_mvcc_terminal_commit()
        .context("MVCC terminal commit state is missing")?;
    {
        let admission = (|| -> Result<()> {
            if terminal.commit_admission.is_none() {
                terminal.commit_admission = SelectedCommitStaging::acquire_commit_admission(
                    &terminal.prepared_commit,
                    store.store_opaque().transaction_state(),
                    store.store_opaque().transaction_region_runtime(),
                )?;
            }
            SelectedCommitStaging::validate_commit(
                &terminal.prepared_commit,
                store.store_opaque().transaction_state(),
                &terminal.durable_publications,
                &terminal.root_delta,
            )?;
            Ok(())
        })();
        if let Err(error) = admission {
            store
                .store_opaque_mut()
                .transaction_state_mut()
                .install_mvcc_terminal_commit(terminal)?;
            return Err(error);
        }
    }
    let visibility = store
        .store_opaque_mut()
        .transaction_state_mut()
        .active_mvcc_commit_context()?
        .0;

    if terminal.decision == MvccTerminalDecision::Rollback {
        let original = terminal
            .completion_error
            .clone()
            .unwrap_or_else(|| "MVCC commit rollback retry".to_string());
        return finish_mvcc_pre_decision_failure(store, &visibility, terminal, original);
    }

    let attempt = (|| -> Result<()> {
        ensure!(
            terminal.durable_publication_markers.len() <= terminal.durable_publications.len(),
            "retained publication progress exceeds prepared batch"
        );
        if terminal.decision == MvccTerminalDecision::ForceCommit {
            // The LP (or markerless irreversible decision) is already accepted.
            // Resume only the idempotent remaining installations and cleanup.
            return force_complete_mvcc_commit(store, &visibility, &mut terminal);
        }
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterPreparation)?;
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark("mv.admission");
        install_mvcc_abortable_current_values(store, &visibility, &mut terminal)?;
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark("mv.install_abortable");
        publish_mvcc_durable_values(store, &mut terminal)?;
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark("mv.publish_records");
        // In-place object images after the publications (the last image
        // carries the commit point), then (Undo) the in-place home writes.
        mvcc_commit_sequence::install_mvcc_home_values(store, &visibility, &mut terminal)?;
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark("mv.home_images_and_writes");
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterDurablePublication)?;

        if let Some(marker) = terminal.final_marker {
            if store
                .store_opaque_mut()
                .transaction_state_mut()
                .take_fail_next_commit_before_lp_for_test()
            {
                bail!("transaction test failure before commit LP");
            }
            crash_before_commit_lp_for_test();
            #[cfg(test)]
            crate::runtime::transaction::cost_probe::mark("mv.before_lp");
            publish_transaction_commit_authority(
                store,
                terminal.stream_id,
                terminal.txid,
                marker,
                &terminal.durable_publications,
                &terminal.durable_publication_markers,
                &terminal.prepared_commit,
            )?;
            #[cfg(test)]
            crate::runtime::transaction::cost_probe::mark("mv.commit_point_rest");
            terminal.lp_published = true;
            crash_after_commit_lp_for_test();
            terminal.decision = MvccTerminalDecision::ForceCommit;
            #[cfg(test)]
            visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterDurableLp)?;
        } else if mvcc_has_irreversible_current_work(&terminal) {
            // Markerless commits have no durable LP. Crossing this internal
            // decision keeps the record pending and the certification permit
            // held while synchronous force-completion installs values that
            // cannot be rolled back (notably monotonic size growth).
            terminal.decision = MvccTerminalDecision::ForceCommit;
        }

        if terminal.decision == MvccTerminalDecision::ForceCommit {
            force_complete_mvcc_commit(store, &visibility, &mut terminal)?;
        } else {
            publish_mvcc_record_and_cleanup(store, &visibility, &mut terminal)?;
        }
        Ok(())
    })();

    match attempt {
        Ok(()) => Ok(()),
        Err(error) if terminal.decision == MvccTerminalDecision::Abortable => {
            finish_mvcc_pre_decision_failure(store, &visibility, terminal, format!("{error:#}"))
        }
        Err(error) => {
            let original = format!("{error:#}");
            terminal.completion_error = Some(original.clone());
            let outcome = if terminal.lp_published {
                "committed durably"
            } else {
                "committed irrevocably"
            };
            if store
                .store_opaque_mut()
                .transaction_state_mut()
                .active_transaction()
                .is_none()
            {
                return Err(crate::format_err!(
                    "transaction {outcome} but completion/cleanup failed: {original}"
                ));
            }
            match force_complete_mvcc_commit(store, &visibility, &mut terminal) {
                Ok(()) => Err(crate::format_err!(
                    "transaction {outcome} but completion/cleanup failed: {original}"
                )),
                Err(completion_error) => {
                    let combined = crate::format_err!(
                        "transaction {outcome} but completion/cleanup failed: {original}; force-completion also failed: {completion_error:#}"
                    );
                    if store
                        .store_opaque_mut()
                        .transaction_state_mut()
                        .active_transaction()
                        .is_some()
                    {
                        store
                            .store_opaque_mut()
                            .transaction_state_mut()
                            .install_mvcc_terminal_commit(terminal)?;
                    }
                    Err(combined)
                }
            }
        }
    }
}

fn finish_mvcc_pre_decision_failure(
    store: &mut dyn VMStore,
    visibility: &Arc<MvccRuntime>,
    mut terminal: SelectedMvccTerminalCommitState,
    original: String,
) -> Result<()> {
    // The rule of `CommitRollback::finish_on_error`
    // (`single_version_commit.rs`): once the durable commit operation was
    // entered the commit may be durable (`publication_requires_recovery`),
    // and once acknowledged it is (`publication_commit_acknowledged`, left
    // by an `after_commit_lp` failure). A rollback would then undo a durable
    // commit in RAM only, so quarantine the Store for recovery instead.
    let state = store.store_opaque_mut().transaction_state_mut();
    let acknowledged = state.publication_commit_acknowledged();
    if state.publication_requires_recovery() || acknowledged {
        terminal.completion_error = Some(original.clone());
        // Retain the terminal while this thread still owns the transaction:
        // the quarantine clears that ownership.
        state.install_mvcc_terminal_commit(terminal)?;
        if acknowledged {
            state.quarantine_active_publication_for_recovery()?;
        }
        bail!("{original}; durable publication outcome requires recovery, rollback not attempted");
    }
    terminal.decision = MvccTerminalDecision::Rollback;
    terminal.completion_error = Some(original.clone());
    let abort_record = match terminal.pending.as_mut() {
        Some(pending) => pending.abort(),
        None => Ok(()),
    };
    if abort_record.is_ok() {
        terminal.pending = None;
    }
    // The transaction is aborted: retire its publication outcome as one
    // (offsets: the aborted births leave the direct-chain registry, rule B).
    SelectedCommitStaging::abort_outcome(store.store_opaque_mut().transaction_state_mut())?;
    let rollback = rollback_mvcc_current_values(store, visibility, &mut terminal);
    let remove_versions = if abort_record.is_ok() && rollback.is_ok() {
        visibility.remove_aborted_commit_versions(&terminal.commit)
    } else {
        Ok(())
    };
    let typed_retry_required =
        abort_record.is_err() || rollback.is_err() || remove_versions.is_err();
    let cleanup = if !typed_retry_required {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        state.abort_allocated_objects(object_table)
    } else {
        Ok(())
    };

    let rollback_result = combine_operation_and_cleanup_results(
        abort_record,
        rollback,
        "failed to restore MVCC current values",
    );
    let rollback_result = combine_operation_and_cleanup_results(
        rollback_result,
        remove_versions,
        "failed to remove aborted MVCC versions",
    );
    let rollback_result = combine_operation_and_cleanup_results(
        rollback_result,
        cleanup,
        "failed to clean up aborted MVCC transaction",
    );
    match rollback_result {
        Ok(()) => Err(crate::format_err!("{original}")),
        Err(rollback_error) => {
            let active = store
                .store_opaque_mut()
                .transaction_state_mut()
                .active_transaction()
                .is_some();
            if typed_retry_required && active {
                store
                    .store_opaque_mut()
                    .transaction_state_mut()
                    .install_mvcc_terminal_commit(terminal)?;
                Err(crate::format_err!(
                    "{original}; MVCC rollback requires an explicit retry: {rollback_error:#}"
                ))
            } else {
                Err(crate::format_err!(
                    "{original}; MVCC rollback/cleanup also failed: {rollback_error:#}"
                ))
            }
        }
    }
}

fn install_mvcc_abortable_current_values(
    store: &mut dyn VMStore,
    visibility: &Arc<MvccRuntime>,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    #[cfg(not(test))]
    let _ = visibility;

    let memories = terminal
        .prepared
        .memories
        .iter()
        .map(|(&key, value)| (key, value.clone()))
        .collect::<Vec<_>>();
    for (granule, prepared) in memories {
        if terminal.installed.memories.contains(&granule) {
            continue;
        }
        let requires_growth = mvcc_memory_install_requires_growth(terminal, granule)?;
        // Redo: a durable memory logs its after-image here; its home is
        // installed after the commit point (`force_complete_mvcc_commit`),
        // before the record is stamped.
        let after_commit = <SelectedLoggingScheme as LoggingScheme>::HOMES_AFTER_COMMIT
            && mvcc_memory_backend(store, terminal.instance, granule)? != TMemoryBackend::VMemory;
        if requires_growth {
            if mvcc_memory_backend(store, terminal.instance, granule)? == TMemoryBackend::VMemory {
                continue;
            }
            reserve_mvcc_memory_capacity(store, terminal, granule)?;
            log_mvcc_memory_image_if_needed(store, terminal, granule, &prepared.value, true)?;
            if !after_commit {
                install_mvcc_memory_value_within_capacity(
                    store,
                    terminal.instance,
                    granule,
                    &prepared.value,
                )?;
            }
        } else {
            log_mvcc_memory_image_if_needed(store, terminal, granule, &prepared.value, false)?;
            if !after_commit {
                install_mvcc_memory_value(store, terminal.instance, granule, &prepared.value)?;
            }
        }
        if !after_commit {
            terminal.installed.memories.insert(granule);
        }
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterMemoryInstall)?;
        #[cfg(test)]
        if !terminal.inside_install_hook_ran {
            terminal.inside_install_hook_ran = true;
            visibility.run_inside_install_hook_for_test()?;
        }
    }

    let globals = terminal
        .prepared
        .globals
        .iter()
        .map(|(&key, value)| (key, value.value))
        .collect::<Vec<_>>();
    for (granule, value) in globals {
        if terminal.installed.globals.contains(&granule) {
            continue;
        }
        install_mvcc_global_value(store, terminal.instance, granule, value)?;
        terminal.installed.globals.insert(granule);
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterGlobalInstall)?;
    }

    let tables = terminal
        .prepared
        .tables
        .iter()
        .map(|(&key, value)| (key, value.clone()))
        .collect::<Vec<_>>();
    for (granule, prepared) in tables {
        if terminal.installed.tables.contains(&granule)
            || prepared.predecessor.elements().len() != prepared.value.elements().len()
        {
            continue;
        }
        install_mvcc_table_value(store, terminal.instance, granule, &prepared.value)?;
        terminal.installed.tables.insert(granule);
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterTableInstall)?;
    }
    Ok(())
}

fn log_mvcc_memory_image_if_needed(
    store: &mut dyn VMStore,
    terminal: &mut SelectedMvccTerminalCommitState,
    granule: GranuleId,
    value: &[u8],
    within_capacity: bool,
) -> Result<()> {
    if terminal.image_logged.contains(&granule) {
        return Ok(());
    }
    let GranuleId::TMemory {
        instance,
        memory_index,
        granule_index,
    } = granule
    else {
        bail!("MVCC memory installer received a non-memory granule");
    };
    let owner = instance
        .map(InstanceId::from_u32)
        .unwrap_or(terminal.instance);
    let memory = TMemoryIndex::from_u32(memory_index);
    let image = {
        let instance_ref = store.instance_mut(owner);
        let instance_ref = instance_ref.as_ref();
        let tmemory = instance_ref
            .get_tmemory(memory)
            .context("transactional memory operation targeted non-transactional memory")?;
        if tmemory.backend() == TMemoryBackend::VMemory {
            terminal.image_logged.insert(granule);
            return Ok(());
        }
        // The scheme's image: an undo before-image (Zero, Undo) or a redo
        // after-image (Redo).
        if within_capacity {
            <SelectedLoggingScheme as MvccLoggingScheme>::prepare_tmemory_image_within_capacity(
                tmemory,
                instance,
                memory_index,
                granule_index,
                value,
            )?
        } else {
            <SelectedLoggingScheme as LoggingScheme>::prepare_tmemory_image(
                tmemory,
                instance,
                memory_index,
                granule_index,
                value,
            )?
        }
    };
    let marker = <SelectedLoggingScheme as LoggingScheme>::publish_tmemory_image(
        store.store_opaque_mut().transaction_state_mut(),
        terminal.stream_id,
        terminal.txid,
        &image,
    )?;
    terminal.final_marker = Some(marker);
    terminal.image_logged.insert(granule);
    Ok(())
}

fn publish_mvcc_durable_values(
    store: &mut dyn VMStore,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    ensure!(
        terminal.durable_publication_markers.len() <= terminal.durable_publications.len(),
        "retained publication progress exceeds prepared batch"
    );
    if terminal.durable_publication_markers.len() == terminal.durable_publications.len() {
        // Preserve the accepted final marker, including an empty object batch
        // whose final marker came from linear-memory undo publication.
        return Ok(());
    }
    if SelectedCommitStaging::publishes_native_graph(&terminal.prepared_commit) {
        ensure!(
            terminal.durable_publication_markers.is_empty(),
            "direct publication cannot resume a partial graph batch"
        );
        let opaque = store.store_opaque_mut();
        let (state, objects) = opaque.transaction_state_and_object_table_mut();
        let markers = state.publish_object_publications_before_commit_with_markers(
            terminal.stream_id,
            terminal.txid,
            objects,
            &terminal.durable_publications,
        )?;
        terminal.final_marker = markers.last().copied().or(terminal.final_marker);
        terminal.durable_publication_markers = markers;
        return Ok(());
    }
    // Resident publications and native metadata retain ordinary accepted-prefix
    // progress; graph records above are always published as one closed batch.
    while terminal.durable_publication_markers.len() < terminal.durable_publications.len() {
        let index = terminal.durable_publication_markers.len();
        let publication = terminal.durable_publications[index].clone();
        let markers = {
            let opaque = store.store_opaque_mut();
            let (state, objects) = opaque.transaction_state_and_object_table_mut();
            state.publish_object_publications_before_commit_with_markers(
                terminal.stream_id,
                terminal.txid,
                objects,
                core::slice::from_ref(&publication),
            )?
        };
        let marker = *markers
            .first()
            .context("durable MVCC publication produced no marker")?;
        terminal.durable_publication_markers.push(marker);
        terminal.final_marker = Some(marker);
    }
    Ok(())
}

fn mvcc_has_irreversible_current_work(terminal: &SelectedMvccTerminalCommitState) -> bool {
    !terminal.prepared.memory_sizes.is_empty()
        || !terminal.prepared.table_sizes.is_empty()
        || !terminal.volatile_objects.is_empty()
        || terminal
            .prepared
            .memories
            .keys()
            .any(|key| !terminal.installed.memories.contains(key))
        || terminal
            .prepared
            .tables
            .keys()
            .any(|key| !terminal.installed.tables.contains(key))
}

fn force_complete_mvcc_commit(
    store: &mut dyn VMStore,
    visibility: &Arc<MvccRuntime>,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    #[cfg(not(test))]
    let _ = visibility;

    terminal.decision = MvccTerminalDecision::ForceCommit;

    let memory_sizes = terminal
        .prepared
        .memory_sizes
        .iter()
        .map(|(&key, value)| (key, value.value))
        .collect::<Vec<_>>();
    for (granule, value) in memory_sizes {
        if terminal.installed.memory_sizes.contains(&granule) {
            continue;
        }
        let GranuleId::TMemorySize {
            instance,
            memory_index,
        } = granule
        else {
            bail!("MVCC memory-size installer received a non-size granule");
        };
        grow_tmemory_to_pages(
            store,
            instance
                .map(InstanceId::from_u32)
                .unwrap_or(terminal.instance),
            memory_index,
            value,
        )?;
        terminal.installed.memory_sizes.insert(granule);
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterMemorySizeInstall)?;
    }

    let table_sizes = terminal
        .prepared
        .table_sizes
        .iter()
        .map(|(&key, value)| (key, value.value))
        .collect::<Vec<_>>();
    for (granule, value) in table_sizes {
        if terminal.installed.table_sizes.contains(&granule) {
            continue;
        }
        let GranuleId::TTableSize {
            instance,
            table_index,
        } = granule
        else {
            bail!("MVCC table-size installer received a non-size granule");
        };
        grow_defined_table_to(
            store,
            instance
                .map(InstanceId::from_u32)
                .unwrap_or(terminal.instance),
            table_index,
            value,
        )?;
        terminal.installed.table_sizes.insert(granule);
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterTableSizeInstall)?;
    }

    let memories = terminal
        .prepared
        .memories
        .iter()
        .map(|(&key, value)| (key, value.value.clone()))
        .collect::<Vec<_>>();
    for (granule, value) in memories {
        if terminal.installed.memories.contains(&granule) {
            continue;
        }
        install_mvcc_memory_value(store, terminal.instance, granule, &value)?;
        terminal.installed.memories.insert(granule);
    }
    let globals = terminal
        .prepared
        .globals
        .iter()
        .map(|(&key, value)| (key, value.value))
        .collect::<Vec<_>>();
    for (granule, value) in globals {
        if terminal.installed.globals.contains(&granule) {
            continue;
        }
        install_mvcc_global_value(store, terminal.instance, granule, value)?;
        terminal.installed.globals.insert(granule);
    }
    let committed_targets = SelectedCommitStaging::committed_targets(
        store.store_opaque().transaction_state(),
        &terminal.durable_publications,
        &terminal.durable_publication_markers,
    )?;
    let tables = terminal
        .prepared
        .tables
        .iter()
        .map(|(&key, value)| (key, value.value.clone()))
        .collect::<Vec<_>>();
    for (granule, value) in tables {
        if terminal.installed.tables.contains(&granule) {
            continue;
        }
        // Newly grown granules were not present in the pre-LP root inventory.
        // Their semantic identities must use this accepted publication's
        // destinations even while installation of RAM object metadata is pending.
        let value =
            SelectedCommitStaging::rewrite_committed_table_value(&committed_targets, value)?;
        install_mvcc_table_value(store, terminal.instance, granule, &value)?;
        terminal.installed.tables.insert(granule);
    }

    let volatile = terminal.volatile_objects.clone();
    for (object, payload) in volatile {
        if terminal.installed.objects.contains(&object) {
            continue;
        }
        store
            .store_opaque_mut()
            .transaction_object_table_mut()
            .install_current_payload_snapshot(object, &payload)?;
        terminal.installed.objects.insert(object);
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterObjectInstall)?;
    }

    #[cfg(test)]
    visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::BeforeMappedObjectInstall)?;
    for (index, publication) in terminal.durable_publications.iter().enumerate() {
        if terminal.durable_publications_installed.contains(&index) {
            continue;
        }
        let marker = terminal
            .durable_publication_markers
            .get(index)
            .copied()
            .context("durable MVCC publication marker is missing")?;
        let installed = {
            let store = store.store_opaque_mut();
            let (state, object_table) = store.transaction_state_and_object_table_mut();
            state.install_committed_mapped_object_publications(
                object_table,
                core::slice::from_ref(publication),
                core::slice::from_ref(&marker),
            )?
        };
        terminal.installed.objects.extend(installed);
        terminal.durable_publications_installed.insert(index);
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterObjectInstall)?;
    }

    if !terminal.root_applied {
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::DuringRootApply)?;
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .prepare_mvcc_root_commit_completion(terminal.root_delta.clone())?;
        terminal.root_applied = true;
    }
    if !terminal.version_bumps_applied {
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .prepare_mvcc_version_commit_completion()?;
        terminal.version_bumps_applied = true;
    }
    mvcc_commit_sequence::note_mvcc_home_versions(store, terminal)?;
    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.force_install");

    publish_mvcc_record_and_cleanup(store, visibility, terminal)
}

fn publish_mvcc_record_and_cleanup(
    store: &mut dyn VMStore,
    visibility: &Arc<MvccRuntime>,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    #[cfg(not(test))]
    let _ = visibility;

    #[cfg(test)]
    if !terminal.before_publish_hook_ran {
        terminal.before_publish_hook_ran = true;
        visibility.run_before_publish_hook_for_test()?;
    }
    if let Some(pending) = terminal.pending.as_mut() {
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::BeforeRecordPublication)?;
        let _timestamp = pending.publish()?;
        if terminal.final_marker.is_none() {
            terminal.decision = MvccTerminalDecision::ForceCommit;
        }
        terminal.pending = None;
    }
    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.record_stamp");
    // The record is stamped (R10: the certification permit, released below,
    // serialised this object's committers through their publish), so the
    // store may now drop the pre-images (install the images) no pin needs.
    mvcc_commit_sequence::publish_mvcc_homes(store, terminal)?;
    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.publish_homes");
    SelectedCommitStaging::finish_outcome(store.store_opaque_mut().transaction_state_mut())?;
    #[cfg(test)]
    visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::AfterRecordTransition)?;
    #[cfg(test)]
    if !terminal.after_publish_hook_ran {
        terminal.after_publish_hook_ran = true;
        visibility.run_after_publish_hook_for_test()?;
    }
    let persistent_gc_delta = terminal.persistent_gc_delta.clone();
    {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        let _ = state.observe_persistent_gc_commit_delta_after_commit_best_effort(
            object_table,
            &persistent_gc_delta,
        );
    }
    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.gc_observe");
    #[cfg(test)]
    visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::DuringCleanup)?;
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .finish_mvcc_commit_cleanup()?;
    #[cfg(test)]
    crate::runtime::transaction::cost_probe::mark("mv.cleanup");
    terminal.certification.take();
    Ok(())
}

fn rollback_mvcc_current_values(
    store: &mut dyn VMStore,
    visibility: &Arc<MvccRuntime>,
    terminal: &mut SelectedMvccTerminalCommitState,
) -> Result<()> {
    #[cfg(not(test))]
    let _ = visibility;

    // The homes were written last (Undo), so they are restored first.
    mvcc_commit_sequence::rollback_mvcc_home_values(store, visibility, terminal)?;

    let objects = terminal
        .installed
        .objects
        .iter()
        .rev()
        .copied()
        .collect::<Vec<_>>();
    for object in objects {
        let prepared = terminal
            .prepared
            .objects
            .get(&object)
            .context("installed MVCC object has no prepared value")?
            .clone();
        let object_table = store.store_opaque_mut().transaction_object_table_mut();
        match prepared.predecessor {
            Some(predecessor) => {
                object_table.install_current_payload_snapshot(object, &predecessor)?
            }
            None => {
                object_table.free(object)?;
            }
        }
        terminal.installed.objects.remove(&object);
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::DuringRollback)?;
    }

    ensure!(
        terminal.installed.table_sizes.is_empty(),
        "MVCC rollback cannot shrink an installed table size"
    );
    let tables = terminal
        .installed
        .tables
        .iter()
        .rev()
        .copied()
        .collect::<Vec<_>>();
    for granule in tables {
        let predecessor = terminal
            .prepared
            .tables
            .get(&granule)
            .context("installed MVCC table has no predecessor")?
            .predecessor
            .clone();
        install_mvcc_table_value(store, terminal.instance, granule, &predecessor)?;
        terminal.installed.tables.remove(&granule);
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::DuringRollback)?;
    }

    let globals = terminal
        .installed
        .globals
        .iter()
        .rev()
        .copied()
        .collect::<Vec<_>>();
    for granule in globals {
        let predecessor = terminal
            .prepared
            .globals
            .get(&granule)
            .context("installed MVCC global has no predecessor")?
            .predecessor;
        install_mvcc_global_value(store, terminal.instance, granule, predecessor)?;
        terminal.installed.globals.remove(&granule);
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::DuringRollback)?;
    }

    ensure!(
        terminal.installed.memory_sizes.is_empty(),
        "MVCC rollback cannot shrink an installed memory size"
    );
    let memories = terminal
        .installed
        .memories
        .iter()
        .rev()
        .copied()
        .collect::<Vec<_>>();
    for granule in memories {
        let predecessor = terminal
            .prepared
            .memories
            .get(&granule)
            .context("installed MVCC memory has no predecessor")?
            .predecessor
            .clone();
        if mvcc_memory_install_requires_growth(terminal, granule)? {
            install_mvcc_memory_value_within_capacity(
                store,
                terminal.instance,
                granule,
                &predecessor,
            )?;
        } else {
            install_mvcc_memory_value(store, terminal.instance, granule, &predecessor)?;
        }
        terminal.installed.memories.remove(&granule);
        #[cfg(test)]
        visibility.inject_commit_fault_for_test(MvccCommitFaultPoint::DuringRollback)?;
    }
    Ok(())
}

fn mvcc_memory_install_requires_growth(
    terminal: &SelectedMvccTerminalCommitState,
    granule: GranuleId,
) -> Result<bool> {
    let GranuleId::TMemory {
        instance,
        memory_index,
        granule_index,
    } = granule
    else {
        bail!("MVCC memory growth check received a non-memory granule");
    };
    let size_key = GranuleId::TMemorySize {
        instance,
        memory_index,
    };
    let Some(size) = terminal.prepared.memory_sizes.get(&size_key) else {
        return Ok(false);
    };
    let granule_start = granule_index
        .checked_mul(u64::try_from(TMEMORY_GRANULE_SIZE).unwrap())
        .context("MVCC memory granule offset overflow")?;
    let old_bytes = size
        .predecessor
        .checked_mul(u64::try_from(crate::runtime::vm::memory::tmemory::WASM_PAGE_SIZE).unwrap())
        .context("MVCC predecessor memory size overflow")?;
    Ok(granule_start >= old_bytes)
}

fn mvcc_memory_backend(
    store: &mut dyn VMStore,
    default_instance: InstanceId,
    granule: GranuleId,
) -> Result<TMemoryBackend> {
    let GranuleId::TMemory {
        instance,
        memory_index,
        ..
    } = granule
    else {
        bail!("MVCC memory backend query received a non-memory granule");
    };
    let owner = instance
        .map(InstanceId::from_u32)
        .unwrap_or(default_instance);
    let instance_ref = store.instance_mut(owner);
    let instance_ref = instance_ref.as_ref();
    let tmemory = instance_ref
        .get_tmemory(TMemoryIndex::from_u32(memory_index))
        .context("transactional memory operation targeted non-transactional memory")?;
    Ok(tmemory.backend())
}

fn reserve_mvcc_memory_capacity(
    store: &mut dyn VMStore,
    terminal: &SelectedMvccTerminalCommitState,
    granule: GranuleId,
) -> Result<()> {
    let GranuleId::TMemory {
        instance,
        memory_index,
        ..
    } = granule
    else {
        bail!("MVCC memory capacity reservation received a non-memory granule");
    };
    let size_key = GranuleId::TMemorySize {
        instance,
        memory_index,
    };
    let target_pages = terminal
        .prepared
        .memory_sizes
        .get(&size_key)
        .context("MVCC hidden-capacity install is missing its prepared memory size")?
        .value;
    let owner = instance
        .map(InstanceId::from_u32)
        .unwrap_or(terminal.instance);
    let mut instance_ref = store.instance_mut(owner);
    let tmemory = instance_ref
        .as_mut()
        .get_tmemory_mut(TMemoryIndex::from_u32(memory_index))
        .context("transactional memory operation targeted non-transactional memory")?;
    tmemory.reserve_backing_capacity_to_pages_for_mvcc(target_pages)
}

fn install_mvcc_memory_value(
    store: &mut dyn VMStore,
    default_instance: InstanceId,
    granule: GranuleId,
    value: &[u8],
) -> Result<()> {
    let GranuleId::TMemory {
        instance,
        memory_index,
        granule_index,
    } = granule
    else {
        bail!("MVCC memory installer received a non-memory granule");
    };
    let owner = instance
        .map(InstanceId::from_u32)
        .unwrap_or(default_instance);
    let mut instance_ref = store.instance_mut(owner);
    let tmemory = instance_ref
        .as_mut()
        .get_tmemory_mut(TMemoryIndex::from_u32(memory_index))
        .context("transactional memory operation targeted non-transactional memory")?;
    tmemory.commit_staged_tmemory_granules_direct(&[(granule_index, value.to_vec())])
}

fn install_mvcc_memory_value_within_capacity(
    store: &mut dyn VMStore,
    default_instance: InstanceId,
    granule: GranuleId,
    value: &[u8],
) -> Result<()> {
    let GranuleId::TMemory {
        instance,
        memory_index,
        granule_index,
    } = granule
    else {
        bail!("MVCC memory capacity installer received a non-memory granule");
    };
    let owner = instance
        .map(InstanceId::from_u32)
        .unwrap_or(default_instance);
    let mut instance_ref = store.instance_mut(owner);
    let tmemory = instance_ref
        .as_mut()
        .get_tmemory_mut(TMemoryIndex::from_u32(memory_index))
        .context("transactional memory operation targeted non-transactional memory")?;
    tmemory.commit_staged_tmemory_granule_within_capacity_for_mvcc(granule_index, value)
}

fn install_mvcc_global_value(
    store: &mut dyn VMStore,
    default_instance: InstanceId,
    granule: GranuleId,
    value: GlobalSnapshot,
) -> Result<()> {
    let GranuleId::TGlobal {
        instance,
        global_index,
        ..
    } = granule
    else {
        bail!("MVCC global installer received a non-global granule");
    };
    let owner = instance
        .map(InstanceId::from_u32)
        .unwrap_or(default_instance);
    let global_index = TGlobalIndex::from_u32(global_index);
    let (_, _, wasm_ty) = transaction_global(store, owner, global_index.as_u32())?;
    let mut global = global_definition_ptr(store, owner, global_index)?;
    write_transaction_global_snapshot(
        store.store_opaque_mut(),
        unsafe { global.as_mut() },
        wasm_ty,
        value,
    )
}

fn install_mvcc_table_value(
    store: &mut dyn VMStore,
    default_instance: InstanceId,
    granule: GranuleId,
    value: &TableGranuleSnapshot,
) -> Result<()> {
    let GranuleId::TTable {
        instance,
        table_index,
        granule_index,
    } = granule
    else {
        bail!("MVCC table installer received a non-table granule");
    };
    let owner = instance
        .map(InstanceId::from_u32)
        .unwrap_or(default_instance);
    let start = granule_index
        .checked_mul(TableGranuleSnapshot::ELEMENT_CAPACITY)
        .context("MVCC table granule offset overflow")?;
    for (offset, element) in value.elements().iter().copied().enumerate() {
        let element_index = start
            .checked_add(u64::try_from(offset).context("MVCC table offset overflow")?)
            .context("MVCC table element index overflow")?;
        write_table_element_snapshot(store, owner, table_index, element_index, element)?;
    }
    Ok(())
}

fn current_tmemory_granule(
    store: &mut dyn VMStore,
    instance: InstanceId,
    memory_index: u32,
    granule_index: u64,
    value_len: usize,
) -> Result<Vec<u8>> {
    let addr = granule_index
        .checked_mul(u64::try_from(crate::runtime::transaction::TMEMORY_GRANULE_SIZE).unwrap())
        .context("tmemory granule address overflow")?;
    let memory_index = TMemoryIndex::from_u32(memory_index);
    let pages = current_tmemory_pages(store, instance, memory_index)?;
    let byte_len = pages
        .checked_mul(u64::try_from(crate::runtime::vm::memory::tmemory::WASM_PAGE_SIZE).unwrap())
        .context("tmemory byte length overflow")?;
    if addr >= byte_len {
        return Ok(vec![0; value_len]);
    }
    let instance_ref = store.instance_mut(instance);
    let instance_ref = instance_ref.as_ref();
    let tmemory = instance_ref
        .get_tmemory(memory_index)
        .context("transactional memory operation targeted non-transactional memory")?;
    Ok(collect_tmemory_access_snapshot(tmemory, addr, value_len)?
        .into_granules()
        .into_iter()
        .next()
        .context("current tmemory snapshot is missing its granule")?
        .into_bytes())
}

/// Whether a nonzero native GC word names an `externref`.
///
/// Under offset addressing transactional objects are offset words, so a
/// native GC word in a staged global is either an `externref`, which MVCC
/// history must name by its durable identity, or an ordinary WasmGC object or
/// `i31` in an ordinary reference global. The latter keep their native word,
/// exactly as with object-table addressing: commit promotion already bound
/// each ordinary object to its persistent copy.
fn native_gc_word_is_externref(store: &StoreOpaque, raw: u32) -> Result<bool> {
    let gc_ref = VMGcRef::from_raw_u32(raw).context("invalid native GC reference")?;
    if gc_ref.is_i31() {
        return Ok(false);
    }
    let gc_store = store.require_gc_store()?;
    Ok(gc_ref.as_externref(&*gc_store.gc_heap).is_some())
}

pub(super) fn semantic_transaction_global_snapshot(
    store: &mut StoreOpaque,
    snapshot: GlobalSnapshot,
) -> Result<GlobalSnapshot> {
    if SELECTED_IS_OFFSET
        && let GlobalSnapshot::TxnRef(raw) = snapshot
        && matches!(
            SelectedAddressing::classify_ref(SelectedRef::from_bits(raw))?,
            RefClass::Extern(_)
        )
    {
        let native = SelectedAddressing::extern_native_raw(store, SelectedRef::from_bits(raw))?;
        return Ok(GlobalSnapshot::SelectedExternRef(
            SelectedAddressing::extern_durable_identity_for_native(store, native)?,
        ));
    }
    let snapshot = if SELECTED_IS_OFFSET
        && let GlobalSnapshot::ExternalizedRef { wrapper, inner } = snapshot
    {
        GlobalSnapshot::RootedExtern {
            wrapper: retain_native_extern_root(store, wrapper)?,
            inner: Some(inner),
        }
    } else {
        snapshot
    };
    if let GlobalSnapshot::RootedExtern { wrapper, inner } = snapshot {
        let raw = rooted_extern_word(store, wrapper)?;
        if inner.is_none() {
            return Ok(GlobalSnapshot::NativeExternRef(
                SelectedAddressing::extern_durable_identity_for_native(store, raw)?,
            ));
        }
        return store
            .transaction_state()
            .global_snapshot_for_shared_visibility(store.transaction_object_table(), snapshot);
    }
    if SELECTED_IS_OFFSET
        && let GlobalSnapshot::GcRef(raw) = snapshot
        && raw != 0
        && native_gc_word_is_externref(store, raw)?
    {
        return Ok(GlobalSnapshot::NativeExternRef(
            SelectedAddressing::extern_durable_identity_for_native(store, raw)?,
        ));
    }
    if matches!(
        snapshot,
        GlobalSnapshot::TxnRef(_) | GlobalSnapshot::ExternalizedRef { .. }
    ) {
        store
            .transaction_state()
            .global_snapshot_for_shared_visibility(store.transaction_object_table(), snapshot)
    } else {
        Ok(snapshot)
    }
}

fn semantic_transaction_table_granule(
    store: &mut StoreOpaque,
    snapshot: TableGranuleSnapshot,
) -> Result<TableGranuleSnapshot> {
    TableGranuleSnapshot::new(
        snapshot
            .into_elements()
            .into_iter()
            .map(|element| {
                if SELECTED_IS_OFFSET
                    && let TableElementSnapshot::TxnRef(raw) = element
                    && matches!(
                        SelectedAddressing::classify_ref(SelectedRef::from_bits(raw))?,
                        RefClass::Extern(_)
                    )
                {
                    let native =
                        SelectedAddressing::extern_native_raw(store, SelectedRef::from_bits(raw))?;
                    return Ok(TableElementSnapshot::SelectedExternRef(
                        SelectedAddressing::extern_durable_identity_for_native(store, native)?,
                    ));
                }

                if let TableElementSnapshot::RootedExtern { wrapper, inner } = element {
                    let raw = rooted_extern_word(store, wrapper)?;
                    if inner.is_none() {
                        return Ok(TableElementSnapshot::NativeExternRef(
                            SelectedAddressing::extern_durable_identity_for_native(store, raw)?,
                        ));
                    }
                    return store
                        .transaction_state()
                        .table_snapshot_for_shared_visibility(
                            store.transaction_object_table(),
                            element,
                        );
                }
                if SELECTED_IS_OFFSET
                    && let TableElementSnapshot::GcRef(raw) = element
                    && raw != 0
                {
                    if let Some(inner) = transaction_externalized_ref_raw(store, raw)? {
                        let wrapper = retain_native_extern_root(store, raw)?;
                        return store
                            .transaction_state()
                            .table_snapshot_for_shared_visibility(
                                store.transaction_object_table(),
                                TableElementSnapshot::RootedExtern {
                                    wrapper,
                                    inner: Some(inner),
                                },
                            );
                    }
                    return Ok(TableElementSnapshot::NativeExternRef(
                        SelectedAddressing::extern_durable_identity_for_native(store, raw)?,
                    ));
                }
                store
                    .transaction_state()
                    .table_snapshot_for_shared_visibility(store.transaction_object_table(), element)
            })
            .collect::<Result<Vec<_>>>()?,
    )
}

fn read_global_snapshot_like(
    store: &mut dyn VMStore,
    instance: InstanceId,
    global: TGlobalIndex,
    _value: GlobalSnapshot,
) -> Result<GlobalSnapshot> {
    let (_, _, wasm_ty) = transaction_global(store, instance, global.as_u32())?;
    read_global_snapshot(store, instance, global, wasm_ty)
}
