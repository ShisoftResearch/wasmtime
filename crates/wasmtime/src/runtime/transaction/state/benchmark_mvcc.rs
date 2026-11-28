//! The single-tmemory benchmark commit under MVCC (unit tests only): the
//! benchmark's terminal commit, driven without a Store, with its fault
//! injection points. The single-version benchmark commit is in `state.rs`.
use super::*;

#[derive(Debug)]
pub(crate) struct BenchmarkMvccTerminalCommitState {
    visibility: Arc<mvcc::MvccRuntime>,
    commit: Arc<mvcc::CommitRecord>,
    pending: Option<mvcc::PendingCommitRegistration>,
    certification: Option<concurrency::MvccCertificationPermit>,
    user_region_permit: Option<region_runtime::UserTransactionRegionPermit>,
    prepared: PreparedDomainValues,
    /// Granules whose home holds the prepared value. Written before the
    /// commit point unless `homes_after_commit`; a rollback restores exactly
    /// these.
    installed: BTreeSet<GranuleId>,
    /// Granules whose logging-scheme image is durable in the log: an undo
    /// before-image (Zero, Undo) or a redo after-image (Redo).
    image_logged: BTreeSet<GranuleId>,
    /// The homes are written after the commit point
    /// (`LoggingScheme::HOMES_AFTER_COMMIT` on a logged memory). Fixed by the
    /// first pre-commit step, so a retry resumes the same sequence.
    homes_after_commit: bool,
    /// `homes_after_commit`: every home is installed and the commit's image
    /// chunks were handed to retirement (`finish_tmemory_redo_install`).
    images_retired: bool,
    stream_id: u32,
    txid: u32,
    final_marker: Option<PendingCommitLogEntry>,
    lp_published: bool,
    version_bumps_applied: bool,
    wrote: bool,
    decision: MvccTerminalDecision,
    completion_error: Option<String>,
}

impl TransactionState {
    pub(crate) fn take_benchmark_committed_mvcc_versions_after_error(&mut self) -> u64 {
        mem::take(&mut self.visibility_state.benchmark_committed_versions_after_error)
    }

