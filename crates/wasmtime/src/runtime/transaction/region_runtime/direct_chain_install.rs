//! Recovery-only direct-chain staging and admission. Native cache repair is
//! rebuildable; a partial write failure must still leave user admission closed.
#![allow(dead_code)]
use super::*;
use crate::runtime::transaction::direct_chain::PreparedDirectChainState;

impl TransactionRegionRuntime {
    pub(crate) fn prepare_checkpoint_direct_chain(
        &self,
        selected: &ValidatedControlBundle,
    ) -> Result<PreparedDirectChainState> {
        use crate::runtime::transaction::commit_record::{CommitRecord, CommitState};
        use crate::runtime::transaction::direct_address::PersistentDirectRef;
        use crate::runtime::transaction::direct_chain::{
            DirectChain, DirectChainMember, DirectPublicationKey,
        };
        let mut publications = BTreeMap::<
            DirectPublicationKey,
            (Arc<CommitRecord>, bool, u64, Vec<DirectChainMember>),
        >::new();
        let mut floor = self.direct_chain().timestamp_floor()?;
        for member in selected.chain_members() {
            member.validate()?;
            floor = floor.max(member.timestamp);
            let outcome = if let Some(outcome) = self
                .direct_chain()
                .publication_outcome(member.publication)?
            {
                ensure!(
                    outcome.state()
                        == if member.committed {
                            CommitState::Committed(member.timestamp)
                        } else {
                            CommitState::Aborted
                        },
                    "selected chain member conflicts with shared publication outcome"
                );
                outcome
            } else {
                // Commitment comes from selected physical membership, never
                // from this timestamp or publication key by itself.
                let outcome = Arc::new(CommitRecord::pending());
                if member.committed {
                    outcome.commit(member.timestamp)?;
                } else {
                    outcome.abort()?;
                }
                outcome
            };
            let r = member.reference;
            let raw = PersistentDirectRef::new(
                u64::from(r.block) * crate::runtime::vm::block_region::BLOCK_SIZE as u64
                    + u64::from(r.offset),
                r.generation,
            )?
            .as_raw();
            let entry = publications
                .entry(member.publication)
                .or_insert_with(|| (outcome, member.committed, member.timestamp, Vec::new()));
            ensure!(
                entry.1 == member.committed && entry.2 == member.timestamp,
                "selected members disagree on one transaction decision"
            );
            entry.3.push(DirectChainMember {
                object: ObjectId {
                    object_index: r.object,
                },
                raw,
                predecessor: member.predecessor,
                current_chain: member.current_chain,
            });
        }
        let prepared = DirectChain::prepare_recovered_state(
            floor,
            publications
                .into_iter()
                .map(|(key, (outcome, _, _, members))| (key, outcome, members)),
        )?;
        #[cfg(feature = "transaction-gc-offset-moving")]
        if selected
            .moving_epoch()
            .is_some_and(|epoch| epoch.normalized)
        {
            // Normalization already certified replacement physical bodies and
            // allocated fresh zero hint cells. A suffix cannot be rebound to
            // those copies merely because its logical identity matches.
            return self.direct_chain().prepare_normalized_checkpoint(
                prepared,
                |key| checkpoint_covers_publication(selected, key),
                |key| checkpoint_abandons_stream(selected, key),
            );
        }
        self.direct_chain()
            .preserve_uncovered_checkpoint_members(prepared, |key| {
                checkpoint_covers_publication(selected, key)
            })
    }

    pub(crate) fn install_recovered_direct_chain_staging(
        &self,
        prepared: PreparedDirectChainState,
    ) -> Result<()> {
        let admission = self.lock_gc_state()?;
        ensure!(
            admission.attached_stores == 0
                && admission.user_commits() == 0
                && !admission.gc_active,
            "direct-chain staging requires an isolated recovery runtime"
        );
        let mut chain = self.direct_chain().lock_recovered_install()?;
        self.restore_recovered_direct_chain_clock(prepared.timestamp_floor())?;
        let displaced = chain.install(prepared);
        drop(chain);
        drop(admission);
        drop(displaced);
        Ok(())
    }

    pub(super) fn restore_recovered_direct_chain_clock(&self, timestamp_floor: u64) -> Result<()> {
        #[cfg(feature = "transaction-mvcc")]
        self.0.visibility.restore_timestamp_floor(timestamp_floor)?;
        #[cfg(not(feature = "transaction-mvcc"))]
        let _ = timestamp_floor;
        Ok(())
    }

