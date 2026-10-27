use super::*;
use crate::runtime::transaction::persist::{GcPageReader, gc_control::*};
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("attempts"), 128).unwrap();
    (dir, region)
}
fn append(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    id: u64,
    txid: u32,
    committed: bool,
    payload: Vec<u8>,
) -> (u32, TxLogEntry) {
    append_sequence(region, stream, id, txid, committed, payload, id)
}
fn append_sequence(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    id: u64,
    txid: u32,
    committed: bool,
    payload: Vec<u8>,
    sequence: u64,
) -> (u32, TxLogEntry) {
    let raw = RecoveredGcRecord {
        stream_id: stream,
        txid,
        epoch: id,
        sequence,
        payload,
    }
    .encode()
    .unwrap();
    let data = region.stream_cursor(0x4000_0000 | stream);
    let location = region.append_data_record(data, &raw).unwrap();
    region.flush_data_chunk(location.chunk_start_block).unwrap();
    region.fence().unwrap();
    let mut entry = TxLogEntry::new(
        id,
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
    let cursor = region.stream_cursor(stream);
    let block = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
    (block, entry)
}
fn scan(region: &FileBackedMemoryBlockRegion) -> Result<Arc<ControlAttemptMetadata>> {
    let inventory = super::inventory(&region.view(), 0)?;
    let mut cursor = ControlAttemptCursor::default();
    while !cursor.step(&region.view(), &inventory, 1)? {}
    cursor.finish()
}
fn selected(
    region: &FileBackedMemoryBlockRegion,
    metadata: Arc<ControlAttemptMetadata>,
) -> Result<Option<ControlSeal>> {
    let mut cursor = ControlSealCursor::from_attempts(metadata);
    while !cursor.step(&region.view(), 0, 1)? {}
    cursor.latest()
}
#[test]
fn no_seal_orphans_and_provisional_lps_advance_independent_frontiers_without_bodies() {
    let (_dir, mut region) = fixture();
    append(&mut region, GC_CARRIER_STREAM, 9, 4, true, vec![0xff]);
    append(&mut region, GC_CARRIER_STREAM, 70, 12, false, vec![0xff]);
    append(&mut region, GC_CONTROL_STREAM, 23, 6, false, vec![0xff]);
    let metadata = scan(&region).unwrap();
    assert!(selected(&region, metadata.clone()).unwrap().is_none());
    assert_eq!(
        metadata.observed(),
        ObservedAttempts {
            max_control_serial: Some(23),
            max_carrier_nonce: Some(70),
            max_control_txid: Some(6),
            max_carrier_txid: Some(12)
        }
    );
    let next = metadata.allocation_frontiers(None).unwrap();
    assert_eq!(
        (
            next.next_control_serial,
            next.next_attempt_nonce,
            next.next_control_txid,
            next.next_carrier_txid
        ),
        (24, 71, 7, 13)
    );
}
#[test]
fn data_only_attempt_does_not_invent_lp_nonce_or_commit_authority() {
    let (_dir, mut region) = fixture();
    let data = region.stream_cursor(0x4000_0000 | GC_CARRIER_STREAM);
    let raw = RecoveredGcRecord {
        stream_id: GC_CARRIER_STREAM,
        txid: 99,
        epoch: 999,
        sequence: 1,
        payload: vec![0xff],
    }
    .encode()
    .unwrap();
    region.append_data_record(data, &raw).unwrap();
    let metadata = scan(&region).unwrap();
    assert_eq!(metadata.observed(), ObservedAttempts::default());
    assert!(selected(&region, metadata).unwrap().is_none());
}
#[test]
fn lost_ack_committed_seal_is_selected_before_corrupt_newest_body() {
    let (_dir, mut region) = fixture();
    let inc = region.view().storage_incarnation().unwrap();
    let id = ControlBatchId {
        scope: ControlScope {
            incarnation_high: inc.high,
            incarnation_low: inc.low,
            region: 0,
        },
        serial: 3,
        nonce: 7,
    };
    let envelope = ControlBatchAccumulator::new(id)
        .unwrap()
        .finish()
        .unwrap()
        .0;
    append(
        &mut region,
        GC_CONTROL_STREAM,
        3,
        1,
        true,
        envelope.encode().unwrap(),
    );
    let metadata = scan(&region).unwrap();
    let seal = selected(&region, metadata).unwrap().unwrap();
    assert_eq!(seal.read_envelope(&region.view(), 0).unwrap(), envelope);
    append(&mut region, GC_CONTROL_STREAM, 4, 2, true, vec![0xff]);
    let metadata = scan(&region).unwrap();
    let seal = selected(&region, metadata).unwrap().unwrap();
    assert_eq!(seal.serial(), 4);
    assert!(seal.read_envelope(&region.view(), 0).is_err());
}
#[test]
fn orphan_body_corruption_ignored_but_bad_lp_is_fatal_and_poisoned() {
    let (_dir, mut region) = fixture();
    let (block, entry) = append(&mut region, GC_CARRIER_STREAM, 7, 1, true, vec![0xff]);
    region
        .write(
            entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize,
            &[0xff; 8],
        )
        .unwrap();
    assert_eq!(scan(&region).unwrap().observed().max_carrier_nonce, Some(7));
    let offset = block as usize * BLOCK_SIZE
        + size_of::<super::super::super::super::durable_log::LogBlockHeader>()
        + 24;
    region
        .write(offset, &(entry.crc32 ^ 1).to_le_bytes())
        .unwrap();
    let inventory = PhysicalInventory::scan(&region.view(), 0).unwrap();
    let mut cursor = ControlAttemptCursor::default();
    loop {
        match cursor.step(&region.view(), &inventory, 1) {
            Ok(done) => assert!(!done),
            Err(_) => break,
        }
    }
    assert!(cursor.step(&region.view(), &inventory, 1).is_err());
    assert!(cursor.finish().is_err());
}
#[test]
fn exhaustion_is_failure_atomic_and_never_wraps_frontiers() {
    for stream in [GC_CONTROL_STREAM, GC_CARRIER_STREAM] {
        for txid_exhaustion in [false, true] {
            let (_dir, mut region) = fixture();
            append(
                &mut region,
                stream,
                if txid_exhaustion { 1 } else { u64::MAX },
                if txid_exhaustion { u32::MAX >> 1 } else { 1 },
                false,
                vec![0xff],
            );
            let metadata = scan(&region).unwrap();
            let before = metadata.observed();
            assert!(metadata.allocation_frontiers(None).is_err());
            assert!(metadata.allocation_frontiers(None).is_err());
            assert_eq!(metadata.observed(), before);
        }
    }
}
#[test]
fn metadata_capture_rechecks_count_generation_scope_and_order() {
    for fault in 0..4 {
        let (_dir, mut region) = fixture();
        let (block, _) = append(&mut region, GC_CONTROL_STREAM, 1, 1, false, vec![0xff]);
        let mut inventory = PhysicalInventory::scan(&region.view(), 0).unwrap();
        let mut cursor = ControlAttemptCursor::default();
        assert!(!cursor.step(&region.view(), &inventory, 1).unwrap());
        match fault {
            0 => {
                let mut h = region.log_block_header(block).unwrap();
                h.entry_count += 1;
                region
                    .write(block as usize * BLOCK_SIZE, &h.as_bytes())
                    .unwrap();
            }
            1 => inventory.streams.get_mut(&GC_CONTROL_STREAM).unwrap().logs[0].generation += 1,
            2 => inventory.scope.region = 1,
            _ => inventory.streams.get_mut(&GC_CONTROL_STREAM).unwrap().logs[0].sequence += 1,
        }
        assert!(cursor.step(&region.view(), &inventory, 1).is_err());
        assert!(cursor.finish().is_err());
    }
}
#[test]
fn singleton_reducers_share_one_metadata_allocation_and_reject_mixed_transaction() {
    let (_dir, mut region) = fixture();
    append(&mut region, GC_CONTROL_STREAM, 2, 1, false, vec![0xff]);
    append(&mut region, GC_CONTROL_STREAM, 2, 1, true, vec![0xff]);
    let metadata = scan(&region).unwrap();
    assert_eq!(
        metadata
            .allocation_frontiers(None)
            .unwrap()
            .next_control_serial,
        3
    );
    assert!(selected(&region, metadata).is_err());
}

#[test]
fn shared_reducers_reuse_metadata_and_selected_durable_floors() {
    let (_dir, mut region) = fixture();
    let inc = region.view().storage_incarnation().unwrap();
    let scope = ControlScope {
        region: 0,
        incarnation_high: inc.high,
        incarnation_low: inc.low,
    };
    let id = ControlBatchId {
        scope,
        serial: 3,
        nonce: 7,
    };
    let genesis = |stream| CapturedStream {
        scope,
        stream,
        state: CapturedStreamState::GenesisRetained {
            first_log: None,
            next_log_sequence: 0,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        },
    };
    let values = vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams: vec![genesis(GC_CARRIER_STREAM), genesis(GC_CONTROL_STREAM)],
            dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        }),
        ControlPayload::Floors(ControlFloors {
            forgotten_application_commits: 0,
            scope,
            next_object_id: 0,
            next_stream_id: 0,
            next_copy_serial: 1,
            next_control_serial: 100,
            next_attempt_nonce: 200,
            next_gc_epoch: 1,
            application_commits: 0,
        }),
    ];
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (i, payload) in values.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: i as u64 + 1,
            payload,
        };
        append_sequence(
            &mut region,
            GC_CARRIER_STREAM,
            id.nonce,
            i as u32 + 1,
            true,
            carrier.encode().unwrap(),
            carrier.ordinal,
        );
        batch.push(carrier).unwrap();
    }
    let envelope = batch.finish().unwrap().0;
    append(
        &mut region,
        GC_CONTROL_STREAM,
        id.serial,
        1,
        true,
        envelope.encode().unwrap(),
    );
    // Unselected corruption/provisional nonce is metadata, never a missing
    // component of the selected complete contract.
    append(&mut region, GC_CARRIER_STREAM, 90, 12, false, vec![0xff]);
    let metadata = scan(&region).unwrap();
    let mut seals = ControlSealCursor::from_attempts(metadata.clone());
    while !seals.step(&region.view(), 0, 1).unwrap() {}
    assert!(Arc::ptr_eq(&metadata, &seals.attempt_metadata().unwrap()));
    let mut carriers =
        super::super::carriers::CarrierScanCursor::from_attempts(envelope, metadata.clone())
            .unwrap();
    while !carriers.step(&region.view(), 0, 1).unwrap() {}
    assert_eq!(carriers.finish().unwrap().len(), 2);
    let bundle = ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&region.view()).unwrap(),
        0,
    )
    .unwrap()
    .unwrap();
    let frontiers = metadata.allocation_frontiers(Some(&bundle)).unwrap();
    assert_eq!(
        (
            frontiers.next_control_serial,
            frontiers.next_attempt_nonce,
            frontiers.next_control_txid,
            frontiers.next_carrier_txid
        ),
        (100, 200, 2, 13)
    );
}

