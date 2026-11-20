//! MVCC persistent GC admission and private immutable preparation.

use super::*;

impl TransactionState {
    pub(super) fn with_persistent_gc_admission<T>(
        &mut self,
        objects: &mut ObjectTable,
        mode: GcAdmissionMode,
        operation: impl FnOnce(
            &dyn TransactionPersistentGc,
            Option<&dyn TransactionMvccGcView>,
            Option<&region_runtime::PersistentGcRegionPermit>,
            &mut Self,
            &mut ObjectTable,
        ) -> Result<T>,
    ) -> Result<T> {
        let shared_runtime = self.shared_region_runtime.clone();
        let visibility = if let Some(runtime) = &shared_runtime {
            runtime.visibility()
        } else {
            self.visibility.clone()
        };

        // Shared admission and policy selection happen together only after the
        // MVCC admission. Declaration order ensures the shared admission leaves
        // before the MVCC permit on every path.
        //
        // Step 7 (`gc_step.rs`, `tests/transaction_gc_tla/mvcc_snapshot_gc`):
        // with no snapshot open and no commit pending the call holds the full
        // barrier, as before. Otherwise a durable-GC call (the paged cycle,
        // whose marker reads the retained E view) takes a trace admission:
        // snapshots keep beginning and ending, commits registered before the
        // call may publish, and each step of the cycle checks its own need.
        // It never rebases (the rebase drops versions open snapshots read)
        // and hands no MVCC view to the policy. Exclusive calls (synchronous
        // collectors over the current state, compaction, volatile collection)
        // still need the full barrier.
        let mvcc_admission = visibility.begin_gc_admission(mode != GcAdmissionMode::Exclusive)?;
        let mvcc_permit = match &mvcc_admission {
            mvcc::MvccGcAdmission::Full(permit) => Some(permit),
            mvcc::MvccGcAdmission::Trace(_) => None,
        };
        let shared_admission = shared_runtime
            .as_ref()
            .map(|runtime| {
                if mode == GcAdmissionMode::Exclusive {
                    runtime.begin_persistent_gc_with_policy()
                } else {
                    runtime.begin_durable_gc_with_policy()
                }
            })
            .transpose()?;
        // The GC barrier is also a safe maintenance point for post-commit
        // durable undo cleanup. Retirement is best-effort because the
        // transaction's commit linearization point is already durable.
        self.retry_post_commit_linear_undo_retirement();
        let local_policy = shared_runtime
            .is_none()
            .then(|| self.persistent_gc_policy.clone());
        let policy = match (&shared_admission, &local_policy) {
            (Some(admission), None) => admission.policy(),
            (None, Some(policy)) => policy.as_ref(),
            _ => unreachable!("persistent GC policy authority must be selected exactly once"),
        };
        // RetainedTrace yields before F. RetainedPreparation executes only one
        // private Gather/Prepare step and cannot execute Handoff in that call.
        // Both skip the rebase and supply no rebased MVCC view. Handoff,
        // recovery, fallback and larger preparation calls use full admission.
        //
        // No full rebase while a GC E pin is held (step 7,
        // `InPlaceMvccGuard.tla` `safe_guard_step7`): a rebase moves the
        // baseline above E, so a home version chain started afterwards over
        // E's own record is stamped above E, and the marker's E read of it
        // either fails the cycle or, after an out-of-place relocation, reads
        // post-E bytes (`guard_code_rebase_while_pinned_reads`). Such a call
        // skips the rebase instead of being refused: the handoff that ends
        // the pin (`Finalized`) itself runs under this admission. No
        // collector operation needs the rebase (the durable path ignores the
        // MVCC view; an MVCC-compliant policy gets no view, as under
        // RetainedTrace), so it is only deferred: if the pin ends during the call, the rebase runs
        // after it, still under the barrier. Zero holds no home pin.
        let full = !matches!(
            mode,
            GcAdmissionMode::RetainedTrace | GcAdmissionMode::RetainedPreparation
        );
        let pinned = || {
            shared_runtime
                .as_ref()
                .is_some_and(region_runtime::TransactionRegionRuntime::home_gc_pin_held)
        };
        let pinned_at_admission = full && pinned();
        let metadata = match mvcc_permit {
            Some(permit) if full && !pinned_at_admission => {
                Some(Self::rebase_mvcc_history(&visibility, permit, objects)?)
            }
            _ => None,
        };
        let mvcc: Option<&dyn TransactionMvccGcView> = match (policy.mvcc_mode(), metadata.as_ref())
        {
            (GcMvccMode::MvccCompliant, Some(metadata)) => Some(metadata),
            _ => None,
        };
        let traced = mvcc_permit.is_none();
        self.gc_call_traced = traced;
        let result = operation(
            policy,
            mvcc,
            shared_admission.as_ref().map(|a| a.permit()),
            self,
            objects,
        );
        self.gc_call_traced = false;
        if let Some(permit) = mvcc_permit {
            if pinned_at_admission && result.is_ok() && !pinned() {
                // Best effort: the collector's outcome is already durable, and a
                // later full admission rebases if this one fails.
                let _ = Self::rebase_mvcc_history(&visibility, permit, objects);
            }
        }
        result
    }

    /// The full MVCC rebase under the GC barrier: validate the current
    /// objects, clear the domains' history, move the baseline to the visible
    /// timestamp, then drain the home version store.
    fn rebase_mvcc_history(
        visibility: &SelectedTransactionVisibility,
        mvcc_permit: &mvcc::MvccGcBarrierPermit,
        objects: &mut ObjectTable,
    ) -> Result<mvcc::MvccGcMetadata> {
        let rebase = visibility.runtime().prepare_full_rebase(mvcc_permit)?;
        let validated = rebase.validate_current_objects(objects)?;
        let metadata = visibility
            .runtime()
            .complete_full_rebase(mvcc_permit, validated)?;
        // The domains are cleared and nothing is pending, so a store that
        // drains without a sink (pre-images) keeps only what a GC pin needs.
        // The MVCC coordinator mutex is released; the barrier permit is held.
        // A failure (a poisoned lock) fails the admission rather than leave
        // chains a collection might expect to be gone. Delayed installs are
        // drained by the GC call after its collection.
        use super::super::version_store::{SelectedVersionStore, VersionStore};
        if <SelectedVersionStore as VersionStore>::DRAINED_AT_FULL_REBASE {
            visibility.runtime().drain_in_place()?;
        }
        Ok(metadata)
    }
}

#[cfg(test)]
impl TransactionState {
    /// Test only: one persistent-GC admission with a no-op operation, as a
    /// `Durable` (`exclusive = false`) or `Exclusive` call takes it, including
    /// its MVCC rebase decision. Stands for a full-admission call that returns
    /// before the cycle completes.
    pub(crate) fn persistent_gc_admission_for_test(
        &mut self,
        objects: &mut ObjectTable,
        exclusive: bool,
    ) -> Result<()> {
        let mode = if exclusive {
            GcAdmissionMode::Exclusive
        } else {
            GcAdmissionMode::Durable
        };
        self.with_persistent_gc_admission(objects, mode, |_, _, _, _, _| Ok(()))
    }
}
