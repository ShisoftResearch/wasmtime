use super::*;

const DATA_STREAM: u32 = 0x4000_0007;
const LOG_STREAM: u32 = 7;

fn record() -> Vec<u8> {
    let payload = crate::runtime::transaction::encode_object_record_for_test(
        1,
        1,
        101,
        &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
    )
    .unwrap();
    TMemory::encode_publication_data_record(
        pack_object_granule_id(PackedGranuleDomain::TStruct, 1).unwrap(),
        1,
        PackedGranuleDomain::TStruct as u16,
        101,
        &payload,
    )
    .unwrap()
}

fn entry(location: DataRecordLocation) -> TxLogEntry {
    let mut entry = TxLogEntry::new(1, 1, 2, location.data_block, location.data_offset);
    entry.seal_crc32();
    entry
}

fn assert_no_file_writes() {
    let observed = io_measurement::snapshot();
    assert_eq!(observed.write_attempted_calls, 0);
    assert_eq!(observed.flush_attempted_calls, 0);
    assert_eq!(observed.fence_data_attempted_calls, 0);
    assert_eq!(observed.fence_all_attempted_calls, 0);
}

#[test]
fn stale_allocation_file_alias_refuses_live_preimage_before_empty_header() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("stale-allocation");
    let mut stale = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
    let mut writer = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let raw = record();
    let cursor = writer.stream_cursor(DATA_STREAM);
    let live = writer.append_data_record(cursor, &raw).unwrap();
    writer.flush_data_chunk(live.chunk_start_block).unwrap();
    writer.fence().unwrap();
    let live_header = writer.data_chunk_header(live.chunk_start_block).unwrap();
    let before = writer.read(0, writer.bytes_len()).unwrap();
    let cached_metas = stale.block_metas.clone();
    let cached_entries = stale
        .block_entries
        .iter()
        .map(|e| (e.used, e.list_num))
        .collect::<Vec<_>>();
    {
        let _measurement = io_measurement::begin();
        let attempted = stale.alloc_data_chunk(0x4000_0008, 0, 64);
        assert!(
            attempted.is_err(),
            "stale allocation {attempted:?} replaced live header {live_header:?} with {:?}",
            stale.data_chunk_header(live.chunk_start_block).unwrap()
        );
        assert_no_file_writes();
    }
    assert_eq!(stale.block_metas, cached_metas);
    assert_eq!(
        stale
            .block_entries
            .iter()
            .map(|e| (e.used, e.list_num))
            .collect::<Vec<_>>(),
        cached_entries
    );
    assert_eq!(writer.read(0, writer.bytes_len()).unwrap(), before);
    stale.refresh_from_image().unwrap();
    let next = stale.alloc_data_chunk(0x4000_0008, 0, 64).unwrap();
    assert_ne!(next, live.chunk_start_block);
    assert_eq!(
        writer.data_chunk_header(live.chunk_start_block).unwrap(),
        live_header
    );
}

