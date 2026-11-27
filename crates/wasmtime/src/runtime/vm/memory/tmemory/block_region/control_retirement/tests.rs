use super::*;

fn fixture(
    kind: BlockKind,
    blocks: u32,
) -> Result<(
    tempfile::TempDir,
    FileBackedMemoryBlockRegion,
    SourceKey,
    u32,
)> {
    let directory = tempfile::tempdir()?;
    let mut native =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("retire"), 64)?;
    let owner = match kind {
        BlockKind::Log => 7,
        BlockKind::ObjectData => 0x4000_0007,
        BlockKind::LinearUndo => 0x8000_0007,
        _ => unreachable!(),
    };
    let chunk = if kind == BlockKind::Log {
        native.alloc_log_block(owner, 0)?
    } else {
        native.alloc_data_chunk_for_kind(owner, 0, kind, (blocks as usize - 1) * BLOCK_SIZE + 1)?
    };
    native.flush(0, native.view().bytes_len())?;
    native.fence()?;
    let meta = native.current_block_meta(chunk)?;
    let incarnation = native.storage_incarnation()?;
    // This is a deliberately non-current prefix extent, not a writable tail.
    native.streams.remove(&owner);
    Ok((
        directory,
        native,
        SourceKey {
            incarnation_high: incarnation.high,
            incarnation_low: incarnation.low,
            region: 9,
            chunk,
            span_blocks: meta.chunk_blocks,
            generation: meta.generation,
        },
        owner,
    ))
}

#[test]
fn control_retirement_all_kinds_and_uniform_retired_retry_refence_without_writes() -> Result<()> {
    for kind in [BlockKind::Log, BlockKind::ObjectData, BlockKind::LinearUndo] {
        let (_directory, mut native, key, owner) = fixture(kind, 1)?;
        assert!(PersistentGcRegion::retire_control_extent(
            &mut native,
            key,
            kind,
            owner
        )?);
        let _run = io_measurement::begin();
        assert!(PersistentGcRegion::retire_control_extent(
            &mut native,
            key,
            kind,
            owner
        )?);
        let seen = io_measurement::snapshot();
        assert_eq!(seen.write_attempted_calls, 0);
        assert_eq!(seen.flush_attempted_calls, 1);
        assert_eq!(seen.fence_data_attempted_calls, 1);
    }
    Ok(())
}

#[test]
fn control_retirement_mixed_seventeen_span_completes_and_late_conflict_has_no_effects() -> Result<()>
{
    for corrupt in [false, true] {
        let (_directory, mut native, key, owner) = fixture(BlockKind::ObjectData, 17)?;
        assert_eq!(key.span_blocks, 17);
        let mut head = native.current_block_meta(key.chunk)?;
        head.state = BlockState::Retired as u8;
        native.write_block_meta(key.chunk as usize, head)?;
        let late = key.chunk + 16;
        let mut last = native.current_block_meta(late)?;
        if corrupt {
            last.generation += 1;
        } else {
            last.state = BlockState::Sealed as u8;
        }
        native.write_block_meta(late as usize, last)?;
        let before = native.read(0, native.view().bytes_len())?;
        let _run = io_measurement::begin();
        let result = PersistentGcRegion::retire_control_extent(
            &mut native,
            key,
            BlockKind::ObjectData,
            owner,
        );
        if corrupt {
            assert!(result.is_err());
            let seen = io_measurement::snapshot();
            assert_eq!(seen.write_attempted_calls, 0);
            assert_eq!(seen.flush_attempted_calls, 0);
            assert_eq!(seen.fence_data_attempted_calls, 0);
            assert_eq!(native.read(0, native.view().bytes_len())?, before);
        } else {
            assert!(result?);
            for block in key.chunk..key.chunk + key.span_blocks {
                assert_eq!(
                    native.current_block_meta(block)?.state()?,
                    BlockState::Retired
                );
            }
        }
    }
    Ok(())
}