    pub(super) fn commit_single_tmemory_for_benchmark_mvcc(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
    ) -> Result<bool> {
        if self.visibility_state.benchmark_terminal_commit.is_some() {
            return self.drive_benchmark_mvcc_terminal_commit(tmemory);
        }

        let (visibility, snapshot, transaction, reads, writes) =
            self.active_mvcc_commit_context()?;
        self.ensure_publication_allocator_initialized()?;
        let shared_runtime = self.shared_region_runtime_for_publication().cloned();
        let user_region_permit = shared_runtime
            .as_ref()
            .map(TransactionRegionRuntime::begin_user_transaction_region)
            .transpose()?;

        if writes.is_empty() {
            self.begin_terminal_commit()?;
            self.complete_commit()?;
            drop(user_region_permit);
            return Ok(false);
        }

        let write_versions = {
            let tmemory = tmemory
                .lock()
                .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
            writes
                .iter()
                .copied()
                .map(|granule| {
                    let GranuleId::TMemory {
                        instance: None,
                        memory_index: 0,
                        granule_index,
                    } = granule
                    else {
                        bail!("single-tmemory benchmark state contains a non-benchmark granule")
                    };
                    let granule_index = usize::try_from(granule_index)
                        .context("benchmark tmemory granule index does not fit usize")?;
                    Ok((granule, tmemory.granule_version(granule_index)?))
                })
                .collect::<Result<BTreeMap<_, _>>>()?
        };
        self.validate_active_writes_with(&mut |granule| {
            write_versions
                .get(&granule)
                .copied()
                .context("benchmark tmemory write-validation granule was not captured")
        })?;

        let certification = match self.acquire_active_mvcc_certification(
            &visibility,
            snapshot,
            transaction,
            &reads,
            &writes,
        ) {
            Ok(certification) => certification,
            Err(error) => {
                let cleanup = if self.active_transaction().is_some() {
                    self.abort()
                } else {
                    Ok(())
                };
                self.record_benchmark_cleanup_failure_for_test(&cleanup);
                return combine_operation_and_cleanup_results(
                    Err(error),
                    cleanup,
                    "failed to abort benchmark transaction after MVCC certification conflict",
                );
            }
        };
        let (commit, pending) = match visibility.begin_pending_commit() {
            Ok(pending) => pending,
            Err(error) => {
                let cleanup = if self.active_transaction().is_some() {
                    self.abort()
                } else {
                    Ok(())
                };
                self.record_benchmark_cleanup_failure_for_test(&cleanup);
                return combine_operation_and_cleanup_results(
                    Err(error),
                    cleanup,
                    "failed to abort benchmark transaction after pending-commit registration",
                );
            }
        };

        let publication_ids = self.durable_publication_ids();
        let (stream_id, txid) = match publication_ids {
            Ok(ids) => ids,
            Err(error) => {
                return self.finish_benchmark_mvcc_uninstalled_failure(
                    tmemory,
                    visibility,
                    commit,
                    pending,
                    certification,
                    user_region_permit,
                    PreparedDomainValues::default(),
                    0,
                    0,
                    error,
                );
            }
        };

        let preparation = (|| -> Result<PreparedDomainValues> {
            let staged = self.staged_tmemory_granules_owned(None, 0)?;
            let tmemory_guard = tmemory
                .lock()
                .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
            let mut physical_values = PreparedDomainValues::default();
            for (granule, granule_index, value) in staged {
                let addr = u64::try_from(granule_index)
                    .context("benchmark tmemory granule index does not fit u64")?
                    .checked_mul(u64::try_from(TMEMORY_GRANULE_SIZE).unwrap())
                    .context("benchmark tmemory granule address overflow")?;
                let predecessor =
                    collect_tmemory_access_snapshot(&tmemory_guard, addr, value.len())?.bytes;
                ensure!(
                    physical_values
                        .memories
                        .insert(granule, PreparedValue { predecessor, value })
                        .is_none(),
                    "benchmark tmemory granule was prepared more than once"
                );
            }
            drop(tmemory_guard);
            visibility.run_predecessor_collected_hook_for_test()?;
            let shards = mvcc::DomainShardSet::of_values(&physical_values);
            let mut prepare = visibility.begin_prepare_in(commit.clone(), shards)?;
            prepare.append_prepared_values(physical_values)?;
            Ok(prepare.into_values())
        })();
        let prepared = match preparation {
            Ok(prepared) => prepared,
            Err(error) => {
                return self.finish_benchmark_mvcc_uninstalled_failure(
                    tmemory,
                    visibility,
                    commit,
                    pending,
                    certification,
                    user_region_permit,
                    PreparedDomainValues::default(),
                    stream_id,
                    txid,
                    error,
                );
            }
        };

        if let Err(error) = self.begin_terminal_commit() {
            return self.finish_benchmark_mvcc_uninstalled_failure(
                tmemory,
                visibility,
                commit,
                pending,
                certification,
                user_region_permit,
                prepared,
                stream_id,
                txid,
                error,
            );
        }

        self.visibility_state.benchmark_terminal_commit = Some(BenchmarkMvccTerminalCommitState {
            visibility,
            commit,
            pending: Some(pending),
            certification: Some(certification),
            user_region_permit,
            wrote: !prepared.memories.is_empty(),
            prepared,
            installed: BTreeSet::new(),
            image_logged: BTreeSet::new(),
            homes_after_commit: false,
            images_retired: false,
            stream_id,
            txid,
            final_marker: None,
            lp_published: false,
            version_bumps_applied: false,
            decision: MvccTerminalDecision::Abortable,
            completion_error: None,
        });
        self.drive_benchmark_mvcc_terminal_commit(tmemory)
    }

