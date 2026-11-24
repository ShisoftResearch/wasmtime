use crate::prelude::*;
use alloc::collections::BTreeMap;

use super::super::{GranuleId, TransactionId};
use super::{ConcurrencyControl, TransactionConflictAction};

/// Optimistic (validation-based) concurrency control: no owners and no
/// locks while the transaction runs; every read and write only records the
/// granule version it saw, and the commit checks that each is unchanged.
/// Implements `ConcurrencyControl`.
///
/// **Selected by:** the cargo feature `transaction-cc-optimistic-validation`,
/// through `SelectedConcurrencyControl` (not the default). Run-time name:
/// `TransactionConcurrencyPolicy::OptimisticValidation`.
///
/// **Compared with siblings:** the only policy besides `TimestampOrdering`
/// with no exclusive owner (`owner_for_granule` is always `None`), and unlike
/// it, it never refuses an access for ordering reasons. An acquisition fails
/// only when the transaction's own earlier record for the granule differs
/// (a `transaction read conflict` or `transaction write conflict` error,
/// "version changed"); it never returns `AbortOther` or `WouldWait`.
/// Conflicts are found at commit: under the certification permit (shared
/// latches on reads, exclusive on writes) `validate_read` and
/// `validate_write` compare each recorded version with the current one, so
/// of two commits that write one granule the later fails. The trade-off:
/// no blocking or wounding while running, but a conflicting transaction runs
/// to its commit before it is aborted. `READS_EXCLUDE_COMMITTER = false`, so
/// `VALIDATES_READ_VERSIONS` holds: in a shared region every granule's
/// version, tmemory's included, comes from the region's shared counter, and
/// reads of an in-place home are validated by the home version store
/// (compatibility rule 3). `CERTIFIES_COMMITS = true`; certification is what
/// makes validate-then-apply atomic for this policy.
///
/// **State:** `read_versions` and `write_versions`, both keyed
/// `(transaction, granule)` and dropped by `release_transaction`. Nothing
/// outlives a transaction.
///
/// **Hot path:** one `BTreeMap` entry lookup or insert per first access of
/// a granule, no lock of its own and no check of other transactions. At
/// commit: the certification permit, then one map lookup per read and per
/// written granule; release is a linear `retain` over both maps.
///
/// Manual: M01 1.4 (The seven policies).
#[derive(Debug, Default)]
pub(crate) struct OptimisticValidation {
    /// Version each transaction saw on its first read of a granule, keyed
    /// `(transaction, granule)`; `validate_read` requires it unchanged.
    pub(crate) read_versions: BTreeMap<(TransactionId, GranuleId), u64>,
    /// Version of each granule when the transaction first acquired it for
    /// writing, keyed `(transaction, granule)`; `validate_write` requires it
    /// unchanged. This record is the policy's write permission.
    pub(crate) write_versions: BTreeMap<(TransactionId, GranuleId), u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OptimisticValidationConflictKind {
    ReadVersionMismatch,
    WriteVersionMismatch,
}

impl OptimisticValidationConflictKind {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::ReadVersionMismatch => {
                "transaction read conflict: optimistic read version changed"
            }
            Self::WriteVersionMismatch => {
                "transaction write conflict: optimistic write version changed"
            }
        }
    }
}

#[cfg(test)]
pub(crate) use self::OptimisticValidationConflictKind as OptimisticValidationConflictKindForTest;

impl OptimisticValidation {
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

    pub(crate) fn release_transaction_result(&mut self, transaction: TransactionId) -> Result<()> {
        self.release_transaction(transaction);
        Ok(())
    }

    pub(crate) fn owner_for_granule(&self, _granule: GranuleId) -> Option<TransactionId> {
        None
    }

