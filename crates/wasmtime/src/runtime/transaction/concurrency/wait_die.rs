//! Wait-die (Rosenkrantz, Stearns and Lewis, 1978) over shared-read /
//! exclusive-write granule locks.
//!
//! A requester older than every conflicting holder waits
//! (`TransactionConflictAction::WouldWait`; the runtime blocks it until a
//! holder releases). A requester younger than any conflicting holder dies:
//! it aborts and restarts with its original timestamp, so it eventually
//! becomes the oldest. Waits only go from older to younger, so the waits-for
//! graph is acyclic.
use crate::prelude::*;
use alloc::sync::Arc;

use super::super::{GranuleId, TransactionId};
use super::lock_table::LockTable;
use super::{ConcurrencyControl, TransactionConflictAction, TransactionTimestamps};

/// Wait-die over shared read locks and exclusive write locks: an older
/// requester waits for the conflicting holders, a younger one dies (is
/// refused and restarts with its original timestamp). Implements
/// `ConcurrencyControl`.
///
/// **Selected by:** the cargo feature `transaction-cc-wait-die`, through
/// `SelectedConcurrencyControl` (not the default). Run-time name:
/// `TransactionConcurrencyPolicy::WaitDie`.
///
/// **Compared with siblings:** one of the two waiting policies
/// (`WAITS = true`), with the same `LockTable` as `WoundWait` and the opposite
/// rule. The conflicting holders are the writer, plus every reader for a write.
/// If the requester is older than every one of them (by the priority timestamps
/// of `TransactionTimestamps`), it returns `WouldWait` for the first holder and
/// records nothing; otherwise it is refused with `transaction read conflict` /
/// `transaction write conflict`. It never wounds (never returns `AbortOther`),
/// so a holder is never disturbed; waits go only from older to younger, so
/// there is no deadlock. Compared with `StrictTwoPhaseLocking` (same lock
/// modes, always refuse) it lets the older side wait instead of restarting. In
/// a shared region the runtime blocks on `WouldWait` until a holder releases
/// (`wait_for_conflict_holder`: up to 30 s, and never when the waiter shares
/// its thread with another live attempt); on a local domain a `WouldWait` fails
/// the access with `transaction conflict would wait`. After a conflict abort
/// the next attempt on the same state keeps its timestamp
/// (`note_conflict_restart`), so it ages until it is the oldest:
/// starvation-free. `READS_EXCLUDE_COMMITTER = true`;
/// `CERTIFIES_COMMITS = true` (a single-version commit takes a certification
/// permit before it validates).
///
/// **State:** `locks`, the shared lock table: writer per granule, readers
/// per granule (a writer is also a reader), first read versions, and the
/// domain's timestamp registry (attached by `attach_transaction_timestamps`).
/// `release_transaction` drops every lock and record of the transaction.
///
/// **Hot path:** a first access computes the conflicting holders (a `Vec`
/// allocation when there are any) and compares timestamps under the
/// registry's `std::sync::Mutex`, once per holder; with no holder it costs a
/// few `BTreeMap` lookups and inserts. A wait parks the thread on the region's
/// release signal. At commit: the certification permit and one validation
/// lookup per granule.
///
/// Manual: M01 1.4 (The seven policies).
#[derive(Debug, Default)]
pub(crate) struct WaitDie {
    /// Read and write locks, first read versions and the timestamp registry
    /// of this domain (`lock_table.rs`).
    pub(crate) locks: LockTable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WaitDieConflictKind {
    ReadOwnedByOther,
    ReadVersionMismatch,
    WriteOwnedByOther,
    WriteReadLockedByOther,
    WriteVersionMismatch,
}

impl WaitDieConflictKind {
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
            Self::WriteReadLockedByOther => {
                "transaction write conflict: granule is read-locked by another transaction"
            }
            Self::WriteVersionMismatch => {
                "transaction write conflict: optimistic read version changed"
            }
        }
    }
}

#[cfg(test)]
pub(crate) use self::WaitDieConflictKind as WaitDieConflictKindForTest;

impl WaitDie {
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

    fn map_conflict_result<T>(result: core::result::Result<T, WaitDieConflictKind>) -> Result<T> {
        match result {
            Ok(value) => Ok(value),
            Err(kind) => bail!(kind.message()),
        }
    }

