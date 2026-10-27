//! Reader-backed PGC dependency check for barrier-bound descriptor forgetting.
//! Empty allocation headers are not PGC records. At most one empty log at the
//! exact reset frontier and one empty object-data successor are admissible.
//! RequiredTail additionally binds the log block/generation; EmptyFrontier uses
//! fresh full-span inventory identity under the caller's actual barrier. This
//! does not advance the reset: a forget-only B must preserve A's PGC descriptor.
use super::super::super::super::{DataChunkHeader, NO_NEXT_BLOCK};
use super::*;

pub(super) fn check_no_new_pgc_dependencies(
    prior: &ValidatedControlBundle,
    reader: &GcPageReader,
) -> Result<()> {
    ensure!(
        prior.contract().dependencies == CaptureDependencyPolicy::RetainImmutableLayouts,
        "forgetting cannot discard retained PGC frontier dependencies"
    );
    for &scope in &prior.contract().regions {
        reader.with_region_view(scope.region, |view| {
            // Fresh scan validates every cell of every allocated span: checked
            // bounds, active/sealed state, kind, owner, incarnation, generation,
            // chunk start/count and reserved fields, then header/tail geometry.
            let inventory = PhysicalInventory::scan(view, scope.region)?;
            ensure!(inventory.scope == scope, "forgetting PGC scope changed");
            prior.validate_inventory(view, &inventory)?;
            let Some(physical) = inventory.streams.get(&PAGED_GC_STREAM) else {
                return Ok(());
            };
            let reset = prior
                .pgc_supersession(scope)?
                .context("forgetting lacks prior PGC reset")?;
            let required = match reset.resume {
                MaintenanceResume::RequiredTail(p) => Some(p),
                MaintenanceResume::EmptyFrontier => None,
            };
            let mut empty_log = false;
            for block in &physical.logs {
                if block.sequence < reset.endpoint.next_log_sequence {
                    continue;
                }
                let header = view.log_block_header(block.block)?;
                ensure!(
                    block.sequence == reset.endpoint.next_log_sequence
                        && header.block_seq == reset.endpoint.next_log_sequence
                        && required.is_none_or(|p| {
                            p.entry == 0
                                && p.sequence == reset.endpoint.next_log_sequence
                                && block.block == p.block
                                && block.generation == p.generation
                        })
                        && header.stream_id == PAGED_GC_STREAM
                        && header.entry_count == 0
                        && header.next_block == NO_NEXT_BLOCK
                        && !empty_log,
                    "new PGC log progress prevents forgetting"
                );
                empty_log = true;
            }
            // RequiredTail must still exist even if all old prefix blocks are gone.
            ensure!(
                required.is_none() || empty_log,
                "required empty PGC tail disappeared"
            );
            for (&sequence, &(block, generation)) in &physical.object_chunks {
                if sequence < reset.endpoint.next_object_data_sequence {
                    continue;
                }
                let header = view.data_chunk_header(block)?;
                let meta = view.block_meta(block)?;
                ensure!(
                    sequence == reset.endpoint.next_object_data_sequence
                        && meta.generation == generation
                        && header.chunk_seq == sequence
                        && header.stream_id == (0x4000_0000 | PAGED_GC_STREAM)
                        && header.next_chunk == NO_NEXT_BLOCK
                        && header.tail_block_delta == 0
                        && usize::try_from(header.tail_in_block)? == size_of::<DataChunkHeader>(),
                    "new PGC data progress prevents forgetting"
                );
            }
            ensure!(
                physical
                    .undo_chunks
                    .keys()
                    .all(|sequence| *sequence < reset.endpoint.next_undo_data_sequence),
                "new PGC undo allocation prevents forgetting"
            );
            Ok(())
        })?;
    }
    Ok(())
}
