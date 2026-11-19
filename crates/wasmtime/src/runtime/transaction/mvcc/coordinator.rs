use super::super::visibility::CommitTimestamp;
use super::{CommitRecord, CommitState};
use crate::prelude::*;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Condvar;
use std::sync::{Mutex, MutexGuard};

/// Shared lifecycle state for MVCC visibility and persistent GC.
#[derive(Debug, Default)]
struct CoordinatorState {
    visible_timestamp: CommitTimestamp,
    baseline_timestamp: CommitTimestamp,
    active_snapshots: BTreeMap<CommitTimestamp, usize>,
    #[cfg(test)]
    snapshots_begun: usize,
    #[cfg(test)]
    snapshots_finished: usize,
    #[cfg(test)]
    snapshots_dropped: usize,
    #[cfg(test)]
    fail_finish_snapshot_once: bool,
    pending_commits: usize,
    reserved_timestamp: Option<CommitTimestamp>,
    recovery_required: bool,
    #[cfg(test)]
    reservation_waiting: Option<std::sync::mpsc::Sender<()>>,
    #[cfg(test)]
    fail_publish_once: bool,
    #[cfg(test)]
    pending_commits_registered: usize,
    #[cfg(test)]
    pending_commits_published: usize,
    #[cfg(test)]
    pending_commits_aborted: usize,
    gc_active: bool,
    gc_barrier_generation: u64,
    /// `pruning_horizon()` published for lock-free readers (the in-place home
    /// version store reads it under its shard locks, so it must not take this
    /// mutex). Republished under the mutex after every change of
    /// `active_snapshots` or `visible_timestamp`.
    horizon: Arc<AtomicU64>,
}

impl CoordinatorState {
    /// Oldest active snapshot, else the visible timestamp.
    fn horizon_value(&self) -> CommitTimestamp {
        self.active_snapshots
            .keys()
            .next()
            .copied()
            .unwrap_or(self.visible_timestamp)
    }

    /// Republish the horizon. It never decreases between recoveries: a new
    /// snapshot begins at `visible_timestamp`, which is at least the current
    /// horizon, and publish and finish only raise it. A stale load is
    /// therefore at most the true horizon, which keeps more versions, never
    /// fewer.
    fn publish_horizon(&self) {
        self.horizon.store(self.horizon_value(), Ordering::Release);
    }

    fn check_admission(&self) -> Result<()> {
        #[cfg(feature = "transaction-address-offset")]
        ensure!(
            !self.recovery_required,
            "MVCC publication recovery required"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MvccGcMetadata {
    pub(crate) oldest_active_snapshot: Option<CommitTimestamp>,
    pub(crate) visible_timestamp: CommitTimestamp,
    pub(crate) baseline_timestamp: CommitTimestamp,
    pub(crate) quiescent: bool,
}

#[derive(Debug)]
pub(super) struct MvccGcBarrierEpoch {
    state: Arc<Mutex<CoordinatorState>>,
    generation: u64,
}

/// Coordinates MVCC snapshots, commit publication, and persistent GC.
#[derive(Debug, Default)]
pub(crate) struct MvccCoordinator {
    state: Arc<Mutex<CoordinatorState>>,
    reservation_released: Arc<Condvar>,
}

/// Retains coordinator exclusion from quiescence validation through the final
/// recovery swap. Dropping it before installation changes no clock or latch.
#[derive(Debug)]
pub(super) struct PreparedRecoveredCoordinatorInstall<'a> {
    state: MutexGuard<'a, CoordinatorState>,
    floor: CommitTimestamp,
}

impl PreparedRecoveredCoordinatorInstall<'_> {
    pub(super) fn install(mut self) {
        // The caller has detached every old RAM history under domain exclusion
        // and installed recovered current values under outer recovery admission.
        // Old application snapshots and reservations were excluded in prepare.
        self.state.visible_timestamp = self.floor;
        self.state.baseline_timestamp = self.floor;
        self.state.recovery_required = false;
        self.state.publish_horizon();
    }
}

impl MvccCoordinator {
    pub(super) fn prepare_recovered_install(
        &self,
        floor: CommitTimestamp,
    ) -> Result<PreparedRecoveredCoordinatorInstall<'_>> {
        ensure!(floor != u64::MAX, "MVCC commit timestamp overflow");
        let state = self.lock()?;
        ensure!(!state.gc_active, "persistent GC is active");
        ensure!(state.pending_commits == 0, "MVCC commits are pending");
        ensure!(
            state.active_snapshots.is_empty(),
            "MVCC snapshots are active"
        );
        ensure!(
            state.reserved_timestamp.is_none(),
            "MVCC timestamp is reserved"
        );
        Ok(PreparedRecoveredCoordinatorInstall { state, floor })
    }

    /// Cancel publication admission without deciding or releasing any pending
    /// owner. The caller must retain uncertain registrations and their permits.
    pub(crate) fn quarantine_publication_waiters(&self) -> Result<()> {
        // Poison must not leave sleepers stranded. Keep the mutex poisoned so
        // ordinary operations still fail, but latch cancellation and notify.
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.recovery_required = true;
        drop(state);
        self.reservation_released.notify_all();
        Ok(())
    }

    /// Returns the timestamp assigned to values without an allocated chain.
    pub(crate) fn baseline_timestamp(&self) -> Result<CommitTimestamp> {
        Ok(self.lock()?.baseline_timestamp)
    }

