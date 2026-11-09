use super::*;
use crate::runtime::transaction::persist::gc_control::{
    ControlBatchId, ControlPayload, ControlScope,
};
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("carriers"), 64).unwrap();
    (dir, region)
}
fn carrier(region: &FileBackedMemoryBlockRegion, ordinal: u64) -> ControlCarrier {
    let inc = region.view().storage_incarnation().unwrap();
    ControlCarrier {
        id: ControlBatchId {
            scope: ControlScope {
                incarnation_high: inc.high,
                incarnation_low: inc.low,
                region: 0,
            },
            serial: 2,
            nonce: 7,
        },
        ordinal,
        payload: ControlPayload::Global {
            instance: None,
            index: ordinal as u32,
            version: 1,
            roots: vec![0],
        },
    }
}
fn envelope(records: &[ControlCarrier]) -> ControlEnvelope {
    let mut batch = ControlBatchAccumulator::new(records[0].id).unwrap();
    for record in records {
        batch.push(record.clone()).unwrap();
    }
    batch.finish().unwrap().0
}
fn append(
    region: &mut FileBackedMemoryBlockRegion,
    record: &ControlCarrier,
    nonce: u64,
    ordinal: u64,
    txid: u32,
    committed: bool,
) -> (TxLogEntry, u32, u32) {
    append_payload(
        region,
        record.encode().unwrap(),
        nonce,
        ordinal,
        txid,
        committed,
    )
}
fn group_bytes(records: &[ControlCarrier]) -> Vec<u8> {
    records.iter().flat_map(|c| c.encode().unwrap()).collect()
}
fn append_payload(
    region: &mut FileBackedMemoryBlockRegion,
    payload: Vec<u8>,
    nonce: u64,
    ordinal: u64,
    txid: u32,
    committed: bool,
) -> (TxLogEntry, u32, u32) {
    append_wrapper(
        region,
        RecoveredGcRecord {
            stream_id: GC_CARRIER_STREAM,
            txid,
            epoch: nonce,
            sequence: ordinal,
            payload,
        },
        nonce,
        committed,
    )
}
fn append_wrapper(
    region: &mut FileBackedMemoryBlockRegion,
    record: RecoveredGcRecord,
    nonce: u64,
    committed: bool,
) -> (TxLogEntry, u32, u32) {
    let txid = record.txid;
    let raw = record.encode().unwrap();
    let data = region.stream_cursor(0x4000_0000 | GC_CARRIER_STREAM);
    let location = region.append_data_record(data, &raw).unwrap();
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
            region
                .view()
                .block_meta(location.data_block)
                .unwrap()
                .generation,
        )
        .unwrap();
    entry.seal_crc32();
    region.flush_data_chunk(location.chunk_start_block).unwrap();
    region.fence().unwrap();
    let stream = region.stream_cursor(GC_CARRIER_STREAM);
    let block = region.append_log_entry(stream, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
    (entry, location.chunk_start_block, block)
}
fn scan(
    region: &FileBackedMemoryBlockRegion,
    envelope: ControlEnvelope,
) -> Result<Vec<ControlCarrier>> {
    let mut cursor = CarrierScanCursor::new(envelope)?;
    while !cursor.step(&region.view(), 0, 1)? {}
    cursor.finish()
}

fn assert_group_rejected_without_prefix(
    region: &FileBackedMemoryBlockRegion,
    records: &[ControlCarrier],
) {
    let mut cursor = CarrierScanCursor::new(envelope(records)).unwrap();
    loop {
        match cursor.step(&region.view(), 0, 1) {
            Ok(false) => {}
            Ok(true) => panic!("invalid selected group was accepted"),
            Err(_) => break,
        }
    }
    // A valid first frame must not survive an invalid later frame or wrapper.
    let accumulator = core::mem::replace(
        &mut cursor.accumulator,
        ControlBatchAccumulator::new(records[0].id).unwrap(),
    );
    assert!(accumulator.finish().unwrap().1.is_empty());
    assert!(cursor.step(&region.view(), 0, 1).is_err());
    assert!(cursor.finish().is_err());
}

#[test]
fn grouped_lps_close_in_logical_order_and_survive_cold_reopen() {
    let (dir, mut r) = fixture();
    let records = (1..=4)
        .map(|ordinal| carrier(&r, ordinal))
        .collect::<Vec<_>>();
    // Groups, like individual carriers, need not arrive in ordinal order.
    append_payload(&mut r, group_bytes(&records[2..]), 7, 3, 1, true);
    append_payload(&mut r, group_bytes(&records[..2]), 7, 1, 2, true);
    let seal = envelope(&records);
    assert_eq!(seal.total, 4);
    assert_eq!(scan(&r, seal.clone()).unwrap(), records);
    drop(r);
    let r = FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("carriers")).unwrap();
    assert_eq!(scan(&r, seal).unwrap(), records);
}