    /// Keep this latch on every cell-write or subsequent preparation failure.
    /// The failure-atomic final install is the only operation that reopens it.
    pub(crate) fn quarantine_direct_chain_recovery(
        &self,
        permit: &PersistentGcRegionPermit,
    ) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.0, &permit.runtime.0),
            "foreign chain recovery permit"
        );
        let mut admission = self.lock_gc_state()?;
        ensure!(
            admission.gc_active
                && admission.user_commits() == 0
                && admission.attached_stores == 1
                && admission.capture_session.upgrade().is_none(),
            "direct-chain repair requires exclusive recovery admission"
        );
        self.close_user_admission_fast();
        admission.durable_gc_pending = true;
        admission.direct_chain_recovery_required = true;
        self.0.direct_object_gates.set_recovery_required(true);
        admission.retained_phase = None;
        Ok(())
    }
}

/// Transaction bounds classify only already registered physical members. This
/// grants no source or outcome authority to an unregistered body. Unknown born
/// streams and genesis-retained histories remain uncovered; absent old names
/// below the selected birth floor have been discharged by selected validation.
fn checkpoint_covers_publication(
    selected: &ValidatedControlBundle,
    key: crate::runtime::transaction::direct_chain::DirectPublicationKey,
) -> Result<bool> {
    use super::super::persist::gc_control::CapturedStreamState;
    ensure!(
        is_application_log_stream(key.stream),
        "registered publication is not an application stream"
    );
    let scope = selected.id().scope;
    let Some(captured) = selected
        .streams()
        .find(|s| s.scope == scope && s.stream == key.stream)
    else {
        return Ok(key.stream < selected.birth_floor());
    };
    Ok(match &captured.state {
        CapturedStreamState::Abandoned(a) => key.transaction < a.endpoint.next_txid,
        CapturedStreamState::Closed(cut) => key.transaction <= cut.final_txid,
        CapturedStreamState::GenesisRetained { .. } => false,
        CapturedStreamState::SupersededPrefix(_) => {
            bail!("application publication has a maintenance cut")
        }
    })
}

/// An abandoned stream has no writer. Its captured endpoint takes its data
/// floors from the stream's complete physical inventory, so every object body
/// of the stream lies below them, and retirement after the selected seal
/// discharges those bodies. Its transaction floor counts only transactions
/// with log entries: an interrupted commit whose bodies reached storage before
/// its first log entry recovers as an aborted publication at or above that
/// floor. Only the normalized (moving) checkpoint may drop such a publication.
#[cfg(feature = "transaction-gc-offset-moving")]
fn checkpoint_abandons_stream(
    selected: &ValidatedControlBundle,
    key: crate::runtime::transaction::direct_chain::DirectPublicationKey,
) -> Result<bool> {
    use super::super::persist::gc_control::CapturedStreamState;
    let scope = selected.id().scope;
    Ok(selected.streams().any(|s| {
        s.scope == scope
            && s.stream == key.stream
            && matches!(s.state, CapturedStreamState::Abandoned(_))
    }))
}

#[cfg(feature = "transaction-gc-offset-moving")]
impl TransactionRegionRuntime {
    /// Physical movement is a brief quiescent operation even when a logical E
    /// trace remains unfinished. This session grants capture only; selected
    /// topology and rebound E are separately required for source retirement.
    pub(crate) fn begin_direct_normalization_capture(
        &self,
        permit: &PersistentGcRegionPermit,
    ) -> Result<PersistentGcCaptureSession> {
        ensure!(
            Arc::ptr_eq(&self.0, &permit.runtime.0),
            "foreign normalization permit"
        );
        let mut admission = self.lock_gc_state()?;
        ensure!(
            admission.gc_active
                && admission.durable_gc_pending
                && admission.direct_reference_relocation_active
                && admission.attached_stores == 1
                && admission.user_commits() == 0
                && admission.capture_session.upgrade().is_none(),
            "normalization capture requires exclusive pending relocation"
        );
        let identity = Arc::new(CaptureSessionIdentity);
        admission.capture_session = Arc::downgrade(&identity);
        Ok(PersistentGcCaptureSession {
            runtime: self.clone(),
            identity,
        })
    }

