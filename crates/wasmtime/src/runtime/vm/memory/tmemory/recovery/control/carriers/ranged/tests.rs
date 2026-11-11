use super::*;
use crate::runtime::transaction::persist::gc_control::{
    ControlBatchId, ControlPayload, ControlScope,
};
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let native =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("ranged"), 128).unwrap();
    (dir, native)
}
fn carrier_records(native: &FileBackedMemoryBlockRegion, roots: u64) -> Vec<ControlCarrier> {
    let inc = native.view().storage_incarnation().unwrap();
    let id = ControlBatchId {
        scope: ControlScope {
            incarnation_high: inc.high,
            incarnation_low: inc.low,
            region: 0,
        },
        serial: 2,
        nonce: 7,
    };
    vec![
        ControlCarrier {
            id,
            ordinal: 1,
            payload: ControlPayload::Table {
                instance: None,
                table: 1,
                element: 0,
                version: 1,
                roots: (0..roots).collect(),
            },
        },
        ControlCarrier {
            id,
            ordinal: 2,
            payload: ControlPayload::Global {
                instance: None,
                index: 2,
                version: 3,
                roots: vec![9],
            },
        },
    ]
}
fn envelope(records: &[ControlCarrier]) -> ControlEnvelope {
    let mut batch = ControlBatchAccumulator::new(records[0].id).unwrap();
    for c in records {
        batch.push(c.clone()).unwrap();
    }
    batch.finish().unwrap().0
}
fn append(
    native: &mut FileBackedMemoryBlockRegion,
    payload: Vec<u8>,
    nonce: u64,
    sequence: u64,
    txid: u32,
    committed: bool,
) -> (TxLogEntry, usize) {
    let bytes = RecoveredGcRecord {
        stream_id: GC_CARRIER_STREAM,
        txid,
        epoch: nonce,
        sequence,
        payload,
    }
    .encode()
    .unwrap();
    let cursor = native.stream_cursor(0x4000_0000 | GC_CARRIER_STREAM);
    let location = native.append_data_record(cursor, &bytes).unwrap();
    let mut entry = TxLogEntry::new(
        nonce,
        txid,
        (txid << 1) | u32::from(committed),
        location.data_block,
        location.data_offset,
    );
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(
            native
                .view()
                .block_meta(location.data_block)
                .unwrap()
                .generation,
        )
        .unwrap();
    entry.seal_crc32();
    native.flush_data_chunk(location.chunk_start_block).unwrap();
    native.fence().unwrap();
    let cursor = native.stream_cursor(GC_CARRIER_STREAM);
    let block = native.append_log_entry(cursor, entry).unwrap();
    native.flush_log_block(block).unwrap();
    native.fence().unwrap();
    (entry, bytes.len())
}
fn attempts(native: &FileBackedMemoryBlockRegion) -> Arc<ControlAttemptMetadata> {
    let inventory = attempts::inventory(&native.view(), 0).unwrap();
    let mut cursor = ControlAttemptCursor::default();
    while !cursor.step(&native.view(), &inventory, 1).unwrap() {}
    cursor.finish().unwrap()
}
fn scan(
    native: &FileBackedMemoryBlockRegion,
    envelope: ControlEnvelope,
    bytes: u64,
) -> Result<Vec<ControlCarrier>> {
    let mut cursor = CarrierScanCursor::from_attempts_ranged(envelope, attempts(native))?;
    loop {
        let p = cursor.step(&native.view(), 0, ReadBudget { bytes, work: 3 })?;
        assert!(p.bytes <= bytes && p.work <= 3);
        if p.done {
            break;
        }
        assert!(p.work > 0);
    }
    cursor.finish()
}

#[test]
fn ranged_carriers_tiny_budgets_grouped_out_of_order_and_cold_reopen() {
    let (dir, mut native) = fixture();
    let records = carrier_records(&native, 8192);
    append(&mut native, records[1].encode().unwrap(), 7, 2, 1, true);
    append(&mut native, records[0].encode().unwrap(), 7, 1, 2, true);
    let envelope = envelope(&records);
    for bytes in [1, 56, 4096] {
        assert_eq!(scan(&native, envelope.clone(), bytes).unwrap(), records);
    }
    drop(native);
    let native = FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("ranged")).unwrap();
    assert_eq!(scan(&native, envelope, 56).unwrap(), records);
}

