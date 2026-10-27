//! Isolated local recovery state. Only the recovery-related fields are swapped;
//! transaction handles, module bindings and Store attachment identity remain in
//! their existing owner. Displaced fields are dropped after shared locks leave.
use super::*;

#[derive(Debug)]
pub(crate) struct PreparedRecoveredState(TransactionState);

impl PreparedRecoveredState {
    pub(super) fn new(state: TransactionState) -> Self {
        Self(state)
    }

    pub(crate) fn pending_gc(&self) -> bool {
        self.0.gc_maintenance_replay
            || self
                .0
                .paged_gc
                .as_ref()
                .is_some_and(|cycle| !cycle.collector.complete())
    }
}

impl TransactionState {
    pub(crate) fn install_prepared_recovered_state(
        &mut self,
        mut prepared: PreparedRecoveredState,
    ) -> PreparedRecoveredState {
        core::mem::swap(&mut self.durable_log, &mut prepared.0.durable_log);
        core::mem::swap(&mut self.paged_gc, &mut prepared.0.paged_gc);
        core::mem::swap(&mut self.gc_capture, &mut prepared.0.gc_capture);
        core::mem::swap(
            &mut self.persistent_gc_state,
            &mut prepared.0.persistent_gc_state,
        );
        core::mem::swap(
            &mut self.gc_maintenance_replay,
            &mut prepared.0.gc_maintenance_replay,
        );
        core::mem::swap(&mut self.gc_epoch_floor, &mut prepared.0.gc_epoch_floor);
        core::mem::swap(
            &mut self.durable_gc_recovery_retraced,
            &mut prepared.0.durable_gc_recovery_retraced,
        );
        core::mem::swap(&mut self.persistent_roots, &mut prepared.0.persistent_roots);
        core::mem::swap(
            &mut self.persistent_root_versions,
            &mut prepared.0.persistent_root_versions,
        );
        core::mem::swap(
            &mut self.unbound_recovered_globals,
            &mut prepared.0.unbound_recovered_globals,
        );
        core::mem::swap(
            &mut self.recovered_global_bindings,
            &mut prepared.0.recovered_global_bindings,
        );
        prepared
    }
}
