use super::*;

fn file() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let directory = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("copy"), 96).unwrap();
    (directory, region)
}

fn no_writes() {
    let measured = io_measurement::snapshot();
    assert_eq!(measured.write_attempted_calls, 0);
    assert_eq!(measured.flush_attempted_calls, 0);
    assert_eq!(measured.fence_data_attempted_calls, 0);
}

fn fill(region: &mut FileBackedMemoryBlockRegion, token: &mut RawCopyReservation) {
    while token.written < token.extent().len as usize {
        let at = token.written;
        let n = (token.extent().len as usize - at).min(4096);
        region.gc_write_copy_extent(token, at, &vec![7; n]).unwrap();
    }
}

#[test]
fn raw_copy_reservation_duplicate_rejects_and_live_refresh_preserves_claim() {
    let (_directory, mut region) = file();
    let mut token = region.gc_reserve_copy_extent(128).unwrap();
    let original = token.extent();
    {
        let _measurement = io_measurement::begin();
        assert!(region.gc_reserve_copy_extent(128).is_err());
        no_writes();
    }
    region
        .gc_write_copy_extent(&mut token, 0, &[7; 64])
        .unwrap();
    region.refresh_from_image().unwrap();
    assert_eq!(token.extent(), original);
    assert_eq!(token.written, 64);
    assert!(region.gc_reserve_copy_extent(128).is_err());
    region
        .gc_write_copy_extent(&mut token, 64, &[7; 64])
        .unwrap();
    region.gc_finish_copy_extent(token).unwrap();
    let next = region.gc_reserve_copy_extent(56).unwrap();
    assert_eq!(next.extent().chunk, original.chunk);
    assert_eq!(next.extent().offset, original.offset + original.len);
}

#[test]
fn raw_copy_reservation_drop_requires_successful_refresh_before_restart() {
    let (_directory, mut region) = file();
    let mut token = region.gc_reserve_copy_extent(128).unwrap();
    let original = token.extent();
    region
        .gc_write_copy_extent(&mut token, 0, &[7; 64])
        .unwrap();
    drop(token);
    {
        let _measurement = io_measurement::begin();
        assert!(region.gc_reserve_copy_extent(128).is_err());
        no_writes();
    }
    assert_eq!(
        region
            .chunk_tail_offset(region.data_chunk_header(original.chunk).unwrap())
            .unwrap(),
        original.offset as usize
    );
    region.refresh_from_image().unwrap();
    let restarted = region.gc_reserve_copy_extent(128).unwrap();
    assert_eq!(restarted.extent(), original);
}

#[test]
fn raw_copy_reservation_linked_head_rejects_reserve_without_mutation_then_adopts_successor() {
    let (directory, mut region) = file();
    let token = region.gc_reserve_copy_extent(64).unwrap();
    let old = token.extent();
    drop(token);
    region.refresh_from_image().unwrap();
    let mut writer =
        FileBackedMemoryBlockRegion::open_for_test(&directory.path().join("copy")).unwrap();
    let successor = writer.alloc_data_chunk(COPY_DATA_STREAM, 1, 64).unwrap();
    let mut header = writer.data_chunk_header(old.chunk).unwrap();
    header.next_chunk = successor;
    writer.write_data_chunk_header(old.chunk, header).unwrap();
    writer.flush_data_chunk(old.chunk).unwrap();
    writer.flush_data_chunk(successor).unwrap();
    writer.fence().unwrap();
    let streams = region.streams.clone();
    {
        let _measurement = io_measurement::begin();
        assert!(region.gc_reserve_copy_extent(64).is_err());
        no_writes();
    }
    assert_eq!(region.streams, streams);
    region.refresh_from_image().unwrap();
    assert_eq!(
        region.gc_reserve_copy_extent(64).unwrap().extent().chunk,
        successor
    );
}

#[test]
fn raw_copy_reservation_late_span_change_fails_before_first_write_and_refresh_cannot_reopen() {
    let (directory, mut region) = file();
    let mut token = region
        .gc_reserve_copy_extent((16 * BLOCK_SIZE + 1) as u32)
        .unwrap();
    let extent = token.extent();
    let head = region.current_block_meta(extent.chunk).unwrap();
    assert_eq!(head.chunk_blocks, 17);
    let late = extent.chunk as usize + 16;
    let mut writer =
        FileBackedMemoryBlockRegion::open_for_test(&directory.path().join("copy")).unwrap();
    let mut changed = writer.current_block_meta(late as u32).unwrap();
    changed.generation += 1;
    writer.write_block_meta(late, changed).unwrap();
    writer.flush_block_meta_range(late, 1).unwrap();
    writer.fence().unwrap();
    {
        let _measurement = io_measurement::begin();
        assert!(region.refresh_from_image().is_err());
        assert!(matches!(
            region.raw_copy_slot.snapshot().unwrap(),
            SlotState::Live(_)
        ));
        assert!(
            region
                .gc_write_copy_extent(&mut token, 0, &[7; 56])
                .is_err()
        );
        assert!(region.gc_reserve_copy_extent(56).is_err());
        no_writes();
    }
    assert_eq!(token.written, 0);
    assert!(token.failed);
    // Restoring the injected fault cannot make the failed token writable.
    writer.write_block_meta(late, head).unwrap();
    writer.flush_block_meta_range(late, 1).unwrap();
    writer.fence().unwrap();
    region.refresh_from_image().unwrap();
    assert!(region.gc_reserve_copy_extent(56).is_err());
    {
        let _measurement = io_measurement::begin();
        assert!(
            region
                .gc_write_copy_extent(&mut token, 0, &[7; 56])
                .is_err()
        );
        no_writes();
    }
    drop(token);
    assert!(region.gc_reserve_copy_extent(56).is_err());
    region.refresh_from_image().unwrap();
    assert!(region.gc_reserve_copy_extent(56).is_ok());
}

