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
                .is_some_and(|cycle| !cycle.collector.complete() || !cycle.finalized)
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
        core::mem::swap(
            &mut self.publication_recovery_required,
            &mut prepared.0.publication_recovery_required,
        );
        #[cfg(feature = "transaction-address-offset")]
        {
            // Staging starts empty. Displace old transaction-bound outcomes,
            // source pins, and publication guards into the returned owner so
            // none can survive recovery or drop under runtime install locks.
            core::mem::swap(
                &mut self.direct_commit_quarantine_admission,
                &mut prepared.0.direct_commit_quarantine_admission,
            );
            core::mem::swap(
                &mut self.direct_chain_publication,
                &mut prepared.0.direct_chain_publication,
            );
            core::mem::swap(
                &mut self.direct_chain_bases,
                &mut prepared.0.direct_chain_bases,
            );
            core::mem::swap(
                &mut self.direct_chain_source_pins,
                &mut prepared.0.direct_chain_source_pins,
            );
        }
        prepared
    }
}
impl TransactionState {
    pub(crate) fn adopt_pending_storage_runtime(
        &mut self,
        runtime: TransactionRegionRuntime,
        attachment: region_runtime::RegionStoreAttachment,
    ) -> Result<()> {
        ensure!(
            self.active_transaction().is_none() && self.durable_log.is_volatile(),
            "pending runtime adoption requires an inactive unconfigured Store"
        );
        ensure!(
            attachment.is_for(&runtime),
            "pending Store attachment belongs to another runtime"
        );
        let mut attachments = Vec::new();
        attachments.try_reserve(1)?;
        attachments.push(attachment);
        self.shared_region_runtime = Some(runtime);
        self.region_store_attachment = attachments;
        Ok(())
    }
}
