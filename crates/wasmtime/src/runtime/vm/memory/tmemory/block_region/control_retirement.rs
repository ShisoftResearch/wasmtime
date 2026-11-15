//! Exact physical retirement after caller-proven selected-control authority.
//! The caller routes `key.region` to this actual backend and holds its exact
//! SourceRetirementToken through every write, flush, fence and error outcome.
use super::*;
use crate::runtime::transaction::SourceKey;

pub(super) fn retire<R: PersistentGcRegion + ?Sized>(
    region: &mut R,
    key: SourceKey,
    kind: BlockKind,
    owner: u32,
) -> Result<bool> {
    key.validate()?;
    ensure!(
        matches!(
            kind,
            BlockKind::Log | BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog
        ),
        "unsupported control retirement kind"
    );
    let _mutation = region.gc_mutation_guard()?;
    let incarnation = region.gc_view().storage_incarnation()?;
    ensure!(
        incarnation.high == key.incarnation_high && incarnation.low == key.incarnation_low,
        "control retirement incarnation changed"
    );
    let end = key
        .chunk
        .checked_add(key.span_blocks)
        .context("control retirement extent overflow")?;
    ensure!(
        key.chunk as usize >= reserved_metadata_blocks(region.gc_num_blocks())?
            && end as usize <= region.gc_num_blocks()
            && (kind != BlockKind::Log || key.span_blocks == 1),
        "control retirement extent outside payload"
    );
    let expected = BlockMeta::active(kind, key.generation, owner, key.chunk, key.span_blocks);
    let mut changed = Vec::new();
    for block in key.chunk..end {
        let mut actual = region.gc_block_meta(block)?;
        let state = actual.state()?;
        ensure!(
            matches!(
                state,
                BlockState::Active | BlockState::Sealed | BlockState::Retired
            ),
            "control retirement encountered free/reused span"
        );
        actual.state = BlockState::Active as u8;
        ensure!(
            actual == expected,
            "control retirement kind, owner, generation or whole extent changed"
        );
        if state != BlockState::Retired {
            changed.push(block);
        }
    }
    // Prefix permission never authorizes retirement of a currently appendable
    // tail. Stale native policy must be refreshed by the caller before retry.
    let current = if kind == BlockKind::Log {
        region.gc_current_log_block(owner)
    } else {
        region.gc_current_data_chunk(owner)
    };
    if current == Some(key.chunk) {
        return Ok(false);
    }

    let mut retired = expected;
    retired.state = BlockState::Retired as u8;
    for block in changed {
        region.gc_write_block_meta(block as usize, retired)?;
    }
    // Even uniform Retired may only be dirty page-cache state left by a failed
    // fence. Re-establish durability before reporting completion or RAM reuse.
    region.gc_flush_block_meta_range(key.chunk as usize, key.span_blocks as usize)?;
    region.gc_fence()?;
    // Admission to the native allocator follows the acknowledged fence.
    for block in key.chunk..end {
        region.gc_mark_block_large_free(block as usize)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