    /// Wait if older than every conflicting holder; otherwise die.
    fn resolve(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> core::result::Result<TransactionConflictAction, WaitDieConflictKind> {
        let holders = self.locks.holders(transaction, granule, is_write);
        let Some(first) = holders.first().copied() else {
            return Ok(TransactionConflictAction::Continue);
        };
        if let Some(older) = holders
            .iter()
            .copied()
            .find(|holder| !self.locks.is_older(transaction, *holder))
        {
            return Err(if !is_write {
                WaitDieConflictKind::ReadOwnedByOther
            } else if self.locks.owners.get(&granule) == Some(&older) {
                WaitDieConflictKind::WriteOwnedByOther
            } else {
                WaitDieConflictKind::WriteReadLockedByOther
            });
        }
        Ok(TransactionConflictAction::WouldWait(first))
    }

    fn record_read_typed(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> core::result::Result<TransactionConflictAction, WaitDieConflictKind> {
        if self.locks.read_version_differs(transaction, granule, version) {
            return Err(WaitDieConflictKind::ReadVersionMismatch);
        }
        let action = self.resolve(transaction, granule, false)?;
        if action != TransactionConflictAction::Continue {
            return Ok(action);
        }
        self.locks.grant_read(transaction, granule, version);
        Ok(TransactionConflictAction::Continue)
    }

    fn acquire_write_typed(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<TransactionConflictAction, WaitDieConflictKind> {
        if self
            .locks
            .read_version_differs(transaction, granule, current_version)
        {
            return Err(WaitDieConflictKind::WriteVersionMismatch);
        }
        let action = self.resolve(transaction, granule, true)?;
        if action != TransactionConflictAction::Continue {
            return Ok(action);
        }
        self.locks
            .grant_write(transaction, granule, current_version);
        Ok(TransactionConflictAction::Continue)
    }

    fn validate_read_typed(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<(), WaitDieConflictKind> {
        if self.locks.foreign_owner(transaction, granule) {
            return Err(WaitDieConflictKind::ReadOwnedByOther);
        }
        if self
            .locks
            .read_version_differs(transaction, granule, current_version)
        {
            return Err(WaitDieConflictKind::ReadVersionMismatch);
        }
        Ok(())
    }

    fn validate_write_typed(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
    ) -> core::result::Result<(), WaitDieConflictKind> {
        if self.locks.owners.get(&granule).copied() != Some(transaction) {
            return Err(WaitDieConflictKind::WriteOwnedByOther);
        }
        Ok(())
    }
}

#[cfg(test)]
impl WaitDie {
    pub(crate) fn record_read_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> Result<()> {
        match self.record_read(transaction, granule, version)? {
            TransactionConflictAction::Continue => Ok(()),
            TransactionConflictAction::WouldWait(owner) => {
                bail!("wait-die test setup would wait on owner {:?}", owner)
            }
            TransactionConflictAction::AbortOther(owner) => {
                bail!("wait-die should not abort another transaction: {:?}", owner)
            }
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
            TransactionConflictAction::WouldWait(owner) => {
                bail!("wait-die test setup would wait on owner {:?}", owner)
            }
            TransactionConflictAction::AbortOther(owner) => {
                bail!("wait-die should not abort another transaction: {:?}", owner)
            }
        }
    }

    pub(crate) fn record_read_result_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> core::result::Result<TransactionConflictAction, WaitDieConflictKindForTest> {
        self.record_read_typed(transaction, granule, version)
    }

    pub(crate) fn acquire_write_result_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<TransactionConflictAction, WaitDieConflictKindForTest> {
        self.acquire_write_typed(transaction, granule, current_version)
    }

    pub(crate) fn validate_read_result_for_test(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<(), WaitDieConflictKindForTest> {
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

impl ConcurrencyControl for WaitDie {
    const KIND: super::super::TransactionConcurrencyPolicy = super::super::TransactionConcurrencyPolicy::WaitDie;
    const WAITS: bool = true;
    const READS_EXCLUDE_COMMITTER: bool = true;
    const CERTIFIES_COMMITS: bool = true;

    /// Refuses a changed version first; then waits (`WouldWait`, nothing
    /// recorded) if older than the conflicting writer, or dies (`Err`).
    /// Grants a read lock when there is no conflicting writer.
    fn acquire_granule_read(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        self.record_read(transaction, granule, current_version)
    }

    /// As the read, against the writer and every other reader; on grant takes
    /// the write lock and a read lock.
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
        WaitDie::validate_read(self, transaction, granule, current_version)
    }

    /// Write-lock ownership only: `current_version` is ignored.
    fn validate_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        WaitDie::validate_write(self, transaction, granule, current_version)
    }

    fn refresh_read_version(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) {
        WaitDie::refresh_read_version(self, transaction, granule, current_version);
    }

    fn release_transaction(&mut self, transaction: TransactionId) {
        WaitDie::release_transaction(self, transaction);
    }

    fn release_transaction_result(&mut self, transaction: TransactionId) -> Result<()> {
        WaitDie::release_transaction_result(self, transaction)
    }

    fn owner_for_granule(&self, granule: GranuleId) -> Option<TransactionId> {
        WaitDie::owner_for_granule(self, granule)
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
