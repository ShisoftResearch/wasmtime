//! The MVCC side of the transaction state: the terminal commit state that
//! `vm/libcalls/mvcc_commit.rs` drives, its certification and commit context,
//! and the staged-object queries only the MVCC commit makes. Compiled only
//! into MVCC builds (`Visibility::MULTIVERSION`); the single-version commit
//! needs none of it.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MvccTerminalDecision {
    Abortable,
    Rollback,
    ForceCommit,
}

/// The MVCC terminal commit state of the build's addressing mode:
/// `MvccTerminalCommitState` of `SelectedAddressing` (`PersistentOffset`
/// under `transaction-address-offset`, else `ObjectTableAddressing`).
/// Compiled only with `transaction-mvcc`.
pub(crate) type SelectedMvccTerminalCommitState = MvccTerminalCommitState<SelectedAddressing>;

/// What only MVCC visibility keeps in the transaction state
/// (`Visibility::State`, a `VisibilityState`): the terminal commit that
/// outlives the call that began it. The active transaction's is in the
/// state, a suspended one's in its workspace.
///
/// **Selected by:** `MvccVisibility::State`, under `transaction-mvcc`, for
/// addressing mode `A`.
///
/// **Compared with siblings:** `SingleVersionState` is zero-sized and never
/// pending. This one reports a pending commit while `terminal_commit` is
/// set, so the unwind boundary keeps that workspace, `ensure_active` refuses
/// operations (`MVCC terminal commit retry is pending`), and the libcalls
/// finish the commit before a new transaction begins.
///
/// **State:** `terminal_commit`, set by the MVCC commit driver when a
/// commit outlives its call and cleared when it completes; it moves with the
/// workspace on suspend and resume. Test builds add the benchmark's terminal
/// commit (moved the same way) and a Store-level counter that stays.
///
/// **Hot path:** `terminal_commit_pending` and `ensure_no_terminal_commit`
/// are one `Option` check each, run by every transaction operation.
///
/// Manual: M01 1.5 (Interface: `Visibility`).
#[derive(Debug)]
pub(crate) struct MvccState<A: Addressing> {
    /// The terminal commit in flight, retried by the next commit call
    /// (`vm/libcalls/mvcc_commit.rs`).
    pub(crate) terminal_commit: Option<MvccTerminalCommitState<A>>,
    /// The benchmark's terminal commit (`benchmark_mvcc.rs`).
    #[cfg(test)]
    pub(crate) benchmark_terminal_commit:
        Option<super::benchmark_mvcc::BenchmarkMvccTerminalCommitState>,
    /// Store level, not part of a workspace: versions the benchmark commit
    /// created before an error.
    #[cfg(test)]
    pub(crate) benchmark_committed_versions_after_error: u64,
}

impl<A: Addressing> Default for MvccState<A> {
    fn default() -> Self {
        Self {
            terminal_commit: None,
            #[cfg(test)]
            benchmark_terminal_commit: None,
            #[cfg(test)]
            benchmark_committed_versions_after_error: 0,
        }
    }
}

impl<A: Addressing> VisibilityState for MvccState<A> {
    #[inline(always)]
    fn terminal_commit_pending(&self) -> bool {
        #[cfg(test)]
        if self.benchmark_terminal_commit.is_some() {
            return true;
        }
        self.terminal_commit.is_some()
    }

    #[inline]
    fn ensure_no_terminal_commit(&self) -> Result<()> {
        ensure!(
            self.terminal_commit.is_none(),
            "MVCC terminal commit retry is pending"
        );
        #[cfg(test)]
        ensure!(
            self.benchmark_terminal_commit.is_none(),
            "benchmark MVCC terminal commit retry is pending"
        );
        Ok(())
    }

    #[inline]
    fn take_workspace(&mut self) -> Self {
        Self {
            terminal_commit: self.terminal_commit.take(),
            #[cfg(test)]
            benchmark_terminal_commit: self.benchmark_terminal_commit.take(),
            #[cfg(test)]
            benchmark_committed_versions_after_error: 0,
        }
    }

    #[inline]
    fn install_workspace(&mut self, workspace: Self) {
        self.terminal_commit = workspace.terminal_commit;
        #[cfg(test)]
        {
            self.benchmark_terminal_commit = workspace.benchmark_terminal_commit;
        }
    }
}