    pub(crate) fn benchmark_mvcc_version_count_for_commit(&self) -> Result<u64> {
        let count = match &self.visibility_state.benchmark_terminal_commit {
            Some(terminal) => terminal.prepared.memories.len(),
            None => self
                .staged_granules
                .keys()
                .filter(|granule| {
                    matches!(
                        granule,
                        GranuleId::TMemory {
                            instance: None,
                            memory_index: 0,
                            ..
                        }
                    )
                })
                .count(),
        };
        u64::try_from(count).context("benchmark MVCC created-version count does not fit u64")
    }

    pub(crate) fn has_benchmark_mvcc_terminal_for_test(&self) -> bool {
        self.visibility_state.benchmark_terminal_commit.is_some()
    }

    /// The retained benchmark terminal commit's durable stream and txid.
    pub(crate) fn benchmark_mvcc_terminal_publication_for_test(&self) -> Option<(u32, u32)> {
        self.visibility_state.benchmark_terminal_commit
            .as_ref()
            .map(|terminal| (terminal.stream_id, terminal.txid))
    }

    fn finish_benchmark_mvcc_uninstalled_failure(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        visibility: Arc<mvcc::MvccRuntime>,
        commit: Arc<mvcc::CommitRecord>,
        pending: mvcc::PendingCommitRegistration,
        certification: concurrency::MvccCertificationPermit,
        user_region_permit: Option<region_runtime::UserTransactionRegionPermit>,
        prepared: PreparedDomainValues,
        stream_id: u32,
        txid: u32,
        error: crate::Error,
    ) -> Result<bool> {
        let terminal = BenchmarkMvccTerminalCommitState {
            visibility,
            commit,
            pending: Some(pending),
            certification: Some(certification),
            user_region_permit,
            wrote: !prepared.memories.is_empty(),
            prepared,
            installed: BTreeSet::new(),
            image_logged: BTreeSet::new(),
            homes_after_commit: false,
            images_retired: false,
            stream_id,
            txid,
            final_marker: None,
            lp_published: false,
            version_bumps_applied: false,
            decision: MvccTerminalDecision::Abortable,
            completion_error: None,
        };
        self.finish_benchmark_mvcc_pre_decision_failure(tmemory, terminal, format!("{error:#}"))
    }

    fn drive_benchmark_mvcc_terminal_commit(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
    ) -> Result<bool> {
        self.ensure_publication_outcome_known()?;
        let mut terminal = self
            .visibility_state
            .benchmark_terminal_commit
            .take()
            .context("benchmark MVCC terminal commit state is missing")?;
        if terminal.decision == MvccTerminalDecision::Rollback {
            let original = terminal
                .completion_error
                .clone()
                .unwrap_or_else(|| "benchmark MVCC rollback retry".to_string());
            return self.finish_benchmark_mvcc_pre_decision_failure(tmemory, terminal, original);
        }

        // The logging scheme orders the steps (`LoggingScheme::HOMES_AFTER_COMMIT`):
        // Zero and Undo log before-images, write the homes, then publish the
        // commit point; Redo logs after-images, publishes the commit point,
        // then installs the homes and retires the images
        // (`force_complete_benchmark_mvcc_commit`). A failure before the
        // commit point rolls back; after it, completion is only ever retried
        // forward, resuming from `installed`.
        let attempt = (|| -> Result<()> {
            if terminal.decision == MvccTerminalDecision::Abortable {
                terminal
                    .visibility
                    .inject_commit_fault_for_test(MvccCommitFaultPoint::AfterPreparation)?;
                self.write_benchmark_mvcc_before_commit(tmemory, &mut terminal)?;
                if let Some(marker) = terminal.final_marker {
                    self.publish_commit_lp(terminal.stream_id, terminal.txid, marker)?;
                    terminal.lp_published = true;
                    terminal.decision = MvccTerminalDecision::ForceCommit;
                    terminal
                        .visibility
                        .inject_commit_fault_for_test(MvccCommitFaultPoint::AfterDurableLp)?;
                }
            }
            self.force_complete_benchmark_mvcc_commit(tmemory, &mut terminal)
        })();

        match attempt {
            Ok(()) => Ok(terminal.wrote),
            Err(error) if terminal.decision == MvccTerminalDecision::Abortable => self
                .finish_benchmark_mvcc_pre_decision_failure(
                    tmemory,
                    terminal,
                    format!("{error:#}"),
                ),
            Err(error) => {
                let original = format!("{error:#}");
                terminal.completion_error = Some(original.clone());
                let outcome = if terminal.lp_published {
                    "committed durably"
                } else {
                    "committed irrevocably"
                };
                if self.active_transaction().is_none() {
                    self.record_benchmark_committed_mvcc_versions_after_error(&terminal)?;
                    return Err(crate::format_err!(
                        "benchmark transaction {outcome} but completion/cleanup failed: {original}"
                    ));
                }
                match self.force_complete_benchmark_mvcc_commit(tmemory, &mut terminal) {
                    Ok(()) => {
                        self.record_benchmark_committed_mvcc_versions_after_error(&terminal)?;
                        Err(crate::format_err!(
                            "benchmark transaction {outcome} but completion/cleanup failed: {original}"
                        ))
                    }
                    Err(completion_error) => {
                        if self.active_transaction().is_some() {
                            self.visibility_state.benchmark_terminal_commit = Some(terminal);
                        } else {
                            self.record_benchmark_committed_mvcc_versions_after_error(&terminal)?;
                        }
                        Err(crate::format_err!(
                            "benchmark transaction {outcome} but completion/cleanup failed: {original}; force-completion also failed: {completion_error:#}"
                        ))
                    }
                }
            }
        }
    }

