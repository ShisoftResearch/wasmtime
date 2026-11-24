//! Shared-read / exclusive-write lock table for the waiting policies
//! (wait-die, wound-wait). Policies decide conflicts; the table only records
//! holders and read versions.
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec::Vec;

use super::super::{GranuleId, TransactionId};
use super::TransactionTimestamps;

#[derive(Debug, Default)]
pub(crate) struct LockTable {
    /// Exclusive (write) lock holder per granule.
    pub(crate) owners: BTreeMap<GranuleId, TransactionId>,
    /// Shared (read) lock holders per granule. A writer is also a reader.
    pub(crate) readers: BTreeMap<GranuleId, BTreeSet<TransactionId>>,
    /// The granule version each transaction observed, validated at commit.
    pub(crate) read_versions: BTreeMap<(TransactionId, GranuleId), u64>,
    pub(crate) timestamps: Arc<TransactionTimestamps>,
}

impl LockTable {
    /// Every other transaction holding a lock that conflicts with
    /// `transaction` reading (`is_write == false`) or writing `granule`:
    /// the writer first, then readers in id order.
    pub(crate) fn holders(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> Vec<TransactionId> {
        let mut holders = Vec::new();
        if let Some(owner) = self.owners.get(&granule).copied() {
            if owner != transaction {
                holders.push(owner);
            }
        }
        if is_write {
            if let Some(readers) = self.readers.get(&granule) {
                for reader in readers {
                    if *reader != transaction && !holders.contains(reader) {
                        holders.push(*reader);
                    }
                }
            }
        }
        holders
    }

    pub(crate) fn is_older(&self, requester: TransactionId, holder: TransactionId) -> bool {
        self.timestamps.is_older(requester, holder)
    }

    pub(crate) fn grant_read(&mut self, transaction: TransactionId, granule: GranuleId, version: u64) {
        self.readers.entry(granule).or_default().insert(transaction);
        self.read_versions
            .entry((transaction, granule))
            .or_insert(version);
    }

    pub(crate) fn grant_write(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) {
        self.owners.insert(granule, transaction);
        self.grant_read(transaction, granule, version);
    }

    pub(crate) fn read_version_differs(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) -> bool {
        self.read_versions
            .get(&(transaction, granule))
            .is_some_and(|recorded| *recorded != version)
    }

    pub(crate) fn refresh_read_version(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        version: u64,
    ) {
        if let Some(recorded) = self.read_versions.get_mut(&(transaction, granule)) {
            *recorded = version;
        }
    }

    pub(crate) fn foreign_owner(&self, transaction: TransactionId, granule: GranuleId) -> bool {
        self.owners
            .get(&granule)
            .is_some_and(|owner| *owner != transaction)
    }

    pub(crate) fn release(&mut self, transaction: TransactionId) {
        self.owners.retain(|_, owner| *owner != transaction);
        self.readers.retain(|_, readers| {
            readers.remove(&transaction);
            !readers.is_empty()
        });
        self.read_versions
            .retain(|(reader, _), _| *reader != transaction);
    }

    pub(crate) fn read_granules(&self, transaction: TransactionId) -> Vec<GranuleId> {
        self.read_versions
            .keys()
            .filter_map(|(reader, granule)| (*reader == transaction).then_some(*granule))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn write_granules(&self, transaction: TransactionId) -> Vec<GranuleId> {
        self.owners
            .iter()
            .filter_map(|(granule, owner)| (*owner == transaction).then_some(*granule))
            .collect()
    }
}
