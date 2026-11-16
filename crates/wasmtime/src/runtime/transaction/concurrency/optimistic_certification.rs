use super::super::{GranuleId, TransactionId};
use crate::prelude::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use std::sync::{Condvar, Mutex, MutexGuard};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CertificationMode {
    Shared,
    Exclusive,
}

#[derive(Debug, Default)]
struct LatchState {
    readers: BTreeSet<TransactionId>,
    writer: Option<TransactionId>,
}

impl LatchState {
    fn is_compatible(&self, mode: CertificationMode) -> bool {
        match mode {
            CertificationMode::Shared => self.writer.is_none(),
            CertificationMode::Exclusive => self.writer.is_none() && self.readers.is_empty(),
        }
    }

    fn reserve(&mut self, transaction: TransactionId, mode: CertificationMode) {
        match mode {
            CertificationMode::Shared => {
                let inserted = self.readers.insert(transaction);
                debug_assert!(inserted);
            }
            CertificationMode::Exclusive => {
                debug_assert!(self.writer.is_none());
                self.writer = Some(transaction);
            }
        }
    }

    fn release(&mut self, transaction: TransactionId, mode: CertificationMode) {
        match mode {
            CertificationMode::Shared => {
                let removed = self.readers.remove(&transaction);
                debug_assert!(removed);
            }
            CertificationMode::Exclusive => {
                debug_assert_eq!(self.writer, Some(transaction));
                if self.writer == Some(transaction) {
                    self.writer = None;
                }
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.readers.is_empty() && self.writer.is_none()
    }
}

#[derive(Debug, Default)]
struct CertificationState {
    granules: BTreeMap<GranuleId, LatchState>,
    #[cfg(feature = "transaction-address-offset")]
    recovery_required: bool,
    #[cfg(feature = "transaction-address-offset")]
    waiting_acquisitions: usize,
    #[cfg(test)]
    blocked_transactions: BTreeSet<TransactionId>,
    #[cfg(test)]
    acquisitions: usize,
    #[cfg(test)]
    active_permits: usize,
    #[cfg(test)]
    last_reservations: Vec<(GranuleId, CertificationMode)>,
}

#[derive(Debug, Default)]
pub(crate) struct OptimisticCertificationAuthority {
    state: Mutex<CertificationState>,
    changed: Condvar,
}

impl OptimisticCertificationAuthority {
    /// Wake and reject waiters without releasing the uncertain owner's latches.
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn quarantine_for_recovery(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.recovery_required = true;
        drop(state);
        self.changed.notify_all();
        Ok(())
    }

    /// Caller must first validate native recovery and settle all retained
    /// owners. This is never an ordinary abort/retry path. Old sleeping calls
    /// must also unwind before reset, so none can escape into the new epoch.
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn reset_after_validated_recovery(&self) -> Result<()> {
        let mut state = self.lock()?;
        ensure!(
            state.granules.is_empty(),
            "certification permits are active"
        );
        ensure!(
            state.waiting_acquisitions == 0,
            "certification waiters have not unwound"
        );
        state.recovery_required = false;
        Ok(())
    }

    pub(crate) fn acquire(
        self: &Arc<Self>,
        transaction: TransactionId,
        reads: &BTreeSet<GranuleId>,
        writes: &BTreeSet<GranuleId>,
    ) -> Result<OptimisticCertificationPermit> {
        let reservations = sorted_reservations(reads, writes);
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_cc_certify");
        let mut state = self.lock()?;
        loop {
            #[cfg(feature = "transaction-address-offset")]
            ensure!(
                !state.recovery_required,
                "optimistic certification recovery required"
            );
            if reservations.iter().all(|(granule, mode)| {
                state
                    .granules
                    .get(granule)
                    .is_none_or(|latch| latch.is_compatible(*mode))
            }) {
                break;
            }
            #[cfg(feature = "transaction-address-offset")]
            {
                state.waiting_acquisitions = state
                    .waiting_acquisitions
                    .checked_add(1)
                    .context("certification waiter count overflow")?;
            }
            #[cfg(test)]
            {
                state.blocked_transactions.insert(transaction);
                self.changed.notify_all();
            }
            let waited = self.changed.wait(state);
            let poisoned = waited.is_err();
            state = waited.unwrap_or_else(|error| error.into_inner());
            #[cfg(feature = "transaction-address-offset")]
            {
                state.waiting_acquisitions -= 1;
            }
            #[cfg(test)]
            state.blocked_transactions.remove(&transaction);
            ensure!(
                !poisoned,
                "optimistic certification authority lock is poisoned"
            );
        }

        for (granule, mode) in reservations.iter().copied() {
            state
                .granules
                .entry(granule)
                .or_default()
                .reserve(transaction, mode);
        }
        #[cfg(test)]
        {
            state.acquisitions += 1;
            state.active_permits += 1;
            state.last_reservations = reservations.clone();
        }
        drop(state);
        Ok(OptimisticCertificationPermit {
            authority: self.clone(),
            transaction,
            reservations,
        })
    }

    #[cfg(test)]
    pub(crate) fn wait_until_blocked_for_test(
        &self,
        transaction: TransactionId,
        timeout: std::time::Duration,
    ) -> Result<bool> {
        let state = self.lock()?;
        let (state, _) = self
            .changed
            .wait_timeout_while(state, timeout, |state| {
                !state.blocked_transactions.contains(&transaction)
            })
            .map_err(|_| {
                crate::format_err!("optimistic certification authority lock is poisoned")
            })?;
        Ok(state.blocked_transactions.contains(&transaction))
    }

    #[cfg(test)]
    pub(crate) fn lifecycle_counts_for_test(&self) -> Result<(usize, usize)> {
        let state = self.lock()?;
        Ok((state.acquisitions, state.active_permits))
    }

    #[cfg(test)]
    pub(crate) fn last_reservations_for_test(&self) -> Result<Vec<(GranuleId, CertificationMode)>> {
        Ok(self.lock()?.last_reservations.clone())
    }

    fn lock(&self) -> Result<MutexGuard<'_, CertificationState>> {
        self.state
            .lock()
            .map_err(|_| crate::format_err!("optimistic certification authority lock is poisoned"))
    }
}

fn sorted_reservations(
    reads: &BTreeSet<GranuleId>,
    writes: &BTreeSet<GranuleId>,
) -> Vec<(GranuleId, CertificationMode)> {
    let mut reservations = BTreeMap::new();
    for granule in reads.iter().copied() {
        reservations.insert(granule, CertificationMode::Shared);
    }
    for granule in writes.iter().copied() {
        reservations.insert(granule, CertificationMode::Exclusive);
    }
    reservations.into_iter().collect()
}

#[derive(Debug)]
pub(crate) struct OptimisticCertificationPermit {
    authority: Arc<OptimisticCertificationAuthority>,
    transaction: TransactionId,
    reservations: Vec<(GranuleId, CertificationMode)>,
}

impl OptimisticCertificationPermit {
    #[cfg(test)]
    pub(crate) fn reservations_for_test(&self) -> &[(GranuleId, CertificationMode)] {
        &self.reservations
    }
}

impl Drop for OptimisticCertificationPermit {
    fn drop(&mut self) {
        let _timed =
            crate::runtime::vm::block_region::wait_timer::Timed::new("w_cc_certify_release");
        let mut state = match self.authority.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        for (granule, mode) in self.reservations.iter().copied() {
            let remove = {
                let latch = state
                    .granules
                    .get_mut(&granule)
                    .expect("certification permit reservation must exist");
                latch.release(self.transaction, mode);
                latch.is_empty()
            };
            if remove {
                state.granules.remove(&granule);
            }
        }
        #[cfg(test)]
        {
            state.active_permits -= 1;
        }
        drop(state);
        self.authority.changed.notify_all();
    }
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod quarantine_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn footprint(index: u64) -> BTreeSet<GranuleId> {
        BTreeSet::from([GranuleId::TMemory {
            instance: None,
            memory_index: 0,
            granule_index: index,
        }])
    }

