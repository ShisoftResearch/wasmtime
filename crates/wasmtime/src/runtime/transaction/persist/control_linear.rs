//! Authenticated current linear-state reconciliation for a complete capture.
//! This capability is process-local; the final selected seal is the durable
//! discharge receipt. No abort or independent completion record is appended.
use super::*;
use crate::runtime::transaction::TransactionConfig;
use crate::runtime::transaction::region_runtime::{
    PersistentGcRegionPermit, TransactionRegionRuntime,
};
use crate::runtime::vm::block_region::{
    CaptureBarrier, ControlPhysicalInventory, ValidatedControlBundle,
};
use gc_control::{CapturedEndpoint, ControlScope};
use sha2::{Digest, Sha256};

#[derive(Debug)]
pub(crate) struct ReconciledLinearCapture {
    owner: Arc<StorageExecutionOwner>,
    backings: Vec<StorageCoordinationKey>,
    revisions: Vec<crate::runtime::vm::block_region::AppendPolicyRevision>,
    metadata_digest: [u8; 32],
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
        barrier.validate_reader(reader)?;
        let (digest, backings) = metadata_stamp(reader)?;
        ensure!(
            digest == self.metadata_digest && backings == self.backings,
            "linear reconciliation capture metadata changed"
        );
        ensure!(
            self.revisions.len() == reader.region_count()? as usize,
            "linear reconciliation cohort changed"
        );
        for (region, revision) in self.revisions.iter().enumerate() {
            ensure!(
                barrier.revision(region as u32)? == *revision,
                "linear reconciliation authority revision changed"
            );
            self.owner.validate(&self.backings[region])?;
        }
        Ok(())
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
        barrier.validate_reader(&reader)?;
        let owner = runtime.storage_execution_owner()?;
        let (metadata_digest, backings) = metadata_stamp(&reader)?;
        for backing in &backings {
            owner.validate(backing)?;
        }
        let selected = ValidatedControlBundle::read_selected(&reader, 0)?;
        let mut endpoints = BTreeMap::new();
        for region in 0..reader.region_count()? {
            reader.with_region_view(region, |view| {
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
        let revisions = (0..reader.region_count()?)
            .map(|r| barrier.revision(r))
            .collect::<Result<Vec<_>>>()?;
        let proof = ReconciledLinearCapture {
            owner,
            backings,
            revisions,
            metadata_digest,
            endpoints,
            _linear_pins: linear_pins,
            rollback_bytes,
        };
        proof.validate(barrier, &reader)?;
        Ok(proof)
    }
}

/// Hash only the authenticated metadata view, not historical object bodies.
/// This is an explicit synchronous O(metadata) validation pass; no fixed memory
/// cap or spill file is introduced, and it performs no persistent writes.
fn metadata_stamp(reader: &GcPageReader) -> Result<([u8; 32], Vec<StorageCoordinationKey>)> {
    let mut digest = Sha256::new();
    let mut backings = Vec::new();
    for region in 0..reader.region_count()? {
        reader.with_region_view(region, |view| {
            let source = view
                .mapped_region_source()
                .context("linear capture lacks mapped backing")?;
            backings.push(source.storage_coordination_key()?);
            let inventory = ControlPhysicalInventory::scan(view, region)?;
            digest.update(region.to_le_bytes());
            digest.update(inventory.scope.incarnation_high.to_le_bytes());
            digest.update(inventory.scope.incarnation_low.to_le_bytes());
            for block in 0..view.num_blocks() {
                digest.update(view.block_meta(u32::try_from(block)?)?.as_bytes());
            }
            for (stream, physical) in inventory.streams {
                digest.update(stream.to_le_bytes());
                for log in physical.logs {
                    let header = view.log_block_header(log.block)?;
                    digest.update(header.as_bytes());
                    for ordinal in 0..header.entry_count {
                        let entry = view.log_block_entry(log.block, ordinal)?;
                        digest.update(entry.logical_id.to_le_bytes());
                        for n in [
                            entry.version,
                            entry.tx_meta,
                            entry.data_block,
                            entry.data_offset,
                            entry.crc32,
                            entry.entry_meta,
                        ] {
                            digest.update(n.to_le_bytes());
                        }
                    }
                }
                for (_, (block, _)) in physical
                    .object_chunks
                    .into_iter()
                    .chain(physical.undo_chunks)
                {
                    digest.update(view.data_chunk_header(block)?.as_bytes());
                }
            }
            Ok(())
        })?;
    }
    Ok((digest.finalize().into(), backings))
}

#[cfg(all(test, unix))]
mod tests;
