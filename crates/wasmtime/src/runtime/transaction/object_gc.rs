#[cfg(test)]
use super::TransactionState;
use super::visibility::CommitTimestamp;
use super::{ObjectId, ObjectTable, current_thread_transaction};
use crate::prelude::*;
use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use core::fmt::Debug;

/// Result of a quiescent collection of native transactional object storage.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TransactionGcReport {
    /// Whether collection was deferred because execution or transaction state is live.
    pub deferred: bool,
    /// Objects remaining in this Store's object table.
    pub live_objects: usize,
    /// Unreachable nonpersistent objects removed from this Store.
    pub reclaimed_objects: usize,
    /// Current backing records retained after collection.
    pub retained_records: usize,
    /// Obsolete or unreachable backing records released during collection.
    pub reclaimed_records: usize,
    /// Serialized bytes occupied by retained volatile records.
    pub volatile_record_bytes: u64,
    /// Volatile arena capacity, including reusable free space.
    pub volatile_capacity_bytes: usize,
    /// Compact identity tombstone intervals retained to prevent stale handle reuse.
    pub retired_handle_ranges: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GcMvccMode {
    CurrentStateOnly,
    MvccCompliant,
}

/// The MVCC metadata an MVCC-aware [`TransactionPersistentGc`] policy
/// receives: a plain copy of the MVCC coordinator's GC-relevant state, taken
/// under the coordinator mutex by `gc_metadata` (`mvcc/coordinator.rs`).
///
/// It deliberately carries no object payloads, version chains or roots: only
/// the coordinator's timestamps and whether it is quiescent. Compiled in
/// every build, so the policy signatures name one concrete type; only the
/// MVCC coordinator (`transaction-mvcc`) creates one.
///
/// **Selected by:** no feature or setting of its own. Taken by
/// `MvccCoordinator::with_gc_barrier` (before the rebase),
/// `complete_gc_rebase` (after it, which raises the baseline to the visible
/// timestamp: the copy a policy receives) and `metadata` (tests).
///
/// **Passed:** as `Option<&MvccGcMetadata>` to every
/// [`TransactionPersistentGc`] method by
/// `TransactionState::with_persistent_gc_admission`. The MVCC admission
/// (`state/gc_admission_mvcc.rs`) passes `Some` only when the policy's
/// `mvcc_mode` is `GcMvccMode::MvccCompliant` and the call took the full
/// barrier and rebased (not a retained trace or preparation step, and no GC
/// E pin held at admission); the single-version admission always passes
/// `None`. The production policy, `CurrentStatePersistentGc`, is
/// `CurrentStateOnly` and refuses one, so today only test policies
/// (`transaction/tests/mvcc.rs`) receive it. The values stay valid for the
/// whole call, since the barrier permit is held until the policy returns.
///
/// **State:** a `Copy` value, never updated after it is taken.
/// `complete_gc_rebase` compares the copy taken by `with_gc_barrier` with a
/// fresh one (`Eq`) and refuses a rebase plan whose coordinator state
/// changed. Under the full barrier (`lock_gc_barrier`) no snapshot is open
/// and no commit is pending, so there `oldest_active_snapshot` is `None` and
/// `quiescent` reduces to `check_admission`.
///
/// **Hot path:** no; taken a few times per MVCC GC admission.
///
/// Manual: M01 1.7 (GC admission per visibility), M03 3.4.2.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MvccGcMetadata {
    /// Begin timestamp of the oldest open snapshot (the first key of the
    /// coordinator's `active_snapshots`), or `None` when none is open. Read
    /// only by test policies today; a collector would use it to keep
    /// versions an open snapshot still reads.
    pub(crate) oldest_active_snapshot: Option<CommitTimestamp>,
    /// The coordinator's `visible_timestamp`: the commit timestamp of the
    /// latest commit made visible to new snapshots. Read only by test
    /// policies today.
    pub(crate) visible_timestamp: CommitTimestamp,
    /// The coordinator's `baseline_timestamp`: the timestamp of values
    /// without a version chain. Equals `visible_timestamp` in the copy that
    /// `complete_gc_rebase` returns, so no version chain older than the
    /// current state remains. Read only by test policies today.
    pub(crate) baseline_timestamp: CommitTimestamp,
    /// No snapshot open, `pending_commits == 0`, and the coordinator admits
    /// work (`check_admission`: in offset builds, no publication recovery is
    /// required). The default
    /// [`TransactionPersistentGc::collect_volatile_objects`] refuses metadata
    /// that is not quiescent; tests also assert it.
    pub(crate) quiescent: bool,
}