#[derive(Debug)]
pub(crate) struct MvccTerminalCommitState<A: Addressing> {
    pub(crate) prepared_commit: <<A as Addressing>::Commit as CommitStaging>::Prepared,
    // Retain authority across uncertain LP/errors until all root fixups finish.
    pub(crate) commit_admission: Option<<<A as Addressing>::Commit as CommitStaging>::Admission>,
    pub(crate) instance: InstanceId,
    pub(crate) stream_id: u32,
    pub(crate) txid: u32,
    pub(crate) commit: Arc<mvcc::CommitRecord>,
    pub(crate) pending: Option<mvcc::PendingCommitRegistration>,
    pub(crate) certification: Option<concurrency::MvccCertificationPermit>,
    pub(crate) user_region_permit: Option<region_runtime::UserTransactionRegionPermit>,
    pub(crate) prepared: PreparedDomainValues,
    pub(crate) installed: InstalledDomainKeys,
    /// Granules whose logging-scheme image is durable in the log: an undo
    /// before-image (Zero, Undo) or a redo after-image (Redo).
    pub(crate) image_logged: BTreeSet<GranuleId>,
    pub(crate) durable_publications: Vec<persist::PendingPublication>,
    pub(crate) durable_publication_markers: Vec<PendingCommitLogEntry>,
    pub(crate) durable_publications_installed: BTreeSet<usize>,
    pub(crate) root_delta: PersistentRootDelta,
    pub(crate) persistent_gc_delta: PersistentGcCommitDelta,
    pub(crate) volatile_objects: Vec<(ObjectId, ObjectPayload)>,
    /// The objects this commit registers in the home version store (written
    /// in place, or published out of place over a store chain).
    pub(crate) homes: MvccTerminalHomes,
    pub(crate) final_marker: Option<PendingCommitLogEntry>,
    pub(crate) lp_published: bool,
    pub(crate) decision: MvccTerminalDecision,
    pub(crate) root_applied: bool,
    pub(crate) version_bumps_applied: bool,
    pub(crate) completion_error: Option<String>,
    #[cfg(test)]
    pub(crate) inside_install_hook_ran: bool,
    #[cfg(test)]
    pub(crate) before_publish_hook_ran: bool,
    #[cfg(test)]
    pub(crate) after_publish_hook_ran: bool,
}

impl TransactionState {
    pub(crate) fn active_mvcc_commit_context(
        &self,
    ) -> Result<(
        Arc<mvcc::MvccRuntime>,
        CommitTimestamp,
        TransactionId,
        BTreeSet<GranuleId>,
        BTreeSet<GranuleId>,
    )> {
        let transaction = self.active_transaction_required()?;
        let context = self.active_visibility_read_context()?;
        Ok((
            context.visibility.runtime().clone(),
            context.snapshot,
            transaction,
            self.read_granules.clone(),
            self.write_granules.clone(),
        ))
    }

    pub(crate) fn acquire_active_mvcc_certification(
        &self,
        runtime: &Arc<mvcc::MvccRuntime>,
        snapshot: CommitTimestamp,
        transaction: TransactionId,
        reads: &BTreeSet<GranuleId>,
        writes: &BTreeSet<GranuleId>,
    ) -> Result<concurrency::MvccCertificationPermit> {
        if let Some(region) = &self.shared_region_runtime {
            return region.acquire_mvcc_certification(
                transaction,
                reads,
                writes,
                snapshot,
                runtime,
            );
        }
        let permit = self
            .concurrency
            .acquire_mvcc_certification(transaction, reads, writes)?;
        for granule in reads.union(writes).copied() {
            ensure!(
                runtime.latest_committed_timestamp(granule)? <= snapshot,
                "transaction MVCC certification conflict on {granule:?}"
            );
        }
        Ok(permit)
    }

    pub(crate) fn install_mvcc_terminal_commit(
        &mut self,
        terminal: SelectedMvccTerminalCommitState,
    ) -> Result<()> {
        // Retaining an uncertain terminal is bookkeeping, not permission to
        // mutate. `ensure_active` intentionally blocks such mutations, so check
        // ownership directly while preserving every permit and pending record.
        let thread_transaction = current_thread_transaction();
        // Quarantine clears TLS. Only this bound publication's explicit recovery
        // phase proves ownership then; a runtime-wide recovery flag does not.
        let quarantined_owner = SelectedCommitStaging::quarantined_owner(
            self,
            thread_transaction,
            terminal.stream_id,
            terminal.txid,
        );
        ensure!(
            self.active.is_some() && (thread_transaction == self.active || quarantined_owner),
            "terminal commit state requires its active transaction"
        );
        ensure!(
            self.visibility_state.terminal_commit.is_none(),
            "MVCC terminal commit state is already installed"
        );
        self.visibility_state.terminal_commit = Some(terminal);
        Ok(())
    }

    pub(crate) fn take_mvcc_terminal_commit(&mut self) -> Option<SelectedMvccTerminalCommitState> {
        self.visibility_state.terminal_commit.take()
    }

    pub(crate) fn has_mvcc_terminal_commit(&self) -> bool {
        self.visibility_state.terminal_commit.is_some()
    }

    pub(crate) fn prepare_mvcc_root_commit_completion(
        &mut self,
        delta: PersistentRootDelta,
    ) -> Result<()> {
        self.begin_terminal_commit()?;
        self.ensure_no_pending_conflict_aborted_allocated_objects()?;
        self.retry_post_commit_linear_undo_retirement();
        if self.shared_region_runtime.is_some() {
            self.commit_shared_persistent_root_delta_before_complete_commit(delta)?;
        } else {
            self.apply_committed_persistent_root_delta(delta)?;
        }
        Ok(())
    }