#[test]
fn malformed_later_frame_rejects_whole_selected_lp_without_retaining_prefix() {
    for fault in 0..11 {
        let (_dir, mut r) = fixture();
        let records = vec![carrier(&r, 1), carrier(&r, 2)];
        let mut second = records[1].encode().unwrap();
        match fault {
            0 => second.truncate(8),
            1 => second.truncate(11),
            2 => second.truncate(12),
            3 => second.truncate(second.len() - 1),
            4 => second[8..12].copy_from_slice(&0u32.to_le_bytes()),
            5 => second[8..12].copy_from_slice(&11u32.to_le_bytes()),
            6 => {
                let length = second.len() as u32 + 1;
                second[8..12].copy_from_slice(&length.to_le_bytes());
            }
            7 => second[8..12].copy_from_slice(&u32::MAX.to_le_bytes()),
            8 => second[0] ^= 1,
            9 => second.push(0),
            10 => {
                let length = second.len() as u32 - 1;
                second[8..12].copy_from_slice(&length.to_le_bytes());
            }
            _ => unreachable!(),
        }
        let mut payload = records[0].encode().unwrap();
        payload.extend(second);
        // Re-encode the outer wrapper so its framing/CRC remain valid: the
        // failure must come from parsing the selected group's later frame.
        append_payload(&mut r, payload, 7, 1, 1, true);
        assert_group_rejected_without_prefix(&r, &records);
    }
}

#[test]
fn selected_group_requires_nonempty_payload_and_exact_wrapper_identity() {
    for fault in 0..3 {
        let (_dir, mut r) = fixture();
        let records = vec![carrier(&r, 1), carrier(&r, 2)];
        let mut payload = group_bytes(&records);
        if fault == 0 {
            payload.clear();
        }
        append_wrapper(
            &mut r,
            RecoveredGcRecord {
                stream_id: GC_CARRIER_STREAM,
                txid: 1,
                epoch: if fault == 1 { 8 } else { 7 },
                sequence: if fault == 2 { 2 } else { 1 },
                payload,
            },
            7,
            true,
        );
        assert_group_rejected_without_prefix(&r, &records);
    }
}

#[test]
fn selected_group_rejects_foreign_later_batch_and_noncontiguous_ordinals() {
    for fault in 0..8 {
        let (_dir, mut r) = fixture();
        let records = vec![carrier(&r, 1), carrier(&r, 2)];
        let mut bad = records.clone();
        match fault {
            0 => bad[1].id.scope.region += 1,
            1 => bad[1].id.scope.incarnation_high ^= 1,
            2 => bad[1].id.scope.incarnation_low ^= 1,
            3 => bad[1].id.serial += 1,
            4 => bad[1].id.nonce += 1,
            5 => bad[1].ordinal = 1,
            6 => bad[1].ordinal = 3,
            7 => bad.swap(0, 1),
            _ => unreachable!(),
        }
        append_payload(&mut r, group_bytes(&bad), 7, bad[0].ordinal, 1, true);
        assert_group_rejected_without_prefix(&r, &records);
    }
}

#[test]
fn selected_groups_reject_duplicate_ordinals_and_normalized_payload_keys() {
    for duplicate_key in [false, true] {
        let (_dir, mut r) = fixture();
        let records = (1..=3)
            .map(|ordinal| carrier(&r, ordinal))
            .collect::<Vec<_>>();
        append_payload(&mut r, group_bytes(&records[..2]), 7, 1, 1, true);
        let mut tail = records[1..].to_vec();
        if duplicate_key {
            tail = vec![records[2].clone()];
            tail[0].payload = records[0].payload.clone();
        }
        append_payload(&mut r, group_bytes(&tail), 7, tail[0].ordinal, 2, true);
        let error = scan(&r, envelope(&records)).unwrap_err();
        assert!(error.to_string().contains(if duplicate_key {
            "duplicate normalized"
        } else {
            "ordinal"
        }));
    }
}

#[test]
fn provisional_group_cannot_supply_any_selected_fact() {
    let (_dir, mut r) = fixture();
    let records = vec![carrier(&r, 1), carrier(&r, 2)];
    append_payload(&mut r, group_bytes(&records), 7, 1, 1, false);
    assert!(scan(&r, envelope(&records)).is_err());
}