/// The policy behind the exclusive (uncoordinated) object-table collections
/// of a transaction state: volatile collection, the in-memory persistent
/// mark-sweep and its incremental steps, and explicit object compaction.
///
/// Distinct from the persistent collector component (`PersistentCollector`,
/// the durable paged cycle of `transaction_persistent_gc`). The state and the
/// region runtime hold one as `Arc<dyn TransactionPersistentGc>`; every build
/// uses `CurrentStatePersistentGc`, and tests swap in recording policies
/// (`set_persistent_gc_policy_for_test`). Each method is called by the
/// `TransactionState` method of the same name inside
/// `with_persistent_gc_admission(.., GcAdmissionMode::Exclusive, ..)`: no
/// transaction is active or suspended, the shared GC admission is held, and
/// under MVCC the full barrier is held and history has been rebased (unless
/// a GC E pin is held, when no metadata is passed).
///
/// The policy is selected per state (the region runtime's copy when the
/// state shares one, else the state's own); there is no `Selected*` alias.
/// Production reaches only `collect_volatile_objects`, from
/// `Store::transaction_gc`. The four persistent-mark and compaction methods
/// are `#[cfg(test)]` members, with their `TransactionState` callers: they
/// serve the `*_for_test` wrappers and the test-only benchmark
/// (`benchmark/storage.rs`, the maintenance step). The
/// durable paged cycle (`Store::transaction_persistent_gc` and the automatic
/// schedule) takes the same admission but its operation ignores the policy
/// and the metadata; the admission still selects the policy (an `Arc` clone
/// without a shared runtime) and, under MVCC, calls `mvcc_mode` once. So
/// this trait's per-call cost (a virtual call per method) is paid by
/// `Store::transaction_gc` only. A test seam, manual M00 0.1.2.
///
/// # Implementing
///
/// Return the policy's `GcMvccMode` from `mvcc_mode`. A `CurrentStateOnly`
/// policy always receives `mvcc == None`, and its `#[cfg(test)]` persistent
/// methods must refuse metadata (the provided `collect_volatile_objects`
/// accepts quiescent metadata); an
/// `MvccCompliant` one receives the rebased `MvccGcMetadata` under a full
/// MVCC admission. Delegate the work to the state's `*_uncoordinated`
/// methods (or do equivalent work): the admission is already taken, so a
/// method must not take it again, and it must leave the state's
/// `persistent_gc_state` consistent for the next incremental step.
pub(super) trait TransactionPersistentGc: Debug + Send + Sync + 'static {
    /// Whether the policy accepts `MvccGcMetadata`. Read at admission
    /// (`state/gc_admission_mvcc.rs`): only an `MvccCompliant` policy is
    /// handed the rebased metadata; a `CurrentStateOnly` policy gets `None` and
    /// sees current state only. Must be constant for the policy's lifetime.
    /// `CurrentStatePersistentGc` returns `CurrentStateOnly`; the recording
    /// test policy returns the mode it was built with.
    fn mvcc_mode(&self) -> GcMvccMode;

    /// Collect unreachable volatile (non-persistent) objects of `objects`
    /// from `roots` (the persistent roots and the host's live handles). The
    /// default refuses non-quiescent MVCC metadata and runs
    /// `ObjectTable::collect_volatile_objects`.
    ///
    /// Called by `TransactionState::collect_volatile_objects`, from
    /// `Store::transaction_gc` once the Store has no frames, suspended
    /// continuations or borrowed root callbacks (otherwise the Store reports
    /// `deferred` without calling). The table adds its persistent objects
    /// and live bridge targets to `roots`. Returns the table's report; an
    /// `Err` fails the call (the sweep is not transactional: slots cleared
    /// before the error stay cleared). No impl overrides the default.
    fn collect_volatile_objects(
        &self,
        mvcc: Option<&MvccGcMetadata>,
        objects: &mut ObjectTable,
        roots: BTreeSet<ObjectId>,
    ) -> Result<TransactionGcReport> {
        if let Some(metadata) = mvcc {
            ensure!(
                metadata.quiescent,
                "transactional collector requires quiescent MVCC state"
            );
        }
        objects.collect_volatile_objects(roots)
    }

    /// One complete in-memory mark from the persistent roots and a sweep of
    /// the unreachable volatile objects it finds; drops any incremental mark
    /// state. Reports what was reachable, unreachable and dangling.
    ///
    /// Called by `TransactionState::persistent_mark_sweep_collect`, which
    /// first requires that no transaction is active or suspended
    /// (test-only). `CurrentStatePersistentGc` refuses metadata and
    /// runs `persistent_mark_sweep_collect_uncoordinated`.
    #[cfg(test)]
    fn persistent_mark_sweep_collect(
        &self,
        mvcc: Option<&MvccGcMetadata>,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
    ) -> Result<PersistentMarkSweepReport>;

    /// One bounded step of an incremental mark: start a mark from the
    /// persistent roots if none is in progress (or the shared GC epoch moved
    /// on), then mark up to `budget` objects. The caller discards the mark
    /// state if the step fails.
    ///
    /// Called by `TransactionState::persistent_gc_maintenance_step` (same
    /// precondition as the mark-sweep), from tests and the test-only
    /// benchmark. The mark state lives in the state's
    /// `persistent_gc_state`, so steps of one mark may span calls; the
    /// report counts the objects scanned and enqueued by this step.
    /// `CurrentStatePersistentGc` runs
    /// `persistent_gc_maintenance_step_uncoordinated`.
    #[cfg(test)]
    fn persistent_gc_maintenance_step(
        &self,
        mvcc: Option<&MvccGcMetadata>,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
        budget: PersistentGcBudget,
    ) -> Result<PersistentGcStepReport>;

    /// Finish the incremental mark that `persistent_gc_maintenance_step`
    /// started and sweep. `Ok(None)` when no mark is in progress and none
    /// needs rebuilding.
    ///
    /// Called by `TransactionState::finish_persistent_gc_cycle_and_sweep`
    /// (same precondition; test-only). A mark made stale by a
    /// newer shared GC epoch is rebuilt from the roots first; the impl then
    /// marks to completion, refuses to sweep a mark with dangling references
    /// or invalid roots (`ensure_sweepable`), and consumes the mark state.
    #[cfg(test)]
    fn finish_persistent_gc_cycle_and_sweep(
        &self,
        mvcc: Option<&MvccGcMetadata>,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
    ) -> Result<Option<PersistentMarkSweepReport>>;

    /// Copy the live persistent objects out of partly dead chunks and retire
    /// the chunks, from the reachability `recovery_report` records. Reached
    /// only where the addressing copies survivors (`GC_COPIES_SURVIVORS`, the
    /// object table); `permit` is the region's GC permit when the state has a
    /// shared region runtime.
    ///
    /// Called by `TransactionState::compact_persistent_object_chunks`,
    /// which refuses a format without `GC_COPIES_SURVIVORS` (offsets) and an
    /// active or suspended transaction before taking
    /// admission (test-only). The report lists the
    /// copied objects and the retired and skipped chunks.
    #[cfg(test)]
    fn compact_persistent_object_chunks(
        &self,
        mvcc: Option<&MvccGcMetadata>,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
        recovery_report: &PersistentRecoveryGcReport,
        permit: Option<&super::region_runtime::PersistentGcRegionPermit>,
    ) -> Result<PersistentObjectCompactionReport>;
}

