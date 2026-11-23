use super::super::object_value::{ObjectRead, ObjectReadResult};
use super::super::visibility::{CommitTimestamp, ReadBackoff, Visibility};
use super::super::{GlobalSnapshot, GranuleId, ObjectId, ObjectPayload, TableGranuleSnapshot};
use crate::prelude::*;
use alloc::sync::Arc;

use super::{MvccGcBarrierPermit, MvccPruneBudget, MvccRuntime, SnapshotRegistration};

/// Objects whose in-place pre-images one snapshot finish may drop.
const IN_PLACE_ADVANCE_BUDGET: usize = 64;

/// Feature-selected multiversion visibility facade.
#[derive(Clone, Debug)]
pub(crate) struct MvccVisibility(Arc<MvccRuntime>);

impl MvccVisibility {
    pub(crate) fn select_object_for_table<T>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        current: impl FnOnce() -> Result<T>,
    ) -> Result<super::domains::TableObjectSelection<T>> {
        self.0.select_object_for_table(snapshot, object, current)
    }
    /// Fail existing and new publication waiters closed while leaving uncertain
    /// commit owners registered. Reopen only through validated recovery.
    pub(crate) fn quarantine_publication_waiters(&self) -> Result<()> {
        self.0.coordinator.quarantine_publication_waiters()
    }

    pub(crate) fn restore_timestamp_floor(&self, floor: CommitTimestamp) -> Result<()> {
        self.0.coordinator.restore_timestamp_floor(floor)
    }

    pub(crate) fn new(runtime: Arc<MvccRuntime>) -> Self {
        Self(runtime)
    }

    pub(crate) fn runtime(&self) -> &Arc<MvccRuntime> {
        &self.0
    }

    /// The newest published commit timestamp (a GC E cut under exclusive
    /// admission, when no commit is pending).
    pub(crate) fn visible_timestamp(&self) -> Result<CommitTimestamp> {
        self.0.coordinator.visible_timestamp()
    }

    pub(crate) fn extern_bridge_history_is_quiescent(&self) -> Result<bool> {
        Ok(self.0.coordinator.metadata()?.quiescent)
    }

    pub(in crate::runtime::transaction) fn begin_gc_barrier(&self) -> Result<MvccGcBarrierPermit> {
        self.0.coordinator.begin_gc_barrier()
    }

    /// Admit a persistent-GC call: the full barrier when quiescent, else a
    /// trace admission if `allow_trace` (step 7).
    pub(in crate::runtime::transaction) fn begin_gc_admission(
        &self,
        allow_trace: bool,
    ) -> Result<super::MvccGcAdmission> {
        self.0.begin_gc_admission(allow_trace)
    }

    /// Step 7 counters of the persistent GC calls this runtime admitted.
    pub(crate) fn gc_snapshot_counters(&self) -> Result<super::MvccGcSnapshotCounters> {
        self.0.coordinator.gc_snapshot_counters()
    }

    #[cfg(test)]
    pub(crate) fn begin_gc_barrier_for_test(&self) -> Result<MvccGcBarrierPermit> {
        self.begin_gc_barrier()
    }

    #[cfg(test)]
    pub(crate) fn snapshot_lifecycle_counts_for_test(
        &self,
    ) -> Result<(usize, usize, usize, usize)> {
        self.0.coordinator.snapshot_lifecycle_counts_for_test()
    }

    #[cfg(test)]
    pub(crate) fn fail_finish_snapshot_once_for_test(&self) -> Result<()> {
        self.0.coordinator.fail_finish_snapshot_once_for_test()
    }

    #[cfg(test)]
    pub(crate) fn opportunistically_pruned_version_count_for_test(&self) -> u64 {
        self.0
            .opportunistically_pruned_versions
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Default for MvccVisibility {
    fn default() -> Self {
        Self(Arc::new(MvccRuntime::default()))
    }
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod quarantine_tests {
    use super::*;

    #[test]
    fn visibility_clones_share_quarantine_until_quiescent_recovery_restores_floor() {
        let visibility = MvccVisibility::default();
        let clone = visibility.clone();
        let snapshot = visibility.begin_snapshot().unwrap();
        visibility.quarantine_publication_waiters().unwrap();
        assert!(clone.begin_snapshot().is_err());
        assert!(!clone.extern_bridge_history_is_quiescent().unwrap());
        assert!(clone.restore_timestamp_floor(17).is_err());
        visibility.finish_snapshot(snapshot).unwrap();
        assert!(clone.begin_snapshot().is_err());
        clone.restore_timestamp_floor(17).unwrap();
        let recovered = visibility.begin_snapshot().unwrap();
        assert_eq!(recovered.timestamp(), 17);
        recovered.finish().unwrap();
    }
}

/// MVCC reads keep no read witnesses, so the object table's mutator never
/// backs off (`Visibility::ReadBackoff`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NoReadBackoff;

impl ReadBackoff for NoReadBackoff {
    #[inline(always)]
    fn is_set(self) -> bool {
        false
    }
    #[inline(always)]
    fn set(&mut self) {}
}

impl Visibility for MvccVisibility {
    const KIND: super::super::TransactionVisibilityMode = super::super::TransactionVisibilityMode::Mvcc;
    type Snapshot = SnapshotRegistration;
    type State<A: crate::runtime::transaction::Addressing> =
        crate::runtime::transaction::MvccState<A>;
    type ReadBackoff = NoReadBackoff;

    fn begin_snapshot(&self) -> Result<Self::Snapshot> {
        self.0.coordinator.begin_snapshot()
    }

    fn snapshot_timestamp(snapshot: &Self::Snapshot) -> CommitTimestamp {
        snapshot.timestamp()
    }

    fn finish_snapshot(&self, snapshot: Self::Snapshot) -> Result<()> {
        snapshot.finish()?;
        #[cfg(test)]
        if let Ok(report) = self.0.prune_versions(MvccPruneBudget::chains(8)) {
            self.0.opportunistically_pruned_versions.fetch_add(
                u64::try_from(report.removed_versions).unwrap_or(u64::MAX),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        #[cfg(not(test))]
        let _ = self.0.prune_versions(MvccPruneBudget::chains(8));
        // The ended snapshot may have been the last one an in-place version
        // was kept (or an install held back) for. The coordinator mutex is
        // released by now. Without an attached store this does nothing.
        self.0.advance_in_place(IN_PLACE_ADVANCE_BUDGET);
        Ok(())
    }

    fn read_memory<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<Vec<u8>>
    where
        F: FnOnce() -> Result<Vec<u8>>,
    {
        self.0.read_memory(snapshot, granule, current)
    }

    fn read_memory_size<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<u64>
    where
        F: FnOnce() -> Result<u64>,
    {
        self.0.read_memory_size(snapshot, granule, current)
    }

    fn read_global<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<GlobalSnapshot>
    where
        F: FnOnce() -> Result<GlobalSnapshot>,
    {
        self.0.read_global(snapshot, granule, current)
    }

    #[inline(always)]
    fn global_version_is_identity(value: &GlobalSnapshot) -> bool {
        matches!(value, GlobalSnapshot::PersistentObjectRef(_))
    }

    fn read_table<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<TableGranuleSnapshot>
    where
        F: FnOnce() -> Result<TableGranuleSnapshot>,
    {
        self.0.read_table(snapshot, granule, current)
    }

    fn read_table_size<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<u64>
    where
        F: FnOnce() -> Result<u64>,
    {
        self.0.read_table_size(snapshot, granule, current)
    }

    fn read_object<F>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        current: F,
    ) -> Result<Option<ObjectPayload>>
    where
        F: FnOnce() -> Result<Option<ObjectPayload>>,
    {
        self.0.read_object(snapshot, object, current)
    }

    fn read_object_request<F>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        request: ObjectRead,
        current: F,
    ) -> Result<Option<ObjectReadResult>>
    where
        F: FnOnce() -> Result<Option<ObjectReadResult>>,
    {
        self.0
            .read_object_request(snapshot, object, request, current)
    }

    fn read_object_history(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        request: ObjectRead,
    ) -> Result<Option<ObjectReadResult>> {
        self.0.read_object_history(snapshot, object, request)
    }

    fn read_home_version<T>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        image: impl FnOnce(&[u8]) -> Result<T>,
        current: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        self.0.read_home_version(snapshot, object, image, current)
    }

    fn home_version_snapshot_pin(
        &self,
    ) -> Option<Arc<dyn crate::runtime::transaction::home_versions::SnapshotPinSource>> {
        Some(self.0.in_place_snapshot_pin())
    }

    fn attach_home_version_store(
        &self,
        store: Arc<crate::runtime::transaction::home_versions::SelectedHomeStore>,
    ) -> Result<()> {
        self.0.attach_in_place_store(store)
    }

    fn gc_cut_timestamp(&self) -> Result<CommitTimestamp> {
        self.0.coordinator.gc_cut()
    }

    fn gc_need_met(
        &self,
        need: crate::runtime::transaction::gc_step::GcVisibilityNeed,
    ) -> Result<bool> {
        self.0.coordinator.gc_need_met(need)
    }

    fn gc_barrier_available(&self) -> Result<bool> {
        self.0.coordinator.gc_barrier_available()
    }

    fn forget_collected_object(&self, object: ObjectId) -> Result<()> {
        self.0.forget_collected_object(object)
    }

    fn note_gc_trace_slices(&self, slices: u64) {
        let _ = self.0.coordinator.record_gc_trace_slices(slices);
    }

    fn release_collapsed_home_chains(
        &self,
        store: &crate::runtime::transaction::home_versions::SelectedHomeStore,
    ) -> usize {
        // A poisoned lock releases nothing: the chains are only memory and
        // the next drain or the recovery reset retries.
        self.0.release_collapsed_in_place_chains_of(store).unwrap_or(0)
    }
}
