//! Finish authorized, interrupted whole-extent retirement before reuse.
//!
//! A Retired marker is evidence of the preceding retirement authority check,
//! not a new commit authority. Only the first aligned eight-byte gate is atomic;
//! occupied body bytes precede that gate; coherent forgery remains out of scope.
//!
//! Rebuild/refresh scans the loaded metadata, flushes observed Retired extents
//! and Free runs, then fences before allocator reset. Reads through another
//! mapping can still expose dirty page-cache/CPU-cache bytes after failed I/O.
//! These barriers add refresh cost but no new records; only differing retired
//! spans incur metadata writes. Orphan-cleanup stores retain their generation.
use super::*;

/// Interrupted Retired(g) -> Free(g+1) conversion. The allocator checked the
/// retired extent before ANY Free gate, and must fence ALL gates before changing
/// old headers/bodies. A surviving retired anchor therefore authenticates only
/// exact matching Retired spans plus canonical Free spans at precisely g+1.
#[derive(Debug)]
pub(super) struct ReuseFreePlan {
    projected: Vec<BlockMeta>,
    extents: Vec<BlockMeta>,
}
impl ReuseFreePlan {
    pub(super) fn projected_metas(&self) -> &[BlockMeta] {
        &self.projected
    }
}
pub(super) fn plan_reuse_free(metas: &[BlockMeta], reserved: usize) -> Result<ReuseFreePlan> {
    let mut result = ReuseFreePlan {
        projected: metas.to_vec(),
        extents: Vec::new(),
    };
    let mut anchors = BTreeMap::new();
    for (index, &meta) in metas.iter().enumerate().skip(reserved) {
        if meta.state()? != BlockState::Retired {
            continue;
        }
        let start = meta.chunk_start as usize;
        let end = start
            .checked_add(meta.chunk_blocks as usize)
            .context("reuse Free extent overflow")?;
        ensure!(
            meta.chunk_blocks > 0
                && start >= reserved
                && start <= index
                && index < end
                && end <= metas.len(),
            "reuse Free invalid retired anchor"
        );
        if let Some(previous) = anchors.insert(start, meta) {
            ensure!(previous == meta, "reuse Free conflicting retired anchors");
        }
    }
    for (start, retired) in anchors {
        let end = start + retired.chunk_blocks as usize;
        if !metas[start..end]
            .iter()
            .any(|m| m.state == BlockState::Free as u8)
        {
            continue;
        }
        ensure!(
            matches!(
                retired.kind()?,
                BlockKind::Log | BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog
            ) && (retired.kind != BlockKind::Log as u8 || retired.chunk_blocks == 1),
            "reuse Free invalid retired kind"
        );
        let generation = retired
            .generation
            .checked_add(1)
            .context("reuse Free generation exhausted")?;
        let free = free_at_generation(generation);
        ensure!(
            metas[start..end].iter().all(|&m| m == retired || m == free),
            "reuse Free span identity or generation mismatch"
        );
        ensure!(
            result.extents.iter().all(|old: &BlockMeta| {
                let a = old.chunk_start as usize;
                let b = a + old.chunk_blocks as usize;
                end <= a || start >= b
            }),
            "reuse Free overlapping extents"
        );
        result.projected[start..end].fill(free);
        result.extents.push(retired);
    }
    Ok(result)
}
pub(super) fn apply_reuse_free(
    region: &mut impl PersistentGcRegion,
    plan: &ReuseFreePlan,
) -> Result<()> {
    for &retired in &plan.extents {
        let start = retired.chunk_start as usize;
        let count = retired.chunk_blocks as usize;
        let free = free_at_generation(
            retired
                .generation
                .checked_add(1)
                .context("reuse Free generation exhausted")?,
        );
        for block in start..start + count {
            if region.gc_block_meta_at(block)? != free {
                region.gc_write_block_meta(block, free)?;
            }
        }
        region.gc_flush_block_meta_range(start, count)?;
    }
    if !plan.extents.is_empty() {
        region.gc_fence()?;
    }
    Ok(())
}