    pub(crate) fn try_begin_normalized_source_retirement(
        &self,
        permit: &PersistentGcRegionPermit,
        topology: &super::super::direct_move_install::InstalledDirectMoveTopology,
        key: SourceKey,
    ) -> Result<Option<SourceRetirementToken>> {
        ensure!(
            Arc::ptr_eq(&self.0, &permit.runtime.0) && Arc::ptr_eq(&self.0, &topology.runtime().0),
            "foreign normalized retirement"
        );
        topology.validate_retirement(key)?;
        let mut admission = self.lock_gc_state()?;
        ensure!(
            admission.gc_active
                && admission.durable_gc_pending
                && admission.direct_reference_relocation_active
                && admission.attached_stores == 1
                && admission.user_commits() == 0,
            "normalized retirement requires exclusive pending relocation"
        );
        admission
            .source_leases(&self.0.storage_execution_owner)?
            .try_begin_retirement(key)
    }
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod tests {
    use super::*;
    use crate::runtime::transaction::commit_record::CommitRecord;
    use crate::runtime::transaction::direct_address::PersistentDirectRef;
    use crate::runtime::transaction::direct_chain::{
        DirectChain, DirectChainMember, DirectPublicationKey,
    };

    fn staged(timestamp: u64) -> Result<TransactionRegionRuntime> {
        let runtime = TransactionRegionRuntime::default();
        let outcome = Arc::new(CommitRecord::pending());
        outcome.commit(timestamp)?;
        let state = DirectChain::prepare_recovered_state(
            timestamp,
            [(
                DirectPublicationKey {
                    stream: 7,
                    transaction: 1,
                },
                outcome,
                vec![DirectChainMember {
                    object: ObjectId { object_index: 7 },
                    raw: PersistentDirectRef::new(4096, 1)?.as_raw(),
                    predecessor: 0,
                    current_chain: true,
                }],
            )],
        )?;
        runtime.install_recovered_direct_chain_staging(state)?;
        Ok(runtime)
    }

    #[test]
    fn recovered_runtime_installs_chain_and_clock_with_other_prepared_metadata() -> Result<()> {
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store_for_test();
        let permit = runtime.begin_storage_recovery()?;
        let before = runtime.persistent_gc_epoch()?;
        let prepared =
            runtime.prepare_recovered_runtime_install(staged(31)?, false, false, &permit)?;
        let result = prepared.commit_with_local(&permit, || 17)?;
        assert_eq!(result, 17);
        assert_eq!(runtime.persistent_gc_epoch()?, before + 1);
        assert_eq!(
            runtime
                .direct_chain()
                .latest_object_timestamp(ObjectId { object_index: 7 })?,
            Some(31)
        );
        assert_eq!(runtime.direct_chain().next_timestamp()?, 32);
        #[cfg(feature = "transaction-mvcc")]
        {
            use crate::runtime::transaction::visibility::Visibility;
            let visibility = runtime.visibility();
            let snapshot = visibility.begin_snapshot()?;
            assert_eq!(
                SelectedVisibility::snapshot_timestamp(&snapshot),
                31
            );
            visibility.finish_snapshot(snapshot)?;
        }
        Ok(())
    }

    #[test]
    fn poisoned_chain_install_lock_prevents_every_shared_metadata_move() -> Result<()> {
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store_for_test();
        let permit = runtime.begin_storage_recovery()?;
        let before = runtime.persistent_gc_epoch()?;
        let prepared =
            runtime.prepare_recovered_runtime_install(staged(31)?, false, false, &permit)?;
        let poisoned = runtime.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.direct_chain().lock_recovered_install().unwrap();
            panic!("poison registry before the recovered install");
        })
        .join();
        let called = core::cell::Cell::new(false);
        assert!(
            prepared
                .commit_with_local(&permit, || called.set(true))
                .is_err()
        );
        assert!(!called.get());
        assert_eq!(runtime.persistent_gc_epoch()?, before);
        assert_eq!(runtime.lock_object_directory()?.next_directory_version, 0);
        Ok(())
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn active_snapshot_clock_refusal_preserves_registry_and_runtime_metadata() -> Result<()> {
        use crate::runtime::transaction::visibility::Visibility;
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store_for_test();
        let permit = runtime.begin_storage_recovery()?;
        let before = runtime.persistent_gc_epoch()?;
        let prepared =
            runtime.prepare_recovered_runtime_install(staged(31)?, false, false, &permit)?;
        let visibility = runtime.visibility();
        let snapshot = visibility.begin_snapshot()?;
        let called = core::cell::Cell::new(false);
        assert!(
            prepared
                .commit_with_local(&permit, || called.set(true))
                .is_err()
        );
        assert!(!called.get());
        assert_eq!(runtime.persistent_gc_epoch()?, before);
        assert_eq!(runtime.direct_chain().timestamp_floor()?, 0);
        assert_eq!(
            runtime
                .direct_chain()
                .latest_object_timestamp(ObjectId { object_index: 7 })?,
            None
        );
        visibility.finish_snapshot(snapshot)?;
        Ok(())
    }
}
