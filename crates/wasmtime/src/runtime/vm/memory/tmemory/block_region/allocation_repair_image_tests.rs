//! Global failure must precede repair of an otherwise valid earlier extent.
//! Images represent independent coherent metadata-record persistence choices.
use super::*;

fn set_meta(region: &FileBackedMemoryBlockRegion, bytes: &mut [u8], at: usize, meta: BlockMeta) {
    let offset = region.block_meta_offset(at).unwrap();
    bytes[offset..offset + BlockMeta::BYTE_LEN].copy_from_slice(&meta.as_bytes());
}

fn set_header(bytes: &mut [u8], start: usize, stream: u32, sequence: u32, nonempty: bool) {
    let header = DataChunkHeader {
        magic: DATA_CHUNK_MAGIC,
        stream_id: stream,
        chunk_seq: sequence,
        next_chunk: NO_NEXT_BLOCK,
        chunk_blocks: 3,
        tail_block_delta: 0,
        tail_in_block: (size_of::<DataChunkHeader>() + usize::from(nonempty) * 24) as u32,
    };
    let offset = start * BLOCK_SIZE;
    bytes[offset..offset + size_of::<DataChunkHeader>()].copy_from_slice(&header.as_bytes());
}

#[test]
fn allocation_repair_images_global_conflicts_reject_before_earlier_repair_writes() -> Result<()> {
    let (_directory, region, _selected) = selected_known_fixture();
    let start = (reserved_metadata_blocks(region.num_blocks())?..region.num_blocks() - 8)
        .find(|start| {
            region.block_metas[*start..*start + 8]
                .iter()
                .all(|m| *m == BlockMeta::free())
        })
        .context("fixture lacks two disjoint candidate extents")?;
    let snapshots = tempfile::tempdir()?;
    let stream = 0x4000_0000 | GC_CARRIER_STREAM;
    let sequence = region.streams[&stream].next_data_chunk_seq;
    for conflict in [
        "owner",
        "generation",
        "extent",
        "kind",
        "sealed",
        "sealed-only",
        "mixed",
        "nonempty",
        "neighbor",
    ] {
        let mut bytes = region.read(0, region.view().bytes_len())?;
        let first = BlockMeta::active(BlockKind::ObjectData, 0, stream, start as u32, 3);
        set_header(&mut bytes, start, stream, sequence, false);
        set_meta(&region, &mut bytes, start, first);
        // This earlier candidate can be repaired in isolation.
        let later = start + 5;
        let active = BlockMeta::active(BlockKind::ObjectData, 7, stream, later as u32, 3);
        let free = BlockMeta {
            generation: 7,
            ..BlockMeta::free()
        };
        set_header(
            &mut bytes,
            later,
            stream,
            sequence + 1,
            conflict == "nonempty",
        );
        set_meta(&region, &mut bytes, later, active);
        set_meta(&region, &mut bytes, later + 1, free);
        set_meta(&region, &mut bytes, later + 2, free);
        if conflict == "sealed-only" {
            set_meta(
                &region,
                &mut bytes,
                later,
                BlockMeta {
                    state: BlockState::Sealed as u8,
                    ..active
                },
            );
        }
        let bad = match conflict {
            "owner" => BlockMeta {
                owner_thread: stream + 1,
                ..active
            },
            "generation" => BlockMeta {
                generation: 8,
                ..free
            },
            "extent" => BlockMeta {
                chunk_blocks: 4,
                ..active
            },
            "kind" => BlockMeta {
                kind: BlockKind::LinearUndo as u8,
                ..active
            },
            "sealed" => BlockMeta {
                state: BlockState::Sealed as u8,
                ..active
            },
            "mixed" => BlockMeta {
                state: BlockState::Retired as u8,
                generation: 6,
                ..active
            },
            "neighbor" => {
                BlockMeta::active(BlockKind::ObjectData, 7, stream, (later + 2) as u32, 2)
            }
            "nonempty" | "sealed-only" => free,
            _ => unreachable!(),
        };
        set_meta(&region, &mut bytes, later + 2, bad);
        let path = snapshots.path().join(conflict);
        std::fs::write(&path, &bytes)?;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)?
            .sync_all()?;
        {
            let _measurement = io_measurement::begin();
            let result = FileBackedMemoryBlockRegion::open_for_test(&path);
            assert!(result.is_err(), "accepted conflicting {conflict} extent");
            let observed = io_measurement::snapshot();
            assert_eq!(observed.write_attempted_calls, 0, "{conflict}");
            assert_eq!(observed.flush_attempted_calls, 0, "{conflict}");
            assert_eq!(observed.fence_all_attempted_calls, 0, "{conflict}");
            assert_eq!(observed.fence_data_attempted_calls, 0, "{conflict}");
        }
        assert_eq!(
            std::fs::read(path)?,
            bytes,
            "mutated rejected {conflict} image"
        );
    }
    Ok(())
}

#[test]
fn allocation_repair_images_previous_allocator_format_rejected_before_writes() -> Result<()> {
    let (_directory, region, _selected) = selected_known_fixture();
    let mut bytes = region.read(0, region.view().bytes_len())?;
    // TRG3 did not establish header-before-Active / LP-before-count ordering.
    bytes[..4].copy_from_slice(&0x5452_4733u32.to_le_bytes());
    let snapshots = tempfile::tempdir()?;
    let path = snapshots.path().join("previous-format");
    std::fs::write(&path, &bytes)?;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)?
        .sync_all()?;
    {
        let _measurement = io_measurement::begin();
        let error = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap_err();
        assert!(error.to_string().contains("magic"), "{error}");
        let observed = io_measurement::snapshot();
        assert_eq!(observed.write_attempted_calls, 0);
        assert_eq!(observed.flush_attempted_calls, 0);
        assert_eq!(observed.fence_all_attempted_calls, 0);
        assert_eq!(observed.fence_data_attempted_calls, 0);
    }
    assert_eq!(std::fs::read(path)?, bytes);
    Ok(())
}
