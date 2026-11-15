//! Adopt the actual retained maps after a pending attempt finishes. No path
//! reopen or second fixed-window mapping is needed to recover the Store.
use super::super::persist_region_set::MultiRegionDurableLogBackend;
use super::super::region_runtime::{PersistentGcRegionPermit, TransactionRegionRuntime};
use super::*;
use crate::runtime::vm::block_region::PendingNativeRegion;

impl TxDurableLog {
    pub(crate) fn from_pending_native_regions(regions: Vec<PendingNativeRegion>) -> Result<Self> {
        ensure!(!regions.is_empty(), "retained durable cohort is empty");
        let count = regions.len();
        let mut incarnations = Vec::with_capacity(count);
        let mut log = match &regions[0] {
            PendingNativeRegion::File(_) => {
                let mut bound = Vec::with_capacity(count);
                for region in regions {
                    let PendingNativeRegion::File(region) = region else {
                        bail!("mixed retained File/DAX cohort is unsupported");
                    };
                    let backend = bind_region_allocator_lock(region, None)?;
                    incarnations.push(backend.storage_incarnation()?);
                    bound.push(backend);
                }
                let mut log =
                    Self::with_backend(MultiRegionDurableLogBackend::from_bound_regions(bound)?);
                log.cleanup_identity = if count == 1 {
                    DurableLogCleanupIdentity::shared_file_backed(incarnations[0])
                } else {
                    DurableLogCleanupIdentity::reopenable_regions(
                        DurableLogCleanupBackend::FileBackedRegions,
                        incarnations,
                    )
                };
                log
            }
            PendingNativeRegion::Dax(first) => {
                let mode = first.persistence_mode();
                let mut bound = Vec::with_capacity(count);
                for region in regions {
                    let PendingNativeRegion::Dax(region) = region else {
                        bail!("mixed retained File/DAX cohort is unsupported");
                    };
                    ensure!(
                        region.persistence_mode() == mode,
                        "mixed retained PMEM policies are unsupported"
                    );
                    let backend = bind_region_allocator_lock(region, None)?;
                    incarnations.push(backend.storage_incarnation()?);
                    bound.push(backend);
                }
                let mut log =
                    Self::with_backend(MultiRegionDurableLogBackend::from_bound_regions(bound)?);
                log.cleanup_identity = DurableLogCleanupIdentity::reopenable_regions(
                    if mode == crate::runtime::vm::block_region::PersistenceMode::RequireCxlPmem {
                        ensure!(count == 1, "CXL PMEM currently supports one region");
                        DurableLogCleanupBackend::CxlPmem
                    } else if count == 1 {
                        DurableLogCleanupBackend::DaxPmem
                    } else {
                        DurableLogCleanupBackend::DaxPmemRegions
                    },
                    incarnations,
                );
                log
            }
        };
        log.restore_control_writer_authority()?;
        Ok(log)
    }

    pub(crate) fn recover_owned_transition_for_runtime<T>(
        mut self,
        runtime: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
        transition: impl FnOnce(
            Self,
            &crate::runtime::vm::RecoveredRegion,
            Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
            u32,
            GcPageReader,
        ) -> Result<T>,
    ) -> Result<T> {
        let preparation =
            self.begin_control_preparation(permit, runtime.begin_capture_session(permit)?)?;
        let reader = self.gc_page_reader()?;
        let mut blocks = 0u32;
        for region in 0..reader.region_count()? {
            blocks = blocks
                .checked_add(
                    reader
                        .with_region_view(region, |view| Ok(u32::try_from(view.num_blocks())?))?,
                )
                .context("retained recovery block count overflow")?;
        }
        let recovered = self
            .storage
            .recover_region_snapshot()?
            .context("retained cohort has no recovered snapshot")?;
        // Undo/Redo builds never capture control state, so they do not reach
        // this path; repair homes anyway before the transition reads bodies.
        self.repair_object_homes(&recovered)?;
        let source = recovered
            .cloned_mapped_region_source()
            .context("retained cohort has no mapped source")?;
        let output = transition(self, &recovered, source, blocks, reader);
        drop(preparation);
        output
    }
}
