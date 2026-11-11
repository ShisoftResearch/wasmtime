//! Authenticated current linear-state reconciliation for a complete capture.
//! This capability is process-local; the final selected seal is the durable
//! discharge receipt. No abort or independent completion record is appended.
use super::*;
use crate::runtime::transaction::TransactionConfig;
use crate::runtime::transaction::region_runtime::{
    PersistentGcRegionPermit, TransactionRegionRuntime,
};
use crate::runtime::vm::block_region::{
    CaptureBarrier, CaptureReadObservation, ControlPhysicalInventory, ValidatedControlBundle,
};
use gc_control::{CapturedEndpoint, ControlScope};

#[derive(Debug)]
pub(crate) struct ReconciledLinearCapture {
    observation: CaptureReadObservation,
    endpoints: BTreeMap<(ControlScope, u32), CapturedEndpoint>,
    _linear_pins: Vec<Arc<StorageBackingPin>>,
    rollback_bytes: u64,
}

impl ReconciledLinearCapture {
    pub(crate) fn rollback_bytes(&self) -> u64 {
        self.rollback_bytes
    }

    pub(crate) fn validate(
        &self,
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
    ) -> Result<()> {
        // The exact live capture excludes native metadata writers. Preparation
        // or registration permanently ends this read phase, even on I/O error.
        self.observation.validate(barrier, reader)
    }

    pub(crate) fn validate_application_endpoint(
        &self,
        scope: ControlScope,
        stream: u32,
        endpoint: &CapturedEndpoint,
    ) -> Result<()> {
        ensure!(
            self.endpoints.get(&(scope, stream)) == Some(endpoint),
            "application endpoint lacks exact linear reconciliation"
        );
        Ok(())
    }
}

impl TxDurableLog {
    /// The final barrier has revoked ordinary copy writers. Re-read all commit
    /// decisions and resolve actual loose undo against later committed versions
    /// before permitting any abandoned endpoint to enter a complete snapshot.
    pub(crate) fn reconcile_linear_for_capture(
        &self,
        runtime: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
        barrier: &CaptureBarrier<'_>,
        config: &TransactionConfig,
    ) -> Result<ReconciledLinearCapture> {
        runtime.validate_capture_admission(permit)?;
        runtime.ensure_quiescent_cleaner_admission()?;
        let reader = self.gc_page_reader()?;
        let observation = barrier.read_observation(&reader)?;
        let owner = runtime.storage_execution_owner()?;
        let mut backings = Vec::new();
        let selected = ValidatedControlBundle::read_selected(&reader, 0)?;
        let mut endpoints = BTreeMap::new();
        for region in 0..reader.region_count()? {
            reader.with_region_view(region, |view| {
                let backing = view
                    .mapped_region_source()
                    .context("linear capture lacks mapped backing")?
                    .storage_coordination_key()?;
                owner.validate(&backing)?;
                backings.push(backing);
                let inventory = ControlPhysicalInventory::scan(view, region)?;
                let mut streams = inventory
                    .streams
                    .keys()
                    .copied()
                    .filter(|s| crate::runtime::vm::block_region::is_application_log_stream(*s))
                    .collect::<BTreeSet<_>>();
                if let Some(selected) = &selected {
                    streams.extend(
                        selected
                            .streams()
                            .filter(|s| {
                                s.scope == inventory.scope
                                    && crate::runtime::vm::block_region::is_application_log_stream(
                                        s.stream,
                                    )
                            })
                            .map(|s| s.stream),
                    );
                }
                for stream in streams {
                    let observed =
                        inventory.observe_capture_endpoint(view, stream, selected.as_ref())?;
                    endpoints.insert((inventory.scope, stream), observed.endpoint);
                }
                Ok(())
            })?;
        }
        let recovered = self
            .recover_region_snapshot()?
            .context("linear reconciliation requires durable recovery metadata")?;
        let has_linear = !recovered.tmemory_undo_rollbacks.is_empty()
            || !recovered.tmemory_size_winners.is_empty();
        let (linear_pins, rollback_bytes) = if has_linear {
            // All successful normal writes already fence before their final LP.
            // Only genuinely unresolved undo requires new writes here.
            runtime.with_shared_file_backed_tmemory_commit_write_lock(|| {
                TMemory::reconcile_capture_rollbacks(
                    config,
                    owner.clone(),
                    &recovered.tmemory_undo_rollbacks,
                    recovered
                        .tmemory_size_winners
                        .iter()
                        .map(|s| s.new_pages)
                        .max(),
                    &backings,
                )
            })?
        } else {
            (Vec::new(), 0)
        };
        let proof = ReconciledLinearCapture {
            observation,
            endpoints,
            _linear_pins: linear_pins,
            rollback_bytes,
        };
        proof.validate(barrier, &reader)?;
        Ok(proof)
    }
}

#[cfg(all(test, unix))]
mod tests;
