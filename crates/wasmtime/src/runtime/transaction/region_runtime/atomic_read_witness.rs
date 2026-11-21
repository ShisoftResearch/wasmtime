//! Atomic observations of mutex-protected authority, never replacement authority.
use super::*;

impl TransactionRegionRuntime {
    /// Must precede canonical admission-closing mutation under gc_state.
    pub(super) fn close_user_admission_fast(&self) {
        // Every closure starts a new collective generation, so physical facts
        // memoized under an earlier admission cannot cross it.
        self.bump_collective_generation();
        // Freeze first: a lock-free permit entry either is counted by the
        // closer or fails and takes the canonical path under gc_state.
        self.0.user_permits.freeze();
        self.0.user_admission_open.store(false, Ordering::Release);
    }

    /// Publish only after canonical state is repaired, while gc_state is held.
    /// A poisoned coordination mutex never grants fast admission.
    pub(super) fn publish_user_admission_fast(&self, state: &GcCoordinationState) {
        self.0.user_admission_open.store(
            !std::thread::panicking()
                && !self.0.gc_state.is_poisoned()
                && !state.gc_active
                && state.user_admission_open(),
            Ordering::Release,
        );
    }

    /// The actual borrowed permit must have passed cold collective admission.
    /// Its lifetime, not an atomic count or this observation, excludes GC and
    /// retirement. This method does not authenticate geometry or source facts.
    pub(crate) fn validate_user_admission_fast(
        &self,
        permit: &UserTransactionRegionPermit,
    ) -> Result<()> {
        crate::runtime::transaction::read_cost_event!(LiveAdmissionCheck);
        if crate::runtime::transaction::UNCHECKED_DIRECT_ADMISSION {
            return Ok(());
        }
        ensure!(
            self.same_instance(&permit.runtime),
            "source admission belongs to another runtime"
        );
        ensure!(
            self.0.user_admission_open.load(Ordering::Acquire) && !self.0.gc_state.is_poisoned(),
            "source access requires open, unpoisoned user admission"
        );
        Ok(())
    }

    /// Only shared semantic Object versions are certified here. The caller
    /// binds a witness to its runtime, transaction, granule and workspace, and
    /// must already have acquired read permission. Other contexts fall back.
    /// Multi-version builds keep no read witnesses
    /// (`Visibility::READ_WITNESSES`) and never certify one.
    pub(crate) fn capture_object_read_witness(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        expected_version: u64,
    ) -> Result<Option<u64>> {
        if !lock_authority::READ_WITNESSES {
            return Ok(None);
        }
        crate::runtime::transaction::read_cost_event!(CanonicalCapture);
        if !matches!(granule, GranuleId::Object { .. })
            || !self.0.user_admission_open.load(Ordering::Acquire)
            || self.0.gc_state.is_poisoned()
        {
            crate::runtime::transaction::read_cost_event!(CanonicalRefused);
            return Ok(None);
        }
        let shard = lock_authority::granule_shard(&granule);
        let authority = self.lock_authority_shard(shard)?;
        // An independent certification/terminal-publication lifecycle is not
        // certified by a shard epoch. Conservatively refuse any pending
        // terminal decision, even for an unrelated granule, rather than infer
        // authority; a later begin moves the generation the witness carries.
        let Some(generation) = self.0.lock_authority.witness_terminal_generation() else {
            crate::runtime::transaction::read_cost_event!(CanonicalRefused);
            return Ok(None);
        };
        if authority.future_even == 0
            || self
                .lock_authority_status(transaction)?
                .conflict_aborted_transactions
                .contains(&transaction)
        {
            crate::runtime::transaction::read_cost_event!(CanonicalRefused);
            return Ok(None);
        }
        let current = authority
            .granule_versions
            .get(&granule)
            .copied()
            .unwrap_or(0);
        if current != expected_version {
            crate::runtime::transaction::read_cost_event!(CanonicalRefused);
            return Ok(None);
        }
        // With no terminal commit pending, the owner-terminal check passes;
        // the policy still rejects a foreign owner.
        authority
            .concurrency
            .validate_read(transaction, granule, current)?;
        crate::runtime::transaction::read_cost_event!(CanonicalAccepted);
        Ok(LockAuthority::witness(generation, authority.future_even))
    }

