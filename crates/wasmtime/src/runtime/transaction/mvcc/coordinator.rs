use super::super::gc_step::GcVisibilityNeed;
use super::super::object_gc::MvccGcMetadata;
use super::super::visibility::CommitTimestamp;
use super::{CommitRecord, CommitState};
use crate::prelude::*;
use alloc::collections::{BTreeMap, BTreeSet};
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
    /// The last timestamp handed out, by a reservation or a publication.
    /// Never below `visible_timestamp`; every value in
    /// `visible_timestamp + 1 ..= issued` is outstanding in `reserved` or
    /// was aborted (burned: a timestamp is never handed out twice between
    /// recoveries, so chain timestamps stay unique).
    issued: CommitTimestamp,
    /// Outstanding reservations (offset chain publications reserve before
    /// their durable seal; a publication without one reserves when it
    /// publishes while others are outstanding). Every member is above
    /// `visible_timestamp`. A publication waits until its timestamp is the
    /// smallest member, so `visible_timestamp` only passes decided
    /// prefixes and a snapshot never changes (model `WriteSetChain.tla`,
    /// `Advance` and `SnapshotStable`; `GateProtocol.tla`, `Publish`).
    reserved: BTreeSet<CommitTimestamp>,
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
    /// A GC call holds a trace admission (step 7): snapshots may begin and
    /// end, a commit registered before the call may be published, new
    /// commits are not registered until the call ends.
    gc_trace_active: bool,
    gc_counters: MvccGcSnapshotCounters,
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

/// Step 7 counters: how persistent GC calls met open snapshots.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MvccGcSnapshotCounters {
    /// GC calls admitted with the full barrier (no snapshot, no pending commit).
    pub(crate) full_admissions: u64,
    /// GC calls admitted under a trace admission: a snapshot was open or a
    /// commit pending, so the call did not rebase.
    pub(crate) trace_admissions: u64,
    /// Of those, the calls with at least one snapshot open at admission.
    pub(crate) trace_admissions_with_snapshots: u64,
    /// GC slices (marking, closing, reclamation) run under trace admissions.
    pub(crate) trace_slices: u64,
    /// GC steps a trace admission deferred because their need did not hold.
    pub(crate) steps_deferred: u64,
    /// Largest age of the oldest open snapshot at an admission, in commits
    /// (`visible - oldest`), over all cycles.
    pub(crate) max_snapshot_age: u64,
    /// The same since the current cycle's E cut.
    pub(crate) cycle_max_snapshot_age: u64,
    /// Largest number of MVCC versions (domain chain versions plus in-place
    /// store entries) a trace admission kept that a full rebase would have
    /// collapsed.
    pub(crate) max_versions_kept_for_snapshots: u64,
    /// Collected objects whose MVCC history a reclaiming step dropped.
    pub(crate) collected_histories_dropped: u64,
}

#[cfg(test)]
impl MvccGcSnapshotCounters {
    /// The counters that are levels (maxima), not running totals: a
    /// measurement window reports their value at its end.
    pub(crate) const LEVELS: &[&str] = &[
        "max_snapshot_age",
        "cycle_max_snapshot_age",
        "max_versions_kept_for_snapshots",
    ];

    /// Every counter by name, in declaration order (benchmark reports).
    pub(crate) fn fields(&self) -> Vec<(&'static str, u64)> {
        let Self {
            full_admissions,
            trace_admissions,
            trace_admissions_with_snapshots,
            trace_slices,
            steps_deferred,
            max_snapshot_age,
            cycle_max_snapshot_age,
            max_versions_kept_for_snapshots,
            collected_histories_dropped,
        } = *self;
        vec![
            ("full_admissions", full_admissions),
            ("trace_admissions", trace_admissions),
            ("trace_admissions_with_snapshots", trace_admissions_with_snapshots),
            ("trace_slices", trace_slices),
            ("steps_deferred", steps_deferred),
            ("max_snapshot_age", max_snapshot_age),
            ("cycle_max_snapshot_age", cycle_max_snapshot_age),
            ("max_versions_kept_for_snapshots", max_versions_kept_for_snapshots),
            ("collected_histories_dropped", collected_histories_dropped),
        ]
    }
}