    /// Returns the timestamp of the latest commit made visible to new snapshots.
    pub(crate) fn visible_timestamp(&self) -> Result<CommitTimestamp> {
        Ok(self.lock()?.visible_timestamp)
    }

    /// Restores the durable timestamp floor before recovery reopens admission.
    ///
    /// The caller must reconstruct retained decisions/history and preserve any
    /// retained E cuts separately. This only raises the admission and unchained
    /// baseline timestamps; it neither resets an epoch nor translates history.
    /// Only validated recovery may call this to reopen a quarantined runtime.
    pub(crate) fn restore_timestamp_floor(&self, durable_max: CommitTimestamp) -> Result<()> {
        ensure!(durable_max != u64::MAX, "MVCC commit timestamp overflow");
        let mut state = self.lock()?;
        ensure!(!state.gc_active, "persistent GC is active");
        ensure!(state.pending_commits == 0, "MVCC commits are pending");
        ensure!(
            state.active_snapshots.is_empty(),
            "MVCC snapshots are active"
        );
        ensure!(
            state.reserved_timestamp.is_none(),
            "MVCC timestamp is reserved"
        );
        state.visible_timestamp = state.visible_timestamp.max(durable_max);
        state.baseline_timestamp = state.baseline_timestamp.max(durable_max);
        state.recovery_required = false;
        state.publish_horizon();
        Ok(())
    }

    /// Registers a snapshot of the currently visible timestamp.
    pub(crate) fn begin_snapshot(&self) -> Result<SnapshotRegistration> {
        let mut state = self.lock()?;
        state.check_admission()?;
        ensure!(!state.gc_active, "persistent GC is active");

        let timestamp = state.visible_timestamp;
        *state.active_snapshots.entry(timestamp).or_default() += 1;
        state.publish_horizon();
        #[cfg(test)]
        {
            state.snapshots_begun += 1;
        }
        Ok(SnapshotRegistration {
            timestamp,
            state: Some(self.state.clone()),
        })
    }

    /// Registers a pending commit that must be published or aborted exactly once.
    pub(crate) fn register_pending_commit(
        &self,
        commit: Arc<CommitRecord>,
    ) -> Result<PendingCommitRegistration> {
        let mut state = self.lock()?;
        state.check_admission()?;
        ensure!(!state.gc_active, "persistent GC is active");
        state.pending_commits += 1;
        #[cfg(test)]
        {
            state.pending_commits_registered += 1;
        }
        Ok(PendingCommitRegistration {
            commit,
            state: Some(self.state.clone()),
            reservation_released: self.reservation_released.clone(),
            reserved_timestamp: None,
        })
    }

    /// Begins a persistent-GC interval once no MVCC work remains active.
    pub(crate) fn begin_gc_barrier(&self) -> Result<MvccGcBarrierPermit> {
        let mut state = self.lock()?;
        state.check_admission()?;
        ensure!(!state.gc_active, "persistent GC is already active");
        ensure!(
            state.active_snapshots.is_empty(),
            "MVCC snapshots are active"
        );
        ensure!(state.pending_commits == 0, "MVCC commits are pending");
        let generation = state
            .gc_barrier_generation
            .checked_add(1)
            .context("MVCC GC barrier generation overflow")?;
        state.gc_barrier_generation = generation;
        state.gc_active = true;
        Ok(MvccGcBarrierPermit {
            state: Some(self.state.clone()),
            generation,
        })
    }

    /// Captures a horizon that remains safe if a new snapshot begins before
    /// the domain-side pruning lock is acquired.
    pub(crate) fn pruning_horizon(&self) -> Result<CommitTimestamp> {
        Ok(self.lock()?.horizon_value())
    }

