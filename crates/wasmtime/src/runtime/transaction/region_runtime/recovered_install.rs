//! Failure-atomic installation of a fully prepared scan recovery. Construction
//! uses a separate metadata-only runtime; it never claims execution ownership or
//! publishes partially validated roots, layouts or object sources to the target.
use super::*;

#[derive(Debug)]
pub(crate) struct PreparedRecoveredRuntimeInstall {
    runtime: TransactionRegionRuntime,
    metadata: PersistentMetadataState,
    directory: PersistentObjectDirectoryState,
    granule_versions: BTreeMap<GranuleId, u64>,
    #[cfg(feature = "transaction-address-offset")]
    direct_chain: crate::runtime::transaction::direct_chain::PreparedDirectChainState,
    pending_gc: bool,
    previous_directory_version: u64,
    previous_gc_epoch: u64,
    next_gc_epoch: u64,
}

impl TransactionRegionRuntime {
    pub(crate) fn prepare_recovered_runtime_install(
        &self,
        staged: TransactionRegionRuntime,
        pending_gc: bool,
        rebind_runtime_types: bool,
        permit: &PersistentGcRegionPermit,
    ) -> Result<PreparedRecoveredRuntimeInstall> {
        self.validate_capture_admission(permit)?;
        ensure!(
            !Arc::ptr_eq(&self.0, &staged.0),
            "recovery staging runtime must be separate"
        );
        let admission = self.lock_gc_state()?;
        ensure!(
            admission.attached_stores == 1 && admission.capture_session.upgrade().is_none(),
            "recovery installation requires one Store and no unresolved capture"
        );
        let previous_gc_epoch = admission.persistent_gc_epoch;
        let next_gc_epoch = previous_gc_epoch
            .checked_add(1)
            .context("recovery GC epoch overflow")?;
        // These clones and merged maps become the installed resident metadata.
        // Moved-in allocations keep their original allocation origin.
        #[cfg(all(test, target_os = "linux"))]
        let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
        let original_versions = self.lock_authority()?.granule_versions.clone();
        let original_metadata = self.lock_persistent_metadata()?;
        let original_directory = self.lock_object_directory()?;
        let mut metadata = core::mem::take(&mut *staged.lock_persistent_metadata()?);
        let mut directory = core::mem::take(&mut *staged.lock_object_directory()?);
        let mut granule_versions = core::mem::take(&mut staged.lock_authority()?.granule_versions);
        for (granule, version) in original_versions {
            granule_versions
                .entry(granule)
                .and_modify(|v| *v = (*v).max(version))
                .or_insert(version);
        }
        metadata.next_object_index = metadata
            .next_object_index
            .max(original_metadata.next_object_index);
        for (&id, &version) in &original_metadata.object_versions {
            metadata
                .object_versions
                .entry(id)
                .and_modify(|v| *v = (*v).max(version))
                .or_insert(version);
        }
        for layout in original_directory.type_layouts.iter().cloned() {
            directory.type_layouts.insert(layout)?;
        }
        let previous_directory_version = original_directory.next_directory_version;
        let count =
            u64::try_from(directory.entries.len()).context("recovered directory count overflow")?;
        let next_version = previous_directory_version
            .checked_add(count)
            .context("recovered directory version overflow")?;
        let mut version = previous_directory_version;
        for entry in directory.entries.values_mut() {
            if let Some(previous) = original_directory.entries.get(&entry.object_id) {
                ensure_matching_persistent_object_metadata(
                    entry.object_id,
                    entry.kind,
                    entry.type_layout_id,
                    previous.kind,
                    previous.type_layout_id,
                    "recovery changes an existing object's type",
                )?;
                // A fresh Store adopting an old pending session can use a new
                // Engine. Numeric VM type indices belong to that old Engine;
                // keep stable persisted layout IDs and bind the new indices.
                if !rebind_runtime_types {
                    entry.runtime_type_index = previous.runtime_type_index;
                }
            }
            version += 1; // the complete range was checked above
            entry.directory_version = version;
        }
        directory.next_directory_version = next_version;
        #[cfg(feature = "transaction-address-offset")]
        let direct_chain = staged.direct_chain().take_prepared_state()?;
        Ok(PreparedRecoveredRuntimeInstall {
            runtime: self.clone(),
            metadata,
            directory,
            granule_versions,
            #[cfg(feature = "transaction-address-offset")]
            direct_chain,
            pending_gc,
            previous_directory_version,
            previous_gc_epoch,
            next_gc_epoch,
        })
    }
}