#[test]
fn committed_carriers_close_in_ordinal_order_and_skip_bad_old_attempt_bodies() {
    let (_dir, mut r) = fixture();
    let one = carrier(&r, 1);
    let mut two = carrier(&r, 2);
    two.payload = ControlPayload::Table {
        instance: Some(3),
        table: 1,
        element: 4,
        version: 9,
        roots: vec![],
    };
    let mut old = one.clone();
    old.id.nonce = 6;
    let (entry, _, _) = append(&mut r, &old, 6, 1, 1, true);
    let at = entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize;
    r.write(at, &[255; 24]).unwrap();
    append(&mut r, &two, 7, 2, 2, true);
    append(&mut r, &one, 7, 1, 3, true);
    let records = vec![one, two];
    assert_eq!(scan(&r, envelope(&records)).unwrap(), records);
}

#[test]
fn absent_or_provisional_carriers_cannot_fill_a_committed_batch() {
    for provisional in [false, true] {
        let (_dir, mut r) = fixture();
        let one = carrier(&r, 1);
        let two = carrier(&r, 2);
        append(&mut r, &one, 7, 1, 1, true);
        if provisional {
            append(&mut r, &two, 7, 2, 2, false);
        }
        assert!(scan(&r, envelope(&[one, two])).is_err());
    }
}

#[test]
fn selected_carrier_wrapper_scope_serial_nonce_and_ordinal_are_exact() {
    for fault in 0..5 {
        let (_dir, mut r) = fixture();
        let good = carrier(&r, 1);
        let seal = envelope(&[good.clone()]);
        let mut bad = good;
        let mut sequence = 1;
        match fault {
            0 => bad.id.scope.region = 1,
            1 => bad.id.serial += 1,
            2 => bad.id.nonce += 1,
            3 => sequence = 2,
            4 => bad.id.scope.incarnation_low ^= 1,
            _ => unreachable!(),
        }
        append(&mut r, &bad, 7, sequence, 1, true);
        assert!(scan(&r, seal).is_err(), "fault {fault}");
    }
}

#[test]
fn duplicate_committed_ordinal_is_not_idempotent_replay_of_one_lp() {
    let (_dir, mut r) = fixture();
    let one = carrier(&r, 1);
    append(&mut r, &one, 7, 1, 1, true);
    append(&mut r, &one, 7, 1, 2, true);
    assert!(
        scan(&r, envelope(&[one]))
            .unwrap_err()
            .to_string()
            .contains("ordinal")
    );
}

#[test]
fn singleton_rule_includes_preceding_other_attempt_entries() {
    for same_txid in [true, false] {
        let (_dir, mut r) = fixture();
        let one = carrier(&r, 1);
        let mut old = one.clone();
        old.id.nonce = 6;
        append(&mut r, &old, 6, 1, 4, false);
        append(&mut r, &one, 7, 1, if same_txid { 4 } else { 5 }, true);
        let result = scan(&r, envelope(&[one]));
        assert_eq!(result.is_err(), same_txid);
    }
}

#[test]
fn missing_or_corrupt_selected_body_is_fatal() {
    for missing in [true, false] {
        let (_dir, mut r) = fixture();
        let one = carrier(&r, 1);
        let (entry, chunk, _) = append(&mut r, &one, 7, 1, 1, true);
        if missing {
            r.retire_chunk_for_gc(chunk, BlockKind::ObjectData).unwrap();
        } else {
            let at = entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize + 40;
            r.write(at, &[255]).unwrap();
        }
        assert!(scan(&r, envelope(&[one])).is_err());
    }
}

#[test]
fn old_carrier_prefix_can_be_retired_and_reused_before_reopen() {
    let (dir, mut r) = fixture();
    let one = carrier(&r, 1);
    let mut old = one.clone();
    old.id.nonce = 6;
    let (_, data, log) = append(&mut r, &old, 6, 1, 1, true);
    r.force_gc_stream_rollover_for_test(GC_CARRIER_STREAM, true, true)
        .unwrap();
    append(&mut r, &one, 7, 1, 2, true);
    r.retire_chunk_for_gc(log, BlockKind::Log).unwrap();
    r.fence().unwrap();
    r.retire_chunk_for_gc(data, BlockKind::ObjectData).unwrap();
    r.fence().unwrap();
    let mut reused = false;
    for i in 0..r.view().num_blocks() as u32 {
        // Reuse through another maintenance namespace, without admitting an
        // ordinary writer against an uninstalled control authority.
        let block = r
            .alloc_log_block(crate::runtime::transaction::GC_COPY_STREAM, i)
            .unwrap();
        r.flush_log_block(block).unwrap();
        if block == log {
            reused = true;
            break;
        }
    }
    assert!(reused);
    r.fence().unwrap();
    drop(r);
    let r = FileBackedMemoryBlockRegion::open_for_test(&dir.path().join("carriers")).unwrap();
    assert_eq!(scan(&r, envelope(&[one.clone()])).unwrap(), vec![one]);
}

