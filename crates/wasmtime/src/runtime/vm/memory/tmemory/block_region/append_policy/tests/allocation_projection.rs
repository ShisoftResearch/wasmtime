//! A valid partial candidate must not cause I/O before installed-policy checks.
use super::*;

#[test]
fn append_policy_allocation_projection_validates_required_tail_before_repair_io() {
    for corrupt_required in [false, true] {
        let (_dir, mut region, bundle, tail) = closed_fixture(true);
        install(&mut region, bundle);
        let start = (reserved_metadata_blocks(region.num_blocks()).unwrap()
            ..region.num_blocks() - 2)
            .find(|start| {
                region.block_metas[*start..*start + 3]
                    .iter()
                    .all(|m| *m == BlockMeta::free())
            })
            .expect("fixture lacks three fresh blocks");
        let active = BlockMeta::active(BlockKind::ObjectData, 0, 0x4000_0007, start as u32, 3);
        let header = DataChunkHeader {
            magic: DATA_CHUNK_MAGIC,
            stream_id: active.owner_thread,
            chunk_seq: 1,
            next_chunk: NO_NEXT_BLOCK,
            chunk_blocks: 3,
            tail_block_delta: 0,
            tail_in_block: size_of::<DataChunkHeader>() as u32,
        };
        // Explicit persisted-image cut: fresh header was fenced, only the first
        // Active metadata cell survived. No body or LP was published.
        region
            .write(start * BLOCK_SIZE, &header.as_bytes())
            .unwrap();
        let offset = region.block_meta_offset(start).unwrap();
        region.write(offset, &active.as_bytes()).unwrap();
        if corrupt_required {
            let tail = tail.unwrap();
            let mut meta = region.block_meta(tail).unwrap();
            meta.generation += 1;
            let offset = region.block_meta_offset(tail as usize).unwrap();
            region.write(offset, &meta.as_bytes()).unwrap();
        }
        region.flush(0, region.view().bytes_len()).unwrap();
        region.fence().unwrap();
        let before = region.read(0, region.view().bytes_len()).unwrap();
        if corrupt_required {
            {
                let _measurement = io_measurement::begin();
                let error = region.refresh_from_image().unwrap_err();
                assert!(error.to_string().contains("certified"), "{error}");
                let observed = io_measurement::snapshot();
                assert_eq!(observed.write_attempted_calls, 0);
                assert_eq!(observed.flush_attempted_calls, 0);
                assert_eq!(observed.fence_data_attempted_calls, 0);
                assert_eq!(observed.fence_all_attempted_calls, 0);
            }
            assert_eq!(region.read(0, region.view().bytes_len()).unwrap(), before);
        } else {
            region.refresh_from_image().unwrap();
            for block in start..start + 3 {
                assert_eq!(region.current_block_meta(block as u32).unwrap(), active);
            }
            ControlPhysicalInventory::scan(&region.view(), 0).unwrap();
        }
    }
}