/// How an MVCC GC call was admitted.
#[derive(Debug)]
pub(crate) enum MvccGcAdmission {
    /// No snapshot open and no commit pending: the full barrier.
    Full(MvccGcBarrierPermit),
    /// Snapshots open or a commit pending: steps check their own needs.
    Trace(MvccGcTracePermit),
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
        // The RAM clock restarts at the durable floor (the greatest
        // recovered committed timestamp), not at the old process's clock:
        // only durable decisions survive, and every later timestamp is
        // above every committed one (`GateProtocol.tla`, `Recover`).
        self.state.issued = self.floor;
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
        ensure!(
            !state.gc_active && !state.gc_trace_active,
            "persistent GC is active"
        );
        ensure!(state.pending_commits == 0, "MVCC commits are pending");
        ensure!(
            state.active_snapshots.is_empty(),
            "MVCC snapshots are active"
        );
        ensure!(state.reserved.is_empty(), "MVCC timestamp is reserved");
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
        ensure!(
            !state.gc_active && !state.gc_trace_active,
            "persistent GC is active"
        );
        ensure!(state.pending_commits == 0, "MVCC commits are pending");
        ensure!(
            state.active_snapshots.is_empty(),
            "MVCC snapshots are active"
        );
        ensure!(state.reserved.is_empty(), "MVCC timestamp is reserved");
        state.visible_timestamp = state.visible_timestamp.max(durable_max);
        state.baseline_timestamp = state.baseline_timestamp.max(durable_max);
        state.issued = state.issued.max(state.visible_timestamp);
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
        ensure!(
            !state.gc_active && !state.gc_trace_active,
            "persistent GC is active"
        );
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
        self.begin_gc_barrier_locked(&mut state)
    }

    /// Admit a persistent-GC call (step 7). Quiescent: the full barrier, as
    /// `begin_gc_barrier`. Otherwise, if `allow_trace`, a trace admission:
    /// new commits wait for the call, snapshots do not, and every step of
    /// the call checks its need (`gc_need_met`). Without `allow_trace` the
    /// call is refused as by `begin_gc_barrier`.
    pub(crate) fn begin_gc_admission(&self, allow_trace: bool) -> Result<MvccGcAdmission> {
        let mut state = self.lock()?;
        state.check_admission()?;
        ensure!(
            !state.gc_active && !state.gc_trace_active,
            "persistent GC is already active"
        );
        if !allow_trace || (state.active_snapshots.is_empty() && state.pending_commits == 0) {
            let permit = self.begin_gc_barrier_locked(&mut state)?;
            state.gc_counters.full_admissions += 1;
            return Ok(MvccGcAdmission::Full(permit));
        }
        state.gc_trace_active = true;
        state.gc_counters.trace_admissions += 1;
        let oldest = state.active_snapshots.keys().next().copied();
        if let Some(oldest) = oldest {
            let age = state.visible_timestamp.saturating_sub(oldest);
            let counters = &mut state.gc_counters;
            counters.trace_admissions_with_snapshots += 1;
            counters.max_snapshot_age = counters.max_snapshot_age.max(age);
            counters.cycle_max_snapshot_age = counters.cycle_max_snapshot_age.max(age);
        }
        Ok(MvccGcAdmission::Trace(MvccGcTracePermit {
            state: Some(self.state.clone()),
        }))
    }

    /// The E cut of a GC cycle: the visible timestamp. Starts the cycle's
    /// snapshot-age counter.
    pub(crate) fn gc_cut(&self) -> Result<CommitTimestamp> {
        let mut state = self.lock()?;
        state.gc_counters.cycle_max_snapshot_age = state
            .active_snapshots
            .keys()
            .next()
            .map_or(0, |oldest| state.visible_timestamp.saturating_sub(*oldest));
        Ok(state.visible_timestamp)
    }

    /// Whether `need` holds now. Under a trace admission new commits are not
    /// registered and new snapshots begin at the visible timestamp, so
    /// `NoPendingCommit` and `NoSnapshotBefore(e)` (`e <= visible`) stay true
    /// for the rest of the call once they hold. `Quiescent` never holds here:
    /// only the full barrier keeps snapshots out for a whole call.
    pub(crate) fn gc_need_met(&self, need: GcVisibilityNeed) -> Result<bool> {
        let mut state = self.lock()?;
        let met = match need {
            #[cfg(test)]
            GcVisibilityNeed::Nothing => true,
            GcVisibilityNeed::NoPendingCommit => {
                state.pending_commits == 0 && state.check_admission().is_ok()
            }
            GcVisibilityNeed::NoSnapshotBefore(e) => state
                .active_snapshots
                .keys()
                .next()
                .is_none_or(|oldest| *oldest >= e),
            GcVisibilityNeed::Quiescent => false,
        };
        if !met {
            state.gc_counters.steps_deferred += 1;
        }
        Ok(met)
    }

    /// Whether [`Self::begin_gc_barrier`] would succeed now: no GC call
    /// active, no snapshot open, no commit pending. An admission error
    /// (publication recovery required) is an error, not an answer.
    pub(crate) fn gc_barrier_available(&self) -> Result<bool> {
        let state = self.lock()?;
        state.check_admission()?;
        Ok(!state.gc_active
            && !state.gc_trace_active
            && state.active_snapshots.is_empty()
            && state.pending_commits == 0)
    }

    pub(crate) fn record_gc_trace_slices(&self, slices: u64) -> Result<()> {
        let mut state = self.lock()?;
        state.gc_counters.trace_slices = state.gc_counters.trace_slices.saturating_add(slices);
        Ok(())
    }

    pub(crate) fn record_gc_versions_kept(&self, versions: u64) -> Result<()> {
        let mut state = self.lock()?;
        let counters = &mut state.gc_counters;
        counters.max_versions_kept_for_snapshots =
            counters.max_versions_kept_for_snapshots.max(versions);
        Ok(())
    }

    pub(crate) fn record_collected_history_dropped(&self) -> Result<()> {
        self.lock()?.gc_counters.collected_histories_dropped += 1;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn gc_snapshot_counters(&self) -> Result<MvccGcSnapshotCounters> {
        Ok(self.lock()?.gc_counters)
    }

    fn begin_gc_barrier_locked(
        &self,
        state: &mut MutexGuard<'_, CoordinatorState>,
    ) -> Result<MvccGcBarrierPermit> {
        state.check_admission()?;
        ensure!(
            !state.gc_active && !state.gc_trace_active,
            "persistent GC is already active"
        );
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
    pub(crate) fn published_horizon(&self) -> Arc<AtomicU64> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .horizon
            .clone()
    }

    /// Test-only: the GC metadata, read by the coordinator, GC and
    /// visibility tests (`extern_bridge_history_is_quiescent`).
    #[cfg(test)]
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

    #[track_caller]
    fn lock(&self) -> Result<MutexGuard<'_, CoordinatorState>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new(
            crate::runtime::vm::block_region::wait_timer::site(
                "w_mvcc_coordinator",
                core::panic::Location::caller(),
            ),
        );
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
    /// Reservations do not wait for each other: several commits may hold one
    /// at once (offset chain publications on disjoint objects), each a
    /// distinct timestamp above every published one. Their publications are
    /// ordered instead (`publish`). An uncertain durable seal must retain this
    /// registration for recovery, rather than cancel its reservation by
    /// ordinary abort or drop.
    pub(crate) fn reserve_timestamp(&mut self) -> Result<CommitTimestamp> {
        let state = self
            .state
            .as_ref()
            .context("pending commit registration is no longer active")?;
        let mut state = state
            .lock()
            .map_err(|_| crate::format_err!("MVCC coordinator lock is poisoned"))?;
        state.check_admission()?;
        ensure!(
            matches!(self.commit.state(), CommitState::Pending),
            "commit record is no longer pending"
        );
        if let Some(timestamp) = self.reserved_timestamp {
            return Ok(timestamp);
        }
        let timestamp = issue_timestamp(&mut state)?;
        state.reserved.insert(timestamp);
        drop(state);
        self.reserved_timestamp = Some(timestamp);
        Ok(timestamp)
    }

    /// Makes the pending record visible at its reserved timestamp, or at a
    /// fresh one if no reservation was made.
    ///
    /// Publications happen in timestamp order: this waits until every smaller
    /// outstanding reservation is published or aborted, then sets the record
    /// and the visible timestamp together, so a snapshot sees exactly a
    /// decided prefix. A publication without a reservation takes the next
    /// timestamp; while others are outstanding it reserves it first and waits
    /// like any other. Callers must not hold storage/domain locks needed by
    /// the owner of a smaller reservation (every reservation is taken after
    /// commit admission and certification, so its owner waits for nothing a
    /// later publisher holds).
    pub(crate) fn publish(&mut self) -> Result<CommitTimestamp> {
        let shared = self
            .state
            .clone()
            .context("pending commit registration is no longer active")?;
        let (mut state, timestamp) = lock_for_publication(
            &shared,
            &self.commit,
            &mut self.reserved_timestamp,
            &self.reservation_released,
        )?;
        #[cfg(test)]
        if core::mem::take(&mut state.fail_publish_once) {
            bail!("injected commit publication failure");
        }
        self.commit.commit(timestamp)?;
        debug_assert!(timestamp > state.visible_timestamp);
        state.visible_timestamp = timestamp;
        state.publish_horizon();
        if self.reserved_timestamp.take().is_some() {
            state.reserved.remove(&timestamp);
            // Wake the next publication in timestamp order.
            self.reservation_released.notify_all();
        }
        state.pending_commits -= 1;
        #[cfg(test)]
        {
            state.pending_commits_published += 1;
        }
        drop(state);
        self.state = None;
        Ok(timestamp)
    }

    /// Aborts the pending record and unregisters this pending commit. A
    /// timestamp reservation is released (burned, never reissued) only after
    /// the record is aborted, which lets the next publication proceed.
    pub(crate) fn abort(&mut self) -> Result<()> {
        let state = self
            .state
            .as_ref()
            .context("pending commit registration is no longer active")?;
        let mut state = state
            .lock()
            .map_err(|_| crate::format_err!("MVCC coordinator lock is poisoned"))?;
        self.commit.abort()?;
        if let Some(timestamp) = self.reserved_timestamp.take() {
            state.reserved.remove(&timestamp);
            self.reservation_released.notify_all();
        }
        state.pending_commits -= 1;
        #[cfg(test)]
        {
            state.pending_commits_aborted += 1;
        }
        drop(state);
        self.state = None;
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
        if let Some(timestamp) = self.reserved_timestamp.take() {
            state.reserved.remove(&timestamp);
            self.reservation_released.notify_all();
        }
        state.pending_commits -= 1;
    }
}