#[test]
fn terminal_tail_file_stale_snapshot_refuses_linked_predecessors_then_refreshes_successors() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("linked");
    let mut stale = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
    let data = stale.stream_cursor(DATA_STREAM);
    let log = stale.stream_cursor(LOG_STREAM);
    let raw = record();
    let initial = stale.append_data_record(data, &raw).unwrap();
    let old_log = stale.append_log_entry(log, entry(initial)).unwrap();
    stale.flush_data_chunk(initial.chunk_start_block).unwrap();
    stale.flush_log_block(old_log).unwrap();
    stale.fence().unwrap();
    let cached = stale.streams.clone();
    let mut writer = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let next_data = writer.alloc_data_chunk(DATA_STREAM, 1, 64).unwrap();
    let next_log = writer.alloc_log_block(LOG_STREAM, 1).unwrap();
    let mut old_data_header = writer.data_chunk_header(initial.chunk_start_block).unwrap();
    let mut old_log_header = writer.log_block_header(old_log).unwrap();
    // This is a reserved, initialized successor; no append has reached it yet.
    old_data_header.next_chunk = next_data;
    old_log_header.next_block = next_log;
    writer
        .write_data_chunk_header(initial.chunk_start_block, old_data_header)
        .unwrap();
    writer
        .write_log_block_header(old_log, old_log_header)
        .unwrap();
    for block in [initial.chunk_start_block, next_data] {
        writer.flush_data_chunk(block).unwrap();
    }
    for block in [old_log, next_log] {
        writer.flush_log_block(block).unwrap();
    }
    writer.fence().unwrap();
    // The old sequence/floor comparison still passes, isolating terminality.
    assert_eq!(
        old_data_header.chunk_seq.checked_add(1),
        Some(cached[&DATA_STREAM].next_data_chunk_seq)
    );
    assert_eq!(
        old_log_header.block_seq.checked_add(1),
        Some(cached[&LOG_STREAM].next_log_block_seq)
    );
    let metadata = stale.block_metas.clone();
    {
        let _measurement = io_measurement::begin();
        assert!(
            stale
                .append_data_record_requires_allocation(data, &raw)
                .unwrap()
        );
        assert!(stale.append_log_entry_requires_allocation(log).unwrap());
        assert!(
            stale
                .append_data_record(data, &raw)
                .unwrap_err()
                .to_string()
                .contains("stale")
        );
        assert!(
            stale
                .append_log_entry(log, entry(initial))
                .unwrap_err()
                .to_string()
                .contains("stale")
        );
        assert_no_file_writes();
    }
    assert_eq!(stale.streams, cached);
    assert_eq!(stale.block_metas, metadata);
    assert_eq!(
        stale.data_chunk_header(initial.chunk_start_block).unwrap(),
        old_data_header
    );
    assert_eq!(stale.log_block_header(old_log).unwrap(), old_log_header);
    stale.refresh_from_image().unwrap();
    assert_eq!(
        stale.streams[&DATA_STREAM].current_data_chunk_start,
        Some(next_data)
    );
    assert_eq!(
        stale.streams[&LOG_STREAM].current_log_block_start,
        Some(next_log)
    );
    assert!(
        !stale
            .append_data_record_requires_allocation(data, &raw)
            .unwrap()
    );
    assert!(!stale.append_log_entry_requires_allocation(log).unwrap());
    assert_eq!(
        stale
            .append_data_record(data, &raw)
            .unwrap()
            .chunk_start_block,
        next_data
    );
    assert_eq!(
        stale.append_log_entry(log, entry(initial)).unwrap(),
        next_log
    );
    assert_eq!(
        stale.data_chunk_header(initial.chunk_start_block).unwrap(),
        old_data_header
    );
    assert_eq!(stale.log_block_header(old_log).unwrap(), old_log_header);
}

#[test]
fn terminal_tail_file_generation_change_rejects_both_direct_appends_without_writes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("generation");
    let mut stale = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
    let data = stale.stream_cursor(DATA_STREAM);
    let log = stale.stream_cursor(LOG_STREAM);
    let raw = record();
    let initial = stale.append_data_record(data, &raw).unwrap();
    let log_block = stale.append_log_entry(log, entry(initial)).unwrap();
    stale.flush_data_chunk(initial.chunk_start_block).unwrap();
    stale.flush_log_block(log_block).unwrap();
    stale.fence().unwrap();
    let cached = stale.streams.clone();
    let cached_meta = stale.block_metas.clone();
    let mut writer = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    for block in [initial.chunk_start_block, log_block] {
        let mut changed = writer.block_meta(block).unwrap();
        changed.generation += 1;
        writer.write_block_meta(block as usize, changed).unwrap();
        writer.flush_block_meta_range(block as usize, 1).unwrap();
    }
    writer.fence().unwrap();
    assert_eq!(
        stale
            .data_chunk_header(initial.chunk_start_block)
            .unwrap()
            .next_chunk,
        NO_NEXT_BLOCK
    );
    assert_eq!(
        stale.log_block_header(log_block).unwrap().next_block,
        NO_NEXT_BLOCK
    );
    {
        let _measurement = io_measurement::begin();
        assert!(
            stale
                .append_data_record_requires_allocation(data, &raw)
                .unwrap()
        );
        assert!(stale.append_log_entry_requires_allocation(log).unwrap());
        assert!(stale.append_data_record(data, &raw).is_err());
        assert!(stale.append_log_entry(log, entry(initial)).is_err());
        assert_no_file_writes();
    }
    assert_eq!(stale.streams, cached);
    assert_eq!(stale.block_metas, cached_meta);
    // Restore the injected metadata fault before checking normal append. This
    // test makes no claim that an unexplained generation change is recovery authority.
    for block in [initial.chunk_start_block, log_block] {
        writer
            .write_block_meta(block as usize, cached_meta[block as usize])
            .unwrap();
        writer.flush_block_meta_range(block as usize, 1).unwrap();
    }
    writer.fence().unwrap();
    stale.refresh_from_image().unwrap();
    assert_eq!(
        stale
            .append_data_record(data, &raw)
            .unwrap()
            .chunk_start_block,
        initial.chunk_start_block
    );
    assert_eq!(
        stale.append_log_entry(log, entry(initial)).unwrap(),
        log_block
    );
}