    /// The published `pruning_horizon()`, readable without this mutex. Lock
    /// order: the in-place home version store loads it under a shard lock;
    /// nothing that holds this mutex takes a shard lock.
    #[cfg(feature = "transaction-logging-undo")]
    pub(crate) fn published_horizon(&self) -> Arc<AtomicU64> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .horizon
            .clone()
    }

    pub(crate) fn metadata(&self) -> Result<MvccGcMetadata> {
        let state = self.lock()?;
        Ok(gc_metadata(&state))
    }

    /// Read-only coordinator/domain lock order for native-root retention. This
    /// observes existing metadata; it opens no GC epoch and rebases no history.
    pub(super) fn with_quiescent_observation<R>(
        &self,
        observe: impl FnOnce(CommitTimestamp) -> Result<R>,
    ) -> Result<Option<R>> {
        let state = self.lock()?;
        if !gc_metadata(&state).quiescent {
            return Ok(None);
        }
        observe(state.visible_timestamp).map(Some)
    }

    pub(super) fn with_gc_barrier<R>(
        &self,
        permit: &MvccGcBarrierPermit,
        operation: impl FnOnce(MvccGcMetadata, MvccGcBarrierEpoch) -> Result<R>,
    ) -> Result<R> {
        let state = self.lock_gc_barrier(permit)?;
        let metadata = gc_metadata(&state);
        let epoch = MvccGcBarrierEpoch {
            state: self.state.clone(),
            generation: state.gc_barrier_generation,
        };
        operation(metadata, epoch)
    }

    pub(super) fn complete_gc_rebase<R>(
        &self,
        permit: &MvccGcBarrierPermit,
        expected_epoch: &MvccGcBarrierEpoch,
        expected_metadata: MvccGcMetadata,
        operation: impl FnOnce(MvccGcMetadata) -> Result<R>,
    ) -> Result<(R, MvccGcMetadata)> {
        let mut state = self.lock_gc_barrier(permit)?;
        ensure!(
            Arc::ptr_eq(&expected_epoch.state, &self.state),
            "validated MVCC GC rebase plan belongs to another coordinator"
        );
        ensure!(
            expected_epoch.generation == state.gc_barrier_generation,
            "validated MVCC GC rebase plan belongs to another barrier epoch"
        );
        let metadata = gc_metadata(&state);
        ensure!(
            metadata == expected_metadata,
            "MVCC GC coordinator metadata changed after object validation"
        );
        let value = operation(metadata)?;
        state.baseline_timestamp = state.visible_timestamp;
        Ok((value, gc_metadata(&state)))
    }

    #[cfg(test)]
    pub(crate) fn snapshot_lifecycle_counts_for_test(
        &self,
    ) -> Result<(usize, usize, usize, usize)> {
        let state = self.lock()?;
        Ok((
            state.active_snapshots.values().sum(),
            state.snapshots_begun,
            state.snapshots_finished,
            state.snapshots_dropped,
        ))
    }

    #[cfg(test)]
    pub(crate) fn fail_finish_snapshot_once_for_test(&self) -> Result<()> {
        self.lock()?.fail_finish_snapshot_once = true;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn commit_lifecycle_counts_for_test(&self) -> Result<(usize, usize, usize)> {
        let state = self.lock()?;
        Ok((
            state.pending_commits_registered,
            state.pending_commits_published,
            state.pending_commits_aborted,
        ))
    }

    fn lock(&self) -> Result<MutexGuard<'_, CoordinatorState>> {
        self.state
            .lock()
            .map_err(|_| crate::format_err!("MVCC coordinator lock is poisoned"))
    }

    fn lock_gc_barrier<'a>(
        &'a self,
        permit: &MvccGcBarrierPermit,
    ) -> Result<MutexGuard<'a, CoordinatorState>> {
        let permit_state = permit
            .state
            .as_ref()
            .context("MVCC GC barrier permit is no longer active")?;
        ensure!(
            Arc::ptr_eq(permit_state, &self.state),
            "MVCC GC barrier permit belongs to another coordinator"
        );
        let state = self.lock()?;
        ensure!(
            state.gc_active,
            "MVCC GC barrier permit is no longer active"
        );
        ensure!(
            state.gc_barrier_generation == permit.generation,
            "MVCC GC barrier permit belongs to another barrier epoch"
        );
        ensure!(
            state.active_snapshots.is_empty(),
            "MVCC snapshots are active"
        );
        ensure!(state.pending_commits == 0, "MVCC commits are pending");
        Ok(state)
    }
}

fn gc_metadata(state: &CoordinatorState) -> MvccGcMetadata {
    MvccGcMetadata {
        oldest_active_snapshot: state.active_snapshots.keys().next().copied(),
        visible_timestamp: state.visible_timestamp,
        baseline_timestamp: state.baseline_timestamp,
        quiescent: state.active_snapshots.is_empty()
            && state.pending_commits == 0
            && state.check_admission().is_ok(),
    }
}

/// A non-cloneable registration for one active MVCC snapshot.
#[derive(Debug)]
pub(crate) struct SnapshotRegistration {
    timestamp: CommitTimestamp,
    state: Option<Arc<Mutex<CoordinatorState>>>,
}

impl SnapshotRegistration {
    /// Returns the timestamp captured when this registration was created.
    pub(crate) fn timestamp(&self) -> CommitTimestamp {
        self.timestamp
    }

    /// Explicitly unregisters this snapshot.
    pub(crate) fn finish(mut self) -> Result<()> {
        self.unregister(true)
    }

    fn unregister(&mut self, _explicit: bool) -> Result<()> {
        let Some(state) = self.state.clone() else {
            return Ok(());
        };
        let mut state = state
            .lock()
            .map_err(|_| crate::format_err!("MVCC coordinator lock is poisoned"))?;
        #[cfg(test)]
        if _explicit && core::mem::take(&mut state.fail_finish_snapshot_once) {
            bail!("injected snapshot finish failure");
        }
        self.state = None;
        let count = state
            .active_snapshots
            .get_mut(&self.timestamp)
            .expect("snapshot registration must have a multiset entry");
        if *count == 1 {
            state.active_snapshots.remove(&self.timestamp);
        } else {
            *count -= 1;
        }
        state.publish_horizon();
        #[cfg(test)]
        if _explicit {
            state.snapshots_finished += 1;
        } else {
            state.snapshots_dropped += 1;
        }
        Ok(())
    }
}

impl Drop for SnapshotRegistration {
    fn drop(&mut self) {
        let _ = self.unregister(false);
    }
}

/// A non-cloneable registration for a pending commit record.
#[derive(Debug)]
pub(crate) struct PendingCommitRegistration {
    commit: Arc<CommitRecord>,
    state: Option<Arc<Mutex<CoordinatorState>>>,
    reservation_released: Arc<Condvar>,
    reserved_timestamp: Option<CommitTimestamp>,
}

