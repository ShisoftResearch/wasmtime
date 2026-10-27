use super::*;
use crate::runtime::transaction::persist::gc_control::{ControlBatchAccumulator, ControlBatchId};
use crate::runtime::vm::memory::tmemory::block_region::{
    FileBackedMemoryBlockRegion, PersistentGcRegion,
};

fn append(
    region: &mut FileBackedMemoryBlockRegion,
    serial: u64,
    committed: bool,
) -> (TxLogEntry, u32) {
    let payload = envelope(region, 0, serial).encode().unwrap();
    append_payload(region, serial, committed, serial, serial, payload)
}

fn envelope(
    region: &FileBackedMemoryBlockRegion,
    region_index: u32,
    serial: u64,
) -> ControlEnvelope {
    let incarnation = region.view().storage_incarnation().unwrap();
    // Fixture-only nonce assignment. Runtime must scan its durable high-water.
    ControlBatchAccumulator::new(ControlBatchId {
        scope: ControlScope {
            incarnation_high: incarnation.high,
            incarnation_low: incarnation.low,
            region: region_index,
        },
        serial,
        nonce: serial,
    })
    .unwrap()
    .finish()
    .unwrap()
    .0
}

fn append_payload(
    region: &mut FileBackedMemoryBlockRegion,
    serial: u64,
    committed: bool,
    epoch: u64,
    sequence: u64,
    payload: Vec<u8>,
) -> (TxLogEntry, u32) {
    let txid = (serial % 1000) as u32;
    let record = RecoveredGcRecord {
        stream_id: GC_CONTROL_STREAM,
        txid,
        epoch,
        sequence,
        payload,
    };
    let stream = region.stream_cursor(GC_CONTROL_STREAM);
    let data_stream = region.stream_cursor(0x4000_0000 | GC_CONTROL_STREAM);
    let location = region
        .append_data_record(data_stream, &record.encode().unwrap())
        .unwrap();
    let mut entry = TxLogEntry::new(
        serial,
        txid,
        (txid << 1) | u32::from(committed),
        location.data_block,
        location.data_offset,
    );
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(
            region
                .view()
                .block_meta(location.data_block)
                .unwrap()
                .generation,
        )
        .unwrap();
    entry.seal_crc32();
    region.flush_data_chunk(location.chunk_start_block).unwrap();
    let log = region.append_log_entry(stream, entry).unwrap();
    region.flush_log_block(log).unwrap();
    region.fence().unwrap();
    (entry, location.chunk_start_block)
}

fn write_first_entry(region: &mut FileBackedMemoryBlockRegion, block: u32, entry: TxLogEntry) {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&entry.logical_id.to_le_bytes());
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
    assert_eq!(bytes.len(), 32);
    region
        .write(
            block as usize * BLOCK_SIZE + size_of::<LogBlockHeader>(),
            &bytes,
        )
        .unwrap();
    let mut header = region.view().log_block_header(block).unwrap();
    assert_eq!(header.entry_count, 0);
    header.entry_count = 1;
    region
        .write(block as usize * BLOCK_SIZE, &header.as_bytes())
        .unwrap();
    assert_eq!(region.view().log_block_entry(block, 0).unwrap(), entry);
}

fn latest(region: &FileBackedMemoryBlockRegion) -> ControlSeal {
    let mut cursor = ControlSealCursor::default();
    assert!(cursor.latest().is_err());
    while !cursor.step(&region.view(), 0, 1).unwrap() {}
    cursor.latest().unwrap().unwrap()
}

fn rollover(region: &mut FileBackedMemoryBlockRegion) {
    region
        .force_gc_stream_rollover_for_test(GC_CONTROL_STREAM, true, true)
        .unwrap();
}

