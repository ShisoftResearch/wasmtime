//! Actual-file checks for forgetting across zero-record PGC successor extents.
//! Faults deliberately modify image bytes, not production append admission.
use super::super::empty_pgc::check_no_new_pgc_dependencies;
use super::*;
use crate::runtime::vm::block_region::{BLOCK_SIZE, PersistentGcRegion};

fn fixture_with_empty_pgc(
    required_tail: bool,
) -> (
    tempfile::TempDir,
    FileBackedMemoryBlockRegion,
    ValidatedControlBundle,
    u32,
    u32,
) {
    fixture_with_empty_pgc_span(required_tail, false)
}
fn fixture_with_empty_pgc_span(
    required_tail: bool,
    large: bool,
) -> (
    tempfile::TempDir,
    FileBackedMemoryBlockRegion,
    ValidatedControlBundle,
    u32,
    u32,
) {
    let (dir, mut region) = fixture();
    region
        .force_gc_stream_rollover_for_test(PAGED_GC_STREAM, true, !large)
        .unwrap();
    if large {
        // Allocate a real multi-block span, then construct the explicitly empty
        // published-tail image before A. No LP ever refers to these payload bytes.
        let record = RecoveredGcRecord {
            stream_id: PAGED_GC_STREAM,
            txid: 1,
            epoch: 5,
            sequence: 1,
            payload: vec![0xa5; BLOCK_SIZE + 1],
        }
        .encode()
        .unwrap();
        let cursor = region.stream_cursor(0x4000_0000 | PAGED_GC_STREAM);
        let at = region.append_data_record(cursor, &record).unwrap();
        let mut header = region
            .view()
            .data_chunk_header(at.chunk_start_block)
            .unwrap();
        header.tail_block_delta = 0;
        header.tail_in_block = size_of::<DataChunkHeader>() as u32;
        region
            .write(
                at.chunk_start_block as usize * BLOCK_SIZE,
                &header.as_bytes(),
            )
            .unwrap();
        region.flush_data_chunk(at.chunk_start_block).unwrap();
        region.fence().unwrap();
    }
    let inventory = PhysicalInventory::scan(&region.view(), 0).unwrap();
    let physical = &inventory.streams[&PAGED_GC_STREAM];
    let log = physical.logs[0];
    let (&data_seq, &(data, _)) = physical.object_chunks.first_key_value().unwrap();
    assert_eq!(log.sequence, 0);
    assert_eq!(data_seq, 0);
    let mut values = payloads(&region);
    let ControlPayload::CaptureContract(contract) = &mut values[0] else {
        panic!()
    };
    contract.dependencies = CaptureDependencyPolicy::RetainImmutableLayouts;
    contract.streams.push(CapturedStream {
        scope: scope(&region),
        stream: PAGED_GC_STREAM,
        state: CapturedStreamState::SupersededPrefix(MaintenancePrefix {
            endpoint: CapturedEndpoint {
                last_log: None,
                next_log_sequence: 0,
                next_object_data_sequence: 0,
                next_undo_data_sequence: 0,
                application_commits: 0,
                next_txid: 1,
            },
            resume: if required_tail {
                MaintenanceResume::RequiredTail(ControlLogPosition {
                    block: log.block,
                    generation: log.generation,
                    sequence: 0,
                    entry: 0,
                })
            } else {
                MaintenanceResume::EmptyFrontier
            },
            replacement: MaintenanceReplacement::Pgc { through_epoch: 4 },
        }),
    });
    contract.streams.sort_by_key(|s| (s.scope, s.stream));
    publish(&mut region, values);
    let prior = read(&region).unwrap().unwrap();
    (dir, region, prior, log.block, data)
}
fn assert_readonly(
    dir: &tempfile::TempDir,
    region: &FileBackedMemoryBlockRegion,
    prior: &ValidatedControlBundle,
    accepted: bool,
) {
    let path = dir.path().join("semantic");
    let before = std::fs::read(&path).unwrap();
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let outcome = check_no_new_pgc_dependencies(prior, &reader);
    assert_eq!(outcome.is_ok(), accepted, "{outcome:?}");
    assert_eq!(std::fs::read(path).unwrap(), before);
}
#[test]
fn forgetting_accepts_exact_certified_empty_pgc_successors_without_writes() {
    let (dir, region, prior, _, _) = fixture_with_empty_pgc(true);
    assert_readonly(&dir, &region, &prior, true);
}
#[test]
fn forgetting_rejects_pending_or_final_pgc_lp_without_writes() {
    for required_tail in [false, true] {
        for final_bit in [0, 1] {
            let (dir, mut region, prior, log, data) = fixture_with_empty_pgc(required_tail);
            let mut entry = TxLogEntry::new(
                5,
                1,
                2 | final_bit,
                data,
                size_of::<DataChunkHeader>() as u32,
            );
            entry.set_role(TxLogEntryRole::Gc);
            entry
                .set_data_block_generation(region.view().block_meta(data).unwrap().generation)
                .unwrap();
            entry.seal_crc32();
            // Explicit wire fields, no unsafe native struct serialization.
            let mut bytes = entry.logical_id.to_le_bytes().to_vec();
            for field in [
                entry.version,
                entry.tx_meta,
                entry.data_block,
                entry.data_offset,
                entry.crc32,
                entry.entry_meta,
            ] {
                bytes.extend_from_slice(&field.to_le_bytes());
            }
            region
                .write(
                    log as usize * BLOCK_SIZE + size_of::<LogBlockHeader>(),
                    &bytes,
                )
                .unwrap();
            let mut header = region.view().log_block_header(log).unwrap();
            header.entry_count = 1;
            region
                .write(log as usize * BLOCK_SIZE, &header.as_bytes())
                .unwrap();
            region.flush_log_block(log).unwrap();
            region.fence().unwrap();
            assert_readonly(&dir, &region, &prior, false);
        }
    }
}
#[test]
fn forgetting_rejects_pgc_data_progress_links_and_later_sequences_without_writes() {
    for required_tail in [false, true] {
        for fault in 0..5 {
            let (dir, mut region, prior, log, data) = fixture_with_empty_pgc(required_tail);
            if fault < 3 {
                let mut header = region.view().data_chunk_header(data).unwrap();
                match fault {
                    0 => header.tail_in_block += 1,
                    1 => header.chunk_seq += 1,
                    _ => header.next_chunk = data,
                }
                region
                    .write(data as usize * BLOCK_SIZE, &header.as_bytes())
                    .unwrap();
                region.flush_data_chunk(data).unwrap();
            } else {
                let mut header = region.view().log_block_header(log).unwrap();
                if fault == 3 {
                    header.block_seq += 1;
                } else {
                    header.next_block = log;
                }
                region
                    .write(log as usize * BLOCK_SIZE, &header.as_bytes())
                    .unwrap();
                region.flush_log_block(log).unwrap();
            }
            region.fence().unwrap();
            assert_readonly(&dir, &region, &prior, false);
        }
    }
}
#[test]
fn forgetting_rejects_empty_pgc_extent_with_incoherent_interior_metadata() {
    for required_tail in [false, true] {
        let (dir, mut region, prior, _, data) = fixture_with_empty_pgc_span(required_tail, true);
        let meta = region.gc_block_meta(data).unwrap();
        assert!(
            meta.chunk_blocks > 1,
            "fixture must exercise full-span validation"
        );
        let interior = data + 1;
        let mut bad = region.gc_block_meta(interior).unwrap();
        bad.generation += 1;
        region.gc_write_block_meta(interior as usize, bad).unwrap();
        region
            .gc_flush_block_meta_range(interior as usize, 1)
            .unwrap();
        region.gc_fence().unwrap();
        assert_readonly(&dir, &region, &prior, false);
    }
}