    pub(crate) fn prepare_mvcc_version_commit_completion(&mut self) -> Result<()> {
        self.begin_terminal_commit()?;
        self.ensure_no_pending_conflict_aborted_allocated_objects()?;
        self.bump_active_versioned_write_granules()
    }

    pub(crate) fn finish_mvcc_commit_cleanup(&mut self) -> Result<()> {
        let transaction = self.active_transaction_required()?;
        self.finish_commit_after_policy_hook(transaction)
    }

    pub(crate) fn has_staged_object_payloads(&self) -> bool {
        !self.staged_objects.is_empty()
    }

    pub(crate) fn staged_object_payloads_for_commit(
        &self,
        object_table: &ObjectTable,
    ) -> Result<Vec<(ObjectId, ObjectPayload)>> {
        self.ensure_active()?;
        let pending_in_place = self.pending_in_place_promotions();
        self.staged_objects
            .iter()
            .filter_map(
                |(&object, record)| match object_table.is_persistent(object) {
                    Ok(true) => Some(Ok((object, record.payload().clone()))),
                    Ok(false) if pending_in_place.contains(&object) => {
                        Some(Ok((object, record.payload().clone())))
                    }
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                },
            )
            .collect()
    }

    /// The durable side of an MVCC commit's objects: out-of-place
    /// publications (new objects, and every object under Zero), the volatile
    /// objects, and, under Undo, the in-place home updates of committed
    /// persistent objects (chosen exactly as the single-version commit does).
    pub(crate) fn prepare_mvcc_object_payload_publications(
        &mut self,
        object_table: &mut ObjectTable,
    ) -> Result<(
        Vec<persist::PendingPublication>,
        Vec<(ObjectId, ObjectPayload)>,
        MvccTerminalHomes,
    )> {
        self.ensure_active()?;
        let pending_in_place = self.pending_in_place_promotions();
        let updates = self
            .staged_objects
            .iter()
            .map(|(&object_id, record)| {
                let payload = record.payload().clone();
                ensure!(
                    object_table.kind(object_id)? == payload.kind(),
                    "object payload kind does not match object table slot kind"
                );
                Ok((
                    object_id,
                    payload,
                    object_table.is_persistent(object_id)?,
                    pending_in_place.contains(&object_id),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let reserved_object_versions = if let Some(runtime) = &self.shared_region_runtime {
            runtime.reserve_persistent_object_record_versions(updates.iter().filter_map(
                |(object_id, _, persistent, pending)| {
                    (*persistent || *pending).then_some(*object_id)
                },
            ))?
        } else {
            BTreeMap::new()
        };
        let in_place = self.mvcc_in_place_home_store().is_some();
        let mut home_updates = Vec::new();
        let mut published_existing = Vec::new();
        let mut publications = Vec::new();
        let mut volatile = Vec::new();
        for (object_id, payload, persistent, pending) in updates {
            if !persistent && !pending {
                volatile.push((object_id, payload));
                continue;
            }
            if in_place
                && persistent
                && !pending
                && <SelectedAddressing as addressing::HomeAddressing>::writes_home_in_place(
                    !pending_in_place.is_empty(),
                )
            {
                if let Some(update) = object_table.object_home_update(object_id, &payload, &pending_in_place)? {
                    home_updates.push(update);
                    continue;
                }
            }
            if persistent && !pending {
                published_existing.push(object_id);
            }
            let version = reserved_object_versions.get(&object_id).copied();
            let mut publication = if pending || !pending_in_place.is_empty() {
                if let Some(version) = version {
                    object_table.workspace_shared_object_pending_publication_from_payload_with_record_version(
                            object_id,
                            &payload,
                            version,
                            &pending_in_place,
                        )?
                } else {
                    object_table.workspace_shared_object_pending_publication_from_payload(
                        object_id,
                        &payload,
                        &pending_in_place,
                    )?
                }
            } else if let Some(version) = version {
                object_table
                    .persistent_object_pending_publication_from_payload_with_record_version(
                        object_id, &payload, version,
                    )?
            } else {
                object_table
                    .persistent_object_pending_publication_from_payload(object_id, &payload)?
            };
            if pending {
                publication.bumps_object_granule_version = self.owns_object_write(object_id);
            }
            publications.push(publication);
        }
        let homes = self.mvcc_terminal_homes(object_table, home_updates, &published_existing)?;
        Ok((publications, volatile, homes))
    }

    pub(crate) fn object_is_newly_allocated_for_commit(&self, object: ObjectId) -> Result<bool> {
        self.ensure_active()?;
        Ok(self.allocated_objects.contains(&object)
            || self.promoted_objects.get(&object) == Some(&object))
    }

    pub(crate) fn direct_extern_history_is_quiescent(&self) -> Result<bool> {
        self.visibility_for_new_workspace()
            .extern_bridge_history_is_quiescent()
    }

    #[cfg(test)]
    pub(in crate::runtime::transaction) fn begin_visibility_gc_barrier_for_test(
        &self,
    ) -> Result<super::mvcc::MvccGcBarrierPermit> {
        self.visibility.begin_gc_barrier_for_test()
    }
}
