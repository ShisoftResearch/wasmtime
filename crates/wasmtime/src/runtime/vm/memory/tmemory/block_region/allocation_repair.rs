//! Complete interrupted framed allocation only after global, read-only preflight.
//!
//! This requires every relevant writer to fence a fresh empty header before any
//! new Active metadata cell. A coherent cell is old-or-new; this does not assume
//! atomic persistence of an extent or authorize repair of arbitrary byte tears.
//! Bare linear-payload allocation has no framed header and is never repaired.
//! Reuse accepts one independently coherent old Retired identity at exactly the
//! same extent and generation new-minus-one. Its kind/owner may differ from the
//! new allocation; all remaining old cells must agree, and old logs are singleton.
use super::*;

#[derive(Debug)]
pub(super) struct Plan {
    projected: Vec<BlockMeta>,
    extents: Vec<BlockMeta>,
    actions: Vec<(usize, BlockMeta)>,
}
impl Plan {
    pub(super) fn projected_metas(&self) -> &[BlockMeta] {
        &self.projected
    }
    /// Flush the whole extent, including cells already observed as new Active,
    /// and fence before allocator rebuild or any publication/link mutation.
    pub(super) fn extents(&self) -> &[BlockMeta] {
        &self.extents
    }
    pub(super) fn actions(&self) -> impl Iterator<Item = (usize, BlockMeta)> + '_ {
        self.actions.iter().copied()
    }
}

fn extent(meta: BlockMeta, index: usize, reserved: usize, len: usize) -> Result<(usize, usize)> {
    ensure!(
        meta.reserved0 == 0 && meta.reserved1 == 0,
        "allocation repair noncanonical reserved fields"
    );
    let start = usize::try_from(meta.chunk_start)?;
    let count = usize::try_from(meta.chunk_blocks)?;
    let end = start
        .checked_add(count)
        .context("allocation repair extent overflow")?;
    ensure!(
        count > 0 && start <= index && index < end && end <= len,
        "allocation repair invalid anchored extent"
    );
    let kind = meta.kind()?;
    ensure!(
        matches!(
            kind,
            BlockKind::Metadata | BlockKind::Log | BlockKind::ObjectData | BlockKind::LinearUndo
        ),
        "allocation repair invalid occupied kind"
    );
    ensure!(
        kind == BlockKind::Metadata || start >= reserved,
        "allocation repair extent overlaps reserved metadata"
    );
    ensure!(
        kind != BlockKind::Log || count == 1,
        "allocation repair log extent must be a singleton"
    );
    Ok((start, end))
}
fn as_active(meta: BlockMeta) -> BlockMeta {
    BlockMeta {
        state: BlockState::Active as u8,
        ..meta
    }
}
fn canonical_free(meta: BlockMeta, generation: u32) -> bool {
    meta == BlockMeta {
        generation,
        ..BlockMeta::free()
    }
}
fn previous_retired(meta: BlockMeta, active: BlockMeta) -> bool {
    meta.state == BlockState::Retired as u8
        && matches!(
            meta.kind(),
            Ok(BlockKind::Log | BlockKind::ObjectData | BlockKind::LinearUndo)
        )
        && (meta.kind != BlockKind::Log as u8 || meta.chunk_blocks == 1)
        && meta.reserved0 == 0
        && meta.reserved1 == 0
        && meta.generation.checked_add(1) == Some(active.generation)
        && meta.chunk_start == active.chunk_start
        && meta.chunk_blocks == active.chunk_blocks
}
fn empty_header(view: &BlockRegionBackendView<'_>, active: BlockMeta) -> Result<()> {
    match active.kind()? {
        BlockKind::Log => {
            let h = view.log_block_header(active.chunk_start)?;
            ensure!(
                h.magic == LOG_BLOCK_MAGIC
                    && h.stream_id == active.owner_thread
                    && h.stream_id >> 30 == 0
                    && h.entry_count == 0
                    && h.next_block == NO_NEXT_BLOCK
                    && h.block_seq.checked_add(1).is_some(),
                "allocation repair requires a fresh empty matching log header"
            );
        }
        BlockKind::ObjectData | BlockKind::LinearUndo => {
            let role = if active.kind()? == BlockKind::ObjectData {
                1
            } else {
                2
            };
            let h = view.data_chunk_header(active.chunk_start)?;
            ensure!(
                h.magic == DATA_CHUNK_MAGIC
                    && h.stream_id == active.owner_thread
                    && h.stream_id >> 30 == role
                    && h.chunk_blocks == active.chunk_blocks
                    && h.next_chunk == NO_NEXT_BLOCK
                    && h.tail_block_delta == 0
                    && h.tail_in_block as usize == size_of::<DataChunkHeader>()
                    && h.chunk_seq.checked_add(1).is_some(),
                "allocation repair requires a fresh empty matching data header"
            );
        }
        _ => bail!("allocation repair cannot repair an unframed extent"),
    }
    Ok(())
}