    fn record_benchmark_committed_mvcc_versions_after_error(
        &mut self,
        terminal: &BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        ensure!(
            terminal.pending.is_none(),
            "benchmark committed-error MVCC versions are not published"
        );
        let created = u64::try_from(terminal.prepared.memories.len())
            .context("benchmark MVCC created-version count does not fit u64")?;
        self.visibility_state.benchmark_committed_versions_after_error = self
            .visibility_state
            .benchmark_committed_versions_after_error
            .checked_add(created)
            .context("benchmark committed-error MVCC created-version overflow")?;
        Ok(())
    }

    /// Run `step` under the shared file-backed TMemory commit read lock, when
    /// the Store has one: the benchmark's home writes and image logging stay
    /// excluded from a writer of the shared file, as a Store's commit is.
    fn with_benchmark_tmemory_commit_read_lock(
        &mut self,
        step: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let region = self.shared_region_runtime_for_publication().cloned();
        match region {
            Some(region) => region.with_shared_file_backed_tmemory_commit_read_lock(|| step(self)),
            None => step(self),
        }
    }

    /// Before the commit point: log every prepared granule's image, the
    /// scheme's (`LoggingScheme::prepare_tmemory_image`, `publish_tmemory_image`:
    /// an undo before-image for Zero and Undo, a redo after-image for Redo),
    /// then, unless the homes follow the commit point, write the homes. Every
    /// image is durable before any home is written. A volatile memory has no
    /// log and writes its homes here under every scheme. Resumable: progress
    /// is kept per granule.
    fn write_benchmark_mvcc_before_commit(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        self.with_benchmark_tmemory_commit_read_lock(|state| {
            state.write_benchmark_mvcc_before_commit_inner(tmemory, terminal)
        })
    }