macro_rules! linked_backend_case {
    ($region:expr, $adopt:expr) => {{
        let mut region = $region;
        let raw = record();
        let data = region.stream_cursor(DATA_STREAM);
        let log = region.stream_cursor(LOG_STREAM);
        let initial = region.append_data_record(data, &raw).unwrap();
        let old_log = region.append_log_entry(log, entry(initial)).unwrap();
        let next_data = region
            .alloc_data_chunk_for_kind(DATA_STREAM, 1, BlockKind::ObjectData, 64)
            .unwrap();
        let next_log = region.alloc_log_block(LOG_STREAM, 1).unwrap();
        let mut header = region.data_chunk_header(initial.chunk_start_block).unwrap();
        header.next_chunk = next_data;
        region
            .write_data_chunk_header(initial.chunk_start_block, header)
            .unwrap();
        let mut header = region.log_block_header(old_log).unwrap();
        header.next_block = next_log;
        region.write_log_block_header(old_log, header).unwrap();
        let state = region.streams.clone();
        let metadata = region.block_metas.clone();
        let image = region.read(0, region.bytes_len()).unwrap();
        assert!(
            region
                .append_data_record_requires_allocation(data, &raw)
                .unwrap()
        );
        assert!(region.append_log_entry_requires_allocation(log).unwrap());
        assert!(region.append_data_record(data, &raw).is_err());
        assert!(region.append_log_entry(log, entry(initial)).is_err());
        assert_eq!(region.read(0, region.bytes_len()).unwrap(), image);
        assert_eq!(region.streams, state);
        assert_eq!(region.block_metas, metadata);
        ($adopt)(&mut region, next_data, next_log);
        assert_eq!(
            region
                .append_data_record(data, &raw)
                .unwrap()
                .chunk_start_block,
            next_data
        );
        assert_eq!(
            region.append_log_entry(log, entry(initial)).unwrap(),
            next_log
        );
    }};
}

#[test]
fn terminal_tail_vmemory_direct_append_rejects_linked_predecessors() {
    linked_backend_case!(
        VMemoryBlockRegion::new_for_test(16).unwrap(),
        |region: &mut VMemoryBlockRegion, next_data, next_log| {
            // Volatile storage has no reopen/rebuild operation. Model adoption
            // of the successor explicitly, without resetting either sequence.
            region
                .streams
                .get_mut(&DATA_STREAM)
                .unwrap()
                .current_data_chunk_start = Some(next_data);
            region
                .streams
                .get_mut(&DATA_STREAM)
                .unwrap()
                .next_data_chunk_seq = 2;
            region
                .streams
                .get_mut(&LOG_STREAM)
                .unwrap()
                .current_log_block_start = Some(next_log);
            region
                .streams
                .get_mut(&LOG_STREAM)
                .unwrap()
                .next_log_block_seq = 2;
        }
    );
}

#[cfg(unix)]
#[test]
fn terminal_tail_dax_direct_append_rejects_linked_predecessors_then_refreshes() {
    linked_backend_case!(
        DaxPmemBlockRegion::new_for_test(16).unwrap(),
        |region: &mut DaxPmemBlockRegion, _, _| {
            region.refresh_from_image().unwrap();
        }
    );
}

#[test]
fn terminal_tail_vmemory_sequence_mismatch_refuses_before_bytes_or_cursor_change() {
    let mut region = VMemoryBlockRegion::new_for_test(16).unwrap();
    let raw = record();
    let data = region.stream_cursor(DATA_STREAM);
    let log = region.stream_cursor(LOG_STREAM);
    let initial = region.append_data_record(data, &raw).unwrap();
    region.append_log_entry(log, entry(initial)).unwrap();
    region
        .streams
        .get_mut(&DATA_STREAM)
        .unwrap()
        .next_data_chunk_seq += 1;
    region
        .streams
        .get_mut(&LOG_STREAM)
        .unwrap()
        .next_log_block_seq += 1;
    let state = region.streams.clone();
    let image = region.data.clone();
    assert!(
        region
            .append_data_record_requires_allocation(data, &raw)
            .unwrap()
    );
    assert!(region.append_log_entry_requires_allocation(log).unwrap());
    assert!(region.append_data_record(data, &raw).is_err());
    assert!(region.append_log_entry(log, entry(initial)).is_err());
    assert_eq!(region.streams, state);
    assert_eq!(region.data, image);
}