/// Preflight every anchored extent before the caller may mutate ANY metadata.
/// Anchors may occur in a suffix: persistence need not follow write order.
pub(super) fn plan(metas: &[BlockMeta], reserved: usize) -> Result<Vec<BlockMeta>> {
    ensure!(
        reserved <= metas.len(),
        "retirement repair reserved range exceeds region"
    );
    let mut anchors = BTreeMap::new();
    for (index, meta) in metas.iter().copied().enumerate() {
        if meta.state()? != BlockState::Retired {
            continue;
        }
        let kind = meta.kind()?;
        ensure!(
            matches!(
                kind,
                BlockKind::Log | BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog
            ),
            "retirement repair invalid retired kind"
        );
        ensure!(
            kind != BlockKind::Log || meta.chunk_blocks == 1,
            "retirement repair log extent must be a singleton"
        );
        ensure!(
            meta.reserved0 == 0 && meta.reserved1 == 0,
            "retirement repair noncanonical reserved fields"
        );
        let start =
            usize::try_from(meta.chunk_start).context("retirement repair start overflow")?;
        let count =
            usize::try_from(meta.chunk_blocks).context("retirement repair length overflow")?;
        let end = start
            .checked_add(count)
            .context("retirement repair extent overflow")?;
        ensure!(
            count > 0 && start >= reserved && start <= index && index < end && end <= metas.len(),
            "retirement repair invalid retired extent"
        );
        if let Some(previous) = anchors.insert(start, meta) {
            ensure!(previous == meta, "retirement repair conflicting anchors");
        }
    }
    let mut previous_end = reserved;
    for (&start, retired) in &anchors {
        ensure!(
            start >= previous_end,
            "retirement repair overlapping extents"
        );
        let end = start + retired.chunk_blocks as usize; // checked above
        for span in &metas[start..end] {
            ensure!(
                matches!(
                    span.state()?,
                    BlockState::Active | BlockState::Sealed | BlockState::Retired
                ),
                "retirement repair free span in anchored extent"
            );
            ensure!(
                BlockMeta {
                    state: BlockState::Retired as u8,
                    ..*span
                } == *retired,
                "retirement repair span identity mismatch"
            );
        }
        previous_end = end;
    }
    Ok(anchors.into_values().collect())
}

/// The complete plan must already have passed global preflight. On any error,
/// opening fails before allocator rebuild/admission. Another open repeats the
/// same protocol; writes only turn matching old spans into Retired markers.
#[cfg(test)]
pub(super) fn apply(region: &mut impl PersistentGcRegion, plan: &[BlockMeta]) -> Result<()> {
    apply_with(region, plan, |_, _| Ok(()))
}

// A callback permits deterministic persisted-image cuts in tests without a
// global fault switch. Production instantiates this with a no-op callback.
#[cfg(test)]
pub(super) fn apply_with<R: PersistentGcRegion>(
    region: &mut R,
    plan: &[BlockMeta],
    before_write: impl FnMut(&mut R, usize) -> Result<()>,
) -> Result<()> {
    write_and_flush(region, plan, before_write)?;
    if !plan.is_empty() {
        region.gc_fence()?;
    }
    Ok(())
}

fn write_and_flush<R: PersistentGcRegion>(
    region: &mut R,
    plan: &[BlockMeta],
    mut before_write: impl FnMut(&mut R, usize) -> Result<()>,
) -> Result<()> {
    for &retired in plan {
        let start = retired.chunk_start as usize;
        let count = retired.chunk_blocks as usize;
        for block in start..start + count {
            if region.gc_block_meta_at(block)? == retired {
                continue;
            }
            before_write(region, block)?;
            region.gc_write_block_meta(block, retired)?;
        }
        // A new mapping/refresh can observe dirty page-cache or CPU-cache
        // metadata left by an earlier failed flush/fence. Uniform Retired
        // therefore avoids writes, but cannot prove durability by itself.
        region.gc_flush_block_meta_range(start, count)?;
    }
    Ok(())
}

/// Free metadata can also be dirty after orphan-cleanup failure. Discover its
/// runs before any repair mutation; refresh must not treat page-cache reads as
/// a durable image. This needs no additional metadata writes or commit records.
pub(super) fn free_runs(metas: &[BlockMeta], reserved: usize) -> Result<Vec<(usize, usize)>> {
    ensure!(
        reserved <= metas.len(),
        "free stabilization reserved range exceeds region"
    );
    let mut runs = Vec::new();
    let mut start = None;
    for block in reserved..metas.len() {
        if metas[block].state()? == BlockState::Free {
            ensure!(
                metas[block] == orphan_free(metas[block]),
                "free stabilization noncanonical Free metadata"
            );
            start.get_or_insert(block);
        } else if let Some(first) = start.take() {
            runs.push((first, block - first));
        }
    }
    if let Some(first) = start {
        runs.push((first, metas.len() - first));
    }
    Ok(runs)
}

pub(super) fn apply_for_rebuild(
    region: &mut impl PersistentGcRegion,
    plan: &[BlockMeta],
    free_runs: &[(usize, usize)],
) -> Result<()> {
    write_and_flush(region, plan, |_, _| Ok(()))?;
    for &(start, count) in free_runs {
        region.gc_flush_block_meta_range(start, count)?;
    }
    if !plan.is_empty() || !free_runs.is_empty() {
        region.gc_fence()?;
    }
    Ok(())
}

pub(super) fn orphan_free(meta: BlockMeta) -> BlockMeta {
    BlockMeta {
        generation: meta.generation,
        ..BlockMeta::free()
    }
}