    /// Linearizes at the Acquire load. This is a read observation, not a lock
    /// or permission to retain a selected value across a context change.
    pub(crate) fn validate_object_read_witness(&self, witness: u64) -> bool {
        crate::runtime::transaction::read_cost_event!(WitnessCheck);
        let valid = self.0.lock_authority.validate_witness(witness);
        crate::runtime::transaction::read_cost_event!(WitnessValid, u64::from(valid));
        valid
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "transaction-mvcc"))]
    fn object() -> GranuleId {
        GranuleId::Object {
            object_id: ObjectId { object_index: 41 },
        }
    }

    #[test]
    #[cfg(not(feature = "transaction-mvcc"))]
    fn witness_requires_completed_guard_and_invalidates_on_authority_access() -> Result<()> {
        let runtime = TransactionRegionRuntime::default();
        let guard = runtime.lock_authority()?;
        let witness = guard.future_even();
        assert!(!runtime.validate_object_read_witness(witness));
        drop(guard);
        assert!(runtime.validate_object_read_witness(witness));
        let guard = runtime.lock_authority()?;
        assert!(!runtime.validate_object_read_witness(witness));
        drop(guard);
        assert!(!runtime.validate_object_read_witness(witness));
        Ok(())
    }

    #[test]
    #[cfg(not(feature = "transaction-mvcc"))]
    fn read_capture_checks_versions_terminal_decisions_and_release() -> Result<()> {
        let runtime = TransactionRegionRuntime::default();
        let tx = runtime.allocate_transaction_id()?;
        runtime.acquire_granule_read(tx, object(), 0)?;
        let witness = runtime
            .capture_object_read_witness(tx, object(), 0)?
            .unwrap();
        assert!(runtime.validate_object_read_witness(witness));
        runtime.begin_terminal_commit(tx)?;
        assert!(!runtime.validate_object_read_witness(witness));
        assert!(
            runtime
                .capture_object_read_witness(tx, object(), 0)?
                .is_none()
        );
        runtime.end_terminal_commit(tx)?;
        runtime.bump_versioned_granules([object()])?;
        assert!(
            runtime
                .capture_object_read_witness(tx, object(), 0)?
                .is_none()
        );
        runtime.release_transaction(tx)?;
        assert!(!runtime.validate_object_read_witness(witness));
        Ok(())
    }

    #[test]
    #[cfg(not(feature = "transaction-mvcc"))]
    fn epoch_exhaustion_and_authority_poison_never_revalidate() -> Result<()> {
        let runtime = TransactionRegionRuntime::default();
        let shard = lock_authority::granule_shard(&object());
        // The last epoch below the 32-bit witness limit for this shard.
        let last = (1u64 << 32) - 2 * lock_authority::SHARDS as u64 + 2 * shard as u64;
        runtime.0.lock_authority.set_epoch_for_test(shard, last);
        drop(runtime.lock_granule_authority(object())?);
        assert_eq!(runtime.0.lock_authority.epoch_for_test(shard), 0);
        drop(runtime.lock_granule_authority(object())?);
        assert_eq!(runtime.0.lock_authority.epoch_for_test(shard), 0);
        assert!(!runtime.validate_object_read_witness(0));
        let tx = runtime.allocate_transaction_id()?;
        runtime.acquire_granule_read(tx, object(), 0)?;
        assert!(runtime.capture_object_read_witness(tx, object(), 0)?.is_none());
        let runtime = TransactionRegionRuntime::default();
        let guard = runtime.lock_authority()?;
        let witness = guard.future_even();
        drop(guard);
        assert!(runtime.validate_object_read_witness(witness));
        runtime.poison_lock_authority_for_test();
        assert!(!runtime.validate_object_read_witness(witness));
        assert_eq!(runtime.0.lock_authority.epoch_for_test(0), 0);
        Ok(())
    }

    #[test]
    fn fast_admission_tracks_pending_gc_and_rejects_foreign_permits() -> Result<()> {
        let runtime = TransactionRegionRuntime::default();
        let permit = runtime.begin_user_transaction_region()?;
        runtime.validate_user_admission_fast(&permit)?;
        assert!(
            TransactionRegionRuntime::default()
                .validate_user_admission_fast(&permit)
                .is_err()
        );
        assert!(runtime.begin_persistent_gc().is_err());
        runtime.set_durable_gc_pending(true)?;
        assert!(runtime.validate_user_admission_fast(&permit).is_err());
        runtime.set_durable_gc_pending(false)?;
        runtime.validate_user_admission_fast(&permit)?;
        drop(permit);
        let gc = runtime.begin_persistent_gc()?;
        assert!(!runtime.0.user_admission_open.load(Ordering::Acquire));
        drop(gc);
        let permit = runtime.begin_user_transaction_region()?;
        runtime.validate_user_admission_fast(&permit)?;
        Ok(())
    }

    #[test]
    fn poisoned_gc_mutex_denies_fast_admission_even_with_open_mirror() -> Result<()> {
        let runtime = TransactionRegionRuntime::default();
        let permit = runtime.begin_user_transaction_region()?;
        let other = runtime.clone();
        let _ = std::thread::spawn(move || {
            let _guard = other.0.gc_state.lock().unwrap();
            panic!("poison GC coordination without a latch mutation");
        })
        .join();
        assert!(runtime.validate_user_admission_fast(&permit).is_err());
        Ok(())
    }
}
