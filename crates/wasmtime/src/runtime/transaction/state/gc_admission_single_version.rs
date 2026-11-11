//! Single-version persistent GC admission ordering.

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
        // Keep this maintenance hook feature-neutral: non-MVCC collectors use
        // the same barrier to drain generation-qualified durable undo cleanup.
        self.retry_post_commit_linear_undo_retirement();
        let local_policy = shared_runtime
            .is_none()
            .then(|| self.persistent_gc_policy.clone());
        let policy = match (&shared_admission, &local_policy) {
            (Some(admission), None) => admission.policy(),
            (None, Some(policy)) => policy.as_ref(),
            _ => unreachable!("persistent GC policy authority must be selected exactly once"),
        };
        operation(
            policy,
            None,
            shared_admission.as_ref().map(|a| a.permit()),
            self,
            objects,
        )
    }
}