/// Lock the coordinator once this registration's timestamp is the next
/// one to publish, and return it. Without a reservation and with none
/// outstanding, that is the next timestamp at once (the object table's
/// only case); otherwise the registration reserves one and waits.
fn lock_for_publication<'a>(
    state: &'a Mutex<CoordinatorState>,
    commit: &CommitRecord,
    reserved_timestamp: &mut Option<CommitTimestamp>,
    reservation_released: &Condvar,
) -> Result<(MutexGuard<'a, CoordinatorState>, CommitTimestamp)> {
    let _timed =
        crate::runtime::vm::block_region::wait_timer::Timed::new("w_mvcc_coordinator_publish");
    let mut state = state
        .lock()
        .map_err(|_| crate::format_err!("MVCC coordinator lock is poisoned"))?;
    state.check_admission()?;
    ensure!(
        matches!(commit.state(), CommitState::Pending),
        "commit record is no longer pending"
    );
    let timestamp = match *reserved_timestamp {
        Some(timestamp) => timestamp,
        None if state.reserved.is_empty() => {
            let timestamp = issue_timestamp(&mut state)?;
            return Ok((state, timestamp));
        }
        None => {
            // Kept on a wait error, like any reservation: a retry publishes
            // the same timestamp, and abort or drop releases it.
            let timestamp = issue_timestamp(&mut state)?;
            state.reserved.insert(timestamp);
            *reserved_timestamp = Some(timestamp);
            timestamp
        }
    };
    while state.reserved.first().is_some_and(|&first| first < timestamp) {
        #[cfg(test)]
        if let Some(waiting) = state.reservation_waiting.take() {
            let _ = waiting.send(());
        }
        state = reservation_released
            .wait(state)
            .map_err(|_| crate::format_err!("MVCC coordinator lock is poisoned"))?;
        state.check_admission()?;
    }
    Ok((state, timestamp))
}