    fn map_conflict_result<T>(
        result: core::result::Result<T, OptimisticValidationConflictKind>,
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
    ) -> core::result::Result<TransactionConflictAction, OptimisticValidationConflictKind> {
        match self.read_versions.entry((transaction, granule)) {
            alloc::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(version);
            }
            alloc::collections::btree_map::Entry::Occupied(entry) => {
                if *entry.get() != version {
                    return Err(OptimisticValidationConflictKind::ReadVersionMismatch);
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
    ) -> core::result::Result<TransactionConflictAction, OptimisticValidationConflictKind> {
        match self.write_versions.entry((transaction, granule)) {
            alloc::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(current_version);
            }
            alloc::collections::btree_map::Entry::Occupied(entry) => {
                if *entry.get() != current_version {
                    return Err(OptimisticValidationConflictKind::WriteVersionMismatch);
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
    ) -> core::result::Result<(), OptimisticValidationConflictKind> {
        if self
            .read_versions
            .get(&(transaction, granule))
            .is_some_and(|version| *version != current_version)
        {
            return Err(OptimisticValidationConflictKind::ReadVersionMismatch);
        }

        Ok(())
    }

    fn validate_write_typed(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<(), OptimisticValidationConflictKind> {
        if self.write_versions.get(&(transaction, granule)).copied() != Some(current_version) {
            return Err(OptimisticValidationConflictKind::WriteVersionMismatch);
        }

        Ok(())
    }
}

#[cfg(test)]
impl OptimisticValidation {
    pub(crate) fn record_read_for_test(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> Result<()> {
        match self.record_read(transaction, granule, version)? {
            TransactionConflictAction::Continue => Ok(()),
            TransactionConflictAction::AbortOther(owner) => bail!(
                "optimistic-validation should not abort another transaction: {:?}",
                owner
            ),
            TransactionConflictAction::WouldWait(owner) => {
                bail!("optimistic-validation should not wait on owner {:?}", owner)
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
                "optimistic-validation should not abort another transaction: {:?}",
                owner
            ),
            TransactionConflictAction::WouldWait(owner) => {
                bail!("optimistic-validation should not wait on owner {:?}", owner)
            }
        }
    }

    pub(crate) fn validate_write_result_for_test(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> core::result::Result<(), OptimisticValidationConflictKindForTest> {
        self.validate_write_typed(transaction, granule, current_version)
    }
}

impl ConcurrencyControl for OptimisticValidation {
    const KIND: super::super::TransactionConcurrencyPolicy = super::super::TransactionConcurrencyPolicy::OptimisticValidation;
    const READS_EXCLUDE_COMMITTER: bool = false;
    const CERTIFIES_COMMITS: bool = true;

    /// Records the version (refusing one that differs from this
    /// transaction's earlier read); never looks at other transactions.
    fn acquire_granule_read(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        self.record_read(transaction, granule, current_version)
    }

    /// Records the version in `write_versions` (refusing one that differs
    /// from this transaction's earlier write record). It does not compare
    /// the transaction's recorded read version, which the trait asks for; a
    /// changed read is refused at commit by `validate_read` instead.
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
        OptimisticValidation::validate_read(self, transaction, granule, current_version)
    }

    /// Requires a recorded write version equal to `current_version`; a
    /// granule with no record fails (lost write permission).
    fn validate_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        OptimisticValidation::validate_write(self, transaction, granule, current_version)
    }

    fn refresh_read_version(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) {
        OptimisticValidation::refresh_read_version(self, transaction, granule, current_version);
    }

    fn release_transaction(&mut self, transaction: TransactionId) {
        OptimisticValidation::release_transaction(self, transaction);
    }

    fn release_transaction_result(&mut self, transaction: TransactionId) -> Result<()> {
        OptimisticValidation::release_transaction_result(self, transaction)
    }

    /// Always `None`: the policy has no owners.
    fn owner_for_granule(&self, granule: GranuleId) -> Option<TransactionId> {
        OptimisticValidation::owner_for_granule(self, granule)
    }

    fn read_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId> {
        self.read_versions
            .keys()
            .filter_map(|(reader, granule)| (*reader == transaction).then_some(*granule))
            .collect()
    }

    fn write_granules_for_transaction(&self, transaction: TransactionId) -> Vec<GranuleId> {
        self.write_versions
            .keys()
            .filter_map(|(writer, granule)| (*writer == transaction).then_some(*granule))
            .collect()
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