#[test]
fn control_selects_newest_committed_before_missing_corrupt_or_reused_body() {
    let directory = tempfile::tempdir().unwrap();
    for damage in ["missing", "corrupt", "reused", "truncated"] {
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join(damage), 128)
                .unwrap();
        append(&mut region, 1, true);
        let old = latest(&region);
        rollover(&mut region);
        let (entry, chunk) = append(&mut region, 2, true);
        match damage {
            "missing" | "reused" => {
                region
                    .retire_chunk_for_gc(chunk, BlockKind::ObjectData)
                    .unwrap();
                if damage == "reused" {
                    let stream = region
                        .stream_cursor(0x4000_0000 | crate::runtime::transaction::GC_COPY_STREAM);
                    let location = region.append_data_record(stream, &[0; 64]).unwrap();
                    assert_eq!(location.chunk_start_block, chunk);
                    assert_ne!(
                        region.view().block_meta(chunk).unwrap().generation,
                        entry.data_block_generation()
                    );
                }
            }
            "corrupt" => region
                .write(
                    entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize + 40,
                    &[0xff],
                )
                .unwrap(),
            "truncated" => {
                // A claimed payload outside the durable extent must fail before
                // allocating the selected bundle, rather than choosing serial1.
                region
                    .write(
                        entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize + 16,
                        &u32::MAX.to_le_bytes(),
                    )
                    .unwrap();
            }
            _ => unreachable!(),
        }
        assert_eq!(old.read_envelope(&region.view(), 0).unwrap().id.serial, 1);
        let selected = latest(&region);
        assert_eq!(selected.serial(), 2);
        assert!(selected.read_envelope(&region.view(), 0).is_err());
    }
}

#[test]
fn control_ignores_obsolete_body_and_uncommitted_higher_serial() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("obsolete"), 128)
            .unwrap();
    let (old, _) = append(&mut region, 1, true);
    rollover(&mut region);
    append(&mut region, 2, true);
    append(&mut region, 3, false);
    region
        .write(
            old.data_block as usize * BLOCK_SIZE + old.data_offset as usize,
            &[255; 24],
        )
        .unwrap();
    let selected = latest(&region);
    assert_eq!(selected.serial(), 2);
    assert_eq!(
        selected.read_envelope(&region.view(), 0).unwrap().id.serial,
        2
    );
}

#[test]
fn control_bootstrap_survives_prefix_removal_and_physical_reuse() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("prefix"), 128)
            .unwrap();
    let (_, old_chunk) = append(&mut region, 1, true);
    let old_seal = latest(&region);
    rollover(&mut region);
    append(&mut region, 2, true);
    assert_eq!(latest(&region).position.sequence, 1);
    region
        .retire_chunk_for_gc(old_seal.position.block, BlockKind::Log)
        .unwrap();
    region
        .retire_chunk_for_gc(old_chunk, BlockKind::ObjectData)
        .unwrap();
    let mut reused = false;
    for sequence in 0..region.view().num_blocks() as u32 {
        let allocated = region
            .alloc_log_block(crate::runtime::transaction::GC_COPY_STREAM, sequence)
            .unwrap();
        if allocated == old_seal.position.block {
            reused = true;
            break;
        }
    }
    assert!(reused, "retired control log slot was not physically reused");
    assert_ne!(
        region
            .view()
            .block_meta(old_seal.position.block)
            .unwrap()
            .generation,
        old_seal.position.generation
    );
    let selected = latest(&region);
    assert_eq!(selected.serial(), 2);
    assert_eq!(
        selected.read_envelope(&region.view(), 0).unwrap().id.serial,
        2
    );
    region.flush(0, region.view().bytes_len()).unwrap();
    region.fence().unwrap();
    drop(region);
    let reopened =
        FileBackedMemoryBlockRegion::open_for_test(&directory.path().join("prefix")).unwrap();
    let recovered = latest(&reopened);
    assert_eq!(recovered.serial(), 2);
    assert_eq!(
        recovered
            .read_envelope(&reopened.view(), 0)
            .unwrap()
            .id
            .serial,
        2
    );
    // Discovery independence alone does not authorize prefix retirement. These
    // low-level fixtures simulate an already validated semantic rollover.
}

#[test]
fn control_rejects_conflicting_duplicate_serial_even_below_latest() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("duplicate"), 128)
            .unwrap();
    append(&mut region, 3, true);
    append(&mut region, 1, true);
    append(&mut region, 1, true);
    let mut cursor = ControlSealCursor::default();
    let error = loop {
        match cursor.step(&region.view(), 0, 1) {
            Err(e) => break e,
            Ok(done) => assert!(!done),
        }
    };
    assert!(
        error
            .to_string()
            .contains("conflicting committed control seal serial")
    );
    assert!(cursor.latest().is_err());
    assert!(cursor.step(&region.view(), 0, 1).is_err());
}

