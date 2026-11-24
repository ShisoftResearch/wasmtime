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
use crate::prelude::*;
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
/// `WouldWait(first holder)`. It never refuses a lock conflict itself; only a
/// changed read version fails. A holder that has begun its terminal commit is
/// never wounded: in a shared region `check_terminal_owner_conflict` makes the
/// older requester wait for it. Waits go only from younger to older, so there
/// is no deadlock. `LockBased` also wounds when older but refuses when younger,
/// has no read locks and does not age restarts. In a shared region the runtime
/// blocks on `WouldWait` until a holder releases (`wait_for_conflict_holder`:
/// up to 30 s, and never when the waiter shares its thread with another live
/// attempt); on a local domain a `WouldWait` fails the access with
/// `transaction conflict would wait`. After a conflict abort the next attempt
/// on the same state keeps its timestamp (`note_conflict_restart`), so it ages
/// until it is the oldest: starvation-free. `READS_EXCLUDE_COMMITTER = true`;
/// `CERTIFIES_COMMITS = true` (a single-version commit takes a certification
/// permit before it validates).
///
/// **State:** `locks`, the shared lock table: writer per granule, readers
/// per granule (a writer is also a reader), first read versions, and the
/// domain's timestamp registry (attached by `attach_transaction_timestamps`).
/// `release_transaction`, and a wound for its victim, drop every lock and
/// record of the transaction.
///
/// **Hot path:** a first access computes the conflicting holders (a `Vec`
/// allocation when there are any) and compares timestamps under the
/// registry's `std::sync::Mutex`; a wound also scans the whole table to
/// release the victim and recomputes the holders. With no holder it costs a
/// few `BTreeMap` lookups and inserts. A wait parks the thread on the
/// region's release signal. At commit: the certification permit and one
/// validation lookup per granule.
///
/// Manual: M01 1.4 (The seven policies).
#[derive(Debug, Default)]
pub(crate) struct WoundWait {
    /// Read and write locks, first read versions and the timestamp registry
    /// of this domain (`lock_table.rs`).
    pub(crate) locks: LockTable,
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

    /// Wound one younger conflicting holder, or wait for an older one.
    ///
    /// A wound releases the victim here (the runtime releases it in every
    /// shard and marks it conflict-aborted). The requester is granted the
    /// lock only once no conflicting holder remains; otherwise it retries the
    /// acquisition after the wound, or waits.
    fn resolve(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> Resolution {
        let holders = self.locks.holders(transaction, granule, is_write);
        let Some(first) = holders.first().copied() else {
            return Resolution::Grant;
        };
        if let Some(victim) = holders
            .iter()
            .copied()
            .find(|holder| self.locks.is_older(transaction, *holder))
        {
            self.locks.release(victim);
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
}

impl ConcurrencyControl for WoundWait {
    const KIND: super::super::TransactionConcurrencyPolicy = super::super::TransactionConcurrencyPolicy::WoundWait;
    const WAITS: bool = true;
    const READS_EXCLUDE_COMMITTER: bool = true;
    const CERTIFIES_COMMITS: bool = true;

    /// Refuses a changed version first; then wounds a younger conflicting
    /// writer (`AbortOther`, read granted) or waits for an older one
    /// (`WouldWait`, nothing recorded).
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