/// Hand out the next timestamp (`issued + 1`); the caller reserves or
/// publishes it. `u64::MAX` is never handed out.
fn issue_timestamp(state: &mut CoordinatorState) -> Result<CommitTimestamp> {
    let timestamp = state
        .issued
        .max(state.visible_timestamp)
        .checked_add(1)
        .filter(|timestamp| *timestamp != u64::MAX)
        .ok_or_else(|| crate::format_err!("MVCC commit timestamp overflow"))?;
    state.issued = timestamp;
    Ok(timestamp)
}

/// A persistent-GC call's trace admission (`begin_gc_admission`). Dropping
/// it lets commits register again.
#[derive(Debug)]
pub(crate) struct MvccGcTracePermit {
    state: Option<Arc<Mutex<CoordinatorState>>>,
}

impl Drop for MvccGcTracePermit {
    fn drop(&mut self) {
        let Some(state) = self.state.take() else {
            return;
        };
        let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
        state.gc_trace_active = false;
    }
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

    /// The outstanding reservations, smallest first.
    fn reserved(coordinator: &MvccCoordinator) -> Vec<CommitTimestamp> {
        coordinator
            .state
            .lock()
            .unwrap()
            .reserved
            .iter()
            .copied()
            .collect()
    }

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

    /// Step 7: with a snapshot open a GC call takes a trace admission, which
    /// lets snapshots begin, keeps new commits out for the call, and answers
    /// each step's need; the full barrier is still taken when quiescent.
    #[test]
    fn gc_trace_admission_admits_snapshots_and_answers_needs() {
        let coordinator = MvccCoordinator::default();
        coordinator
            .register_pending_commit(Arc::new(CommitRecord::pending()))
            .unwrap()
            .publish()
            .unwrap();
        let old = coordinator.begin_snapshot().unwrap();
        coordinator
            .register_pending_commit(Arc::new(CommitRecord::pending()))
            .unwrap()
            .publish()
            .unwrap();
        assert_eq!(old.timestamp(), 1);
        let e = coordinator.gc_cut().unwrap();
        assert_eq!(e, 2);

        // Exclusive calls still need the full barrier.
        assert_eq!(
            coordinator.begin_gc_admission(false).unwrap_err().to_string(),
            "MVCC snapshots are active"
        );
        let admission = coordinator.begin_gc_admission(true).unwrap();
        assert!(matches!(admission, MvccGcAdmission::Trace(_)));
        assert_eq!(
            coordinator.begin_gc_admission(true).unwrap_err().to_string(),
            "persistent GC is already active"
        );
        // Snapshots begin during the call; new commits wait for it.
        let newer = coordinator.begin_snapshot().unwrap();
        assert_eq!(newer.timestamp(), 2);
        assert_eq!(
            coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap_err()
                .to_string(),
            "persistent GC is active"
        );
        assert!(coordinator.gc_need_met(GcVisibilityNeed::Nothing).unwrap());
        assert!(coordinator.gc_need_met(GcVisibilityNeed::NoPendingCommit).unwrap());
        assert!(!coordinator.gc_need_met(GcVisibilityNeed::NoSnapshotBefore(e)).unwrap());
        assert!(!coordinator.gc_need_met(GcVisibilityNeed::Quiescent).unwrap());
        old.finish().unwrap();
        assert!(coordinator.gc_need_met(GcVisibilityNeed::NoSnapshotBefore(e)).unwrap());
        drop(admission);

        let counters = coordinator.gc_snapshot_counters().unwrap();
        assert_eq!(counters.trace_admissions, 1);
        assert_eq!(counters.trace_admissions_with_snapshots, 1);
        assert_eq!(counters.max_snapshot_age, 1);
        assert_eq!(counters.steps_deferred, 2);

        // A commit registered before a call may still publish during it.
        let mut pending = coordinator
            .register_pending_commit(Arc::new(CommitRecord::pending()))
            .unwrap();
        let admission = coordinator.begin_gc_admission(true).unwrap();
        assert!(!coordinator.gc_need_met(GcVisibilityNeed::NoPendingCommit).unwrap());
        assert_eq!(pending.publish().unwrap(), 3);
        assert!(coordinator.gc_need_met(GcVisibilityNeed::NoPendingCommit).unwrap());
        drop(admission);
        newer.finish().unwrap();
        let full = coordinator.begin_gc_admission(true).unwrap();
        assert!(matches!(full, MvccGcAdmission::Full(_)));
        assert_eq!(
            coordinator.begin_snapshot().unwrap_err().to_string(),
            "persistent GC is active"
        );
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
        assert_eq!(reserved(&coordinator), [1]);
        drop(prepared);
        assert!(reserved(&coordinator).is_empty());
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

        /// Quarantine wakes a publication waiting for a smaller reservation
        /// with an error and keeps the uncertain owner's reservation. A
        /// second reservation does not wait (several may be outstanding);
        /// only its publication does.
        #[test]
        fn quarantine_wakes_waiting_publications_with_owner_retained() {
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
                if reserves {
                    assert_eq!(second.reserve_timestamp().unwrap(), 2);
                    assert_eq!(reserved(&coordinator), [1, 2]);
                }
                let (waiting_tx, waiting_rx) = mpsc::channel();
                coordinator.state.lock().unwrap().reservation_waiting = Some(waiting_tx);
                let (done_tx, done_rx) = mpsc::channel();
                let worker = std::thread::spawn(move || {
                    let error = second.publish().unwrap_err();
                    // The cancelled waiter's reservation is not uncertain: it
                    // never sealed, so ordinary abort cleanup releases it.
                    second.abort().unwrap();
                    done_tx.send(error.to_string()).unwrap();
                });
                waiting_rx
                    .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
                    .unwrap();
                // The signal was sent under the coordinator mutex immediately
                // before wait. Quarantine taking that mutex proves the second
                // registration has actually entered the condition-variable wait.
                coordinator.quarantine_publication_waiters().unwrap();
                coordinator.quarantine_publication_waiters().unwrap();
                let error = done_rx
                    .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
                    .unwrap();
                worker.join().unwrap();
                assert!(error.contains("recovery required"), "{error}");
                assert_eq!(first_record.state(), CommitState::Pending);
                assert_eq!(second_record.state(), CommitState::Aborted);
                assert_eq!(coordinator.visible_timestamp().unwrap(), 0);
                {
                    let state = coordinator.state.lock().unwrap();
                    assert_eq!(state.reserved.iter().copied().collect::<Vec<_>>(), [1]);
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
            assert_eq!(reserved(&coordinator), [1]);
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
            assert!(reserved(&coordinator).is_empty());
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
        /// The second commit always publishes at 2: a reservation is never
        /// handed out twice, and an unreserved publication reserves the next
        /// timestamp while another is outstanding.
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
            if second_reserves {
                // No wait: both reservations are outstanding at once, and the
                // second writer has a timestamp for its seal, but its runtime
                // outcome and the watermark stay unpublished.
                assert_eq!(second.reserve_timestamp().unwrap(), 2);
                assert_eq!(reserved(&coordinator), [1, 2]);
                assert_eq!(second_record.state(), CommitState::Pending);
                assert_eq!(coordinator.visible_timestamp().unwrap(), 0);
            }

            let (waiting_tx, waiting_rx) = mpsc::channel();
            coordinator.state.lock().unwrap().reservation_waiting = Some(waiting_tx);
            let (done_tx, done_rx) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                done_tx.send(second.publish().unwrap()).unwrap();
            });

            waiting_rx
                .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
                .unwrap();
            let old_snapshot = coordinator.begin_snapshot().unwrap();
            assert_eq!(old_snapshot.timestamp(), 0);
            assert_eq!(coordinator.visible_timestamp().unwrap(), 0);
            assert_eq!(first_record.state(), CommitState::Pending);
            assert_eq!(second_record.state(), CommitState::Pending);
            assert_eq!(reserved(&coordinator), [1, 2]);
            assert_eq!(coordinator.state.lock().unwrap().pending_commits, 2);
            assert!(matches!(done_rx.try_recv(), Err(TryRecvError::Empty)));

            match release {
                Release::Publish => {
                    assert_eq!(first.publish().unwrap(), 1);
                    assert_eq!(first_record.state(), CommitState::Committed(1));
                }
                Release::Abort => {
                    first.abort().unwrap();
                    assert_eq!(first_record.state(), CommitState::Aborted);
                    assert!(first.abort().is_err());
                    assert!(first.publish().is_err());
                    assert!(first.reserve_timestamp().is_err());
                }
                Release::Drop => {}
            }
            drop(first);
            if matches!(release, Release::Drop) {
                assert_eq!(first_record.state(), CommitState::Aborted);
            }

            let timestamp = done_rx
                .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
                .unwrap();
            worker.join().unwrap();
            assert_eq!(timestamp, 2);
            assert_eq!(second_record.state(), CommitState::Committed(timestamp));
            assert_eq!(coordinator.visible_timestamp().unwrap(), timestamp);
            assert_eq!(old_snapshot.timestamp(), 0);
            old_snapshot.finish().unwrap();
            assert!(reserved(&coordinator).is_empty());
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
        fn competing_reservations_coexist_and_publish_in_order() {
            for release in [Release::Publish, Release::Abort, Release::Drop] {
                competing_commit_waits(release, true);
            }
        }

        /// `UniqueStamps`: reservations taken back to back, none decided,
        /// are distinct and above every published timestamp, and publishing
        /// them in order moves the watermark one decided value at a time.
        #[test]
        fn several_reservations_are_outstanding_and_distinct() {
            let coordinator = MvccCoordinator::default();
            let records = (0..3)
                .map(|_| Arc::new(CommitRecord::pending()))
                .collect::<Vec<_>>();
            let mut pending = records
                .iter()
                .map(|record| coordinator.register_pending_commit(record.clone()).unwrap())
                .collect::<Vec<_>>();
            let stamps = pending
                .iter_mut()
                .map(|pending| pending.reserve_timestamp().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(stamps, [1, 2, 3]);
            assert_eq!(reserved(&coordinator), [1, 2, 3]);
            assert_eq!(coordinator.visible_timestamp().unwrap(), 0);
            for (index, pending) in pending.iter_mut().enumerate() {
                let expected = u64::try_from(index).unwrap() + 1;
                assert_eq!(pending.publish().unwrap(), expected);
                assert_eq!(coordinator.visible_timestamp().unwrap(), expected);
            }
            assert!(reserved(&coordinator).is_empty());
        }

        /// `SnapshotStable`: a publication waits while ANY smaller
        /// reservation is outstanding, not only the smallest; deciding one
        /// of several keeps it waiting, and the watermark never passes an
        /// undecided timestamp.
        #[test]
        fn publication_waits_for_every_smaller_reservation() {
            let coordinator = MvccCoordinator::default();
            let mut first = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            let mut second = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            let third_record = Arc::new(CommitRecord::pending());
            let mut third = coordinator
                .register_pending_commit(third_record.clone())
                .unwrap();
            assert_eq!(first.reserve_timestamp().unwrap(), 1);
            assert_eq!(second.reserve_timestamp().unwrap(), 2);
            assert_eq!(third.reserve_timestamp().unwrap(), 3);
            let (waiting_tx, waiting_rx) = mpsc::channel();
            coordinator.state.lock().unwrap().reservation_waiting = Some(waiting_tx);
            let (done_tx, done_rx) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                done_tx.send(third.publish().unwrap()).unwrap();
            });
            waiting_rx
                .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
                .unwrap();
            first.abort().unwrap();
            // 2 is still outstanding: 3 cannot be published.
            let snapshot = coordinator.begin_snapshot().unwrap();
            assert_eq!(snapshot.timestamp(), 0);
            assert_eq!(third_record.state(), CommitState::Pending);
            assert_eq!(reserved(&coordinator), [2, 3]);
            assert!(matches!(done_rx.try_recv(), Err(TryRecvError::Empty)));
            assert_eq!(second.publish().unwrap(), 2);
            assert_eq!(
                done_rx
                    .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
                    .unwrap(),
                3
            );
            worker.join().unwrap();
            assert_eq!(coordinator.visible_timestamp().unwrap(), 3);
            assert_eq!(snapshot.timestamp(), 0);
            snapshot.finish().unwrap();
        }