impl PendingCommitRegistration {
    /// Reserves the timestamp to bind into the durable decision seal.
    ///
    /// This leaves both the record and snapshot watermark unchanged. Repeated
    /// calls retain the same reservation, including after a publication error.
    /// Other reservations and publications wait until this registration is
    /// published, explicitly aborted, or dropped. Waiting releases the
    /// coordinator mutex; no coordinator lock survives this call. Callers must
    /// not hold storage/domain locks needed by the current reservation owner.
    /// An uncertain durable seal must retain this registration for recovery,
    /// rather than cancel its reservation by ordinary abort or drop.
    pub(crate) fn reserve_timestamp(&mut self) -> Result<CommitTimestamp> {
        let mut state = self.lock_for_publication()?;
        ensure!(
            matches!(self.commit.state(), CommitState::Pending),
            "commit record is no longer pending"
        );
        let timestamp = match self.reserved_timestamp {
            Some(timestamp) => return Ok(timestamp),
            None => next_timestamp(&state)?,
        };
        debug_assert!(state.reserved_timestamp.is_none());
        state.reserved_timestamp = Some(timestamp);
        drop(state);
        self.reserved_timestamp = Some(timestamp);
        Ok(timestamp)
    }

    /// Makes the pending record visible at its reserved timestamp, or assigns
    /// the next consecutive timestamp if no reservation was made.
    ///
    /// In offset builds every publication, including nonobject-only commits,
    /// waits for another registration's outstanding reservation. Callers must
    /// not hold storage/domain locks needed by that reservation's owner.
    pub(crate) fn publish(&mut self) -> Result<CommitTimestamp> {
        let mut state = self.lock_for_publication()?;
        ensure!(
            matches!(self.commit.state(), CommitState::Pending),
            "commit record is no longer pending"
        );
        #[cfg(feature = "transaction-address-offset")]
        let timestamp = match self.reserved_timestamp {
            Some(timestamp) => timestamp,
            None => next_timestamp(&state)?,
        };
        #[cfg(not(feature = "transaction-address-offset"))]
        let timestamp = next_timestamp(&state)?;
        #[cfg(all(test, feature = "transaction-address-offset"))]
        if core::mem::take(&mut state.fail_publish_once) {
            bail!("injected commit publication failure");
        }
        self.commit.commit(timestamp)?;
        state.visible_timestamp = timestamp;
        state.publish_horizon();
        #[cfg(feature = "transaction-address-offset")]
        if self.reserved_timestamp.is_some() {
            debug_assert_eq!(state.reserved_timestamp, self.reserved_timestamp);
            state.reserved_timestamp = None;
            self.reservation_released.notify_all();
        }
        state.pending_commits -= 1;
        #[cfg(test)]
        {
            state.pending_commits_published += 1;
        }
        drop(state);
        self.state = None;
        #[cfg(feature = "transaction-address-offset")]
        {
            self.reserved_timestamp = None;
        }
        Ok(timestamp)
    }

    fn lock_for_publication(&self) -> Result<MutexGuard<'_, CoordinatorState>> {
        let state = self
            .state
            .as_ref()
            .context("pending commit registration is no longer active")?;
        let state = state
            .lock()
            .map_err(|_| crate::format_err!("MVCC coordinator lock is poisoned"))?;
        #[cfg(feature = "transaction-address-offset")]
        let state = {
            let mut state = state;
            loop {
                state.check_admission()?;
                if state.reserved_timestamp.is_none()
                    || state.reserved_timestamp == self.reserved_timestamp
                {
                    break;
                }
                #[cfg(test)]
                if let Some(waiting) = state.reservation_waiting.take() {
                    let _ = waiting.send(());
                }
                state = self
                    .reservation_released
                    .wait(state)
                    .map_err(|_| crate::format_err!("MVCC coordinator lock is poisoned"))?;
            }
            state
        };
        Ok(state)
    }

    /// Aborts the pending record and unregisters this pending commit. An offset
    /// timestamp reservation is cancelled only after the record is aborted.
    pub(crate) fn abort(&mut self) -> Result<()> {
        let state = self
            .state
            .as_ref()
            .context("pending commit registration is no longer active")?;
        let mut state = state
            .lock()
            .map_err(|_| crate::format_err!("MVCC coordinator lock is poisoned"))?;
        self.commit.abort()?;
        #[cfg(feature = "transaction-address-offset")]
        if self.reserved_timestamp.is_some() {
            debug_assert_eq!(state.reserved_timestamp, self.reserved_timestamp);
            state.reserved_timestamp = None;
            self.reservation_released.notify_all();
        }
        state.pending_commits -= 1;
        #[cfg(test)]
        {
            state.pending_commits_aborted += 1;
        }
        drop(state);
        self.state = None;
        #[cfg(feature = "transaction-address-offset")]
        {
            self.reserved_timestamp = None;
        }
        Ok(())
    }
}

impl Drop for PendingCommitRegistration {
    fn drop(&mut self) {
        let Some(state) = self.state.take() else {
            return;
        };
        let Ok(mut state) = state.lock() else {
            return;
        };
        if matches!(self.commit.state(), CommitState::Pending) {
            let _ = self.commit.abort();
            #[cfg(test)]
            {
                state.pending_commits_aborted += 1;
            }
        }
        #[cfg(feature = "transaction-address-offset")]
        if self.reserved_timestamp.take().is_some() {
            state.reserved_timestamp = None;
            self.reservation_released.notify_all();
        }
        state.pending_commits -= 1;
    }
}

fn next_timestamp(state: &CoordinatorState) -> Result<CommitTimestamp> {
    state
        .visible_timestamp
        .checked_add(1)
        .filter(|timestamp| *timestamp != u64::MAX)
        .ok_or_else(|| crate::format_err!("MVCC commit timestamp overflow"))
}

/// Keeps the persistent-GC begin barrier active for its lifetime.
#[derive(Debug)]
pub(crate) struct MvccGcBarrierPermit {
    state: Option<Arc<Mutex<CoordinatorState>>>,
    generation: u64,
}

