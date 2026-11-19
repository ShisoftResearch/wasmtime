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
        // MVCC barrier. Declaration order ensures the shared admission leaves
        // before the MVCC permit on every path.
        let mvcc_permit = visibility.begin_gc_barrier()?;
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
        // Both retain the barriers and supply no rebased MVCC view. Handoff,
        // recovery, fallback and larger preparation calls use full admission.
        let metadata = if matches!(
            mode,
            GcAdmissionMode::RetainedTrace | GcAdmissionMode::RetainedPreparation
        ) {
            None
        } else {
            let rebase = visibility.runtime().prepare_full_rebase(&mvcc_permit)?;
            let validated = rebase.validate_current_objects(objects)?;
            let metadata = visibility
                .runtime()
                .complete_full_rebase(&mvcc_permit, validated)?;
            // Undo: the domains are cleared and nothing is pending, so the
            // home version store keeps only what a GC pin needs. The MVCC
            // coordinator mutex is released; the barrier permit is held. A
            // failure (a poisoned lock) fails the admission rather than leave
            // chains a collection might expect to be gone.
            #[cfg(feature = "transaction-logging-undo")]
            visibility.runtime().drain_in_place()?;
            Some(metadata)
        };
        let mvcc: Option<&dyn TransactionMvccGcView> = match (policy.mvcc_mode(), metadata.as_ref())
        {
            (GcMvccMode::MvccCompliant, Some(metadata)) => Some(metadata),
            _ => None,
        };
        operation(
            policy,
            mvcc,
            shared_admission.as_ref().map(|a| a.permit()),
            self,
            objects,
        )
    }
}