#[test]
fn forgetting_accepts_empty_frontier_actual_successor_and_unpublished_data_bytes() {
    let (dir, mut region, prior, _, data) = fixture_with_empty_pgc(false);
    assert_readonly(&dir, &region, &prior, true);
    // Unadvanced data tail does not publish these deliberately nonzero bytes.
    region
        .write(
            data as usize * BLOCK_SIZE + size_of::<DataChunkHeader>(),
            &[0xa5; 64],
        )
        .unwrap();
    region.flush_data_chunk(data).unwrap();
    region.fence().unwrap();
    assert_readonly(&dir, &region, &prior, true);
}

#[test]
fn forgetting_rejects_second_empty_pgc_log_even_without_link() {
    for required_tail in [false, true] {
        let (dir, mut region, prior, log, _) = fixture_with_empty_pgc(required_tail);
        let spare = (0..region.view().num_blocks())
            .find(|b| {
                region.gc_block_meta(*b as u32).unwrap().state
                    == crate::runtime::vm::block_region::GcBlockMeta::free().state
            })
            .unwrap() as u32;
        // Explicit malformed-image injection, not a bypass in normal append.
        let mut meta = region.gc_block_meta(log).unwrap();
        meta.chunk_start = spare;
        meta.generation = region
            .gc_block_meta(spare)
            .unwrap()
            .generation
            .checked_add(1)
            .unwrap();
        let mut header = region.view().log_block_header(log).unwrap();
        header.block_seq += 1;
        region
            .write(spare as usize * BLOCK_SIZE, &header.as_bytes())
            .unwrap();
        region.gc_write_block_meta(spare as usize, meta).unwrap();
        region.gc_flush_block_meta_range(spare as usize, 1).unwrap();
        region.flush_log_block(spare).unwrap();
        region.fence().unwrap();
        assert_readonly(&dir, &region, &prior, false);
    }
}