/// The production `TransactionPersistentGc` policy: runs every exclusive
/// object-table collection over the current object state only and refuses
/// `MvccGcMetadata`.
///
/// **Selected by:** every build, with no feature or setting: installed as
/// `Arc<dyn TransactionPersistentGc>` by `TransactionState::default`
/// (`state.rs`) and by the region runtime's `Default` (`region_runtime.rs`).
/// Tests replace it through `set_persistent_gc_policy_for_test`.
///
/// **Compared with siblings:** the only production implementation. The
/// test-only `RecordingPersistentGc` (`transaction/tests.rs`) records calls
/// and can declare `GcMvccMode::MvccCompliant` to receive the rebased
/// `MvccGcMetadata`; this policy returns `CurrentStateOnly`, so the MVCC
/// admission never hands it metadata, and each persistent method fails if
/// some arrives anyway
/// (`ensure_current_state_view`), then delegates to the state's
/// `*_uncoordinated` method of the same name. `collect_volatile_objects` is
/// the trait default (`ObjectTable::collect_volatile_objects`).
///
/// **State:** stateless marker. Incremental mark state lives in the
/// transaction state's `persistent_gc_state`.
///
/// **Hot path:** no. Production reaches only `collect_volatile_objects` (the
/// trait default, from `Store::transaction_gc`), a quiescent sweep; the four
/// persistent-mark and compaction methods are `#[cfg(test)]`.
///
/// Manual: M00 0.1.2 (Dispatch).
#[derive(Debug, Default)]
pub(super) struct CurrentStatePersistentGc;

