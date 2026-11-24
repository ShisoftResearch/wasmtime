//! Wound-wait (Rosenkrantz, Stearns and Lewis, 1978) over shared-read /
//! exclusive-write granule locks.
//!
//! A requester older than a conflicting holder wounds it: the holder aborts
//! (`TransactionConflictAction::AbortOther`) and restarts with its original
//! timestamp. A requester younger than a conflicting holder waits
//! (`TransactionConflictAction::WouldWait`; the runtime blocks it until a
//! holder releases). A holder that has begun its terminal commit is never
//! wounded; the runtime makes an older requester wait for it instead. Waits
//! only go from younger to older, so the waits-for graph is acyclic.
//!
//! A request that is not granted (it waits, or it wounded a holder and must
//! retry) is queued on its granule. A younger requester that conflicts with
//! an older queued request waits behind it instead of being granted or
//! wounding, so younger transactions cannot keep re-taking the locks the
//! older one is wounding them for (see
//! `docs/shisoft/2026-11-23-wait-die-liveness.md`).
use crate::prelude::*;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;

use super::super::{GranuleId, TransactionId};
use super::lock_table::LockTable;
use super::{ConcurrencyControl, TransactionConflictAction, TransactionTimestamps};

/// Wound-wait over shared read locks and exclusive write locks: an older
/// requester wounds (aborts) a younger conflicting holder, a younger
/// requester waits for an older one. Implements `ConcurrencyControl`.
///
/// **Selected by:** the cargo feature `transaction-cc-wound-wait`, through
/// `SelectedConcurrencyControl` (not the default). Run-time name:
/// `TransactionConcurrencyPolicy::WoundWait`.
///
/// **Compared with siblings:** one of the two waiting policies
/// (`WAITS = true`), with the same `LockTable` as `WaitDie` and the opposite
/// rule. The conflicting holders are the writer, plus every reader for a write.
/// If the requester is older than one of them (by the priority timestamps of
/// `TransactionTimestamps`), that holder is released here and returned as
/// `AbortOther(victim)`: with the access granted if no conflicting holder is
/// left, else ungranted, and the caller retries. Otherwise it returns
/// `WouldWait(first holder)`. An ungranted request is queued (`queued`): a
/// later requester younger than a queued request it conflicts with (either
/// side writes), and not repeating a lock it holds, gets `WouldWait(that
/// waiter)` and is queued too; an older requester ignores younger queued
/// requests. It never refuses a lock conflict itself; only a changed read
/// version fails. A holder that has begun its terminal commit is
/// never wounded: in a shared region `check_terminal_owner_conflict` makes the
/// older requester wait for it. Waits go only from younger to older, so there
/// is no deadlock. `LockBased` also wounds when older but refuses when younger,
/// has no read locks and does not age restarts. In a shared region the runtime
/// blocks on `WouldWait` until a holder releases (`wait_for_conflict_holder`:
/// up to 30 s, and never when the waiter shares its thread with another live
/// attempt); on a local domain a `WouldWait` fails the access with
/// `transaction conflict would wait`. After a conflict abort the next attempt
/// on the same state keeps its timestamp (`note_conflict_restart`), so it ages
/// until it is the oldest, and the queue keeps younger requesters from
/// re-taking the locks it wounds them for: starvation-free (TLA+ model
/// `wait_die_shared_lock_liveness`, case `ww_queued`). Queue waits also go
/// from younger to older only. `READS_EXCLUDE_COMMITTER = true`;
/// `CERTIFIES_COMMITS = true` (a single-version commit takes a certification
/// permit before it validates).
///
/// **State:** `locks`, the shared lock table: writer per granule, readers
/// per granule (a writer is also a reader), first read versions, and the
/// domain's timestamp registry (attached by `attach_transaction_timestamps`);
/// `queued`, the ungranted requests per granule. `release_transaction`, and a
/// wound for its victim, drop every lock, queued request and record of the
/// transaction.
///
/// **Hot path:** a first access computes the conflicting holders (a `Vec`
/// allocation when there are any) and compares timestamps under the
/// registry's `std::sync::Mutex`; a wound also scans the whole table to
/// release the victim and recomputes the holders. With no holder it costs a
/// few `BTreeMap` lookups and inserts, plus one lookup in `queued` (usually
/// empty). A wait parks the thread on the
/// region's release signal. At commit: the certification permit and one
/// validation lookup per granule.
///
/// Manual: M01 1.4 (The seven policies).
#[derive(Debug, Default)]
pub(crate) struct WoundWait {
    /// Read and write locks, first read versions and the timestamp registry
    /// of this domain (`lock_table.rs`).
    pub(crate) locks: LockTable,
    /// Requests neither granted nor released yet (waiting, or retrying after
    /// a wound): per granule, each requester and whether it asks to write.
    /// A younger conflicting requester waits behind them.
    queued: BTreeMap<GranuleId, BTreeMap<TransactionId, bool>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WoundWaitConflictKind {
    ReadOwnedByOther,
    ReadVersionMismatch,
    WriteOwnedByOther,
    WriteVersionMismatch,
}

impl WoundWaitConflictKind {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::ReadOwnedByOther => {
                "transaction read conflict: granule is owned by another transaction"
            }
            Self::ReadVersionMismatch => {
                "transaction read conflict: optimistic read version changed"
            }
            Self::WriteOwnedByOther => {
                "transaction write conflict: granule is owned by another transaction"
            }
            Self::WriteVersionMismatch => {
                "transaction write conflict: optimistic read version changed"
            }
        }
    }
}