#[test]
fn ranged_carriers_corrupt_body_and_malformed_late_frame_never_finish_prefix() {
    for corrupt_crc in [false, true] {
        let (_dir, mut native) = fixture();
        let records = carrier_records(&native, 2);
        let mut bytes = records[0].encode().unwrap();
        let mut late = records[1].encode().unwrap();
        if !corrupt_crc {
            late[8..12].copy_from_slice(&11u32.to_le_bytes());
        }
        bytes.extend_from_slice(&late);
        let (entry, len) = append(&mut native, bytes, 7, 1, 1, true);
        if corrupt_crc {
            let at =
                entry.data_block as usize * native.block_size() + entry.data_offset as usize + len
                    - 1;
            let corrupt = native.read(at, 1).unwrap()[0] ^ 1;
            native.write(at, &[corrupt]).unwrap();
            native.flush(at, 1).unwrap();
            native.fence().unwrap();
        }
        let mut cursor =
            CarrierScanCursor::from_attempts_ranged(envelope(&records), attempts(&native)).unwrap();
        loop {
            match cursor.step(&native.view(), 0, ReadBudget { bytes: 1, work: 1 }) {
                Ok(p) => assert!(!p.done),
                Err(_) => break,
            }
        }
        assert!(
            cursor
                .step(&native.view(), 0, ReadBudget { bytes: 56, work: 1 })
                .is_err()
        );
        assert!(cursor.finish().is_err());
    }
}

#[test]
fn ranged_carriers_skip_other_attempt_bodies_and_reject_non_singleton_selected_lp() {
    let (_dir, mut native) = fixture();
    let records = carrier_records(&native, 1);
    let (old, len) = append(&mut native, vec![0], 99, 1, 1, true);
    let at = old.data_block as usize * native.block_size() + old.data_offset as usize + len - 1;
    let corrupt = native.read(at, 1).unwrap()[0] ^ 1;
    native.write(at, &[corrupt]).unwrap();
    native.flush(at, 1).unwrap();
    native.fence().unwrap();
    let payload = records.iter().flat_map(|c| c.encode().unwrap()).collect();
    append(&mut native, payload, 7, 1, 2, true);
    assert_eq!(scan(&native, envelope(&records), 1).unwrap(), records);
    let (_dir, mut native) = fixture();
    let records = carrier_records(&native, 1);
    append(&mut native, records[0].encode().unwrap(), 7, 1, 2, false);
    append(&mut native, records[1].encode().unwrap(), 7, 2, 2, true);
    assert!(scan(&native, envelope(&records), 56).is_err());
}

