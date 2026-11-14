use super::*;
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, MappedGcReadBackend};

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let directory = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("cursor"), 64).unwrap();
    (directory, region)
}

#[test]
fn physical_cursor_matches_inventory_across_single_unit_and_drain_budgets() {
    let (_directory, mut region) = fixture();
    for stream in [7, crate::runtime::transaction::PAGED_GC_STREAM] {
        region.alloc_log_block(stream, 1).unwrap();
        region.alloc_log_block(stream, 0).unwrap();
        region
            .alloc_data_chunk(0x4000_0000 | stream, 4, 3 * BLOCK_SIZE + 64)
            .unwrap();
        region
            .alloc_data_chunk(0x4000_0000 | stream, 2, 64)
            .unwrap();
    }
    let expected = PhysicalInventory::scan(&region.view(), 2).unwrap();
    for budget in [
        ReadBudget { work: 1, bytes: 1 },
        ReadBudget { work: 1, bytes: 56 },
        ReadBudget {
            work: 1,
            bytes: 128,
        },
        ReadBudget {
            work: 3,
            bytes: 256,
        },
        ReadBudget {
            work: u64::MAX,
            bytes: u64::MAX,
        },
    ] {
        let mut cursor = PhysicalInventoryCursor::new(2);
        let mut units = 0;
        loop {
            let progress = cursor.step(&region.view(), budget).unwrap();
            assert!(progress.work <= budget.work && progress.bytes <= budget.bytes);
            assert!(progress.work > 0 || progress.complete);
            units += progress.work;
            if progress.complete {
                break;
            }
        }
        // One operation cannot hide a multi-block extent or the final ordering.
        assert!(units > region.view().num_blocks() as u64);
        let actual = cursor.finish().unwrap();
        assert_eq!(actual.scope, expected.scope);
        assert_eq!(actual.streams.len(), expected.streams.len());
        for (id, before) in &expected.streams {
            let after = &actual.streams[id];
            let logs = |stream: &PhysicalStream| {
                stream
                    .logs
                    .iter()
                    .map(|log| (log.block, log.generation, log.sequence))
                    .collect::<Vec<_>>()
            };
            assert_eq!(logs(after), logs(before));
            assert_eq!(after.object_chunks, before.object_chunks);
            assert_eq!(after.undo_chunks, before.undo_chunks);
            assert_eq!(
                (
                    after.next_log_sequence,
                    after.next_object_sequence,
                    after.next_undo_sequence
                ),
                (
                    before.next_log_sequence,
                    before.next_object_sequence,
                    before.next_undo_sequence
                )
            );
        }
    }
}

#[test]
fn physical_cursor_insufficient_budget_and_unfinished_result_grant_no_inventory() {
    let (_directory, region) = fixture();
    let mut cursor = PhysicalInventoryCursor::new(0);
    assert_eq!(
        cursor
            .step(
                &region.view(),
                ReadBudget {
                    work: 0,
                    bytes: u64::MAX
                }
            )
            .unwrap(),
        PhysicalInventoryProgress::default()
    );
    assert!(cursor.finish().is_err());
    let mut cursor = PhysicalInventoryCursor::new(0);
    assert!(
        cursor
            .step(&region.view(), ReadBudget { work: 1, bytes: 0 })
            .is_err()
    );
    assert!(cursor.finish().is_err());
}

#[test]
fn physical_cursor_late_extent_corruption_and_duplicate_sequence_poison_result() {
    for duplicate in [false, true] {
        let (_directory, mut region) = fixture();
        if duplicate {
            region.alloc_log_block(7, 0).unwrap();
            region.alloc_log_block(7, 0).unwrap();
        } else {
            let first = region
                .alloc_data_chunk(0x4000_0007, 0, 3 * BLOCK_SIZE + 64)
                .unwrap();
            let mut meta = region.view().block_meta(first + 2).unwrap();
            meta.generation += 1;
            region
                .corrupt_block_meta_for_test(first as usize + 2, meta)
                .unwrap();
        }
        let mut cursor = PhysicalInventoryCursor::new(0);
        let budget = ReadBudget {
            work: 1,
            bytes: 128,
        };
        let mut successful = 0;
        loop {
            match cursor.step(&region.view(), budget) {
                Err(_) => break,
                Ok(progress) => {
                    assert!(!progress.complete);
                    successful += 1;
                }
            }
        }
        assert!(successful > 1);
        assert!(cursor.step(&region.view(), budget).is_err());
        assert!(cursor.finish().is_err());
    }
}

#[test]
fn physical_cursor_rejects_changed_backing_between_partial_header_steps() {
    let (_directory, region) = fixture();
    let (_other_directory, other) = fixture();
    let mut cursor = PhysicalInventoryCursor::new(0);
    let budget = ReadBudget { work: 1, bytes: 1 };
    assert!(!cursor.step(&region.view(), budget).unwrap().complete);
    assert!(cursor.step(&other.view(), budget).is_err());
    assert!(cursor.finish().is_err());
}

