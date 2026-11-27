//! The dirty-line set returns to empty after a commit cycle (`dirty_lines`,
//! "Keeping the set bounded"): a cycle's flushes and fence leave no line
//! marked, also when the cycle rolls a stream over (a link stored into the
//! previous tail, which the cycle's flushes do not cover) or stores a
//! rebuildable forward cell.
use super::*;

fn dirty(mapping: &FileBackedMapping) -> Vec<core::ops::Range<usize>> {
    mapping
        .inner
        .native_exclusion
        .take_dirty(0, mapping.len())
        .unwrap()
        .to_vec()
}

/// Two commit cycles, each flushing the chunks and log blocks it appended to,
/// as `DurableRegionLog` does, then fencing. The second rolls both streams
/// over, so it stores a link into a chunk and a log block only the first
/// cycle flushed.
#[test]
fn commit_cycles_that_roll_streams_over_leave_no_dirty_line() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("dirty"), 32)?;
    region.flush(0, region.bytes_len())?;
    region.fence()?;
    assert!(dirty(&region.mapping).is_empty());
    let data = region.stream_cursor(0x4000_0003);
    let log = region.stream_cursor(3);
    let record = |version| {
        TMemory::encode_publication_data_record(
            0x1000_0000_0000_002a,
            version,
            1,
            0,
            &vec![5; BLOCK_SIZE / 2],
        )
    };
    let entry = |region: &FileBackedMemoryBlockRegion, at: DataRecordLocation| -> Result<_> {
        let mut entry = TxLogEntry::new(0x1000_0000_0000_002a, 1, 3, at.data_block, at.data_offset);
        entry.set_data_block_generation(region.block_meta(at.data_block)?.generation)?;
        entry.seal_crc32();
        Ok(entry)
    };

    // Cycle 1: one record; log entries up to a full log block.
    let first = region.append_data_record(data, &record(1)?)?;
    let first_entry = entry(&region, first)?;
    let first_log = region.append_log_entry(log, first_entry)?;
    for _ in 1..region.log_entry_capacity() {
        assert_eq!(region.append_log_entry(log, first_entry)?, first_log);
    }
    region.flush_data_chunk(first.chunk_start_block)?;
    region.flush_log_block(first_log)?;
    region.fence()?;
    assert!(dirty(&region.mapping).is_empty());

    // Cycle 2: neither fits, so both streams link a new tail.
    let second = region.append_data_record(data, &record(2)?)?;
    assert_ne!(second.chunk_start_block, first.chunk_start_block);
    let second_log = region.append_log_entry(log, entry(&region, second)?)?;
    assert_ne!(second_log, first_log);
    assert_eq!(
        region
            .data_chunk_header(first.chunk_start_block)?
            .next_chunk,
        second.chunk_start_block
    );
    assert_eq!(region.log_block_header(first_log)?.next_block, second_log);
    region.flush_data_chunk(second.chunk_start_block)?;
    region.flush_log_block(second_log)?;
    region.fence()?;
    assert!(
        dirty(&region.mapping).is_empty(),
        "a stream link stayed dirty"
    );
    Ok(())
}

/// A rebuildable forward-cell store, appended or replaced, marks no line.
#[cfg(unix)]
#[test]
fn rebuildable_forward_cell_stores_mark_no_line() -> Result<()> {
    let mut mapping = FileBackedMapping::new_temp(8192)?;
    mapping.write(4096, &[0xa5; 64])?;
    mapping.flush(0, 8192)?;
    mapping.fence_data()?;
    assert!(dirty(&mapping).is_empty());
    let owner = Arc::new(StorageExecutionOwner::new());
    owner.claim(vec![mapping.backing_lifetime_pin()?])?;
    let stores = mapping.own_store_count();
    mapping.store_rebuildable_forward_cell_with_owner(8, 2, &owner)?;
    assert!(mapping.try_replace_rebuildable_forward_cell_with_owner(8, 2, 3, &owner)?);
    assert_eq!(mapping.read(8, 8)?, 3u64.to_le_bytes());
    // Counted as stores (allocator image freshness), not marked dirty.
    assert_eq!(mapping.own_store_count(), stores + 2);
    assert!(
        dirty(&mapping).is_empty(),
        "a forward cell left its line dirty"
    );
    Ok(())
}