macro_rules! kind_rollover_case {
    ($region:expr) => {{
        let mut region = $region;
        let data = region.stream_cursor(DATA_STREAM);
        let first = region.append_data_record(data, &record()).unwrap();
        let undo = TMemory::encode_granule_undo_data_record(
            0,
            1,
            PackedGranuleDomain::TMemory as u16,
            0,
            &[7; 8],
        )
        .unwrap();
        assert!(
            region
                .append_data_record_requires_allocation(data, &undo)
                .unwrap()
        );
        let second = region.append_data_record(data, &undo).unwrap();
        assert_ne!(first.chunk_start_block, second.chunk_start_block);
        assert_eq!(
            region
                .data_chunk_header(first.chunk_start_block)
                .unwrap()
                .next_chunk,
            second.chunk_start_block
        );
        assert_eq!(
            region
                .block_meta(second.chunk_start_block)
                .unwrap()
                .kind()
                .unwrap(),
            BlockKind::LinearUndo
        );
        assert!(
            !region
                .append_data_record_requires_allocation(data, &undo)
                .unwrap()
        );
        assert_eq!(
            region
                .append_data_record(data, &undo)
                .unwrap()
                .chunk_start_block,
            second.chunk_start_block
        );
    }};
}

#[test]
fn terminal_tail_vmemory_permits_legitimate_kind_rollover() {
    kind_rollover_case!(VMemoryBlockRegion::new_for_test(16).unwrap());
}

#[cfg(unix)]
#[test]
fn terminal_tail_dax_permits_legitimate_kind_rollover() {
    kind_rollover_case!(DaxPmemBlockRegion::new_for_test(16).unwrap());
}

#[test]
fn terminal_tail_file_permits_legitimate_kind_rollover() {
    let directory = tempfile::tempdir().unwrap();
    kind_rollover_case!(
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("kinds"), 16).unwrap()
    );
}

#[test]
fn terminal_tail_file_commit_patch_rejects_stale_or_corrupt_log_without_writes() {
    for fault in ["linked", "generation", "crc"] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(fault);
        let mut stale = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
        let data = stale.stream_cursor(DATA_STREAM);
        let log = stale.stream_cursor(LOG_STREAM);
        let location = stale.append_data_record(data, &record()).unwrap();
        let expected = entry(location);
        let receipt = stale.append_log_entry_with_receipt(log, expected).unwrap();
        let block = receipt.block();
        stale.flush_data_chunk(location.chunk_start_block).unwrap();
        stale.flush_log_block(block).unwrap();
        stale.fence().unwrap();
        let mut writer = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        match fault {
            "linked" => {
                let next = writer.alloc_log_block(LOG_STREAM, 1).unwrap();
                let mut header = writer.log_block_header(block).unwrap();
                header.next_block = next;
                writer.write_log_block_header(block, header).unwrap();
                writer.flush_log_block(next).unwrap();
            }
            "generation" => {
                let mut meta = writer.block_meta(block).unwrap();
                meta.generation += 1;
                writer.write_block_meta(block as usize, meta).unwrap();
                writer.flush_block_meta_range(block as usize, 1).unwrap();
            }
            "crc" => {
                let offset = writer.block_offset(block).unwrap() + size_of::<LogBlockHeader>();
                let mut bytes = writer.read(offset, size_of::<TxLogEntry>()).unwrap();
                // Corrupt data without resealing. Identity mismatches must not
                // be the only protection for a damaged log entry.
                bytes[0] ^= 1;
                writer.write(offset, &bytes).unwrap();
            }
            _ => unreachable!(),
        }
        writer.flush_log_block(block).unwrap();
        writer.fence().unwrap();
        let offset = stale.block_offset(block).unwrap() + size_of::<LogBlockHeader>();
        let before = stale.read(offset, size_of::<TxLogEntry>()).unwrap();
        let state = stale.streams.clone();
        {
            let _measurement = io_measurement::begin();
            let error = stale
                .mark_last_log_entry_committed(log, receipt)
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(if fault == "crc" { "corrupt" } else { "stale" })
            );
            assert_no_file_writes();
        }
        assert_eq!(stale.read(offset, size_of::<TxLogEntry>()).unwrap(), before);
        assert_eq!(stale.streams, state);
    }
}

mod allocation_preimage;