impl Drop for MvccGcBarrierPermit {
    fn drop(&mut self) {
        let Some(state) = self.state.take() else {
            return;
        };
        let Ok(mut state) = state.lock() else {
            return;
        };
        state.gc_active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;

    fn snapshot_count(coordinator: &MvccCoordinator, timestamp: CommitTimestamp) -> usize {
        coordinator
            .state
            .lock()
            .unwrap()
            .active_snapshots
            .get(&timestamp)
            .copied()
            .unwrap_or_default()
    }

    #[test]
    fn begin_snapshot_captures_and_registers_visible_timestamp() {
        let coordinator = MvccCoordinator::default();
        let first = coordinator.begin_snapshot().unwrap();

        assert_eq!(first.timestamp(), 0);
        assert_eq!(snapshot_count(&coordinator, 0), 1);

        let commit = Arc::new(CommitRecord::pending());
        coordinator
            .register_pending_commit(commit)
            .unwrap()
            .publish()
            .unwrap();
        let second = coordinator.begin_snapshot().unwrap();

        assert_eq!(second.timestamp(), 1);
        assert_eq!(snapshot_count(&coordinator, 0), 1);
        assert_eq!(snapshot_count(&coordinator, 1), 1);
    }

    #[test]
    fn finishing_snapshot_deregisters_exactly_once() {
        let coordinator = MvccCoordinator::default();
        let snapshot = coordinator.begin_snapshot().unwrap();

        assert_eq!(snapshot_count(&coordinator, 0), 1);
        snapshot.finish().unwrap();
        assert_eq!(snapshot_count(&coordinator, 0), 0);
    }

    #[test]
    fn dropping_snapshot_deregisters_exactly_once() {
        let coordinator = MvccCoordinator::default();
        let snapshot = coordinator.begin_snapshot().unwrap();

        assert_eq!(snapshot_count(&coordinator, 0), 1);
        drop(snapshot);
        assert_eq!(snapshot_count(&coordinator, 0), 0);
    }

    #[test]
    fn same_timestamp_snapshots_are_counted_separately() {
        let coordinator = MvccCoordinator::default();
        let first = coordinator.begin_snapshot().unwrap();
        let second = coordinator.begin_snapshot().unwrap();

        assert_eq!(snapshot_count(&coordinator, 0), 2);
        first.finish().unwrap();
        assert_eq!(snapshot_count(&coordinator, 0), 1);
        second.finish().unwrap();
        assert_eq!(snapshot_count(&coordinator, 0), 0);
    }

    #[test]
    fn coordinator_assigns_timestamp_at_visibility_transition() {
        let coordinator = MvccCoordinator::default();
        let commit = Arc::new(CommitRecord::pending());
        let mut prepared = coordinator.register_pending_commit(commit.clone()).unwrap();

        assert_eq!(coordinator.visible_timestamp().unwrap(), 0);
        assert_eq!(commit.state(), CommitState::Pending);
        let timestamp = prepared.publish().unwrap();
        assert_eq!(timestamp, 1);
        assert_eq!(commit.state(), CommitState::Committed(1));
        assert_eq!(coordinator.visible_timestamp().unwrap(), 1);
    }

    #[test]
    fn publication_allocates_consecutive_timestamps() {
        let coordinator = MvccCoordinator::default();
        let mut first = coordinator
            .register_pending_commit(Arc::new(CommitRecord::pending()))
            .unwrap();
        let mut second = coordinator
            .register_pending_commit(Arc::new(CommitRecord::pending()))
            .unwrap();

        assert_eq!(first.publish().unwrap(), 1);
        assert_eq!(second.publish().unwrap(), 2);
        assert_eq!(coordinator.visible_timestamp().unwrap(), 2);
    }

    #[test]
    fn gc_barrier_rejects_active_snapshots_and_pending_commits() {
        let coordinator = MvccCoordinator::default();
        let snapshot = coordinator.begin_snapshot().unwrap();

        assert_eq!(
            coordinator.begin_gc_barrier().unwrap_err().to_string(),
            "MVCC snapshots are active"
        );
        snapshot.finish().unwrap();

        let mut pending = coordinator
            .register_pending_commit(Arc::new(CommitRecord::pending()))
            .unwrap();
        assert_eq!(
            coordinator.begin_gc_barrier().unwrap_err().to_string(),
            "MVCC commits are pending"
        );
        pending.abort().unwrap();
    }

    #[test]
    fn gc_barrier_blocks_new_snapshots_until_dropped() {
        let coordinator = MvccCoordinator::default();
        let barrier = coordinator.begin_gc_barrier().unwrap();

        assert_eq!(
            coordinator.begin_snapshot().unwrap_err().to_string(),
            "persistent GC is active"
        );
        drop(barrier);
        coordinator.begin_snapshot().unwrap().finish().unwrap();
    }

    #[test]
    fn failed_registration_abort_retains_registration_until_explicit_drop() {
        let coordinator = MvccCoordinator::default();
        let commit = Arc::new(CommitRecord::pending());
        let mut prepared = coordinator.register_pending_commit(commit.clone()).unwrap();
        #[cfg(feature = "transaction-address-offset")]
        prepared.reserve_timestamp().unwrap();
        commit.commit(1).unwrap();

        assert_eq!(
            prepared.abort().unwrap_err().to_string(),
            "commit record is no longer pending"
        );
        assert!(prepared.state.is_some());
        assert_eq!(commit.state(), CommitState::Committed(1));
        #[cfg(feature = "transaction-address-offset")]
        assert_eq!(
            coordinator.state.lock().unwrap().reserved_timestamp,
            Some(1)
        );
        drop(prepared);
        #[cfg(feature = "transaction-address-offset")]
        assert_eq!(coordinator.state.lock().unwrap().reserved_timestamp, None);
        coordinator.begin_gc_barrier().unwrap();
        assert_eq!(
            coordinator.commit_lifecycle_counts_for_test().unwrap(),
            (1, 0, 0)
        );
    }

    #[test]
    fn pending_commit_drop_does_not_abort_after_lock_poisoning() {
        let coordinator = MvccCoordinator::default();
        let commit = Arc::new(CommitRecord::pending());
        let pending = coordinator.register_pending_commit(commit.clone()).unwrap();
        let state = coordinator.state.clone();

        let _ = std::thread::spawn(move || {
            let _guard = state.lock().unwrap();
            panic!("poison the coordinator mutex");
        })
        .join();

        drop(pending);
        assert_eq!(commit.state(), CommitState::Pending);
    }

    #[test]
    fn repeated_terminal_calls_do_not_unregister_twice() {
        let coordinator = MvccCoordinator::default();
        let mut published = coordinator
            .register_pending_commit(Arc::new(CommitRecord::pending()))
            .unwrap();
        assert_eq!(published.publish().unwrap(), 1);
        assert!(published.publish().is_err());
        assert!(published.abort().is_err());
        drop(published);

        let mut aborted = coordinator
            .register_pending_commit(Arc::new(CommitRecord::pending()))
            .unwrap();
        aborted.abort().unwrap();
        assert!(aborted.abort().is_err());
        assert!(aborted.publish().is_err());
        drop(aborted);

        assert_eq!(
            coordinator.commit_lifecycle_counts_for_test().unwrap(),
            (2, 1, 1)
        );
        assert!(coordinator.metadata().unwrap().quiescent);
        coordinator.begin_gc_barrier().unwrap();
    }

    #[cfg(feature = "transaction-address-offset")]
    mod offset_reservations {
        use super::*;
        use std::sync::mpsc::{self, TryRecvError};
        use std::time::Duration;

        #[test]
        fn quarantine_wakes_waiting_reservations_and_publications_with_owner_retained() {
            for reserves in [false, true] {
                let coordinator = MvccCoordinator::default();
                let first_record = Arc::new(CommitRecord::pending());
                let mut first = coordinator
                    .register_pending_commit(first_record.clone())
                    .unwrap();
                assert_eq!(first.reserve_timestamp().unwrap(), 1);
                let snapshot = coordinator.begin_snapshot().unwrap();
                let second_record = Arc::new(CommitRecord::pending());
                let mut second = coordinator
                    .register_pending_commit(second_record.clone())
                    .unwrap();
                let (waiting_tx, waiting_rx) = mpsc::channel();
                coordinator.state.lock().unwrap().reservation_waiting = Some(waiting_tx);
                let (done_tx, done_rx) = mpsc::channel();
                let worker = std::thread::spawn(move || {
                    let error = if reserves {
                        second.reserve_timestamp()
                    } else {
                        second.publish()
                    }
                    .unwrap_err();
                    // The cancelled waiter owns no uncertain reservation and
                    // must still be able to perform ordinary abort cleanup.
                    second.abort().unwrap();
                    done_tx.send(error.to_string()).unwrap();
                });
                waiting_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                // The signal was sent under the coordinator mutex immediately
                // before wait. Quarantine taking that mutex proves the second
                // registration has actually entered the condition-variable wait.
                coordinator.quarantine_publication_waiters().unwrap();
                coordinator.quarantine_publication_waiters().unwrap();
                let error = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                worker.join().unwrap();
                assert!(error.contains("recovery required"), "{error}");
                assert_eq!(first_record.state(), CommitState::Pending);
                assert_eq!(second_record.state(), CommitState::Aborted);
                assert_eq!(coordinator.visible_timestamp().unwrap(), 0);
                {
                    let state = coordinator.state.lock().unwrap();
                    assert_eq!(state.reserved_timestamp, Some(1));
                    assert_eq!(state.pending_commits, 1);
                }
                assert!(first.reserve_timestamp().is_err());
                assert!(first.publish().is_err());
                assert!(coordinator.begin_snapshot().is_err());
                assert!(coordinator.begin_gc_barrier().is_err());
                assert!(
                    coordinator
                        .register_pending_commit(Arc::new(CommitRecord::pending()))
                        .is_err()
                );
                assert!(coordinator.restore_timestamp_floor(9).is_err());

                // Simulate validated recovery settling this retained decision.
                // Ordinary owner cleanup alone must not clear quarantine.
                first.abort().unwrap();
                assert!(coordinator.begin_snapshot().is_err());
                assert!(coordinator.restore_timestamp_floor(9).is_err());
                snapshot.finish().unwrap();
                assert!(coordinator.restore_timestamp_floor(u64::MAX).is_err());
                assert!(coordinator.begin_snapshot().is_err());
                coordinator.restore_timestamp_floor(9).unwrap();
                let recovered = coordinator.begin_snapshot().unwrap();
                assert_eq!(recovered.timestamp(), 9);
                recovered.finish().unwrap();
                let mut next = coordinator
                    .register_pending_commit(Arc::new(CommitRecord::pending()))
                    .unwrap();
                assert_eq!(next.publish().unwrap(), 10);
            }
        }

        #[test]
        fn reservation_is_invisible_and_publication_retry_keeps_exact_timestamp() {
            let coordinator = MvccCoordinator::default();
            let commit = Arc::new(CommitRecord::pending());
            let mut pending = coordinator.register_pending_commit(commit.clone()).unwrap();

            assert_eq!(pending.reserve_timestamp().unwrap(), 1);
            assert_eq!(pending.reserve_timestamp().unwrap(), 1);
            assert_eq!(commit.state(), CommitState::Pending);
            assert_eq!(coordinator.visible_timestamp().unwrap(), 0);
            assert_eq!(coordinator.baseline_timestamp().unwrap(), 0);
            let snapshot = coordinator.begin_snapshot().unwrap();
            assert_eq!(snapshot.timestamp(), 0);

            coordinator.state.lock().unwrap().fail_publish_once = true;
            assert_eq!(
                pending.publish().unwrap_err().to_string(),
                "injected commit publication failure"
            );
            assert_eq!(pending.reserve_timestamp().unwrap(), 1);
            assert_eq!(
                coordinator.state.lock().unwrap().reserved_timestamp,
                Some(1)
            );
            assert_eq!(coordinator.visible_timestamp().unwrap(), 0);
            assert_eq!(commit.state(), CommitState::Pending);
            assert_eq!(
                coordinator.commit_lifecycle_counts_for_test().unwrap(),
                (1, 0, 0)
            );

            assert_eq!(pending.publish().unwrap(), 1);
            assert_eq!(commit.state(), CommitState::Committed(1));
            assert_eq!(snapshot.timestamp(), 0);
            assert_eq!(coordinator.visible_timestamp().unwrap(), 1);
            assert!(pending.reserve_timestamp().is_err());
            assert!(pending.publish().is_err());
            assert!(pending.abort().is_err());
            drop(pending);
            snapshot.finish().unwrap();
            assert_eq!(coordinator.state.lock().unwrap().reserved_timestamp, None);
            assert_eq!(
                coordinator.commit_lifecycle_counts_for_test().unwrap(),
                (1, 1, 0)
            );
            coordinator.begin_gc_barrier().unwrap();
        }

        #[derive(Clone, Copy)]
        enum Release {
            Publish,
            Abort,
            Drop,
        }

        /// The notification is sent under the coordinator mutex immediately
        /// before waiting. Taking a snapshot after receiving it also proves
        /// that the waiter released that mutex, without a scheduling sleep.
        fn competing_commit_waits(release: Release, second_reserves: bool) {
            let coordinator = MvccCoordinator::default();
            let first_record = Arc::new(CommitRecord::pending());
            let mut first = coordinator
                .register_pending_commit(first_record.clone())
                .unwrap();
            assert_eq!(first.reserve_timestamp().unwrap(), 1);
            let second_record = Arc::new(CommitRecord::pending());
            let mut second = coordinator
                .register_pending_commit(second_record.clone())
                .unwrap();

            let (waiting_tx, waiting_rx) = mpsc::channel();
            coordinator.state.lock().unwrap().reservation_waiting = Some(waiting_tx);
            let (reserved_tx, reserved_rx) = mpsc::channel();
            let (publish_tx, publish_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                if second_reserves {
                    let timestamp = second.reserve_timestamp().unwrap();
                    reserved_tx.send(timestamp).unwrap();
                    publish_rx.recv().unwrap();
                }
                done_tx.send(second.publish().unwrap()).unwrap();
            });

            waiting_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            let old_snapshot = coordinator.begin_snapshot().unwrap();
            assert_eq!(old_snapshot.timestamp(), 0);
            assert_eq!(coordinator.visible_timestamp().unwrap(), 0);
            assert_eq!(first_record.state(), CommitState::Pending);
            assert_eq!(second_record.state(), CommitState::Pending);
            assert_eq!(coordinator.state.lock().unwrap().pending_commits, 2);
            assert!(matches!(done_rx.try_recv(), Err(TryRecvError::Empty)));
            assert!(matches!(reserved_rx.try_recv(), Err(TryRecvError::Empty)));

            let first_visible = match release {
                Release::Publish => {
                    assert_eq!(first.publish().unwrap(), 1);
                    assert_eq!(first_record.state(), CommitState::Committed(1));
                    1
                }
                Release::Abort => {
                    first.abort().unwrap();
                    assert_eq!(first_record.state(), CommitState::Aborted);
                    assert!(first.abort().is_err());
                    assert!(first.publish().is_err());
                    assert!(first.reserve_timestamp().is_err());
                    0
                }
                Release::Drop => 0,
            };
            drop(first);
            if matches!(release, Release::Drop) {
                assert_eq!(first_record.state(), CommitState::Aborted);
            }

            if second_reserves {
                assert_eq!(
                    reserved_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
                    first_visible + 1
                );
                // The second writer has a timestamp for its seal, but has not
                // been allowed to publish its runtime outcome or watermark.
                assert_eq!(second_record.state(), CommitState::Pending);
                assert_eq!(coordinator.visible_timestamp().unwrap(), first_visible);
                let snapshot = coordinator.begin_snapshot().unwrap();
                assert_eq!(snapshot.timestamp(), first_visible);
                snapshot.finish().unwrap();
                assert!(matches!(done_rx.try_recv(), Err(TryRecvError::Empty)));
                publish_tx.send(()).unwrap();
            }

            let timestamp = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            worker.join().unwrap();
            assert_eq!(timestamp, first_visible + 1);
            assert_eq!(second_record.state(), CommitState::Committed(timestamp));
            assert_eq!(coordinator.visible_timestamp().unwrap(), timestamp);
            assert_eq!(old_snapshot.timestamp(), 0);
            old_snapshot.finish().unwrap();
            assert_eq!(coordinator.state.lock().unwrap().reserved_timestamp, None);
            let expected = if matches!(release, Release::Publish) {
                (2, 2, 0)
            } else {
                (2, 1, 1)
            };
            assert_eq!(
                coordinator.commit_lifecycle_counts_for_test().unwrap(),
                expected
            );
            assert!(coordinator.metadata().unwrap().quiescent);
            coordinator.begin_gc_barrier().unwrap();
        }

        #[test]
        fn publication_without_reservation_waits_for_reserved_commit() {
            competing_commit_waits(Release::Publish, false);
        }

        #[test]
        fn publication_without_reservation_waits_for_reserved_abort() {
            competing_commit_waits(Release::Abort, false);
        }

        #[test]
        fn dropping_reservation_wakes_unreserved_publication() {
            competing_commit_waits(Release::Drop, false);
        }

        #[test]
        fn competing_reservations_wait_then_seal_before_publication() {
            for release in [Release::Publish, Release::Abort, Release::Drop] {
                competing_commit_waits(release, true);
            }
        }

        #[test]
        fn finishing_unreserved_commits_does_not_clear_another_reservation() {
            let coordinator = MvccCoordinator::default();
            let mut first = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            let mut second = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            first.reserve_timestamp().unwrap();
            second.abort().unwrap();
            drop(second);
            assert_eq!(
                coordinator.state.lock().unwrap().reserved_timestamp,
                Some(1)
            );
            let third = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            drop(third);
            assert_eq!(
                coordinator.state.lock().unwrap().reserved_timestamp,
                Some(1)
            );
            assert_eq!(first.publish().unwrap(), 1);
            assert_eq!(
                coordinator.commit_lifecycle_counts_for_test().unwrap(),
                (3, 1, 2)
            );
            coordinator.begin_gc_barrier().unwrap();
        }

        #[test]
        fn recovered_floor_is_monotone_and_future_reservations_are_above_it() {
            let coordinator = MvccCoordinator::default();
            coordinator.restore_timestamp_floor(41).unwrap();
            assert_eq!(coordinator.visible_timestamp().unwrap(), 41);
            assert_eq!(coordinator.baseline_timestamp().unwrap(), 41);
            coordinator.restore_timestamp_floor(0).unwrap();
            assert_eq!(coordinator.visible_timestamp().unwrap(), 41);
            assert_eq!(coordinator.baseline_timestamp().unwrap(), 41);
            let snapshot = coordinator.begin_snapshot().unwrap();
            assert_eq!(snapshot.timestamp(), 41);
            snapshot.finish().unwrap();

            let mut pending = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            assert_eq!(pending.reserve_timestamp().unwrap(), 42);
            assert_eq!(coordinator.visible_timestamp().unwrap(), 41);
            assert_eq!(pending.publish().unwrap(), 42);
            coordinator.restore_timestamp_floor(40).unwrap();
            assert_eq!(coordinator.visible_timestamp().unwrap(), 42);
            assert_eq!(coordinator.baseline_timestamp().unwrap(), 41);
            let mut next = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            assert_eq!(next.publish().unwrap(), 43);
        }

        #[test]
        fn recovery_floor_requires_quiescence_and_valid_timestamp() {
            let coordinator = MvccCoordinator::default();
            let snapshot = coordinator.begin_snapshot().unwrap();
            assert!(coordinator.restore_timestamp_floor(9).is_err());
            snapshot.finish().unwrap();
            let mut pending = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            assert!(coordinator.restore_timestamp_floor(9).is_err());
            pending.reserve_timestamp().unwrap();
            assert!(coordinator.restore_timestamp_floor(9).is_err());
            pending.abort().unwrap();
            let barrier = coordinator.begin_gc_barrier().unwrap();
            assert!(coordinator.restore_timestamp_floor(9).is_err());
            drop(barrier);
            assert!(coordinator.restore_timestamp_floor(u64::MAX).is_err());
            assert_eq!(coordinator.visible_timestamp().unwrap(), 0);
            assert_eq!(coordinator.baseline_timestamp().unwrap(), 0);
            coordinator.restore_timestamp_floor(9).unwrap();
            assert_eq!(coordinator.visible_timestamp().unwrap(), 9);
            assert_eq!(coordinator.baseline_timestamp().unwrap(), 9);
        }

        #[test]
        fn timestamp_exhaustion_does_not_leave_a_reservation_or_pending_leak() {
            let coordinator = MvccCoordinator::default();
            coordinator.restore_timestamp_floor(u64::MAX - 2).unwrap();
            let mut last = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            assert_eq!(last.reserve_timestamp().unwrap(), u64::MAX - 1);
            assert_eq!(last.publish().unwrap(), u64::MAX - 1);
            let mut exhausted = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            assert!(exhausted.reserve_timestamp().is_err());
            assert_eq!(coordinator.state.lock().unwrap().reserved_timestamp, None);
            assert!(exhausted.publish().is_err());
            exhausted.abort().unwrap();
            assert_eq!(
                coordinator.commit_lifecycle_counts_for_test().unwrap(),
                (2, 1, 1)
            );
            coordinator.begin_gc_barrier().unwrap();
        }
    }
}