#[cfg(test)]
pub(crate) use self::WoundWaitConflictKind as WoundWaitConflictKindForTest;

enum Resolution {
    Grant,
    /// The wounded victim was the last conflicting holder.
    GrantAfterWound(TransactionId),
    /// Retry after this wound, or wait for this older holder.
    Pending(TransactionConflictAction),
}

impl WoundWait {
    pub(crate) fn record_read(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> Result<TransactionConflictAction> {
        Self::map_conflict_result(self.record_read_typed(transaction, granule, version))
    }

    pub(crate) fn acquire_write(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        Self::map_conflict_result(self.acquire_write_typed(transaction, granule, current_version))
    }

    pub(crate) fn validate_read(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        Self::map_conflict_result(self.validate_read_typed(transaction, granule, current_version))
    }

    pub(crate) fn validate_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        _current_version: u64,
    ) -> Result<()> {
        Self::map_conflict_result(self.validate_write_typed(transaction, granule))
    }

    pub(crate) fn refresh_read_version(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) {
        self.locks
            .refresh_read_version(transaction, granule, current_version);
    }

    pub(crate) fn release_transaction(&mut self, transaction: TransactionId) {
        self.locks.release(transaction);
        if !self.queued.is_empty() {
            self.queued.retain(|_, waiters| {
                waiters.remove(&transaction);
                !waiters.is_empty()
            });
        }
    }

    pub(crate) fn release_transaction_result(&mut self, transaction: TransactionId) -> Result<()> {
        self.release_transaction(transaction);
        Ok(())
    }

    pub(crate) fn owner_for_granule(&self, granule: GranuleId) -> Option<TransactionId> {
        self.locks.owners.get(&granule).copied()
    }

    fn map_conflict_result<T>(result: core::result::Result<T, WoundWaitConflictKind>) -> Result<T> {
        match result {
            Ok(value) => Ok(value),
            Err(kind) => bail!(kind.message()),
        }
    }