fn log_only_inventory(
    region: &FileBackedMemoryBlockRegion,
    budget: ReadBudget,
) -> Result<PhysicalInventory> {
    let mut cursor = PhysicalInventoryCursor::log_only(3);
    loop {
        let progress = cursor.step(&region.view(), budget)?;
        assert!(progress.bytes <= budget.bytes && progress.work <= budget.work);
        assert!(progress.work > 0 || progress.complete);
        if progress.complete {
            return cursor.finish();
        }
    }
}

#[test]
fn log_only_matches_bootstrap_without_reading_data_or_unrelated_log_headers() {
    use super::super::super::{GC_CARRIER_STREAM, GC_CONTROL_STREAM, attempts};

    let (_directory, mut region) = fixture();
    // Ordinary allocation must precede unselected control-header construction;
    // production append policy correctly rejects later unsealed fallback.
    let unrelated = region.alloc_log_block(7, 0).unwrap();
    let data = region
        .alloc_data_chunk(0x4000_0007, 0, 3 * BLOCK_SIZE + 64)
        .unwrap();
    for stream in [GC_CONTROL_STREAM, GC_CARRIER_STREAM] {
        region.alloc_log_block(stream, 8).unwrap();
        region.alloc_log_block(stream, 2).unwrap();
    }
    // Both would fail if bootstrap inspected their headers. Data span identity
    // is also deliberately inconsistent, but every BlockMeta remains decodable.
    region
        .write(unrelated as usize * BLOCK_SIZE, &[0; 4])
        .unwrap();
    region.write(data as usize * BLOCK_SIZE, &[0; 4]).unwrap();
    let mut meta = region.view().block_meta(data + 1).unwrap();
    meta.generation += 1;
    region
        .corrupt_block_meta_for_test(data as usize + 1, meta)
        .unwrap();
    assert!(PhysicalInventory::scan(&region.view(), 3).is_err());
    let expected = attempts::inventory(&region.view(), 3).unwrap();
    assert_eq!(expected.streams.len(), 2);
    for bytes in [1, 56, u64::MAX] {
        let actual = log_only_inventory(&region, ReadBudget { bytes, work: 1 }).unwrap();
        assert_eq!(actual.scope, expected.scope);
        assert_eq!(actual.streams.len(), expected.streams.len());
        for (id, stream) in &expected.streams {
            let result = &actual.streams[id];
            let logs = |stream: &PhysicalStream| {
                stream
                    .logs
                    .iter()
                    .map(|log| (log.block, log.generation, log.sequence))
                    .collect::<Vec<_>>()
            };
            assert_eq!(logs(result), logs(stream));
            assert_eq!(result.next_log_sequence, stream.next_log_sequence);
            assert!(result.object_chunks.is_empty() && result.undo_chunks.is_empty());
            assert_eq!(
                (result.next_object_sequence, result.next_undo_sequence),
                (0, 0)
            );
        }
    }
    let drained = log_only_inventory(
        &region,
        ReadBudget {
            bytes: u64::MAX,
            work: u64::MAX,
        },
    )
    .unwrap();
    assert_eq!(drained.streams.len(), expected.streams.len());
}

#[test]
fn log_only_matches_bootstrap_rejection_of_matching_header_and_metadata_faults() {
    use super::super::super::{GC_CONTROL_STREAM, attempts};

    for fault in 0..7 {
        let (_directory, mut region) = fixture();
        let block = region.alloc_log_block(GC_CONTROL_STREAM, 0).unwrap();
        match fault {
            0 => {
                region.alloc_log_block(GC_CONTROL_STREAM, 0).unwrap();
            }
            1..=4 => {
                let mut header = region.log_block_header(block).unwrap();
                match fault {
                    1 => header.magic = 0,
                    2 => header.stream_id = 7,
                    3 => header.entry_count = u32::MAX,
                    _ => header.block_seq = u32::MAX,
                }
                region
                    .write(block as usize * BLOCK_SIZE, &header.as_bytes())
                    .unwrap();
            }
            5 => {
                let mut meta = region.view().block_meta(block).unwrap();
                meta.chunk_start += 1;
                region
                    .corrupt_block_meta_for_test(block as usize, meta)
                    .unwrap();
            }
            _ => {
                // Every metadata descriptor must be decoded, including a free
                // block after the valid control log; corruption cannot be skipped.
                let header = RegionHeader::from_bytes(
                    region.view().read(0, size_of::<RegionHeader>()).unwrap(),
                )
                .unwrap();
                let offset = header.block_table_start_block as usize * BLOCK_SIZE
                    + (region.view().num_blocks() - 1) * BlockMeta::BYTE_LEN;
                region.write(offset, &[0xff]).unwrap();
            }
        }
        // The production reader decodes metadata from the mapped source rather
        // than the writer's cached BlockMeta array, including raw corruption.
        let reader = MappedGcReadBackend::from_view(&region.view()).unwrap();
        assert!(
            attempts::inventory(&BlockRegionBackendView::new(&reader), 3).is_err(),
            "fault {fault}"
        );
        for bytes in [1, 56, u64::MAX] {
            assert!(
                log_only_inventory(&region, ReadBudget { bytes, work: 1 }).is_err(),
                "fault {fault}, bytes {bytes}"
            );
        }
    }
}