#[test]
fn raw_copy_reservation_retired_destination_refuses_write_before_reuse() {
    let (directory, mut region) = file();
    let mut token = region.gc_reserve_copy_extent(64).unwrap();
    let old = token.extent();
    let mut writer =
        FileBackedMemoryBlockRegion::open_for_test(&directory.path().join("copy")).unwrap();
    // Fault injection models a backend identity change, not retirement authority.
    writer
        .retire_chunk_for_gc(old.chunk, BlockKind::ObjectData)
        .unwrap();
    writer.fence().unwrap();
    {
        let _measurement = io_measurement::begin();
        assert!(
            region
                .gc_write_copy_extent(&mut token, 0, &[7; 64])
                .is_err()
        );
        assert!(region.refresh_from_image().is_err());
        no_writes();
    }
    drop(token);
    region.refresh_from_image().unwrap();
    let next = region.gc_reserve_copy_extent(64).unwrap();
    assert_eq!(next.extent().chunk, old.chunk);
    assert_eq!(next.extent().generation, old.generation + 1);
}

#[test]
fn raw_copy_reservation_link_change_after_reserve_blocks_write_and_finish() {
    for finishing in [false, true] {
        let (directory, mut region) = file();
        let mut token = region.gc_reserve_copy_extent(64).unwrap();
        let old = token.extent();
        if finishing {
            fill(&mut region, &mut token);
        }
        let mut writer =
            FileBackedMemoryBlockRegion::open_for_test(&directory.path().join("copy")).unwrap();
        let successor = writer.alloc_data_chunk(COPY_DATA_STREAM, 1, 64).unwrap();
        let mut header = writer.data_chunk_header(old.chunk).unwrap();
        let old_tail = writer.chunk_tail_offset(header).unwrap();
        header.next_chunk = successor;
        writer.write_data_chunk_header(old.chunk, header).unwrap();
        writer.flush_data_chunk(old.chunk).unwrap();
        writer.flush_data_chunk(successor).unwrap();
        writer.fence().unwrap();
        {
            let _measurement = io_measurement::begin();
            if finishing {
                assert!(region.gc_finish_copy_extent(token).is_err());
            } else {
                assert!(
                    region
                        .gc_write_copy_extent(&mut token, 0, &[7; 64])
                        .is_err()
                );
                drop(token);
            }
            no_writes();
        }
        assert_eq!(
            region
                .chunk_tail_offset(region.data_chunk_header(old.chunk).unwrap())
                .unwrap(),
            old_tail
        );
        assert!(region.gc_reserve_copy_extent(64).is_err());
        region.refresh_from_image().unwrap();
        assert_eq!(
            region.gc_reserve_copy_extent(64).unwrap().extent().chunk,
            successor
        );
    }
}

#[test]
fn raw_copy_reservation_wrong_backend_and_incomplete_finish_fail_closed() {
    let (_directory, mut region) = file();
    let (_other_directory, mut other) = file();
    let mut token = region.gc_reserve_copy_extent(64).unwrap();
    {
        let _measurement = io_measurement::begin();
        assert!(other.gc_write_copy_extent(&mut token, 0, &[7; 64]).is_err());
        assert!(region.gc_finish_copy_extent(token).is_err());
        no_writes();
    }
    assert!(region.gc_reserve_copy_extent(64).is_err());
    region.refresh_from_image().unwrap();
    let mut token = region.gc_reserve_copy_extent(64).unwrap();
    assert!(region.gc_write_copy_extent(&mut token, 1, &[7; 8]).is_err());
    assert_eq!(token.written, 0);
    assert!(region.gc_finish_copy_extent(token).is_err());
}

#[cfg(unix)]
#[test]
fn raw_copy_reservation_dax_preserves_live_claim_and_consumes_finish() {
    let mut region = DaxPmemBlockRegion::new_for_test(16).unwrap();
    let mut token = region.gc_reserve_copy_extent(64).unwrap();
    let old = token.extent();
    assert!(region.gc_reserve_copy_extent(64).is_err());
    region
        .gc_write_copy_extent(&mut token, 0, &[7; 32])
        .unwrap();
    region.refresh_from_image().unwrap();
    assert!(region.gc_reserve_copy_extent(64).is_err());
    region
        .gc_write_copy_extent(&mut token, 32, &[7; 32])
        .unwrap();
    region.gc_finish_copy_extent(token).unwrap();
    assert_eq!(
        region.gc_reserve_copy_extent(64).unwrap().extent().offset,
        old.offset + 64
    );
}