    /// Wound one younger conflicting holder, or wait for an older one or for
    /// an older queued request.
    ///
    /// A wound releases the victim here (the runtime releases it in every
    /// shard and marks it conflict-aborted). The requester is granted the
    /// lock only once no conflicting holder remains; otherwise it retries the
    /// acquisition after the wound, or waits. Until it is granted its request
    /// stays queued.
    fn resolve(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> Resolution {
        let resolution = self.decide(transaction, granule, is_write);
        match resolution {
            Resolution::Pending(_) => {
                *self
                    .queued
                    .entry(granule)
                    .or_default()
                    .entry(transaction)
                    .or_insert(false) |= is_write;
            }
            Resolution::Grant | Resolution::GrantAfterWound(_) => {
                self.dequeue(transaction, granule);
            }
        }
        resolution
    }

    fn decide(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> Resolution {
        // An older request queued ahead: wait behind it rather than take or
        // wound for a lock it is acquiring. Repeating a held lock is no new
        // grant.
        if let Some(waiter) = self.older_queued_conflict(transaction, granule, is_write) {
            if !self.already_holds(transaction, granule, is_write) {
                return Resolution::Pending(TransactionConflictAction::WouldWait(waiter));
            }
        }
        let holders = self.locks.holders(transaction, granule, is_write);
        let Some(first) = holders.first().copied() else {
            return Resolution::Grant;
        };
        if let Some(victim) = holders
            .iter()
            .copied()
            .find(|holder| self.locks.is_older(transaction, *holder))
        {
            self.release_transaction(victim);
            return if self
                .locks
                .holders(transaction, granule, is_write)
                .is_empty()
            {
                Resolution::GrantAfterWound(victim)
            } else {
                Resolution::Pending(TransactionConflictAction::AbortOther(victim))
            };
        }
        Resolution::Pending(TransactionConflictAction::WouldWait(first))
    }

    fn dequeue(&mut self, transaction: TransactionId, granule: GranuleId) {
        if let Some(waiters) = self.queued.get_mut(&granule) {
            waiters.remove(&transaction);
            if waiters.is_empty() {
                self.queued.remove(&granule);
            }
        }
    }

    /// Whether `transaction` already holds a lock that covers the request.
    fn already_holds(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> bool {
        if is_write {
            self.locks.owners.get(&granule) == Some(&transaction)
        } else {
            self.locks
                .readers
                .get(&granule)
                .is_some_and(|readers| readers.contains(&transaction))
        }
    }

    /// An older queued request on `granule` that conflicts with this one
    /// (either side writes).
    fn older_queued_conflict(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> Option<TransactionId> {
        self.queued
            .get(&granule)?
            .iter()
            .find_map(|(waiter, waits_to_write)| {
                (*waiter != transaction
                    && (is_write || *waits_to_write)
                    && self.locks.is_older(*waiter, transaction))
                .then_some(*waiter)
            })
    }

    fn record_read_typed(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> core::result::Result<TransactionConflictAction, WoundWaitConflictKind> {
        if self.locks.read_version_differs(transaction, granule, version) {
            return Err(WoundWaitConflictKind::ReadVersionMismatch);
        }
        Ok(match self.resolve(transaction, granule, false) {
            Resolution::Grant => {
                self.locks.grant_read(transaction, granule, version);
                TransactionConflictAction::Continue
            }
            Resolution::GrantAfterWound(victim) => {
                self.locks.grant_read(transaction, granule, version);
                TransactionConflictAction::AbortOther(victim)
            }
            Resolution::Pending(action) => action,
        })
    }

    fn acquire_write_typed(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<TransactionConflictAction, WoundWaitConflictKind> {
        if self
            .locks
            .read_version_differs(transaction, granule, current_version)
        {
            return Err(WoundWaitConflictKind::WriteVersionMismatch);
        }
        Ok(match self.resolve(transaction, granule, true) {
            Resolution::Grant => {
                self.locks
                    .grant_write(transaction, granule, current_version);
                TransactionConflictAction::Continue
            }
            Resolution::GrantAfterWound(victim) => {
                self.locks
                    .grant_write(transaction, granule, current_version);
                TransactionConflictAction::AbortOther(victim)
            }
            Resolution::Pending(action) => action,
        })
    }

    fn validate_read_typed(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<(), WoundWaitConflictKind> {
        if self.locks.foreign_owner(transaction, granule) {
            return Err(WoundWaitConflictKind::ReadOwnedByOther);
        }
        if self
            .locks
            .read_version_differs(transaction, granule, current_version)
        {
            return Err(WoundWaitConflictKind::ReadVersionMismatch);
        }
        Ok(())
    }

    fn validate_write_typed(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
    ) -> core::result::Result<(), WoundWaitConflictKind> {
        if self.locks.owners.get(&granule).copied() != Some(transaction) {
            return Err(WoundWaitConflictKind::WriteOwnedByOther);
        }
        Ok(())
    }
}

#[cfg(test)]
impl WoundWait {
    pub(crate) fn record_read_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> Result<()> {
        match self.record_read(transaction, granule, version)? {
            TransactionConflictAction::Continue => Ok(()),
            action => bail!("wound-wait test setup did not grant the read: {action:?}"),
        }
    }

    pub(crate) fn acquire_write_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        match self.acquire_write(transaction, granule, current_version)? {
            TransactionConflictAction::Continue => Ok(()),
            action => bail!("wound-wait test setup did not grant the write: {action:?}"),
        }
    }

    pub(crate) fn record_read_result_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> core::result::Result<TransactionConflictAction, WoundWaitConflictKindForTest> {
        self.record_read_typed(transaction, granule, version)
    }

    pub(crate) fn acquire_write_result_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<TransactionConflictAction, WoundWaitConflictKindForTest> {
        self.acquire_write_typed(transaction, granule, current_version)
    }

    pub(crate) fn validate_read_for_test(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        self.validate_read(transaction, granule, current_version)
    }

    pub(crate) fn validate_read_result_for_test(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<(), WoundWaitConflictKindForTest> {
        self.validate_read_typed(transaction, granule, current_version)
    }

    pub(crate) fn abort_for_test(&mut self, transaction: TransactionId) {
        self.release_transaction(transaction);
    }

    pub(crate) fn owner_for_test(&self, granule: GranuleId) -> Option<TransactionId> {
        self.locks.owners.get(&granule).copied()
    }

    pub(crate) fn timestamps_for_test(&self) -> &Arc<TransactionTimestamps> {
        &self.locks.timestamps
    }

    pub(crate) fn queued_for_test(&self, granule: GranuleId) -> Vec<(TransactionId, bool)> {
        self.queued
            .get(&granule)
            .map(|waiters| waiters.iter().map(|(t, w)| (*t, *w)).collect())
            .unwrap_or_default()
    }
}

impl ConcurrencyControl for WoundWait {
    const KIND: super::super::TransactionConcurrencyPolicy = super::super::TransactionConcurrencyPolicy::WoundWait;
    const WAITS: bool = true;
    const READS_EXCLUDE_COMMITTER: bool = true;
    const CERTIFIES_COMMITS: bool = true;

    /// Refuses a changed version first; then waits behind an older queued
    /// writer (`WouldWait`), wounds a younger conflicting writer
    /// (`AbortOther`, read granted) or waits for an older one (`WouldWait`);
    /// a request that waits is queued.
    fn acquire_granule_read(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        self.record_read(transaction, granule, current_version)
    }

    /// As the read, against the writer and every other reader, wounding one
    /// victim per call: `AbortOther` comes with the write lock only when no
    /// conflicting holder is left, otherwise the caller retries.
    fn acquire_granule_write(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        self.acquire_write(transaction, granule, current_version)
    }

    fn validate_read(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        WoundWait::validate_read(self, transaction, granule, current_version)
    }

    /// Write-lock ownership only: `current_version` is ignored.
    fn validate_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        WoundWait::validate_write(self, transaction, granule, current_version)
    }

    fn refresh_read_version(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) {
        WoundWait::refresh_read_version(self, transaction, granule, current_version);
    }

    fn release_transaction(&mut self, transaction: TransactionId) {
        WoundWait::release_transaction(self, transaction);
    }

    fn release_transaction_result(&mut self, transaction: TransactionId) -> Result<()> {
        WoundWait::release_transaction_result(self, transaction)
    }

    fn owner_for_granule(&self, granule: GranuleId) -> Option<TransactionId> {
        WoundWait::owner_for_granule(self, granule)
    }

    /// The lock table's holders: the writer, and for a write every other
    /// reader too (`LockTable::holders`).
    fn conflicting_holders(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> Vec<TransactionId> {
        self.locks.holders(transaction, granule, is_write)
    }

    /// Keeps the domain's registry in the lock table; age comparisons read it.
    fn attach_transaction_timestamps(&mut self, timestamps: Arc<TransactionTimestamps>) {
        self.locks.timestamps = timestamps;
    }

    fn read_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId> {
        self.locks.read_granules(transaction)
    }

    fn write_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId> {
        self.locks.write_granules(transaction)
    }

    #[cfg(test)]
    fn remove_owner_for_granule_for_test(&mut self, granule: GranuleId) -> Option<TransactionId> {
        self.locks.owners.remove(&granule)
    }
}
