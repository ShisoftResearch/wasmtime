//! Atomic observations of mutex-protected authority, never replacement authority.
use super::*;
#[cfg(not(feature = "transaction-mvcc"))]
use core::ops::{Deref, DerefMut};

/// Every authority access invalidates older read witnesses before exposing the
/// protected state, including accesses which later fail or only read metadata.
/// The inner MutexGuard is dropped after our Drop publishes the stable epoch.
#[cfg(not(feature = "transaction-mvcc"))]
pub(super) struct AuthorityGuard<'a> {
    guard: MutexGuard<'a, LockAuthorityState>,
    epoch: &'a AtomicU64,
    future_even: u64,
}

#[cfg(not(feature = "transaction-mvcc"))]
impl<'a> AuthorityGuard<'a> {
    pub(super) fn new(guard: MutexGuard<'a, LockAuthorityState>, epoch: &'a AtomicU64) -> Self {
        let current = epoch.load(Ordering::Relaxed);
        let future_even = if current != 0 && current % 2 == 0 {
            current.checked_add(2).unwrap_or(0)
        } else {
            0
        };
        // AcqRel prevents protected accesses moving before invalidation. Zero
        // is sticky: exhaustion never wraps into a previously issued witness.
        epoch.swap(
            if future_even == 0 { 0 } else { current + 1 },
            Ordering::AcqRel,
        );
        Self {
            guard,
            epoch,
            future_even,
        }
    }
}

#[cfg(not(feature = "transaction-mvcc"))]
impl Deref for AuthorityGuard<'_> {
    type Target = LockAuthorityState;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

#[cfg(not(feature = "transaction-mvcc"))]
impl DerefMut for AuthorityGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

#[cfg(not(feature = "transaction-mvcc"))]
impl Drop for AuthorityGuard<'_> {
    fn drop(&mut self) {
        let even = if std::thread::panicking() {
            0
        } else {
            self.future_even
        };
        self.epoch.store(even, Ordering::Release);
    }
}

impl TransactionRegionRuntime {
    /// Must precede canonical admission-closing mutation under gc_state.
    pub(super) fn close_user_admission_fast(&self) {
        // Every closure starts a new collective generation, so physical facts
        // memoized under an earlier admission cannot cross it.
        self.bump_collective_generation();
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
    #[cfg(not(feature = "transaction-mvcc"))]
    pub(crate) fn capture_object_read_witness(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        expected_version: u64,
    ) -> Result<Option<u64>> {
        crate::runtime::transaction::read_cost_event!(CanonicalCapture);
        if !matches!(granule, GranuleId::Object { .. })
            || !self.0.user_admission_open.load(Ordering::Acquire)
            || self.0.gc_state.is_poisoned()
        {
            crate::runtime::transaction::read_cost_event!(CanonicalRefused);
            return Ok(None);
        }
        let authority = self.lock_authority()?;
        // An independent certification/terminal-publication lifecycle is not
        // certified by a mutex epoch. Conservatively refuse any pending terminal
        // decision, even for an unrelated granule, rather than infer authority.
        if !authority.terminal_commits.is_empty()
            || authority
                .conflict_aborted_transactions
                .contains(&transaction)
            || authority.future_even == 0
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
        Self::check_terminal_owner_conflict(&authority, transaction, granule, false)?;
        authority
            .concurrency
            .validate_read(transaction, granule, current)?;
        crate::runtime::transaction::read_cost_event!(CanonicalAccepted);
        Ok(Some(authority.future_even))
    }

    /// Linearizes at the Acquire load. This is a read observation, not a lock
    /// or permission to retain a selected value across a context change.
    #[cfg(not(feature = "transaction-mvcc"))]
    pub(crate) fn validate_object_read_witness(&self, witness: u64) -> bool {
        crate::runtime::transaction::read_cost_event!(WitnessCheck);
        let valid = witness != 0
            && witness % 2 == 0
            && self.0.authority_epoch.load(Ordering::Acquire) == witness
            && !self.0.lock_authority.is_poisoned();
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
        let witness = guard.future_even;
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
        runtime
            .0
            .authority_epoch
            .store(u64::MAX - 1, Ordering::Release);
        drop(runtime.lock_authority()?);
        assert_eq!(runtime.0.authority_epoch.load(Ordering::Acquire), 0);
        drop(runtime.lock_authority()?);
        assert_eq!(runtime.0.authority_epoch.load(Ordering::Acquire), 0);
        assert!(!runtime.validate_object_read_witness(0));
        let runtime = TransactionRegionRuntime::default();
        let guard = runtime.lock_authority()?;
        let witness = guard.future_even;
        drop(guard);
        runtime.poison_lock_authority_for_test();
        assert!(!runtime.validate_object_read_witness(witness));
        assert_eq!(runtime.0.authority_epoch.load(Ordering::Acquire), 0);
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