#[test]
fn seal_reducer_rejects_metadata_changed_after_capture() {
    for change_count in [false, true] {
        let (_dir, mut region) = fixture();
        let (block, _) = append(&mut region, GC_CONTROL_STREAM, 2, 1, true, vec![0xff]);
        let metadata = scan(&region).unwrap();
        if change_count {
            let mut header = region.log_block_header(block).unwrap();
            header.entry_count += 1;
            region
                .write(block as usize * BLOCK_SIZE, &header.as_bytes())
                .unwrap();
        } else {
            let offset = block as usize * BLOCK_SIZE
                + size_of::<super::super::super::super::durable_log::LogBlockHeader>();
            region.write(offset, &[0xff]).unwrap();
        }
        let mut seals = ControlSealCursor::from_attempts(metadata);
        assert!(seals.step(&region.view(), 0, 1).is_err());
        assert!(seals.latest().is_err());
    }
}

#[test]
fn bootstrap_ignores_orphan_data_headers_without_hiding_selected_body_errors() {
    let (_dir, mut region) = fixture();
    let (_, entry) = append(&mut region, GC_CONTROL_STREAM, 8, 2, true, vec![0xff]);
    let chunk = region
        .view()
        .block_meta(entry.data_block)
        .unwrap()
        .chunk_start;
    region.write(chunk as usize * BLOCK_SIZE, &[0; 4]).unwrap();
    // Full semantic inventory remains strict, but cannot precede selection.
    assert!(PhysicalInventory::scan(&region.view(), 0).is_err());
    let metadata = scan(&region).unwrap();
    assert_eq!(metadata.observed().max_control_serial, Some(8));
    let mut seals = ControlSealCursor::default();
    while !seals.step(&region.view(), 0, 1).unwrap() {}
    let newest = seals.latest().unwrap().unwrap();
    assert_eq!(newest.serial(), 8);
    assert!(newest.read_envelope(&region.view(), 0).is_err());
}

#[test]
fn bootstrap_no_seal_orphan_bad_data_header_is_not_authority() {
    let (_dir, mut region) = fixture();
    let (_, entry) = append(&mut region, GC_CARRIER_STREAM, 19, 3, false, vec![0xff]);
    let chunk = region
        .view()
        .block_meta(entry.data_block)
        .unwrap()
        .chunk_start;
    region.write(chunk as usize * BLOCK_SIZE, &[0; 4]).unwrap();
    let metadata = scan(&region).unwrap();
    assert_eq!(
        metadata
            .allocation_frontiers(None)
            .unwrap()
            .next_attempt_nonce,
        20
    );
    assert!(selected(&region, metadata).unwrap().is_none());
}