impl PreparedRecoveredRuntimeInstall {
    pub(crate) fn commit_with_local<R>(
        self,
        permit: &PersistentGcRegionPermit,
        install_local: impl FnOnce() -> R,
    ) -> Result<R> {
        ensure!(
            Arc::ptr_eq(&self.runtime.0, &permit.runtime.0),
            "foreign recovery install permit"
        );
        let mut admission = self.runtime.lock_gc_state()?;
        ensure!(
            admission.gc_active
                && admission.active_user_commits == 0
                && admission.attached_stores == 1
                && admission.capture_session.upgrade().is_none()
                && admission.persistent_gc_epoch == self.previous_gc_epoch,
            "recovery installation admission changed"
        );
        #[cfg(feature = "transaction-address-offset")]
        ensure!(
            !admission.direct_chain_publication_active
                && !admission.direct_reference_relocation_active,
            "recovery installation requires old publication/relocation owners to unwind"
        );
        #[cfg(feature = "transaction-address-offset")]
        self.runtime.close_user_admission_fast();
        let mut authority = self.runtime.lock_authority()?;
        let mut metadata = self.runtime.lock_persistent_metadata()?;
        let mut directory = self.runtime.lock_object_directory()?;
        ensure!(
            directory.next_directory_version == self.previous_directory_version,
            "recovery directory changed after preparation"
        );
        #[cfg(feature = "transaction-address-offset")]
        let mut chain = self.runtime.direct_chain().lock_recovered_install()?;
        // Coordinator-before-domains preparation holds both locks without
        // changing clocks or histories. Recovery uses the reconstructed floor
        // exactly, including when retired history makes it numerically lower.
        #[cfg(all(feature = "transaction-address-offset", feature = "transaction-mvcc"))]
        let mvcc = self
            .runtime
            .0
            .visibility
            .runtime()
            .prepare_recovered_install(self.direct_chain.timestamp_floor())?;
        // Both certification accessors share one authority. Obtain it through
        // the guard already held, rather than recursively locking authority.
        #[cfg(all(feature = "transaction-address-offset", feature = "transaction-mvcc"))]
        let certification = authority.concurrency.mvcc_certification_authority();
        #[cfg(all(
            feature = "transaction-address-offset",
            not(feature = "transaction-mvcc"),
            not(feature = "transaction-cc-strict-2pl")
        ))]
        let certification = authority.concurrency.optimistic_certification_authority();
        // FINAL fallible operation: live permits and sleeping acquisitions must
        // have unwound. The authority and outer admission guards exclude new
        // actors; every following action is an infallible move/swap.
        #[cfg(all(
            feature = "transaction-address-offset",
            any(
                feature = "transaction-mvcc",
                not(feature = "transaction-cc-strict-2pl")
            )
        ))]
        certification.reset_after_validated_recovery()?;
        #[cfg(feature = "transaction-address-offset")]
        let old_chain = chain.install_recovered(self.direct_chain);
        #[cfg(all(feature = "transaction-address-offset", feature = "transaction-mvcc"))]
        let old_mvcc = mvcc.install();
        // No validation, allocation or I/O follows the first shared move.
        let old_versions =
            core::mem::replace(&mut authority.granule_versions, self.granule_versions);
        let old_metadata = core::mem::replace(&mut *metadata, self.metadata);
        let old_directory = core::mem::replace(&mut *directory, self.directory);
        admission.durable_gc_pending = self.pending_gc;
        admission.persistent_gc_epoch = self.next_gc_epoch;
        let result = install_local();
        #[cfg(feature = "transaction-address-offset")]
        {
            admission.direct_chain_recovery_required = false;
        }
        #[cfg(feature = "transaction-address-offset")]
        drop(chain);
        drop(directory);
        drop(metadata);
        drop(authority);
        #[cfg(feature = "transaction-address-offset")]
        self.runtime.publish_user_admission_fast(&admission);
        drop(admission);
        // Closing old mappings or dropping local states must occur outside all
        // shared locks. The caller likewise receives displaced local state.
        drop((old_versions, old_metadata, old_directory));
        #[cfg(feature = "transaction-address-offset")]
        drop(old_chain);
        #[cfg(all(feature = "transaction-address-offset", feature = "transaction-mvcc"))]
        drop(old_mvcc);
        #[cfg(feature = "transaction-address-offset")]
        self.runtime.0.direct_chain_publication_changed.notify_all();
        Ok(result)
    }
}