#[test]
fn duplicate_empty_log_sequence_and_wrong_scope_fail_before_closure() {
    let (_dir, mut r) = fixture();
    let one = carrier(&r, 1);
    r.alloc_log_block(GC_CARRIER_STREAM, 3).unwrap();
    r.alloc_log_block(GC_CARRIER_STREAM, 3).unwrap();
    assert!(
        scan(&r, envelope(&[one.clone()]))
            .unwrap_err()
            .to_string()
            .contains("duplicate")
    );
    let mut cursor = CarrierScanCursor::new(envelope(&[one])).unwrap();
    assert!(cursor.step(&r.view(), 1, 1).is_err());
    assert!(cursor.step(&r.view(), 0, 1).is_err());
    assert!(cursor.finish().is_err());
}

#[test]
fn empty_closure_is_explicit_and_incomplete_scan_never_finishes() {
    let (_dir, r) = fixture();
    let one = carrier(&r, 1);
    let empty = ControlBatchAccumulator::new(one.id)
        .unwrap()
        .finish()
        .unwrap()
        .0;
    assert!(
        CarrierScanCursor::new(empty.clone())
            .unwrap()
            .finish()
            .is_err()
    );
    assert!(scan(&r, empty).unwrap().is_empty());
}

#[test]
fn selected_log_generation_and_header_are_rechecked_before_body_read() {
    for fault in 0..4 {
        let (_dir, mut r) = fixture();
        let one = carrier(&r, 1);
        let (_, _, block) = append(&mut r, &one, 7, 1, 1, true);
        let mut cursor = CarrierScanCursor::new(envelope(&[one])).unwrap();
        while (cursor.block as usize) < r.view().num_blocks() {
            assert!(!cursor.step(&r.view(), 0, 1).unwrap());
        }
        if fault == 0 {
            let mut meta = r.view().block_meta(block).unwrap();
            meta.generation += 1;
            // Simulate a changed allocator identity, including the backend's
            // resident metadata view, rather than only altering mapped bytes.
            PersistentGcRegion::gc_write_block_meta(&mut r, block as usize, meta).unwrap();
        } else {
            let mut header = r.view().log_block_header(block).unwrap();
            match fault {
                1 => header.block_seq += 1,
                2 => header.stream_id = 123,
                3 => header.entry_count = u32::MAX,
                _ => unreachable!(),
            }
            r.write(block as usize * BLOCK_SIZE, &header.as_bytes())
                .unwrap();
        }
        assert!(cursor.step(&r.view(), 0, 1).is_err(), "fault {fault}");
        assert!(cursor.finish().is_err());
    }
}

#[test]
fn mixed_same_transaction_across_log_blocks_is_not_a_carrier_singleton() {
    let (_dir, mut r) = fixture();
    let one = carrier(&r, 1);
    append(&mut r, &one, 7, 1, 4, false);
    // Allocate the next logical block and refresh the stream cursor. The usual
    // test rollover helper rightly refuses an unresolved previous transaction.
    let next = r.alloc_log_block(GC_CARRIER_STREAM, 1).unwrap();
    r.flush_log_block(next).unwrap();
    r.fence().unwrap();
    r.refresh_from_image().unwrap();
    append(&mut r, &one, 7, 1, 4, true);
    assert!(
        scan(&r, envelope(&[one]))
            .unwrap_err()
            .to_string()
            .contains("singleton")
    );
}

#[test]
fn orphan_carrier_is_reserved_and_grants_no_production_authority() {
    let (_dir, mut r) = fixture();
    let one = carrier(&r, 1);
    append(&mut r, &one, 7, 1, 1, true);
    assert!(!closed_cuts::is_application_log_stream(GC_CARRIER_STREAM));
    // A committed carrier is not a committed control seal. Its alleged root 0
    // has no body and must not enter ordinary recovery or grant a replay cut.
    let recovered = recover_region(&r.view(), r.load_type_layout_metadata().unwrap()).unwrap();
    assert!(recovered.selected_control().is_none());
    assert!(recovered.application_frontier.is_empty());
    assert!(recovered.gc_records.is_empty());
    assert!(recovered.winners.is_empty());
    assert!(recovered.root_winners.is_empty());
    assert!(
        recovered
            .materialize_reachable_objects()
            .unwrap()
            .is_empty()
    );
    assert_eq!(recovered.committed_object_floors().unwrap().0, 0);
    assert_eq!(recovered.next_stream_id, 1);
    // A committed malformed/newest seal remains fatal; semantic tests exercise
    // that separately. This fixture deliberately contains no seal at all.
}