#[test]
fn ranged_carriers_validate_wrapper_identity_after_real_crc_and_extent_generation() {
    for fault in 0..4 {
        let (_dir, mut native) = fixture();
        let root_count = if fault == 3 {
            // Transaction blocks are larger than a page. Force the actual
            // encoded record across a block boundary before corrupting a
            // member descriptor; an unrelated free block proves nothing.
            u64::try_from(native.block_size() / size_of::<u64>() + 1).unwrap()
        } else {
            1024
        };
        let records = carrier_records(&native, root_count);
        let payload = records.iter().flat_map(|c| c.encode().unwrap()).collect();
        let (entry, len) = append(&mut native, payload, 7, 1, 1, true);
        if fault == 3 {
            let target = entry.data_block + 1;
            let last = entry.data_block
                + u32::try_from((entry.data_offset as usize + len - 1) / native.block_size())
                    .unwrap();
            assert!(target <= last, "generation fault must touch this record");
            let first = native.view().block_meta(entry.data_block).unwrap();
            let mut meta = native.view().block_meta(target).unwrap();
            assert!(meta.is_active_or_sealed().unwrap());
            assert_eq!(meta.kind().unwrap(), BlockKind::ObjectData);
            assert_eq!(meta.chunk_start, first.chunk_start);
            assert_eq!(meta.generation, entry.data_block_generation());
            meta.generation = meta.generation.checked_add(1).unwrap();
            PersistentGcRegion::gc_write_block_meta(&mut native, target as usize, meta).unwrap();
            PersistentGcRegion::gc_flush_block_meta_range(&native, target as usize, 1).unwrap();
            PersistentGcRegion::gc_fence(&native).unwrap();
        } else {
            let at = entry.data_block as usize * native.block_size() + entry.data_offset as usize;
            let mut bytes = native.read(at, len).unwrap();
            match fault {
                0 => bytes[24..32].copy_from_slice(&2u64.to_le_bytes()), // wrong first ordinal
                1 => bytes[32..36].copy_from_slice(&123u32.to_le_bytes()), // wrong wrapper stream
                _ => bytes[..8].copy_from_slice(&8u64.to_le_bytes()),    // wrong outer identity
            }
            let checksum = crc32fast::hash(&bytes[..len - 4]);
            bytes[len - 4..].copy_from_slice(&checksum.to_le_bytes());
            native.write(at, &bytes).unwrap();
            native.flush(at, len).unwrap();
            native.fence().unwrap();
        }
        assert!(
            scan(&native, envelope(&records), 56).is_err(),
            "fault {fault}"
        );
    }
}

#[test]
fn ranged_carriers_zero_budgets_do_no_work_and_changed_backing_poisoned() {
    let (_dir, mut native) = fixture();
    let records = carrier_records(&native, 1);
    let payload = records.iter().flat_map(|c| c.encode().unwrap()).collect();
    append(&mut native, payload, 7, 1, 1, true);
    let mut cursor =
        CarrierScanCursor::from_attempts_ranged(envelope(&records), attempts(&native)).unwrap();
    assert_eq!(
        cursor
            .step(&native.view(), 0, ReadBudget { bytes: 1, work: 0 })
            .unwrap(),
        SourcePreparation::default()
    );
    assert_eq!(
        cursor
            .step(&native.view(), 0, ReadBudget { bytes: 0, work: 1 })
            .unwrap(),
        SourcePreparation::default()
    );
    let p = cursor
        .step(&native.view(), 0, ReadBudget { bytes: 1, work: 1 })
        .unwrap();
    assert_eq!((p.bytes, p.work, p.done), (1, 1, false));
    let (_dir, other) = fixture();
    assert!(
        cursor
            .step(&other.view(), 0, ReadBudget { bytes: 1, work: 1 })
            .is_err()
    );
    assert!(cursor.finish().is_err());
}

#[test]
fn ranged_carriers_nonzero_publisher_and_empty_batch_preserve_scope() {
    for empty in [true, false] {
        let (_dir, mut native) = fixture();
        let mut records = carrier_records(&native, 1);
        for record in &mut records {
            record.id.scope.region = 3;
        }
        let mut batch = ControlBatchAccumulator::new(records[0].id).unwrap();
        if !empty {
            let payload = records.iter().flat_map(|c| c.encode().unwrap()).collect();
            append(&mut native, payload, 7, 1, 1, true);
            for record in &records {
                batch.push(record.clone()).unwrap();
            }
        }
        let envelope = batch.finish().unwrap().0;
        let inventory = attempts::inventory(&native.view(), 3).unwrap();
        let mut scan = ControlAttemptCursor::default();
        while !scan.step(&native.view(), &inventory, 1).unwrap() {}
        let mut cursor =
            CarrierScanCursor::from_attempts_ranged(envelope, scan.finish().unwrap()).unwrap();
        loop {
            let p = cursor
                .step(&native.view(), 3, ReadBudget { bytes: 1, work: 1 })
                .unwrap();
            assert!(p.bytes <= 1 && p.work <= 1);
            if p.done {
                break;
            }
        }
        let actual = cursor.finish().unwrap();
        if empty {
            assert!(actual.is_empty());
        } else {
            assert_eq!(actual, records);
        }
    }
}