    fn write_benchmark_mvcc_before_commit_inner(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        type Scheme = super::SelectedLoggingScheme;
        let values = benchmark_mvcc_values(terminal)?;
        let mut tmemory = tmemory
            .lock()
            .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
        let logged = tmemory.backend() != TMemoryBackend::VMemory;
        terminal.homes_after_commit =
            logged && <Scheme as super::LoggingScheme>::HOMES_AFTER_COMMIT;

        if logged {
            for (granule, granule_index, value) in &values {
                if terminal.image_logged.contains(granule) {
                    continue;
                }
                let image = <Scheme as super::LoggingScheme>::prepare_tmemory_image(
                    &tmemory,
                    None,
                    0,
                    *granule_index,
                    value,
                )?;
                terminal.final_marker = Some(<Scheme as super::LoggingScheme>::publish_tmemory_image(
                    self,
                    terminal.stream_id,
                    terminal.txid,
                    &image,
                )?);
                terminal.image_logged.insert(*granule);
            }
        }

        for (granule, granule_index, value) in values {
            if terminal.installed.contains(&granule) {
                continue;
            }
            // Redo leaves the home untouched until the commit point: the
            // granule's step before it is its logged after-image.
            if !terminal.homes_after_commit {
                tmemory.commit_staged_tmemory_granule(granule_index, &value)?;
                terminal.installed.insert(granule);
            }
            terminal
                .visibility
                .inject_commit_fault_for_test(MvccCommitFaultPoint::AfterMemoryInstall)?;
        }
        if !terminal.homes_after_commit {
            terminal.visibility.run_inside_install_hook_for_test()?;
        }
        Ok(())
    }

    /// After the commit point, when the homes follow it (Redo): install every
    /// granule not yet installed, then hand the commit's after-image chunks
    /// to retirement, once. Until then recovery replays the images. A retry
    /// resumes from `installed`; nothing here is ever rolled back.
    fn install_benchmark_mvcc_homes_after_commit(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        if !terminal.homes_after_commit || terminal.images_retired {
            return Ok(());
        }
        ensure!(
            terminal.lp_published,
            "benchmark MVCC homes are installed after the commit point only"
        );
        self.with_benchmark_tmemory_commit_read_lock(|state| {
            let values = benchmark_mvcc_values(terminal)?;
            let mut tmemory = tmemory
                .lock()
                .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
            for (granule, granule_index, value) in values {
                if terminal.installed.contains(&granule) {
                    continue;
                }
                tmemory.commit_staged_tmemory_granule(granule_index, &value)?;
                terminal.installed.insert(granule);
                terminal.visibility.inject_commit_fault_for_test(
                    MvccCommitFaultPoint::AfterCommittedMemoryInstall,
                )?;
            }
            terminal.visibility.run_inside_install_hook_for_test()?;
            drop(tmemory);
            state.finish_tmemory_redo_install(terminal.stream_id);
            terminal.images_retired = true;
            Ok(())
        })
    }

    fn force_complete_benchmark_mvcc_commit(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        // Homes after the commit point: installed before the record is
        // stamped, so a reader of the stamped record sees them current.
        self.install_benchmark_mvcc_homes_after_commit(tmemory, terminal)?;
        if let Some(pending) = terminal.pending.as_mut() {
            terminal
                .visibility
                .inject_commit_fault_for_test(MvccCommitFaultPoint::BeforeRecordPublication)?;
            let _timestamp = pending.publish()?;
            terminal.pending = None;
            terminal.decision = MvccTerminalDecision::ForceCommit;
        }
        terminal
            .visibility
            .inject_commit_fault_for_test(MvccCommitFaultPoint::AfterRecordTransition)?;
        if !terminal.version_bumps_applied {
            self.prepare_mvcc_version_commit_completion()?;
            terminal.version_bumps_applied = true;
        }
        self.remove_staged_tmemory_granules_owned(None, 0)?;
        terminal
            .visibility
            .inject_commit_fault_for_test(MvccCommitFaultPoint::DuringCleanup)?;
        self.finish_mvcc_commit_cleanup()?;
        terminal.certification.take();
        terminal.user_region_permit.take();
        Ok(())
    }

