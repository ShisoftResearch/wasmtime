use super::*;
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, io_measurement};

fn fixture(
    stream: u32,
    payloads: &[Vec<u8>],
) -> (
    tempfile::TempDir,
    FileBackedMemoryBlockRegion,
    Vec<(CommittedScanEvent, usize, usize)>,
) {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("opaque"), 64).unwrap();
    let mut addresses = Vec::new();
    for (ordinal, payload) in payloads.iter().enumerate() {
        let bytes = RecoveredGcRecord {
            stream_id: stream,
            txid: 1,
            epoch: 5,
            sequence: ordinal as u64,
            payload: payload.clone(),
        }
        .encode()
        .unwrap();
        let data = region.stream_cursor(stream | 0x4000_0000);
        let at = region.append_data_record(data, &bytes).unwrap();
        let mut entry = TxLogEntry::new(
            5,
            1,
            2 | u32::from(ordinal + 1 == payloads.len()),
            at.data_block,
            at.data_offset,
        );
        entry.set_role(TxLogEntryRole::Gc);
        entry
            .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
            .unwrap();
        entry.seal_crc32();
        let log = region.stream_cursor(stream);
        region.append_log_entry(log, entry).unwrap();
        addresses.push((
            at.data_block as usize * BLOCK_SIZE + at.data_offset as usize,
            bytes.len(),
        ));
    }
    let view = region.view();
    let physical = control::inventory::PhysicalInventory::scan(&view, 0).unwrap();
    let mut cursor = CommittedStreamCursor::new(view.storage_incarnation().unwrap(), stream);
    let mut events = Vec::new();
    loop {
        let p = cursor
            .step(&view, &physical.streams[&stream], 1, &mut |event| {
                if matches!(event, CommittedScanEvent::Entry { .. }) {
                    events.push(event);
                }
                Ok(())
            })
            .unwrap();
        if p.status == ScanStatus::Exhausted {
            break;
        }
        assert_ne!(p.status, ScanStatus::AwaitingCommit);
    }
    let entries = events
        .into_iter()
        .zip(addresses)
        .map(|(event, (offset, len))| (event, offset, len))
        .collect();
    (directory, region, entries)
}

fn scope(region: &FileBackedMemoryBlockRegion) -> ControlScope {
    let inc = region.view().storage_incarnation().unwrap();
    ControlScope {
        region: 0,
        incarnation_high: inc.high,
        incarnation_low: inc.low,
    }
}

#[test]
fn opaque_gc_empty_large_and_multi_entry_match_existing_decoder_without_payload_retention() {
    for stream in [7, 0x1fff_fffe] {
        let (_dir, region, entries) =
            fixture(stream, &[Vec::new(), vec![0xa5; 3 * BLOCK_SIZE + 137]]);
        for (event, offset, len) in entries {
            let CommittedScanEvent::Entry { entry, .. } = event else {
                unreachable!()
            };
            let old = RecoveredGcRecord::decode_record(
                &region.view().read(offset, len).unwrap(),
                stream,
                entry,
            )
            .unwrap();
            for budget in [
                ReadBudget { bytes: 1, work: 1 },
                ReadBudget { bytes: 56, work: 3 },
                ReadBudget {
                    bytes: u64::MAX,
                    work: u64::MAX,
                },
            ] {
                let mut cursor =
                    GcRecordValidationCursor::new(scope(&region), stream, event).unwrap();
                let _measurement = io_measurement::begin();
                loop {
                    let before = io_measurement::snapshot();
                    let p = cursor.step(&region.view(), budget).unwrap();
                    let after = io_measurement::snapshot();
                    assert_eq!(
                        p.bytes,
                        after.read_attempted_bytes - before.read_attempted_bytes
                    );
                    assert_eq!(after.write_attempted_calls, 0);
                    assert!(p.bytes <= budget.bytes && p.work <= budget.work);
                    assert!(p.work > 0 || p.done);
                    assert!(cursor.0.certificates.is_empty());
                    assert!(cursor.0.scratch.len() <= 48);
                    if p.done {
                        break;
                    }
                }
                assert_eq!(cursor.finish().unwrap(), (old.epoch, old.sequence));
            }
        }
    }
}

#[test]
fn opaque_gc_rejects_late_crc_wrapper_and_header_errors_before_exposing_identity() {
    for fault in 0..3 {
        let (_dir, mut region, entries) = fixture(7, &[vec![0x5a; BLOCK_SIZE + 17]]);
        let (event, offset, len) = entries[0];
        let mut bytes = region.view().read(offset, len).unwrap();
        match fault {
            0 => bytes[len - 1] ^= 1,
            1 => {
                bytes[32..36].copy_from_slice(&8u32.to_le_bytes());
            }
            _ => {
                bytes[20..24].copy_from_slice(&99u32.to_le_bytes());
            }
        }
        if fault != 0 {
            let crc = crc32fast::hash(&bytes[..len - 4]);
            bytes[len - 4..].copy_from_slice(&crc.to_le_bytes());
        }
        region.write(offset, &bytes).unwrap();
        let CommittedScanEvent::Entry { entry, .. } = event else {
            unreachable!()
        };
        assert!(RecoveredGcRecord::decode_record(&bytes, 7, entry).is_err());
        for budget in [
            ReadBudget { bytes: 1, work: 1 },
            ReadBudget { bytes: 56, work: 3 },
            ReadBudget {
                bytes: u64::MAX,
                work: u64::MAX,
            },
        ] {
            let mut cursor = GcRecordValidationCursor::new(scope(&region), 7, event).unwrap();
            loop {
                match cursor.step(&region.view(), budget) {
                    Ok(p) => assert!(!p.done),
                    Err(_) => break,
                }
            }
            assert!(cursor.step(&region.view(), budget).is_err());
            assert!(cursor.finish().is_err());
        }
    }
}
