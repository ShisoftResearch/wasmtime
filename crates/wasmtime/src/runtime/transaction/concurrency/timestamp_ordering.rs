use crate::prelude::*;
use alloc::collections::BTreeMap;

use super::super::{GranuleId, TransactionId};
use super::{
    ConcurrencyControl, TransactionConflictAction, TransactionTimestamp, is_older,
    timestamp_for_transaction,
};

/// Basic timestamp ordering: each granule remembers the newest reader and
/// the newest committed writer, and an access that would run against that
/// order is refused. No owners. Implements `ConcurrencyControl`.
///
/// **Selected by:** the cargo feature `transaction-cc-timestamp-ordering`,
/// through `SelectedConcurrencyControl` (not the default). Run-time name:
/// `TransactionConcurrencyPolicy::TimestampOrdering`.
///
/// **Compared with siblings:** a transaction's timestamp is its raw
/// `TransactionId` (`timestamp_for_transaction`), not the aging registry of
/// the waiting policies, so a restart is younger than before. A read is
/// refused when a younger transaction has committed a write of the granule
/// (`write timestamp too new`); a write is refused when a younger
/// transaction has read the granule or committed a write of it (`read` /
/// `write timestamp too new`), which is `READS_REFUSE_OLDER_WRITERS = true`.
/// The requester always loses: it never returns `AbortOther` or `WouldWait`
/// and never blocks. Like `OptimisticValidation` it has no owner
/// (`owner_for_granule` is `None`), records read and write versions, and
/// finds lost updates at commit by version comparison under the
/// certification permit; it adds the ordering checks while running. The
/// write timestamp advances only in `commit_transaction_result`, so an
/// uncommitted write refuses nobody; a read timestamp advances at the read
/// and stays even if the reader aborts. No aging: a long writer can be
/// refused on every restart by a stream of readers (M01 1.11 item 12).
/// `READS_EXCLUDE_COMMITTER = false` (so `VALIDATES_READ_VERSIONS`);
/// `CERTIFIES_COMMITS = true`.
///
/// **State:** per granule, `read_timestamps` and `write_timestamps`, never
/// pruned (they grow with the distinct granules touched, in each domain or
/// shard); per transaction, `read_versions` and `write_versions`, dropped by
/// `release_transaction`.
///
/// **Hot path:** a first read costs a timestamp lookup, a timestamp update
/// and a version insert (`BTreeMap`); a first write two timestamp lookups and
/// a version insert. No lock of its own. At commit: the certification
/// permit, one lookup per read and written granule, then
/// `commit_transaction_result` scans `write_versions` and raises each
/// written granule's write timestamp.
///
/// Manual: M01 1.4 (The seven policies).
#[derive(Debug, Default)]
pub(crate) struct TimestampOrdering {
    /// Newest timestamp that has read each granule: raised by every read,
    /// committed or not; never removed.
    pub(crate) read_timestamps: BTreeMap<GranuleId, TransactionTimestamp>,
    /// Newest timestamp that has committed a write of each granule: raised
    /// by `commit_transaction_result`; never removed.
    pub(crate) write_timestamps: BTreeMap<GranuleId, TransactionTimestamp>,
    /// Version each transaction saw on its first read of a granule, keyed
    /// `(transaction, granule)`; `validate_read` requires it unchanged.
    pub(crate) read_versions: BTreeMap<(TransactionId, GranuleId), u64>,
    /// Version of each granule when the transaction first acquired it for
    /// writing, keyed `(transaction, granule)`; the write permission, which
    /// `validate_write` requires unchanged and the commit hook reads.
    pub(crate) write_versions: BTreeMap<(TransactionId, GranuleId), u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TimestampOrderingConflictKind {
    ReadWriteTimestampTooNew,
    ReadVersionMismatch,
    WriteReadTimestampTooNew,
    WriteWriteTimestampTooNew,
    WriteVersionMismatch,
}

impl TimestampOrderingConflictKind {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::ReadWriteTimestampTooNew => {
                "transaction read conflict: timestamp ordering write timestamp too new"
            }
            Self::ReadVersionMismatch => {
                "transaction read conflict: timestamp ordering read version changed"
            }
            Self::WriteReadTimestampTooNew => {
                "transaction write conflict: timestamp ordering read timestamp too new"
            }
            Self::WriteWriteTimestampTooNew => {
                "transaction write conflict: timestamp ordering write timestamp too new"
            }
            Self::WriteVersionMismatch => {
                "transaction write conflict: timestamp ordering write version changed"
            }
        }
    }
}