#[test]
fn control_scope_and_corrupt_seal_fail_without_body_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("scope"), 128).unwrap();
    append(&mut region, 1, true);
    let seal = latest(&region);
    assert!(seal.read_envelope(&region.view(), 1).is_err());
    let mut cursor = ControlSealCursor::default();
    cursor.step(&region.view(), 0, 1).unwrap();
    assert!(cursor.step(&region.view(), 1, 1).is_err());
    assert!(cursor.latest().is_err());
    let offset = seal.position.block as usize * BLOCK_SIZE
        + size_of::<LogBlockHeader>()
        + seal.position.entry as usize * size_of::<TxLogEntry>();
    region.write(offset + 24, &[0; 4]).unwrap();
    let mut cursor = ControlSealCursor::default();
    loop {
        match cursor.step(&region.view(), 0, 1) {
            Err(e) => {
                assert!(e.to_string().contains("corrupt control seal"));
                break;
            }
            Ok(done) => assert!(!done),
        }
    }
}

#[test]
fn control_rejects_multientry_commit_in_logical_order() {
    let directory = tempfile::tempdir().unwrap();
    for across_blocks in [false, true] {
        let mut region = FileBackedMemoryBlockRegion::create_for_test(
            &directory.path().join(format!("mixed-{across_blocks}")),
            128,
        )
        .unwrap();
        append(&mut region, 1, true);
        let stream = region.stream_cursor(GC_CONTROL_STREAM);
        let mut provisional = TxLogEntry::new(4, 2, 4, u32::MAX, 0);
        provisional.set_role(TxLogEntryRole::Gc);
        provisional.seal_crc32();
        region.append_log_entry(stream, provisional).unwrap();
        let mut final_lp = TxLogEntry::new(3, 2, 5, u32::MAX, 0);
        final_lp.set_role(TxLogEntryRole::Gc);
        final_lp.seal_crc32();
        if across_blocks {
            let block = region.alloc_log_block(GC_CONTROL_STREAM, 1).unwrap();
            write_first_entry(&mut region, block, final_lp);
            assert_eq!(region.view().log_block_header(block).unwrap().block_seq, 1);
        } else {
            region.append_log_entry(stream, final_lp).unwrap();
        }
        let mut cursor = ControlSealCursor::default();
        loop {
            match cursor.step(&region.view(), 0, 1) {
                Err(e) => {
                    assert!(e.to_string().contains("singleton transaction"));
                    break;
                }
                Ok(done) => assert!(!done),
            }
        }
        assert!(cursor.latest().is_err());
    }
}

#[test]
fn control_serial_is_u64_independent_of_transaction_id() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("u64"), 128).unwrap();
    append(&mut region, 1, true);
    let high = u64::from(u32::MAX) + 100;
    append(&mut region, high, true);
    let selected = latest(&region);
    assert_eq!(selected.serial(), high);
    assert_eq!(
        selected.read_envelope(&region.view(), 0).unwrap().id.serial,
        high
    );
}

#[test]
fn control_grouping_uses_sequence_not_physical_allocation_order() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("logical-order"), 128)
            .unwrap();
    let later = region.alloc_log_block(GC_CONTROL_STREAM, 1).unwrap();
    let mut final_lp = TxLogEntry::new(3, 2, 5, u32::MAX, 0);
    final_lp.set_role(TxLogEntryRole::Gc);
    final_lp.seal_crc32();
    write_first_entry(&mut region, later, final_lp);
    let earlier = region.alloc_log_block(GC_CONTROL_STREAM, 0).unwrap();
    assert!(later < earlier);
    let mut provisional = TxLogEntry::new(4, 2, 4, u32::MAX, 0);
    provisional.set_role(TxLogEntryRole::Gc);
    provisional.seal_crc32();
    write_first_entry(&mut region, earlier, provisional);
    let mut cursor = ControlSealCursor::default();
    loop {
        match cursor.step(&region.view(), 0, 1) {
            Err(e) => {
                assert!(e.to_string().contains("singleton transaction"));
                break;
            }
            Ok(done) => assert!(!done),
        }
    }
}