#[cfg(all(
    test,
    feature = "transaction-address-offset",
    feature = "transaction-mvcc"
))]
mod tests {
    use super::*;
    use crate::runtime::transaction::GlobalSnapshot;
    use crate::runtime::transaction::commit_record::CommitRecord;
    use crate::runtime::transaction::direct_chain::DirectChain;
    use crate::runtime::transaction::visibility::TransactionVisibility;

    fn staged(floor: u64) -> Result<TransactionRegionRuntime> {
        let staged = TransactionRegionRuntime::default();
        staged.install_recovered_direct_chain_staging(DirectChain::prepare_recovered_state(
            floor,
            core::iter::empty(),
        )?)?;
        Ok(staged)
    }

    #[test]
    fn final_recovery_rebases_ram_and_clock_and_only_then_reopens_quarantine() -> Result<()> {
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store_for_test();
        let visibility = runtime.visibility();
        visibility.restore_timestamp_floor(99)?;
        runtime.direct_chain().observe_timestamp(99)?;
        let granule = GranuleId::TGlobal {
            volatile_owner: None,
            instance: None,
            global_index: 0,
        };
        let outcome = Arc::new(CommitRecord::pending());
        let mut prepare = visibility.runtime().begin_prepare(outcome.clone())?;
        prepare.prepare_global(
            granule,
            || Ok(GlobalSnapshot::I32(1)),
            GlobalSnapshot::I32(2),
        )?;
        drop(prepare);
        outcome.commit(99)?;
        let old_count = visibility.runtime().total_version_count_for_test()?;
        let certification = runtime.mvcc_certification_authority()?;
        let permit = certification.acquire(
            TransactionId(1),
            &BTreeSet::new(),
            &[granule].into_iter().collect(),
        )?;
        runtime.quarantine_direct_chain_publications()?;
        let recovery = runtime.begin_storage_recovery()?;
        let mut installed = false;
        let result = runtime
            .prepare_recovered_runtime_install(staged(3)?, false, false, &recovery)?
            .commit_with_local(&recovery, || {
                installed = true;
            });
        assert!(result.is_err());
        assert!(!installed);
        assert!(runtime.lock_gc_state()?.direct_chain_recovery_required);
        assert_eq!(runtime.direct_chain().timestamp_floor()?, 99);
        assert_eq!(
            visibility.runtime().total_version_count_for_test()?,
            old_count
        );
        assert!(visibility.begin_snapshot().is_err());
        drop(permit);

        runtime
            .prepare_recovered_runtime_install(staged(3)?, false, false, &recovery)?
            .commit_with_local(&recovery, || {
                installed = true;
            })?;
        assert!(installed);
        assert!(!runtime.lock_gc_state()?.direct_chain_recovery_required);
        assert_eq!(runtime.direct_chain().next_timestamp()?, 4);
        assert_eq!(visibility.runtime().total_version_count_for_test()?, 0);
        assert_eq!(
            visibility
                .runtime()
                .read_global(3, granule, || Ok(GlobalSnapshot::I32(77)))?,
            GlobalSnapshot::I32(77)
        );
        let snapshot = visibility.begin_snapshot()?;
        assert_eq!(snapshot.timestamp(), 3);
        snapshot.finish()?;
        drop(recovery);
        drop(runtime.begin_user_transaction_region()?);
        Ok(())
    }
}