    fn finish_benchmark_mvcc_pre_decision_failure(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        mut terminal: BenchmarkMvccTerminalCommitState,
        original: String,
    ) -> Result<bool> {
        if self.publication_requires_recovery() {
            terminal.completion_error = Some(original.clone());
            self.visibility_state.benchmark_terminal_commit = Some(terminal);
            bail!(
                "{original}; durable publication outcome requires recovery, rollback not attempted"
            );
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
        let rollback = self.rollback_benchmark_mvcc_current_values(tmemory, &mut terminal);
        let remove_versions = if abort_record.is_ok() && rollback.is_ok() {
            terminal
                .visibility
                .remove_aborted_commit_versions(&terminal.commit)
        } else {
            Ok(())
        };
        let retry_required = abort_record.is_err() || rollback.is_err() || remove_versions.is_err();
        let abort = if retry_required {
            Ok(())
        } else if self.active_transaction().is_some() {
            self.abort()
        } else {
            Ok(())
        };

        let cleanup = combine_operation_and_cleanup_results(
            abort_record,
            rollback,
            "failed to restore benchmark MVCC current values",
        );
        let cleanup = combine_operation_and_cleanup_results(
            cleanup,
            remove_versions,
            "failed to remove aborted benchmark MVCC versions",
        );
        let cleanup = combine_operation_and_cleanup_results(
            cleanup,
            abort,
            "failed to abort benchmark MVCC transaction",
        );
        match cleanup {
            Ok(()) => Err(crate::format_err!("{original}")),
            Err(cleanup_error) => {
                self.benchmark_cleanup_failed = true;
                if retry_required && self.active_transaction().is_some() {
                    self.visibility_state.benchmark_terminal_commit = Some(terminal);
                    Err(crate::format_err!(
                        "{original}; benchmark MVCC rollback requires an explicit retry: {cleanup_error:#}"
                    ))
                } else {
                    Err(crate::format_err!(
                        "{original}; benchmark MVCC rollback/cleanup also failed: {cleanup_error:#}"
                    ))
                }
            }
        }
    }

    fn rollback_benchmark_mvcc_current_values(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        let region = self.shared_region_runtime_for_publication().cloned();
        if let Some(region) = region {
            return region.with_shared_file_backed_tmemory_commit_read_lock(|| {
                self.rollback_benchmark_mvcc_current_values_inner(tmemory, terminal)
            });
        }
        self.rollback_benchmark_mvcc_current_values_inner(tmemory, terminal)
    }

    /// Before the commit point only: restore every home written so far from
    /// its predecessor, newest first. When the homes follow the commit point
    /// (Redo) none was written, so there is nothing to restore.
    fn rollback_benchmark_mvcc_current_values_inner(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        let installed = terminal.installed.iter().rev().copied().collect::<Vec<_>>();
        let mut tmemory = tmemory
            .lock()
            .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
        if !installed.is_empty() {
            terminal.visibility.run_benchmark_rollback_hook_for_test()?;
        }
        for granule in installed {
            let predecessor = terminal
                .prepared
                .memories
                .get(&granule)
                .context("installed benchmark MVCC granule has no predecessor")?
                .predecessor
                .clone();
            let GranuleId::TMemory { granule_index, .. } = granule else {
                bail!("benchmark MVCC rollback received a non-memory granule")
            };
            tmemory.commit_staged_tmemory_granule(granule_index, &predecessor)?;
            terminal.installed.remove(&granule);
            terminal
                .visibility
                .inject_commit_fault_for_test(MvccCommitFaultPoint::DuringRollback)?;
        }
        Ok(())
    }
}

/// The benchmark commit's prepared linear-memory values, in granule order,
/// with each granule's index in the benchmark's one memory.
fn benchmark_mvcc_values(
    terminal: &BenchmarkMvccTerminalCommitState,
) -> Result<Vec<(GranuleId, u64, Vec<u8>)>> {
    terminal
        .prepared
        .memories
        .iter()
        .map(|(&granule, value)| {
            let GranuleId::TMemory {
                instance: None,
                memory_index: 0,
                granule_index,
            } = granule
            else {
                bail!("benchmark MVCC installer received a non-benchmark granule")
            };
            Ok((granule, granule_index, value.value.clone()))
        })
        .collect()
}