#[cfg(test)]
impl CurrentStatePersistentGc {
    fn ensure_current_state_view(mvcc: Option<&MvccGcMetadata>) -> Result<()> {
        ensure!(
            mvcc.is_none(),
            "current-state persistent GC cannot receive an MVCC metadata view"
        );
        Ok(())
    }
}

impl TransactionPersistentGc for CurrentStatePersistentGc {
    /// Always `CurrentStateOnly`: the admission passes `None` for the metadata.
    fn mvcc_mode(&self) -> GcMvccMode {
        GcMvccMode::CurrentStateOnly
    }

    #[cfg(test)]
    fn persistent_mark_sweep_collect(
        &self,
        mvcc: Option<&MvccGcMetadata>,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
    ) -> Result<PersistentMarkSweepReport> {
        Self::ensure_current_state_view(mvcc)?;
        state.persistent_mark_sweep_collect_uncoordinated(objects)
    }

    #[cfg(test)]
    fn persistent_gc_maintenance_step(
        &self,
        mvcc: Option<&MvccGcMetadata>,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
        budget: PersistentGcBudget,
    ) -> Result<PersistentGcStepReport> {
        Self::ensure_current_state_view(mvcc)?;
        state.persistent_gc_maintenance_step_uncoordinated(objects, budget)
    }

    #[cfg(test)]
    fn finish_persistent_gc_cycle_and_sweep(
        &self,
        mvcc: Option<&MvccGcMetadata>,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
    ) -> Result<Option<PersistentMarkSweepReport>> {
        Self::ensure_current_state_view(mvcc)?;
        state.finish_persistent_gc_cycle_and_sweep_uncoordinated(objects)
    }