    #[test]
    fn quarantine_wakes_certification_waiter_without_releasing_owner_permit() {
        let authority = Arc::new(OptimisticCertificationAuthority::default());
        let first_id = TransactionId::from_raw(1);
        let second_id = TransactionId::from_raw(2);
        let owner = authority
            .acquire(first_id, &BTreeSet::new(), &footprint(0))
            .unwrap();
        let waiting = authority.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let error = waiting
                .acquire(second_id, &footprint(0), &footprint(1))
                .unwrap_err();
            done_tx.send(error.to_string()).unwrap();
        });
        assert!(
            authority
                .wait_until_blocked_for_test(second_id, Duration::from_secs(10))
                .unwrap()
        );
        authority.quarantine_for_recovery().unwrap();
        authority.quarantine_for_recovery().unwrap();
        let error = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        worker.join().unwrap();
        assert!(error.contains("recovery required"), "{error}");
        assert_eq!(authority.lifecycle_counts_for_test().unwrap(), (1, 1));
        {
            let state = authority.lock().unwrap();
            assert_eq!(state.granules.len(), 1);
            assert_eq!(
                state.granules[footprint(0).first().unwrap()].writer,
                Some(first_id)
            );
            assert!(state.blocked_transactions.is_empty());
            assert_eq!(state.waiting_acquisitions, 0);
        }
        let next_id = TransactionId::from_raw(3);
        assert!(
            authority
                .acquire(next_id, &BTreeSet::new(), &footprint(1))
                .is_err()
        );
        assert!(
            authority
                .acquire(next_id, &BTreeSet::new(), &BTreeSet::new())
                .is_err()
        );
        assert!(authority.reset_after_validated_recovery().is_err());
        // Recovery may settle and release the retained owner; dropping its
        // permit alone must never restore ordinary certification admission.
        drop(owner);
        assert!(
            authority
                .acquire(next_id, &BTreeSet::new(), &footprint(0))
                .is_err()
        );
        authority.reset_after_validated_recovery().unwrap();
        drop(
            authority
                .acquire(next_id, &BTreeSet::new(), &footprint(0))
                .unwrap(),
        );
        assert_eq!(authority.lifecycle_counts_for_test().unwrap(), (2, 0));
    }

    #[test]
    fn ordinary_owner_release_wakes_certification_waiter_without_quarantine() {
        let authority = Arc::new(OptimisticCertificationAuthority::default());
        let owner = authority
            .acquire(TransactionId::from_raw(1), &BTreeSet::new(), &footprint(0))
            .unwrap();
        let second_id = TransactionId::from_raw(2);
        let waiting = authority.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let permit = waiting.acquire(second_id, &footprint(0), &BTreeSet::new());
            done_tx
                .send(permit.map(drop).map_err(|error| error.to_string()))
                .unwrap();
        });
        assert!(
            authority
                .wait_until_blocked_for_test(second_id, Duration::from_secs(10))
                .unwrap()
        );
        drop(owner);
        done_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
        assert_eq!(authority.lifecycle_counts_for_test().unwrap(), (2, 0));
    }
}