        /// An aborted reservation is burned: the next publication takes a
        /// fresh timestamp, never the aborted one.
        #[test]
        fn an_aborted_reservation_is_never_reissued() {
            let coordinator = MvccCoordinator::default();
            let mut aborted = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            assert_eq!(aborted.reserve_timestamp().unwrap(), 1);
            aborted.abort().unwrap();
            let mut unreserved = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            assert_eq!(unreserved.publish().unwrap(), 2);
            let mut reserving = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            assert_eq!(reserving.reserve_timestamp().unwrap(), 3);
            drop(reserving);
            let mut last = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            assert_eq!(last.publish().unwrap(), 4);
        }

        /// Stress of `SnapshotStable` and `UniqueStamps`: workers reserve,
        /// then publish or abort in any order (some publish unreserved, as
        /// in-place commits do), while a reader checks that every timestamp
        /// at or below each new snapshot is decided.
        #[test]
        fn snapshots_see_only_decided_prefixes_under_concurrent_publication() {
            use std::sync::atomic::AtomicBool;
            const WORKERS: u64 = 8;
            const ROUNDS: u64 = 300;
            let coordinator = Arc::new(MvccCoordinator::default());
            let issued = Arc::new(Mutex::new(BTreeMap::<u64, Arc<CommitRecord>>::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let reader = {
                let (coordinator, issued, stop) = (coordinator.clone(), issued.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut snapshots = 0u64;
                    while !stop.load(Ordering::Acquire) {
                        let snapshot = coordinator.begin_snapshot().unwrap();
                        let at = snapshot.timestamp();
                        for (&timestamp, record) in issued.lock().unwrap().range(..=at) {
                            match record.state() {
                                CommitState::Committed(stamp) => assert_eq!(stamp, timestamp),
                                CommitState::Aborted => {}
                                CommitState::Pending => {
                                    panic!("snapshot {at} passes undecided timestamp {timestamp}")
                                }
                            }
                        }
                        snapshot.finish().unwrap();
                        snapshots += 1;
                    }
                    snapshots
                })
            };
            let workers = (0..WORKERS)
                .map(|worker| {
                    let (coordinator, issued) = (coordinator.clone(), issued.clone());
                    std::thread::spawn(move || {
                        for round in 0..ROUNDS {
                            let record = Arc::new(CommitRecord::pending());
                            let mut pending =
                                coordinator.register_pending_commit(record.clone()).unwrap();
                            let unreserved = (worker + round) % 5 == 0;
                            if unreserved {
                                let timestamp = pending.publish().unwrap();
                                assert!(issued.lock().unwrap().insert(timestamp, record).is_none());
                                continue;
                            }
                            let timestamp = pending.reserve_timestamp().unwrap();
                            assert!(
                                issued.lock().unwrap().insert(timestamp, record.clone()).is_none(),
                                "timestamp {timestamp} handed out twice"
                            );
                            if round % 3 == 0 {
                                std::thread::yield_now();
                            }
                            if (worker * 7 + round) % 4 == 0 {
                                pending.abort().unwrap();
                            } else {
                                assert_eq!(pending.publish().unwrap(), timestamp);
                            }
                        }
                    })
                })
                .collect::<Vec<_>>();
            for worker in workers {
                worker.join().unwrap();
            }
            stop.store(true, Ordering::Release);
            assert!(reader.join().unwrap() > 0);
            let issued = issued.lock().unwrap();
            assert_eq!(issued.len(), usize::try_from(WORKERS * ROUNDS).unwrap());
            let last_committed = issued
                .iter()
                .filter(|(_, record)| matches!(record.state(), CommitState::Committed(_)))
                .map(|(&timestamp, _)| timestamp)
                .max()
                .unwrap();
            assert_eq!(coordinator.visible_timestamp().unwrap(), last_committed);
            assert!(reserved(&coordinator).is_empty());
            assert!(coordinator.metadata().unwrap().quiescent);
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
            assert_eq!(reserved(&coordinator), [1]);
            let third = coordinator
                .register_pending_commit(Arc::new(CommitRecord::pending()))
                .unwrap();
            drop(third);
            assert_eq!(reserved(&coordinator), [1]);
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
            assert!(reserved(&coordinator).is_empty());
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