    #[cfg(test)]
    fn compact_persistent_object_chunks(
        &self,
        mvcc: Option<&MvccGcMetadata>,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
        recovery_report: &PersistentRecoveryGcReport,
        permit: Option<&super::region_runtime::PersistentGcRegionPermit>,
    ) -> Result<PersistentObjectCompactionReport> {
        Self::ensure_current_state_view(mvcc)?;
        state.compact_persistent_object_chunks_uncoordinated(objects, recovery_report, permit)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PersistentRootErrorKind {
    Missing,
    NotPersistent,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PersistentRootError {
    pub(crate) root: ObjectId,
    pub(crate) kind: PersistentRootErrorKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DanglingObjectRefKind {
    Missing,
    NotPersistent,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DanglingObjectRef {
    pub(crate) from: ObjectId,
    pub(crate) to: ObjectId,
    pub(crate) kind: DanglingObjectRefKind,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg(test)]
pub(crate) struct PersistentObjectMarkReport {
    pub(crate) reachable: BTreeSet<ObjectId>,
    pub(crate) unreachable_persistent: BTreeSet<ObjectId>,
    pub(crate) dangling_refs: Vec<DanglingObjectRef>,
    pub(crate) invalid_roots: Vec<PersistentRootError>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg(test)]
pub(crate) struct PersistentVolatileSweepReport {
    pub(crate) removed_objects: Vec<ObjectId>,
    pub(crate) retained_objects: Vec<ObjectId>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg(test)]
pub(crate) struct PersistentMarkSweepReport {
    pub(crate) mark: PersistentObjectMarkReport,
    pub(crate) sweep: PersistentVolatileSweepReport,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PersistentObjectCompactionReport {
    pub(crate) copied_objects: Vec<ObjectId>,
    /// Complete encoded bytes of the copies (outer data header and object
    /// record), as the other copy paths count them (`gc_object_immutable_len`).
    pub(crate) copied_bytes: u64,
    pub(crate) retired_chunks: Vec<u32>,
    pub(crate) skipped_chunks: Vec<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct PersistentRecoveredRecordLocation {
    pub(crate) object_id: ObjectId,
    pub(crate) version: u32,
    pub(crate) data_block: u32,
    pub(crate) data_offset: u32,
    pub(crate) record_len: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg(test)]
pub(crate) struct PersistentRecoveryGcReport {
    pub(crate) mark: PersistentObjectMarkReport,
    pub(crate) installed_winners: Vec<u64>,
    pub(crate) skipped_unreachable_winners: Vec<u64>,
    pub(crate) reachable_record_locations: Vec<PersistentRecoveredRecordLocation>,
    pub(crate) unreachable_record_locations: Vec<PersistentRecoveredRecordLocation>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PersistentGcBudget {
    objects: usize,
}

impl PersistentGcBudget {
    pub(crate) fn objects(objects: usize) -> Self {
        Self { objects }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PersistentGcStepReport {
    pub(crate) scanned_objects: usize,
    pub(crate) enqueued_objects: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct PersistentObjectEdge {
    pub(crate) from: ObjectId,
    pub(crate) to: ObjectId,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PersistentGcCommitDelta {
    pub(crate) new_roots: BTreeSet<ObjectId>,
    pub(crate) edges: BTreeSet<PersistentObjectEdge>,
    pub(crate) invalidates_reachable_cache: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PersistentGcState {
    shared_epoch: Option<u64>,
    /// `Some` while the mark waits to restart from the roots: a commit
    /// invalidated it, and it is seeded when a GC step next uses it
    /// (`TransactionState::seed_restarted_persistent_gc_mark`), not by the
    /// commit. The flag is whether to seed even if no root is left (a commit
    /// that brought roots or edges would have started a mark from none).
    /// Holds no reachability while pending.
    restart: Option<bool>,
    reachable: BTreeSet<ObjectId>,
    grey: Vec<ObjectId>,
    dangling_refs: Vec<DanglingObjectRef>,
    invalid_roots: Vec<PersistentRootError>,
}

#[cfg(test)]
impl PersistentObjectMarkReport {
    pub(crate) fn has_integrity_diagnostics(&self) -> bool {
        !self.invalid_roots.is_empty() || !self.dangling_refs.is_empty()
    }

    pub(crate) fn ensure_sweepable(&self) -> Result<()> {
        ensure!(
            !self.has_integrity_diagnostics(),
            "persistent object sweep requires a valid mark graph: {} invalid roots, {} dangling refs",
            self.invalid_roots.len(),
            self.dangling_refs.len()
        );
        Ok(())
    }
}

impl PersistentGcState {
    #[cfg(test)]
    pub(crate) fn new<I>(objects: &mut ObjectTable, roots: I) -> Result<Self>
    where
        I: IntoIterator<Item = ObjectId>,
    {
        ensure_marker_inactive()?;
        let mut state = Self {
            shared_epoch: None,
            restart: None,
            reachable: BTreeSet::new(),
            grey: Vec::new(),
            dangling_refs: Vec::new(),
            invalid_roots: Vec::new(),
        };
        for root in roots {
            state.seed_root(objects, root)?;
        }
        Ok(state)
    }

    /// A mark that restarts from the roots when it is next used. A commit
    /// that invalidates the mark leaves this instead of rebuilding it: the
    /// rebuild reads every root through the region's shared object
    /// directory, so doing it per commit cost O(roots) shared-lock
    /// acquisitions on every commit, and the next invalidating commit (every
    /// commit that publishes or overwrites an object) dropped it again.
    pub(crate) fn restart_pending(seed_without_roots: bool) -> Self {
        Self {
            shared_epoch: None,
            restart: Some(seed_without_roots),
            reachable: BTreeSet::new(),
            grey: Vec::new(),
            dangling_refs: Vec::new(),
            invalid_roots: Vec::new(),
        }
    }

    /// `Some(seed_without_roots)` while the restart is pending.
    pub(crate) fn pending_restart(&self) -> Option<bool> {
        self.restart
    }

    /// Fold another invalidating commit into a pending restart.
    pub(crate) fn request_restart(&mut self, seed_without_roots: bool) {
        debug_assert!(self.restart.is_some(), "only a pending mark merges restarts");
        if let Some(pending) = self.restart.as_mut() {
            *pending |= seed_without_roots;
        }
    }

    pub(crate) fn observe_commit_delta(
        &mut self,
        objects: &mut ObjectTable,
        delta: &PersistentGcCommitDelta,
        budget: PersistentGcBudget,
    ) -> Result<PersistentGcStepReport> {
        ensure_marker_inactive()?;
        ensure!(
            self.restart.is_none(),
            "a persistent mark restart must be seeded from the roots before it observes a commit"
        );
        for &root in &delta.new_roots {
            self.seed_root(objects, root)?;
        }
        for edge in &delta.edges {
            if self.reachable.contains(&edge.from) {
                self.enqueue_reachable(edge.to);
            }
        }
        self.mark_step(objects, budget)
    }

    pub(crate) fn mark_step(
        &mut self,
        objects: &mut ObjectTable,
        budget: PersistentGcBudget,
    ) -> Result<PersistentGcStepReport> {
        ensure_marker_inactive()?;
        ensure!(
            self.restart.is_none(),
            "a persistent mark restart must be seeded from the roots before it steps"
        );
        ensure!(
            budget.objects != 0 || self.grey.is_empty(),
            "persistent object marker budget must scan at least one object"
        );
        let mut report = PersistentGcStepReport::default();
        for _ in 0..budget.objects {
            let Some(object) = self.grey.pop() else {
                break;
            };
            report.scanned_objects += 1;
            objects.refresh_persistent_object_from_shared_directory(object)?;
            for child in objects
                .trace_object_ids(object)
                .with_context(|| format!("failed to trace persistent object {object:?}"))?
            {
                objects.refresh_persistent_object_from_shared_directory(child)?;
                match objects.live_slot(child) {
                    Ok(slot) if slot.persistent => {
                        if self.enqueue_reachable(child) {
                            report.enqueued_objects += 1;
                        }
                    }
                    Ok(_) => self.dangling_refs.push(DanglingObjectRef {
                        from: object,
                        to: child,
                        kind: DanglingObjectRefKind::NotPersistent,
                    }),
                    Err(_) => self.dangling_refs.push(DanglingObjectRef {
                        from: object,
                        to: child,
                        kind: DanglingObjectRefKind::Missing,
                    }),
                }
            }
        }
        Ok(report)
    }

    #[cfg(test)]
    pub(crate) fn is_complete(&self) -> bool {
        self.grey.is_empty()
    }

    pub(crate) fn shared_epoch(&self) -> Option<u64> {
        self.shared_epoch
    }

    pub(crate) fn set_shared_epoch(&mut self, shared_epoch: Option<u64>) {
        self.shared_epoch = shared_epoch;
    }

    #[cfg(test)]
    pub(crate) fn pending_object_count(&self) -> usize {
        self.grey.len()
    }

    #[cfg(test)]
    pub(crate) fn into_report(self, objects: &ObjectTable) -> Result<PersistentObjectMarkReport> {
        ensure_marker_inactive()?;
        ensure!(
            self.restart.is_none() && self.is_complete(),
            "persistent object marker cannot report with pending work"
        );
        let unreachable_persistent = objects
            .persistent_object_ids()?
            .difference(&self.reachable)
            .copied()
            .collect();
        Ok(PersistentObjectMarkReport {
            reachable: self.reachable,
            unreachable_persistent,
            dangling_refs: self.dangling_refs,
            invalid_roots: self.invalid_roots,
        })
    }

    fn enqueue_reachable(&mut self, object: ObjectId) -> bool {
        if self.reachable.insert(object) {
            self.grey.push(object);
            true
        } else {
            false
        }
    }

    fn seed_root(&mut self, objects: &mut ObjectTable, root: ObjectId) -> Result<()> {
        objects.refresh_persistent_object_from_shared_directory(root)?;
        match objects.live_slot(root) {
            Ok(slot) if slot.persistent => {
                self.enqueue_reachable(root);
            }
            Ok(_) => self.invalid_roots.push(PersistentRootError {
                root,
                kind: PersistentRootErrorKind::NotPersistent,
            }),
            Err(_) => self.invalid_roots.push(PersistentRootError {
                root,
                kind: PersistentRootErrorKind::Missing,
            }),
        }
        Ok(())
    }
}

fn ensure_marker_inactive() -> Result<()> {
    ensure!(
        current_thread_transaction().is_none(),
        "persistent object marker cannot run while a transaction is active"
    );
    Ok(())
}

#[cfg(test)]
pub(super) struct PersistentObjectMarker;

#[cfg(test)]
impl PersistentObjectMarker {
    pub(super) fn mark<I>(objects: &mut ObjectTable, roots: I) -> Result<PersistentObjectMarkReport>
    where
        I: IntoIterator<Item = ObjectId>,
    {
        let mut state = PersistentGcState::new(objects, roots)?;
        while !state.is_complete() {
            state.mark_step(objects, PersistentGcBudget::objects(state.grey.len()))?;
        }
        state.into_report(objects)
    }
}
