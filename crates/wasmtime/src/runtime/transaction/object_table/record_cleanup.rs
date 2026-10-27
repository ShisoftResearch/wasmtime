//! Quiescent reclamation of resident metadata, independent of physical retirement.
use super::*;
use crate::runtime::transaction::persist::GcPageReader;
use crate::runtime::transaction::region_runtime::SourceKey;

impl ObjectTable {
    /// Full MVCC rebase and Store workspace/frame exclusion are required at the
    /// caller, in addition to the shared admission checked here. Current slots
    /// preserve all stable-ID aliases. Source leases preserve old mapped views.
    /// Cells are released in place with generation changes, never compacted or
    /// remapped. No object payloads are read and no physical storage is retired;
    /// pin checks may read mapped region and block metadata.
    pub(crate) fn discard_obsolete_records_step(
        &mut self,
        cursor: &mut usize,
        budget: usize,
        reader: &GcPageReader,
    ) -> Result<ObsoleteRecordCleanup> {
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("record cleanup requires shared runtime")?;
        runtime.ensure_quiescent_cleaner_admission()?;
        ensure!(budget > 0, "record cleanup requires a positive work budget");
        let has_leases = runtime
            .source_lease_usage()?
            .is_some_and(|u| u.live_leases != 0);
        let mut result = ObsoleteRecordCleanup::default();
        while result.work < budget {
            let Some(candidate) = self.heap.record_candidate(*cursor) else {
                result.done = true;
                break;
            };
            if let Some((handle, header, mapped)) = candidate {
                let current = self
                    .live_slot(ObjectId {
                        object_index: header.object_id,
                    })
                    .is_ok_and(|slot| slot.current_record == handle);
                let pinned = if !current && mapped.is_some() && has_leases {
                    mapped_source_is_pinned(
                        runtime,
                        reader,
                        &self
                            .heap
                            .mapped_record_source(handle)?
                            .context("mapped record lost source")?,
                    )?
                } else {
                    false
                };
                if current || pinned {
                    result.referenced += 1;
                } else {
                    self.heap.discard_unreferenced_record(handle)?;
                    result.discarded += 1;
                }
            }
            *cursor = cursor
                .checked_add(1)
                .context("record cleanup cursor overflow")?;
            result.work += 1;
        }
        Ok(result)
    }
}

fn mapped_source_is_pinned(
    runtime: &TransactionRegionRuntime,
    reader: &GcPageReader,
    source: &PersistentObjectRecordSource,
) -> Result<bool> {
    let len = usize::try_from(source.location.record_len)?
        .checked_add(24)
        .context("record pin range overflow")?;
    let Some((backing, offset)) = source.mapped_source.storage_coordination_key_for_range(
        usize::try_from(source.location.data_record_offset)?,
        len,
    )?
    else {
        // Synthetic/unattributable records cannot discharge a real lease.
        return Ok(true);
    };
    for region in 0..reader.region_count()? {
        let pinned = reader.with_region_view(region, |view| {
            let bytes = view
                .num_blocks()
                .checked_mul(view.block_size())
                .context("record pin region size overflow")?;
            let mapped = view
                .mapped_region_source()
                .context("record pin reader is not mapped")?;
            let Some((other, base)) = mapped.storage_coordination_key_for_range(0, bytes)? else {
                return Ok(None);
            };
            if backing != other {
                return Ok(None);
            }
            let local = offset
                .checked_sub(base)
                .context("record pin offset precedes backing")?;
            let end = local.checked_add(len).context("record pin end overflow")?;
            ensure!(end <= bytes, "record pin range exceeds backing");
            let block = u32::try_from(local / view.block_size())?;
            let last = u32::try_from((end - 1) / view.block_size())?;
            let incarnation = view.storage_incarnation()?;
            // Lease overlap deliberately ignores generation. A stale view's
            // physical span remains pinned even after metadata transitions.
            runtime
                .source_span_is_pinned(SourceKey {
                    incarnation_high: incarnation.high,
                    incarnation_low: incarnation.low,
                    region,
                    chunk: block,
                    span_blocks: last - block + 1,
                    generation: view.block_meta(block)?.generation,
                })
                .map(Some)
        })?;
        if let Some(pinned) = pinned {
            return Ok(pinned);
        }
    }
    // Foreign or unavailable mappings never establish absence of a lease.
    Ok(true)
}