#[test]
fn control_retirement_writable_tail_refused_and_reused_identity_errors_before_io() -> Result<()> {
    let (_directory, mut native, key, owner) = fixture(BlockKind::LinearUndo, 1)?;
    native
        .streams
        .entry(owner)
        .or_default()
        .current_data_chunk_start = Some(key.chunk);
    let _run = io_measurement::begin();
    assert!(!PersistentGcRegion::retire_control_extent(
        &mut native,
        key,
        BlockKind::LinearUndo,
        owner
    )?);
    for (mut wrong, wrong_kind, wrong_owner) in [
        (key, BlockKind::ObjectData, owner),
        (key, BlockKind::LinearUndo, owner + 1),
        (
            SourceKey {
                generation: key.generation + 1,
                ..key
            },
            BlockKind::LinearUndo,
            owner,
        ),
        (
            SourceKey {
                span_blocks: key.span_blocks + 1,
                ..key
            },
            BlockKind::LinearUndo,
            owner,
        ),
    ] {
        assert!(
            PersistentGcRegion::retire_control_extent(&mut native, wrong, wrong_kind, wrong_owner)
                .is_err()
        );
        wrong.incarnation_low ^= 1;
        assert!(
            PersistentGcRegion::retire_control_extent(&mut native, wrong, wrong_kind, wrong_owner)
                .is_err()
        );
    }
    let seen = io_measurement::snapshot();
    assert_eq!(seen.write_attempted_calls, 0);
    assert_eq!(seen.flush_attempted_calls, 0);
    assert_eq!(seen.fence_data_attempted_calls, 0);
    Ok(())
}

#[test]
fn control_retirement_failed_fence_uniform_dirty_retired_retry_requires_new_fence() -> Result<()> {
    let (_directory, mut native, key, owner) = fixture(BlockKind::ObjectData, 1)?;
    {
        let _fault = inject_mapping_io_fault(
            native.storage_coordination_key()?,
            MappingIoFaultKind::FenceData,
            1,
            MappingIoFaultTiming::Before,
        );
        assert!(
            PersistentGcRegion::retire_control_extent(
                &mut native,
                key,
                BlockKind::ObjectData,
                owner
            )
            .is_err()
        );
    }
    assert_eq!(
        native.current_block_meta(key.chunk)?.state()?,
        BlockState::Retired
    );
    // A failed durability acknowledgment never made the allocator entry free.
    assert_eq!(native.block_entries[key.chunk as usize].used, 1);
    let _run = io_measurement::begin();
    assert!(PersistentGcRegion::retire_control_extent(
        &mut native,
        key,
        BlockKind::ObjectData,
        owner
    )?);
    let seen = io_measurement::snapshot();
    assert_eq!(seen.write_attempted_calls, 0);
    assert_eq!(seen.flush_attempted_calls, 1);
    assert_eq!(seen.fence_data_attempted_calls, 1);
    assert_eq!(native.block_entries[key.chunk as usize].used, 0);
    Ok(())
}

/// The linear-image retirement retry re-establishes durability like the
/// control path above: a first attempt whose metadata flush fails leaves the
/// Retired gates in the cache only, so the retry must flush and fence them
/// again before it reports the chunk retired.
#[test]
fn linear_image_retirement_failed_flush_retry_writes_back_and_fences() -> Result<()> {
    let (_directory, mut native, key, _owner) = fixture(BlockKind::LinearUndo, 1)?;
    {
        let _fault = inject_mapping_io_fault(
            native.storage_coordination_key()?,
            MappingIoFaultKind::Flush,
            1,
            MappingIoFaultTiming::Before,
        );
        assert!(
            native
                .retire_linear_undo_chunk_generation(key.chunk, key.generation)
                .is_err()
        );
    }
    assert_eq!(
        native.current_block_meta(key.chunk)?.state()?,
        BlockState::Retired
    );
    let _run = io_measurement::begin();
    assert!(native.retire_linear_undo_chunk_generation(key.chunk, key.generation)?);
    let seen = io_measurement::snapshot();
    assert_eq!(seen.write_attempted_calls, 0);
    assert_eq!(seen.flush_attempted_calls, 1, "{seen:?}");
    assert_eq!(seen.flush_successful_calls, 1, "{seen:?}");
    assert_eq!(seen.fence_data_attempted_calls, 1, "{seen:?}");
    Ok(())
}
