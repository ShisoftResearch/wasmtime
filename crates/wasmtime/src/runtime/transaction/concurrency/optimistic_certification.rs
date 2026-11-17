//! Optimistic certification latches.
//!
//! The latch table is sharded by granule. An acquisition locks the shards of
//! its whole footprint in ascending order, so it reserves all or nothing,
//! and commits on different granules share no lock. A blocked acquisition
//! waits on the first incompatible shard alone, rechecking under its lock.
//! See `tests/transaction_gc_tla/certification_shards` for the checked model.
use super::super::{GranuleId, TransactionId};
use crate::prelude::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
#[cfg(feature = "transaction-address-offset")]
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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

const SHARDS: usize = 64;

fn shard_of(granule: &GranuleId) -> usize {
    (super::granule_hash(granule) >> (64 - SHARDS.trailing_zeros())) as usize
}

#[derive(Debug, Default)]
struct ShardState {
    granules: BTreeMap<GranuleId, LatchState>,
    /// Acquisitions waiting on this shard's `changed`.
    waiters: usize,
    /// Permits whose footprint starts at this shard (tests only). Counting
    /// under a shard the permit locks anyway keeps test builds free of a
    /// runtime-wide lock that release builds do not have.
    #[cfg(test)]
    acquisitions: usize,
    #[cfg(test)]
    active_permits: usize,
}

#[derive(Debug, Default)]
#[repr(align(128))]
struct Shard {
    state: Mutex<ShardState>,
    changed: Condvar,
}

#[cfg(test)]
#[derive(Debug, Default)]
struct TestState {
    blocked_transactions: BTreeSet<TransactionId>,
    /// Permits with an empty footprint, which lock no shard.
    acquisitions: usize,
    active_permits: usize,
    /// Recorded by MVCC builds only, whose tests read it.
    last_reservations: Vec<(GranuleId, CertificationMode)>,
}

#[derive(Debug)]
pub(crate) struct OptimisticCertificationAuthority {
    shards: [Shard; SHARDS],
    /// Set and cleared with every shard locked; read under any one.
    #[cfg(feature = "transaction-address-offset")]
    recovery_required: AtomicBool,
    #[cfg(feature = "transaction-address-offset")]
    waiting_acquisitions: AtomicUsize,
    #[cfg(test)]
    test: Mutex<TestState>,
    #[cfg(test)]
    test_changed: Condvar,
}

impl Default for OptimisticCertificationAuthority {
    fn default() -> Self {
        Self {
            shards: core::array::from_fn(|_| Shard::default()),
            #[cfg(feature = "transaction-address-offset")]
            recovery_required: AtomicBool::new(false),
            #[cfg(feature = "transaction-address-offset")]
            waiting_acquisitions: AtomicUsize::new(0),
            #[cfg(test)]
            test: Mutex::default(),
            #[cfg(test)]
            test_changed: Condvar::new(),
        }
    }
}

fn poisoned() -> crate::Error {
    crate::format_err!("optimistic certification authority lock is poisoned")
}