/// All anchors, including suffix-only Active cells, are collected before any
/// candidate is accepted. Normal same-generation retirement/sealing remains for
/// the retirement planner; new-generation completion never consumes Sealed.
pub(super) fn plan(
    view: &BlockRegionBackendView<'_>,
    metas: &[BlockMeta],
    reserved: usize,
) -> Result<Plan> {
    // Current region magic encodes the all-writers ordering prerequisite. A
    // metadata-first old image cannot obtain repair authority from empty bytes.
    view.storage_incarnation()?;
    ensure!(
        reserved <= metas.len() && metas.len() == view.num_blocks(),
        "allocation repair metadata range differs from region"
    );
    let mut occupied = BTreeMap::<usize, usize>::new();
    let mut active = BTreeMap::<usize, BlockMeta>::new();
    let mut sealed = BTreeMap::<usize, BlockMeta>::new();
    for (index, meta) in metas.iter().copied().enumerate() {
        if meta.state()? == BlockState::Free {
            continue;
        }
        let (start, end) = extent(meta, index, reserved, metas.len())?;
        if let Some(old_end) = occupied.insert(start, end) {
            ensure!(
                old_end == end,
                "allocation repair conflicting extent lengths"
            );
        }
        if meta.state()? == BlockState::Sealed {
            if let Some(previous) = sealed.insert(start, meta) {
                ensure!(
                    previous == meta,
                    "allocation repair conflicting Sealed anchors"
                );
            }
        }
        if meta.state()? == BlockState::Active && meta.kind()? != BlockKind::Metadata {
            if let Some(previous) = active.insert(start, meta) {
                ensure!(
                    previous == meta,
                    "allocation repair conflicting Active anchors"
                );
            }
        }
    }
    let mut previous_end = 0;
    for (&start, &end) in &occupied {
        ensure!(
            start >= previous_end,
            "allocation repair neighboring extents overlap"
        );
        previous_end = end;
    }
    // A Sealed-only suffix/head is not an allocation-completion anchor. It
    // still claims its entire extent, so validate it globally before returning
    // any earlier repair actions. Coherent same-generation retirement (including
    // Sealed/Retired or Active/Sealed/Retired) remains for retirement repair.
    for (&start, &anchor) in &sealed {
        ensure!(
            metas[start..occupied[&start]].iter().all(|&meta| matches!(
                meta.state(),
                Ok(BlockState::Active | BlockState::Sealed | BlockState::Retired)
            ) && as_active(meta)
                == as_active(anchor)),
            "allocation repair incomplete or conflicting Sealed extent"
        );
    }
    let mut result = Plan {
        projected: metas.to_vec(),
        extents: Vec::new(),
        actions: Vec::new(),
    };
    for (&start, &new) in &active {
        let end = occupied[&start];
        let spans = &metas[start..end];
        // Neither ordinary data nor an interrupted retirement needs an empty
        // header. This also leaves bare DAX linear payloads entirely untouched.
        if spans.iter().all(|&m| as_active(m) == new) {
            continue;
        }
        let fresh = spans
            .iter()
            .all(|&m| m == new || canonical_free(m, new.generation));
        // Derive the old identity solely from remaining Retired cells. Never
        // infer its owner/kind from the new header, or accept several individually
        // plausible old identities inside the same claimed extent.
        let old = spans
            .iter()
            .copied()
            .find(|m| m.state == BlockState::Retired as u8);
        let reused = old.is_some_and(|old| {
            previous_retired(old, new) && spans.iter().all(|&m| m == new || m == old)
        });
        ensure!(
            fresh || reused,
            "allocation repair span is not exact new Active plus one reusable identity"
        );
        empty_header(view, new)?;
        for block in start..end {
            if metas[block] != new {
                result.actions.push((block, new));
                result.projected[block] = new;
            }
        }
        result.extents.push(new);
    }
    // A persisted predecessor link cannot precede completion of its successor's
    // metadata fence. Inspect every live source, not only repaired candidates.
    let repairing = result
        .extents
        .iter()
        .map(|m| m.chunk_start)
        .collect::<BTreeSet<_>>();
    if !repairing.is_empty() {
        let mut live = BTreeMap::new();
        for &meta in metas {
            if matches!(meta.state()?, BlockState::Active | BlockState::Sealed) {
                live.entry(meta.chunk_start).or_insert(meta);
            }
        }
        for (&start, &meta) in &live {
            let next = match meta.kind()? {
                BlockKind::Log => Some(view.log_block_header(start)?.next_block),
                BlockKind::ObjectData | BlockKind::LinearUndo
                    if matches!(meta.owner_thread >> 30, 1 | 2) =>
                {
                    Some(view.data_chunk_header(start)?.next_chunk)
                }
                _ => None,
            };
            ensure!(
                next.is_none_or(|next| !repairing.contains(&next)),
                "allocation repair successor was linked before metadata completion"
            );
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _directory: tempfile::TempDir,
        region: FileBackedMemoryBlockRegion,
        metas: Vec<BlockMeta>,
        reserved: usize,
        start: usize,
        active: BlockMeta,
    }
    impl Fixture {
        fn new(kind: BlockKind, generation: u32) -> Self {
            Self::with_count(kind, generation, if kind == BlockKind::Log { 1 } else { 3 })
        }
        fn with_count(kind: BlockKind, generation: u32, count: u32) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let mut region =
                FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("repair"), 32)
                    .unwrap();
            let reserved = reserved_metadata_blocks(region.num_blocks()).unwrap();
            let owner = match kind {
                BlockKind::Log => 9,
                BlockKind::ObjectData => 0x4000_0009,
                BlockKind::LinearUndo => 0x8000_0009,
                _ => unreachable!(),
            };
            let start = reserved;
            if kind == BlockKind::Log {
                region
                    .write(
                        start * BLOCK_SIZE,
                        &LogBlockHeader {
                            magic: LOG_BLOCK_MAGIC,
                            stream_id: owner,
                            block_seq: 0,
                            next_block: NO_NEXT_BLOCK,
                            entry_count: 0,
                        }
                        .as_bytes(),
                    )
                    .unwrap();
            } else {
                region
                    .write(
                        start * BLOCK_SIZE,
                        &DataChunkHeader {
                            magic: DATA_CHUNK_MAGIC,
                            stream_id: owner,
                            chunk_seq: 0,
                            next_chunk: NO_NEXT_BLOCK,
                            chunk_blocks: count,
                            tail_block_delta: 0,
                            tail_in_block: size_of::<DataChunkHeader>() as u32,
                        }
                        .as_bytes(),
                    )
                    .unwrap();
            }
            let metas = region.block_metas.clone();
            let active = BlockMeta::active(kind, generation, owner, start as u32, count);
            Self {
                _directory: directory,
                region,
                metas,
                reserved,
                start,
                active,
            }
        }
        fn plan(&self) -> Result<Plan> {
            plan(&self.region.view(), &self.metas, self.reserved)
        }
    }

    #[test]
    fn allocation_repair_all_independent_fresh_and_reused_span_masks() {
        for kind in [BlockKind::ObjectData, BlockKind::LinearUndo] {
            for reused in [false, true] {
                for mask in 0u8..8 {
                    let mut f = Fixture::new(kind, if reused { 3 } else { 0 });
                    let base = if reused {
                        BlockMeta {
                            state: BlockState::Retired as u8,
                            generation: 2,
                            ..f.active
                        }
                    } else {
                        BlockMeta::free()
                    };
                    for span in 0..3 {
                        f.metas[f.start + span] = if mask & (1 << span) != 0 {
                            f.active
                        } else {
                            base
                        };
                    }
                    let bytes = f.region.read(0, f.region.view().bytes_len()).unwrap();
                    let plan = f.plan().unwrap();
                    assert_eq!(plan.extents().len(), usize::from(mask != 0 && mask != 7));
                    if mask != 0 {
                        assert!(
                            plan.projected_metas()[f.start..f.start + 3]
                                .iter()
                                .all(|m| *m == f.active)
                        );
                    }
                    assert_eq!(
                        plan.actions().count(),
                        if mask != 0 {
                            3 - mask.count_ones() as usize
                        } else {
                            0
                        }
                    );
                    assert_eq!(
                        f.region.read(0, f.region.view().bytes_len()).unwrap(),
                        bytes,
                        "planning must not mutate"
                    );
                }
            }
        }
    }

    #[test]
    fn allocation_repair_suffix_anchor_and_preserved_consumed_free_generation() {
        let mut f = Fixture::new(BlockKind::ObjectData, 5);
        f.metas[f.start..f.start + 3].fill(BlockMeta {
            generation: 5,
            ..BlockMeta::free()
        });
        f.metas[f.start + 2] = f.active;
        let plan = f.plan().unwrap();
        assert_eq!(plan.extents(), &[f.active]);
        assert_eq!(
            plan.actions().map(|(block, _)| block).collect::<Vec<_>>(),
            [f.start, f.start + 1]
        );
    }

    #[test]
    fn allocation_repair_rejects_conflicts_without_returning_early_actions() {
        for fault in 0..9 {
            let mut f = Fixture::new(BlockKind::ObjectData, 3);
            let old = BlockMeta {
                state: BlockState::Retired as u8,
                generation: 2,
                ..f.active
            };
            f.metas[f.start..f.start + 3].fill(old);
            f.metas[f.start] = f.active;
            let bad = &mut f.metas[f.start + 2];
            match fault {
                0 => bad.generation = 1,
                1 => bad.owner_thread ^= 1,
                2 => bad.kind = BlockKind::LinearUndo as u8,
                3 => bad.chunk_blocks += 1,
                4 => bad.state = BlockState::Sealed as u8,
                5 => bad.reserved1 = 1,
                6 => {
                    *bad = BlockMeta {
                        generation: 3,
                        ..BlockMeta::free()
                    }
                }
                7 => {
                    *bad = BlockMeta {
                        generation: 2,
                        ..BlockMeta::free()
                    }
                }
                _ => {
                    bad.generation = u32::MAX;
                    f.metas[f.start].generation = 0;
                }
            }
            assert!(f.plan().is_err(), "fault {fault}");
        }
    }

    #[test]
    fn allocation_repair_rejects_nonempty_wrong_role_owner_extent_and_linked_headers() {
        for fault in 0..6 {
            let mut f = Fixture::new(BlockKind::ObjectData, 0);
            f.metas[f.start + 2] = f.active;
            let mut h = f.region.data_chunk_header(f.start as u32).unwrap();
            match fault {
                0 => h.tail_in_block += 1,
                1 => h.tail_block_delta = 1,
                2 => h.stream_id ^= 1,
                3 => h.stream_id = 0x8000_0009,
                4 => h.chunk_blocks = 2,
                _ => h.next_chunk = (f.start + 4) as u32,
            }
            f.region.write(f.start * BLOCK_SIZE, &h.as_bytes()).unwrap();
            assert!(f.plan().is_err(), "header fault {fault}");
        }
    }

    #[test]
    fn allocation_repair_global_neighbor_overlap_in_suffix_is_rejected() {
        let mut f = Fixture::new(BlockKind::ObjectData, 0);
        f.metas[f.start] = f.active;
        // The conflicting anchor itself lies OUTSIDE the candidate. Only a
        // global interval pass notices its claim starts inside the candidate.
        f.metas[f.start + 4] = BlockMeta::active(
            BlockKind::ObjectData,
            1,
            0x4000_000a,
            (f.start + 2) as u32,
            3,
        );
        assert!(f.plan().unwrap_err().to_string().contains("overlap"));
    }

    #[test]
    fn allocation_repair_leaves_same_generation_retirement_and_bare_payload_unchanged() {
        let mut f = Fixture::new(BlockKind::ObjectData, 2);
        f.metas[f.start..f.start + 3].fill(f.active);
        f.metas[f.start + 1].state = BlockState::Retired as u8;
        f.metas[f.start + 2].state = BlockState::Sealed as u8;
        let plan = f.plan().unwrap();
        assert!(plan.extents().is_empty());
        assert_eq!(plan.projected_metas(), f.metas);
        f.metas[f.start..f.start + 3].fill(BlockMeta {
            owner_thread: 0,
            ..f.active
        });
        f.region.write(f.start * BLOCK_SIZE, &[0; 28]).unwrap();
        assert!(f.plan().unwrap().extents().is_empty());
    }

    #[test]
    fn allocation_repair_old_metadata_first_region_magic_rejects_without_mutation() {
        let mut f = Fixture::new(BlockKind::ObjectData, 0);
        f.metas[f.start + 2] = f.active;
        f.region.write(0, &0x5452_4733u32.to_le_bytes()).unwrap();
        let before = f.region.read(0, f.region.view().bytes_len()).unwrap();
        assert!(f.plan().is_err());
        assert_eq!(
            f.region.read(0, f.region.view().bytes_len()).unwrap(),
            before
        );
    }

    #[test]
    fn allocation_repair_late_bad_candidate_rejects_the_entire_plan() {
        let mut f = Fixture::new(BlockKind::ObjectData, 0);
        f.metas[f.start + 1] = f.active;
        assert_eq!(f.plan().unwrap().actions().count(), 2);
        let late = f.start + 4;
        let active = BlockMeta::active(BlockKind::ObjectData, 0, 0x4000_000a, late as u32, 3);
        f.metas[late + 2] = active;
        // This second suffix-only candidate has a coherent but wrong owner in
        // its empty header. Earlier valid actions must never reach the caller.
        f.region
            .write(
                late * BLOCK_SIZE,
                &DataChunkHeader {
                    magic: DATA_CHUNK_MAGIC,
                    stream_id: 0x4000_000b,
                    chunk_seq: 0,
                    next_chunk: NO_NEXT_BLOCK,
                    chunk_blocks: 3,
                    tail_block_delta: 0,
                    tail_in_block: size_of::<DataChunkHeader>() as u32,
                }
                .as_bytes(),
            )
            .unwrap();
        let before = f.region.read(0, f.region.view().bytes_len()).unwrap();
        assert!(f.plan().is_err());
        assert_eq!(
            f.region.read(0, f.region.view().bytes_len()).unwrap(),
            before
        );
    }

    #[test]
    fn allocation_repair_persisted_predecessor_link_to_partial_successor_rejects() {
        let mut f = Fixture::new(BlockKind::ObjectData, 0);
        f.metas[f.start + 2] = f.active;
        let source = f.start + 3;
        f.metas[source] = BlockMeta::active(BlockKind::Log, 0, 10, source as u32, 1);
        f.region
            .write(
                source * BLOCK_SIZE,
                &LogBlockHeader {
                    magic: LOG_BLOCK_MAGIC,
                    stream_id: 10,
                    block_seq: 0,
                    next_block: f.start as u32,
                    entry_count: 1,
                }
                .as_bytes(),
            )
            .unwrap();
        assert!(f.plan().unwrap_err().to_string().contains("linked before"));
    }

    #[test]
    fn allocation_repair_retry_each_repair_prefix_is_monotone_and_idempotent() {
        let mut f = Fixture::new(BlockKind::ObjectData, 4);
        f.metas[f.start..f.start + 3].fill(BlockMeta {
            state: BlockState::Retired as u8,
            generation: 3,
            ..f.active
        });
        f.metas[f.start + 2] = f.active;
        let first = f.plan().unwrap();
        let expected = first.projected_metas().to_vec();
        let actions = first.actions().collect::<Vec<_>>();
        for cut in 0..=actions.len() {
            let mut persisted = f.metas.clone();
            for &(block, new) in &actions[..cut] {
                persisted[block] = new;
            }
            let retry = plan(&f.region.view(), &persisted, f.reserved).unwrap();
            assert_eq!(retry.projected_metas(), expected);
            assert_eq!(retry.actions().count(), actions.len() - cut);
        }
    }

    #[test]
    fn allocation_repair_cross_identity_all_legal_geometries_masks_and_retries() {
        for count in [1u32, 3] {
            for old_kind in [BlockKind::Log, BlockKind::ObjectData, BlockKind::LinearUndo] {
                if old_kind == BlockKind::Log && count != 1 {
                    continue;
                }
                for new_kind in [BlockKind::Log, BlockKind::ObjectData, BlockKind::LinearUndo] {
                    if new_kind == BlockKind::Log && count != 1 {
                        continue;
                    }
                    for owner in [9, 10] {
                        for mask in 0..(1u8 << count) {
                            let mut f = Fixture::with_count(new_kind, 3, count);
                            let old_owner = match old_kind {
                                BlockKind::Log => owner,
                                BlockKind::ObjectData => 0x4000_0000 | owner,
                                BlockKind::LinearUndo => 0x8000_0000 | owner,
                                _ => unreachable!(),
                            };
                            let old = BlockMeta {
                                state: BlockState::Retired as u8,
                                kind: old_kind as u8,
                                generation: 2,
                                owner_thread: old_owner,
                                ..f.active
                            };
                            for span in 0..count as usize {
                                f.metas[f.start + span] = if mask & (1 << span) != 0 {
                                    f.active
                                } else {
                                    old
                                };
                            }
                            let result = f.plan().unwrap();
                            if mask == 0 {
                                assert!(result.extents().is_empty());
                                assert_eq!(result.projected_metas(), f.metas);
                                continue;
                            }
                            assert!(
                                result.projected_metas()[f.start..f.start + count as usize]
                                    .iter()
                                    .all(|m| *m == f.active)
                            );
                            let actions = result.actions().collect::<Vec<_>>();
                            assert_eq!(actions.len(), count as usize - mask.count_ones() as usize);
                            for cut in 0..=actions.len() {
                                let mut persisted = f.metas.clone();
                                for &(block, new) in &actions[..cut] {
                                    persisted[block] = new;
                                }
                                let retried =
                                    plan(&f.region.view(), &persisted, f.reserved).unwrap();
                                assert_eq!(retried.projected_metas(), result.projected_metas());
                                assert_eq!(retried.actions().count(), actions.len() - cut);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn allocation_repair_cross_identity_requires_one_old_identity_and_no_hybrid() {
        for fault in 0..8 {
            let mut f = Fixture::new(BlockKind::ObjectData, 3);
            let old = BlockMeta {
                state: BlockState::Retired as u8,
                kind: BlockKind::LinearUndo as u8,
                generation: 2,
                owner_thread: 0x8000_000a,
                ..f.active
            };
            f.metas[f.start..f.start + 3].fill(old);
            f.metas[f.start + 2] = f.active;
            let bad = &mut f.metas[f.start];
            match fault {
                0 => bad.owner_thread ^= 1,
                1 => bad.kind = BlockKind::ObjectData as u8,
                2 => bad.generation = 1,
                3 => bad.chunk_blocks = 2,
                4 => bad.state = BlockState::Sealed as u8,
                5 => {
                    *bad = BlockMeta {
                        generation: 3,
                        ..BlockMeta::free()
                    }
                }
                6 => bad.reserved0 = 1,
                _ => {
                    f.metas[f.start..f.start + 2].fill(BlockMeta {
                        kind: BlockKind::Log as u8,
                        ..old
                    });
                }
            }
            assert!(f.plan().is_err(), "cross-identity fault {fault}");
        }
    }

    #[test]
    fn allocation_repair_sealed_only_late_extent_rejects_before_earlier_actions() {
        for sealed_span in [0, 2] {
            let mut f = Fixture::new(BlockKind::ObjectData, 0);
            f.metas[f.start + 2] = f.active;
            assert_eq!(f.plan().unwrap().actions().count(), 2);
            let late = f.start + 4;
            f.metas[late + sealed_span] = BlockMeta {
                state: BlockState::Sealed as u8,
                ..BlockMeta::active(BlockKind::ObjectData, 0, 0x4000_000a, late as u32, 3)
            };
            let before = f.region.read(0, f.region.view().bytes_len()).unwrap();
            assert!(f.plan().unwrap_err().to_string().contains("Sealed extent"));
            assert_eq!(
                f.region.read(0, f.region.view().bytes_len()).unwrap(),
                before
            );
        }
    }

    #[test]
    fn allocation_repair_sealed_retirement_and_completed_orphan_free_remain_valid() {
        let mut f = Fixture::new(BlockKind::ObjectData, 2);
        let sealed = BlockMeta {
            state: BlockState::Sealed as u8,
            ..f.active
        };
        f.metas[f.start..f.start + 3].fill(sealed);
        f.metas[f.start + 1].state = BlockState::Retired as u8;
        let allocation = f.plan().unwrap();
        assert!(allocation.extents().is_empty());
        assert_eq!(allocation.projected_metas(), f.metas);
        let retirement = retirement_repair::plan(allocation.projected_metas(), f.reserved).unwrap();
        assert_eq!(
            retirement,
            vec![BlockMeta {
                state: BlockState::Retired as u8,
                ..f.active
            }]
        );
        // Completed orphan cleanup leaves canonical Free metadata at its
        // consumed generation. Stale header bytes supply no allocation anchor.
        f.metas[f.start..f.start + 3].fill(BlockMeta {
            generation: 2,
            ..BlockMeta::free()
        });
        let mut header = f.region.data_chunk_header(f.start as u32).unwrap();
        header.tail_in_block += 8;
        f.region
            .write(f.start * BLOCK_SIZE, &header.as_bytes())
            .unwrap();
        let allocation = f.plan().unwrap();
        assert!(allocation.extents().is_empty());
        assert_eq!(allocation.projected_metas(), f.metas);
    }
}
