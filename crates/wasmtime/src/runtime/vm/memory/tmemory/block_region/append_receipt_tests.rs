use super::*;

fn entry(region: &mut FileBackedMemoryBlockRegion) -> (StreamCursor, TxLogEntry) {
    let data = region.stream_cursor(0x4000_0007);
    let bytes =
        TMemory::encode_publication_data_record(0x1000_0000_0000_002a, 7, 1, 0, &[5; 8]).unwrap();
    let at = region.append_data_record(data, &bytes).unwrap();
    region.flush_data_chunk(at.chunk_start_block).unwrap();
    region.fence().unwrap();
    let mut expected = TxLogEntry::new(
        0x1000_0000_0000_002a,
        7,
        11 << 1,
        at.data_block,
        at.data_offset,
    );
    expected
        .set_data_block_generation(region.block_meta(at.data_block).unwrap().generation)
        .unwrap();
    expected.seal_crc32();
    (region.stream_cursor(7), expected)
}
fn assert_rejected_without_writes(
    region: &mut FileBackedMemoryBlockRegion,
    stream: StreamCursor,
    receipt: NativeLogAppendReceipt,
) {
    let offset = receipt.block() as usize * BLOCK_SIZE
        + size_of::<LogBlockHeader>()
        + receipt.entry() as usize * size_of::<TxLogEntry>();
    let before = region.read(offset, size_of::<TxLogEntry>()).unwrap();
    let _measurement = io_measurement::begin();
    assert!(
        region
            .mark_last_log_entry_committed(stream, receipt)
            .is_err()
    );
    let measured = io_measurement::snapshot();
    assert_eq!(measured.write_attempted_calls, 0);
    assert_eq!(
        region.read(offset, size_of::<TxLogEntry>()).unwrap(),
        before
    );
}

#[test]
fn append_receipt_file_rejects_identical_lp_after_retirement_reuse_and_refresh() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("reuse");
    let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 64).unwrap();
    let (stream, expected) = entry(&mut region);
    let old = region
        .append_log_entry_with_receipt(stream, expected)
        .unwrap();
    region.flush_log_block(old.block()).unwrap();
    region.fence().unwrap();
    assert_eq!(old.generation(), 0);
    // Fault injection, not authorization to retire a pending application LP.
    region
        .retire_chunk_for_gc(old.block(), BlockKind::Log)
        .unwrap();
    region.fence().unwrap();
    region.refresh_from_image().unwrap();
    let stream = region.stream_cursor(7);
    let current = region
        .append_log_entry_with_receipt(stream, expected)
        .unwrap();
    assert_eq!(
        (
            current.block(),
            current.sequence(),
            current.entry(),
            current.preimage()
        ),
        (old.block(), old.sequence(), old.entry(), old.preimage())
    );
    assert!(current.generation() > old.generation());
    assert_rejected_without_writes(&mut region, stream, old);
    region
        .mark_last_log_entry_committed(stream, current)
        .unwrap();
    region.flush_log_block(current.block()).unwrap();
    region.fence().unwrap();
    drop(region);
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    assert_eq!(
        region
            .view()
            .log_block_entry(current.block(), current.entry())
            .unwrap()
            .tx_meta
            & 1,
        1
    );
}

#[test]
fn append_receipt_file_binds_txid_even_with_same_allocation_and_data_pointer() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("txid"), 32).unwrap();
    let (stream, expected) = entry(&mut region);
    let receipt = region
        .append_log_entry_with_receipt(stream, expected)
        .unwrap();
    let mut changed = expected;
    changed.tx_meta = 12 << 1;
    changed.seal_crc32();
    let at = receipt.block() as usize * BLOCK_SIZE + size_of::<LogBlockHeader>();
    region.write(at, &encode_tx_log_entry(changed)).unwrap();
    assert_eq!(
        (
            changed.logical_id,
            changed.version,
            changed.data_block,
            changed.data_offset,
            changed.entry_meta
        ),
        (
            expected.logical_id,
            expected.version,
            expected.data_block,
            expected.data_offset,
            expected.entry_meta
        )
    );
    assert_rejected_without_writes(&mut region, stream, receipt);
}

#[test]
fn append_receipt_file_identical_later_append_cannot_consume_old_marker() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("ordinal"), 32)
            .unwrap();
    let (stream, expected) = entry(&mut region);
    let old = region
        .append_log_entry_with_receipt(stream, expected)
        .unwrap();
    let new = region
        .append_log_entry_with_receipt(stream, expected)
        .unwrap();
    assert_eq!(old.preimage(), new.preimage());
    assert_ne!(old.entry(), new.entry());
    assert_rejected_without_writes(&mut region, stream, old);
    region.mark_last_log_entry_committed(stream, new).unwrap();
}

#[test]
fn append_receipt_file_lost_ack_retry_is_same_lp_and_idempotent() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("lost-ack");
    let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
    let (stream, expected) = entry(&mut region);
    let receipt = region
        .append_log_entry_with_receipt(stream, expected)
        .unwrap();
    region
        .mark_last_log_entry_committed(stream, receipt)
        .unwrap();
    region.flush_log_block(receipt.block()).unwrap();
    region.fence().unwrap();
    drop(region);
    let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let stream = region.stream_cursor(7);
    let before = region
        .view()
        .log_block_entry(receipt.block(), receipt.entry())
        .unwrap();
    region
        .mark_last_log_entry_committed(stream, receipt)
        .unwrap();
    assert_eq!(
        region
            .view()
            .log_block_entry(receipt.block(), receipt.entry())
            .unwrap(),
        before
    );
    receipt.validate_current(&region.view()).unwrap();
}

#[test]
fn append_receipt_file_recreated_image_rejects_old_incarnation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("incarnation");
    let mut first = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
    let (stream, expected) = entry(&mut first);
    let old = first
        .append_log_entry_with_receipt(stream, expected)
        .unwrap();
    drop(first);
    let mut second = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
    let (stream, new_entry) = entry(&mut second);
    let new = second
        .append_log_entry_with_receipt(stream, new_entry)
        .unwrap();
    assert_eq!(
        (
            old.block(),
            old.generation(),
            old.sequence(),
            old.entry(),
            old.preimage()
        ),
        (
            new.block(),
            new.generation(),
            new.sequence(),
            new.entry(),
            new.preimage()
        )
    );
    assert_rejected_without_writes(&mut second, stream, old);
}

#[test]
fn append_receipt_vmemory_uses_real_distinct_volatile_region_identity() {
    let mut first = VMemoryBlockRegion::new_for_test(16).unwrap();
    let mut second = VMemoryBlockRegion::new_for_test(16).unwrap();
    let mut expected = TxLogEntry::new(41, 7, 11 << 1, 0, 0);
    expected.seal_crc32();
    let stream = first.stream_cursor(7);
    let old = first
        .append_log_entry_with_receipt(stream, expected)
        .unwrap();
    let stream = second.stream_cursor(7);
    let new = second
        .append_log_entry_with_receipt(stream, expected)
        .unwrap();
    assert_eq!(old.preimage(), new.preimage());
    assert!(second.mark_last_log_entry_committed(stream, old).is_err());
    second.mark_last_log_entry_committed(stream, new).unwrap();
}