impl OptimisticCertificationAuthority {
    fn lock_shard(&self, shard: usize) -> Result<MutexGuard<'_, ShardState>> {
        self.shards[shard].state.lock().map_err(|_| poisoned())
    }

    /// Every shard, ascending.
    #[cfg(feature = "transaction-address-offset")]
    fn lock_all(&self) -> Vec<MutexGuard<'_, ShardState>> {
        self.shards
            .iter()
            .map(|shard| shard.state.lock().unwrap_or_else(|error| error.into_inner()))
            .collect()
    }

    #[cfg(feature = "transaction-address-offset")]
    fn ensure_not_quarantined(&self) -> Result<()> {
        ensure!(
            !self.recovery_required.load(Ordering::Acquire),
            "optimistic certification recovery required"
        );
        Ok(())
    }

    /// Wake and reject waiters without releasing the uncertain owner's latches.
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn quarantine_for_recovery(&self) -> Result<()> {
        let all = self.lock_all();
        self.recovery_required.store(true, Ordering::Release);
        drop(all);
        for shard in &self.shards {
            shard.changed.notify_all();
        }
        Ok(())
    }

    /// Caller must first validate native recovery and settle all retained
    /// owners. This is never an ordinary abort/retry path. Old sleeping calls
    /// must also unwind before reset, so none can escape into the new epoch.
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn reset_after_validated_recovery(&self) -> Result<()> {
        let all = self
            .shards
            .iter()
            .map(|shard| shard.state.lock().map_err(|_| poisoned()))
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            all.iter().all(|shard| shard.granules.is_empty()),
            "certification permits are active"
        );
        ensure!(
            self.waiting_acquisitions.load(Ordering::Acquire) == 0,
            "certification waiters have not unwound"
        );
        self.recovery_required.store(false, Ordering::Release);
        Ok(())
    }

    pub(crate) fn acquire(
        self: &Arc<Self>,
        transaction: TransactionId,
        reads: &BTreeSet<GranuleId>,
        writes: &BTreeSet<GranuleId>,
    ) -> Result<OptimisticCertificationPermit> {
        let reservations = sharded_reservations(reads, writes);
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_cc_certify");
        loop {
            #[cfg(feature = "transaction-address-offset")]
            self.ensure_not_quarantined()?;
            // Ascending shard order; `reservations` is sorted by shard.
            let mut held: Vec<(usize, MutexGuard<'_, ShardState>)> = Vec::new();
            let mut blocked = None;
            for (shard, granule, mode) in reservations.iter() {
                if held.last().is_none_or(|(last, _)| last != shard) {
                    held.push((*shard, self.lock_shard(*shard)?));
                }
                let state = &held.last().unwrap().1;
                if !state
                    .granules
                    .get(granule)
                    .is_none_or(|latch| latch.is_compatible(*mode))
                {
                    blocked = Some(*shard);
                    break;
                }
            }
            #[cfg(feature = "transaction-address-offset")]
            if !held.is_empty() {
                // Quarantine sets the flag with every shard locked.
                self.ensure_not_quarantined()?;
            }
            let Some(blocked) = blocked else {
                #[cfg(test)]
                match held.first_mut() {
                    Some((_, first)) => {
                        first.acquisitions += 1;
                        first.active_permits += 1;
                    }
                    None => {
                        let mut test = self.test.lock().map_err(|_| poisoned())?;
                        test.acquisitions += 1;
                        test.active_permits += 1;
                    }
                }
                let mut held = held.into_iter();
                let mut current = held.next();
                for (shard, granule, mode) in reservations.iter() {
                    while current.as_ref().is_some_and(|(index, _)| index != shard) {
                        current = held.next();
                    }
                    current
                        .as_mut()
                        .expect("every reserved shard is held")
                        .1
                        .granules
                        .entry(*granule)
                        .or_default()
                        .reserve(transaction, *mode);
                }
                drop(current);
                drop(held);
                #[cfg(all(test, feature = "transaction-mvcc"))]
                {
                    self.test.lock().map_err(|_| poisoned())?.last_reservations =
                        sorted_reservations(reads, writes);
                }
                return Ok(OptimisticCertificationPermit {
                    authority: self.clone(),
                    transaction,
                    reservations,
                });
            };
            // Wait on the blocking shard alone; recheck it under its lock.
            let mut state = held.pop().expect("blocking shard is held").1;
            drop(held);
            let still_blocked = reservations
                .iter()
                .filter(|(shard, _, _)| *shard == blocked)
                .any(|(_, granule, mode)| {
                    !state
                        .granules
                        .get(granule)
                        .is_none_or(|latch| latch.is_compatible(*mode))
                });
            if !still_blocked {
                continue;
            }
            #[cfg(feature = "transaction-address-offset")]
            {
                self.ensure_not_quarantined()?;
                self.waiting_acquisitions.fetch_add(1, Ordering::AcqRel);
            }
            #[cfg(test)]
            {
                self.test
                    .lock()
                    .map_err(|_| poisoned())?
                    .blocked_transactions
                    .insert(transaction);
                self.test_changed.notify_all();
            }
            state.waiters += 1;
            let waited = self.shards[blocked].changed.wait(state);
            let poisoned_wait = waited.is_err();
            let mut state = waited.unwrap_or_else(|error| error.into_inner());
            state.waiters -= 1;
            drop(state);
            #[cfg(feature = "transaction-address-offset")]
            self.waiting_acquisitions.fetch_sub(1, Ordering::AcqRel);
            #[cfg(test)]
            self.test
                .lock()
                .map_err(|_| poisoned())?
                .blocked_transactions
                .remove(&transaction);
            ensure!(
                !poisoned_wait,
                "optimistic certification authority lock is poisoned"
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_until_blocked_for_test(
        &self,
        transaction: TransactionId,
        timeout: std::time::Duration,
    ) -> Result<bool> {
        let test = self.test.lock().map_err(|_| poisoned())?;
        let (test, _) = self
            .test_changed
            .wait_timeout_while(test, timeout, |test| {
                !test.blocked_transactions.contains(&transaction)
            })
            .map_err(|_| poisoned())?;
        Ok(test.blocked_transactions.contains(&transaction))
    }

    #[cfg(test)]
    pub(crate) fn lifecycle_counts_for_test(&self) -> Result<(usize, usize)> {
        let test = self.test.lock().map_err(|_| poisoned())?;
        let mut counts = (test.acquisitions, test.active_permits);
        drop(test);
        for shard in 0..SHARDS {
            let state = self.lock_shard(shard)?;
            counts.0 += state.acquisitions;
            counts.1 += state.active_permits;
        }
        Ok(counts)
    }

    #[cfg(test)]
    pub(crate) fn last_reservations_for_test(&self) -> Result<Vec<(GranuleId, CertificationMode)>> {
        Ok(self.test.lock().map_err(|_| poisoned())?.last_reservations.clone())
    }

    /// Every reserved latch, for assertions.
    #[cfg(all(test, feature = "transaction-address-offset"))]
    fn granules_for_test(&self) -> BTreeMap<GranuleId, (Option<TransactionId>, usize)> {
        self.lock_all()
            .iter()
            .flat_map(|shard| {
                shard
                    .granules
                    .iter()
                    .map(|(granule, latch)| (*granule, (latch.writer, latch.readers.len())))
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

/// Reservations sorted by shard, then granule, each granule once: a write
/// subsumes a read.
fn sharded_reservations(
    reads: &BTreeSet<GranuleId>,
    writes: &BTreeSet<GranuleId>,
) -> Vec<(usize, GranuleId, CertificationMode)> {
    let mut reservations = sorted_reservations(reads, writes)
        .into_iter()
        .map(|(granule, mode)| (shard_of(&granule), granule, mode))
        .collect::<Vec<_>>();
    reservations.sort_by_key(|(shard, _, _)| *shard);
    reservations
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
    /// Sorted by shard.
    reservations: Vec<(usize, GranuleId, CertificationMode)>,
}

impl OptimisticCertificationPermit {
    #[cfg(test)]
    pub(crate) fn reservations_for_test(&self) -> Vec<(GranuleId, CertificationMode)> {
        let mut reservations = self
            .reservations
            .iter()
            .map(|(_, granule, mode)| (*granule, *mode))
            .collect::<Vec<_>>();
        reservations.sort_by_key(|(granule, _)| *granule);
        reservations
    }
}

impl Drop for OptimisticCertificationPermit {
    fn drop(&mut self) {
        let _timed =
            crate::runtime::vm::block_region::wait_timer::Timed::new("w_cc_certify_release");
        // One shard at a time: a waiter rechecks the shard it waits on.
        let mut index = 0;
        while index < self.reservations.len() {
            let shard = self.reservations[index].0;
            let mut state = self.authority.shards[shard]
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            #[cfg(test)]
            if index == 0 {
                state.active_permits -= 1;
            }
            while index < self.reservations.len() && self.reservations[index].0 == shard {
                let (_, granule, mode) = self.reservations[index];
                let latch = state
                    .granules
                    .get_mut(&granule)
                    .expect("certification permit reservation must exist");
                latch.release(self.transaction, mode);
                if latch.is_empty() {
                    state.granules.remove(&granule);
                }
                index += 1;
            }
            let wake = state.waiters != 0;
            drop(state);
            if wake {
                self.authority.shards[shard].changed.notify_all();
            }
        }
        #[cfg(test)]
        if self.reservations.is_empty() {
            let mut test = self
                .authority
                .test
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            test.active_permits -= 1;
        }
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
            let granules = authority.granules_for_test();
            assert_eq!(granules.len(), 1);
            assert_eq!(granules[footprint(0).first().unwrap()].0, Some(first_id));
            assert!(authority.test.lock().unwrap().blocked_transactions.is_empty());
            assert_eq!(authority.waiting_acquisitions.load(Ordering::Acquire), 0);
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