#[cfg(test)]
pub(crate) use self::TimestampOrderingConflictKind as TimestampOrderingConflictKindForTest;

impl TimestampOrdering {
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
        current_version: u64,
    ) -> Result<()> {
        Self::map_conflict_result(self.validate_write_typed(transaction, granule, current_version))
    }

    pub(crate) fn refresh_read_version(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) {
        if let Some(version) = self.read_versions.get_mut(&(transaction, granule)) {
            *version = current_version;
        }
    }

    pub(crate) fn release_transaction(&mut self, transaction: TransactionId) {
        self.read_versions
            .retain(|(reader, _), _| *reader != transaction);
        self.write_versions
            .retain(|(writer, _), _| *writer != transaction);
    }

    pub(crate) fn owner_for_granule(&self, _granule: GranuleId) -> Option<TransactionId> {
        None
    }

    pub(crate) fn commit_transaction_result(&mut self, transaction: TransactionId) -> Result<()> {
        let timestamp = timestamp_for_transaction(transaction);
        let granules: Vec<_> = self
            .write_versions
            .keys()
            .filter_map(|(writer, granule)| (*writer == transaction).then_some(*granule))
            .collect();
        for granule in granules {
            match self.write_timestamps.entry(granule) {
                alloc::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(timestamp);
                }
                alloc::collections::btree_map::Entry::Occupied(mut entry) => {
                    if *entry.get() < timestamp {
                        entry.insert(timestamp);
                    }
                }
            }
        }
        Ok(())
    }

    fn map_conflict_result<T>(
        result: core::result::Result<T, TimestampOrderingConflictKind>,
    ) -> Result<T> {
        match result {
            Ok(value) => Ok(value),
            Err(kind) => bail!(kind.message()),
        }
    }

    fn record_read_typed(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> core::result::Result<TransactionConflictAction, TimestampOrderingConflictKind> {
        if self
            .write_timestamps
            .get(&granule)
            .is_some_and(|write_timestamp| is_older(transaction, *write_timestamp))
        {
            return Err(TimestampOrderingConflictKind::ReadWriteTimestampTooNew);
        }

        // Check the version before anything is recorded, so a refused read
        // leaves no trace (the trait's rule for `Err`).
        match self.read_versions.entry((transaction, granule)) {
            alloc::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(version);
            }
            alloc::collections::btree_map::Entry::Occupied(entry) => {
                if *entry.get() != version {
                    return Err(TimestampOrderingConflictKind::ReadVersionMismatch);
                }
            }
        }

        let transaction_timestamp = timestamp_for_transaction(transaction);
        match self.read_timestamps.entry(granule) {
            alloc::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(transaction_timestamp);
            }
            alloc::collections::btree_map::Entry::Occupied(mut entry) => {
                if *entry.get() < transaction_timestamp {
                    entry.insert(transaction_timestamp);
                }
            }
        }

        Ok(TransactionConflictAction::Continue)
    }

    fn acquire_write_typed(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<TransactionConflictAction, TimestampOrderingConflictKind> {
        if self
            .read_timestamps
            .get(&granule)
            .is_some_and(|read_timestamp| is_older(transaction, *read_timestamp))
        {
            return Err(TimestampOrderingConflictKind::WriteReadTimestampTooNew);
        }
        if self
            .write_timestamps
            .get(&granule)
            .is_some_and(|write_timestamp| is_older(transaction, *write_timestamp))
        {
            return Err(TimestampOrderingConflictKind::WriteWriteTimestampTooNew);
        }

        match self.write_versions.entry((transaction, granule)) {
            alloc::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(current_version);
            }
            alloc::collections::btree_map::Entry::Occupied(entry) => {
                if *entry.get() != current_version {
                    return Err(TimestampOrderingConflictKind::WriteVersionMismatch);
                }
            }
        }

        Ok(TransactionConflictAction::Continue)
    }

    fn validate_read_typed(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<(), TimestampOrderingConflictKind> {
        if self
            .read_versions
            .get(&(transaction, granule))
            .is_some_and(|version| *version != current_version)
        {
            return Err(TimestampOrderingConflictKind::ReadVersionMismatch);
        }

        Ok(())
    }

    fn validate_write_typed(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<(), TimestampOrderingConflictKind> {
        if self.write_versions.get(&(transaction, granule)).copied() != Some(current_version) {
            return Err(TimestampOrderingConflictKind::WriteVersionMismatch);
        }

        Ok(())
    }
}

#[cfg(test)]
impl TimestampOrdering {
    pub(crate) fn record_read_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> Result<()> {
        match self.record_read(transaction, granule, version)? {
            TransactionConflictAction::Continue => Ok(()),
            TransactionConflictAction::AbortOther(owner) => bail!(
                "timestamp-ordering should not abort another transaction: {:?}",
                owner
            ),
            TransactionConflictAction::WouldWait(owner) => {
                bail!("timestamp-ordering should not wait on owner {:?}", owner)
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
            TransactionConflictAction::AbortOther(owner) => bail!(
                "timestamp-ordering should not abort another transaction: {:?}",
                owner
            ),
            TransactionConflictAction::WouldWait(owner) => {
                bail!("timestamp-ordering should not wait on owner {:?}", owner)
            }
        }
    }

    pub(crate) fn acquire_write_result_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<TransactionConflictAction, TimestampOrderingConflictKindForTest> {
        self.acquire_write_typed(transaction, granule, current_version)
    }

    pub(crate) fn write_timestamp_for_test(
        &self,
        granule: GranuleId,
    ) -> Option<TransactionTimestamp> {
        self.write_timestamps.get(&granule).copied()
    }
}

impl ConcurrencyControl for TimestampOrdering {
    const KIND: super::super::TransactionConcurrencyPolicy = super::super::TransactionConcurrencyPolicy::TimestampOrdering;
    const READS_EXCLUDE_COMMITTER: bool = false;
    const CERTIFIES_COMMITS: bool = true;
    /// `record_read` raises the granule's read timestamp and
    /// `acquire_write` refuses a writer older than it (no aging).
    const READS_REFUSE_OLDER_WRITERS: bool = true;

    /// Refuses if a younger transaction committed a write of the granule, or
    /// if the version differs from this transaction's earlier read; otherwise
    /// records the version and raises the read timestamp. Both refusals come
    /// before anything is recorded, so an `Err` leaves no trace.
    fn acquire_granule_read(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        self.record_read(transaction, granule, current_version)
    }

    /// Refuses if a younger transaction read the granule or committed a write
    /// of it, then records the write version (refusing one that differs from
    /// an earlier write record). Like `OptimisticValidation` it does not
    /// compare the recorded read version; as the trait allows, `validate_read`
    /// refuses a changed read at commit.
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
        TimestampOrdering::validate_read(self, transaction, granule, current_version)
    }

    fn validate_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        TimestampOrdering::validate_write(self, transaction, granule, current_version)
    }

    fn refresh_read_version(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) {
        TimestampOrdering::refresh_read_version(self, transaction, granule, current_version);
    }

    /// Drops the transaction's read and write versions; the per-granule
    /// timestamps stay.
    fn release_transaction(&mut self, transaction: TransactionId) {
        TimestampOrdering::release_transaction(self, transaction);
    }

    /// Always `None`: the policy has no owners.
    fn owner_for_granule(&self, granule: GranuleId) -> Option<TransactionId> {
        TimestampOrdering::owner_for_granule(self, granule)
    }

    fn read_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId> {
        self.read_versions
            .keys()
            .filter_map(|(reader, granule)| (*reader == transaction).then_some(*granule))
            .collect()
    }

    #[cfg(test)]
    fn write_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId> {
        self.write_versions
            .keys()
            .filter_map(|(writer, granule)| (*writer == transaction).then_some(*granule))
            .collect()
    }

    /// Raises the write timestamp of every granule the transaction recorded a
    /// write version for to at least its timestamp. Never fails.
    fn commit_transaction_result(&mut self, transaction: TransactionId) -> Result<()> {
        TimestampOrdering::commit_transaction_result(self, transaction)
    }

    #[cfg(test)]
    fn remove_write_version_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
    ) -> bool {
        self.write_versions
            .remove(&(transaction, granule))
            .is_some()
    }
}