#[test]
fn control_duplicate_empty_log_sequence_is_invalid() {
    let directory = tempfile::tempdir().unwrap();
    let mut region = FileBackedMemoryBlockRegion::create_for_test(
        &directory.path().join("duplicate-block"),
        128,
    )
    .unwrap();
    region.alloc_log_block(GC_CONTROL_STREAM, 0).unwrap();
    region.alloc_log_block(GC_CONTROL_STREAM, 0).unwrap();
    let mut cursor = ControlSealCursor::default();
    loop {
        match cursor.step(&region.view(), 0, 1) {
            Err(e) => {
                assert!(
                    e.to_string()
                        .contains("conflicting control log block sequence")
                );
                break;
            }
            Ok(done) => assert!(!done),
        }
    }
}

#[test]
fn control_selected_envelope_binds_companion_data_stream() {
    let directory = tempfile::tempdir().unwrap();
    let mut region = FileBackedMemoryBlockRegion::create_for_test(
        &directory.path().join("wrong-data-stream"),
        128,
    )
    .unwrap();
    let (_, chunk) = append(&mut region, 1, true);
    let seal = latest(&region);
    let mut header = region.data_chunk_header(chunk).unwrap();
    header.stream_id = 0x4000_0007;
    region
        .write(chunk as usize * BLOCK_SIZE, &header.as_bytes())
        .unwrap();
    assert_eq!(latest(&region).serial(), 1);
    assert!(
        seal.read_envelope(&region.view(), 0)
            .unwrap_err()
            .to_string()
            .contains("data stream mismatch")
    );
}

#[test]
fn control_typed_envelope_rejects_mismatch_and_unknown_schema_without_fallback() {
    let directory = tempfile::tempdir().unwrap();
    for damage in [
        "inner-serial",
        "inner-region",
        "incarnation-high",
        "incarnation-low",
        "outer-epoch",
        "outer-sequence",
        "old-gcb1",
        "old-gcsl1",
        "unknown-schema",
        "zero-nonce",
        "class-count",
        "extra-bytes",
    ] {
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join(damage), 128)
                .unwrap();
        append(&mut region, 1, true);
        let old = latest(&region);
        let mut current = envelope(&region, 0, 2);
        let mut epoch = 2;
        let mut sequence = 2;
        match damage {
            "inner-serial" => current.id.serial = 3,
            "inner-region" => current.id.scope.region = 1,
            "incarnation-high" => current.id.scope.incarnation_high ^= 1,
            "incarnation-low" => current.id.scope.incarnation_low ^= 1,
            "outer-epoch" => epoch = 3,
            "outer-sequence" => sequence = 3,
            _ => {}
        }
        let mut payload = current.encode().unwrap();
        match damage {
            // Keep the frame length correct so rejection must inspect schema.
            "old-gcb1" => payload[..8].copy_from_slice(b"GCB1test"),
            "old-gcsl1" => payload[..8].copy_from_slice(b"GCSL0001"),
            "unknown-schema" => payload[..8].copy_from_slice(b"GCSL9999"),
            "zero-nonce" => payload[40..48].fill(0),
            "class-count" => payload[56..64].copy_from_slice(&1u64.to_le_bytes()),
            "extra-bytes" => payload.push(0),
            _ => {}
        }
        // Re-encode the outer GC record so its CRC is valid. These are typed
        // identity/framing failures, not incidental outer checksum failures.
        append_payload(&mut region, 2, true, epoch, sequence, payload);
        let selected = latest(&region);
        assert_eq!(selected.serial(), 2);
        assert_eq!(old.read_envelope(&region.view(), 0).unwrap().id.serial, 1);
        assert!(
            selected.read_envelope(&region.view(), 0).is_err(),
            "{damage}"
        );
        assert_eq!(
            latest(&region),
            selected,
            "invalid newest body must not change selection"
        );
    }
}

#[test]
fn control_typed_envelope_binds_nonzero_region_and_returns_structural_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("region-seven"), 128)
            .unwrap();
    let expected = envelope(&region, 7, 9);
    append_payload(&mut region, 9, true, 9, 9, expected.encode().unwrap());
    let mut cursor = ControlSealCursor::default();
    while !cursor.step(&region.view(), 7, 1).unwrap() {}
    let selected = cursor.latest().unwrap().unwrap();
    assert_eq!(selected.read_envelope(&region.view(), 7).unwrap(), expected);
    assert!(selected.read_envelope(&region.view(), 0).is_err());
    // No carrier scan/semantic validation or certified-start construction is
    // performed by this bootstrap API.
}
