use super::*;
use crate::runtime::transaction::persist::{GcObjectRecordRef, GcPublicationOrigin};
use crate::runtime::vm::block_region::{
    FileBackedMemoryBlockRegion, PersistentGcRegion, io_measurement,
};

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("ranged"), 64).unwrap();
    (dir, region)
}

fn group(region: &FileBackedMemoryBlockRegion, count: usize) -> Vec<GcCopyCertificate> {
    let inc = region.view().storage_incarnation().unwrap();
    // Impossible physical body addresses: certificate capture must not inspect
    // original, expected or replacement object bytes.
    let initial = GcObjectRecordRef {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
        chunk: u32::MAX - 2,
        block: u32::MAX - 2,
        generation: 1,
        offset: 32,
        len: 64,
        object: 42,
        version: 7,
        layout: 19,
        checksum: 1234,
    };
    (1..=count)
        .map(|serial| GcCopyCertificate {
            serial: serial as u64,
            epoch: 5,
            predecessor_serial: 0,
            kind: PackedGranuleDomain::TStruct as u32,
            origin: GcPublicationOrigin {
                stream: 3,
                txid: 8,
                final_log_block: 6,
                final_log_generation: 2,
                final_log_sequence: 9,
                final_log_entry: 10,
                publication_ordinal: 11,
                initial,
            },
            expected: initial,
            replacement: GcObjectRecordRef {
                chunk: u32::MAX - 1,
                block: u32::MAX - 1,
                ..initial
            },
        })
        .collect()
}

fn append(
    region: &mut FileBackedMemoryBlockRegion,
    certificates: &[GcCopyCertificate],
) -> (ControlScope, CommittedScanEvent, usize, usize) {
    let bytes = RecoveredGcRecord {
        stream_id: GC_RELOCATION_STREAM,
        txid: 1,
        epoch: certificates[0].epoch,
        sequence: certificates[0].serial,
        payload: certificates
            .iter()
            .flat_map(|c| c.encode().unwrap())
            .collect(),
    }
    .encode()
    .unwrap();
    let data = region.stream_cursor(GC_RELOCATION_STREAM | 0x4000_0000);
    let at = region.append_data_record(data, &bytes).unwrap();
    let mut entry = TxLogEntry::new(certificates[0].epoch, 1, 3, at.data_block, at.data_offset);
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    let stream = region.stream_cursor(GC_RELOCATION_STREAM);
    region.append_log_entry(stream, entry).unwrap();
    let view = region.view();
    let inc = view.storage_incarnation().unwrap();
    let streams = discover_streams(&view).unwrap();
    let index = streams
        .iter()
        .find(|s| s.stream_id == GC_RELOCATION_STREAM)
        .unwrap();
    let mut scan = CommittedStreamCursor::new(inc, GC_RELOCATION_STREAM);
    let mut event = None;
    loop {
        let progress = scan
            .step(&view, index, 1, &mut |e| {
                if matches!(e, CommittedScanEvent::Entry { .. }) {
                    event = Some(e);
                }
                Ok(())
            })
            .unwrap();
        if progress.status == ScanStatus::Exhausted {
            break;
        }
        assert_ne!(progress.status, ScanStatus::AwaitingCommit);
    }
    (
        ControlScope {
            region: 0,
            incarnation_high: inc.high,
            incarnation_low: inc.low,
        },
        event.unwrap(),
        at.data_block as usize * BLOCK_SIZE + at.data_offset as usize,
        bytes.len(),
    )
}

fn drain(
    region: &FileBackedMemoryBlockRegion,
    scope: ControlScope,
    event: CommittedScanEvent,
    budget: ReadBudget,
) -> Result<Vec<GcCopyCertificate>> {
    let _measurement = io_measurement::begin();
    let mut cursor = CertificateRecordCursor::new(scope, event)?;
    loop {
        let before = io_measurement::snapshot();
        let progress = cursor.step(&region.view(), budget)?;
        let after = io_measurement::snapshot();
        assert_eq!(
            after.read_attempted_bytes - before.read_attempted_bytes,
            progress.bytes
        );
        assert_eq!(after.write_attempted_calls, 0);
        assert!(!after.counter_overflowed);
        assert!(progress.bytes <= budget.bytes && progress.work <= budget.work);
        assert!(progress.work > 0 || progress.done);
        if progress.done {
            return cursor.finish();
        }
    }
}

#[test]
fn ranged_certificate_incomplete_and_invalid_singleton_grant_no_result() {
    let (_dir, mut region) = fixture();
    let mut certificates = group(&region, 1);
    #[cfg(feature = "transaction-address-offset")]
    {
        certificates[0].replacement = certificates[0].origin.initial;
    }
    let (scope, event, _, _) = append(&mut region, &certificates);
    #[cfg(feature = "transaction-address-offset")]
    assert!(CertificateRecordCursor::new(scope, event).is_err());
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        let mut cursor = CertificateRecordCursor::new(scope, event).unwrap();
        assert!(
            !cursor
                .step(&region.view(), ReadBudget { bytes: 1, work: 1 })
                .unwrap()
                .done
        );
        assert!(cursor.finish().is_err());
        let CommittedScanEvent::Entry {
            entry,
            position,
            mut publication,
        } = event
        else {
            unreachable!()
        };
        publication.ordinal = 1;
        assert!(
            CertificateRecordCursor::new(
                scope,
                CommittedScanEvent::Entry {
                    entry,
                    position,
                    publication
                }
            )
            .is_err()
        );
    }
}

#[cfg(not(feature = "transaction-address-offset"))]
mod object_table_addressing {
    use super::*;

    #[test]
    fn ranged_certificate_multiblock_matches_capture_with_tiny_and_drain_budgets() {
        let (_dir, mut region) = fixture();
        let expected = group(&region, BLOCK_SIZE / GcCopyCertificate::ENCODED_LEN + 3);
        let (scope, event, _, _) = append(&mut region, &expected);
        let view = region.view();
        assert_eq!(
            capture_copy_certificates(&view, 0, &discover_streams(&view).unwrap()).unwrap(),
            expected
        );
        for budget in [
            ReadBudget { bytes: 1, work: 1 },
            ReadBudget { bytes: 56, work: 3 },
            ReadBudget {
                bytes: u64::MAX,
                work: u64::MAX,
            },
        ] {
            assert_eq!(drain(&region, scope, event, budget).unwrap(), expected);
        }
    }

    #[test]
    fn ranged_certificate_crc_tail_and_extent_faults_never_expose_a_group() {
        for fault in 0..4 {
            let (_dir, mut region) = fixture();
            let certificates = group(&region, BLOCK_SIZE / GcCopyCertificate::ENCODED_LEN + 3);
            let (scope, event, offset, len) = append(&mut region, &certificates);
            match fault {
                0 => {
                    // All frames decode before the bad final CRC is reached.
                    let old = region.view().read(offset + len - 1, 1).unwrap();
                    region.write(offset + len - 1, &[old[0] ^ 1]).unwrap();
                }
                1 => {
                    // A valid frame with corrupted bytes still needs record CRC.
                    let old = region.view().read(offset + 36 + 40, 1).unwrap();
                    region.write(offset + 36 + 40, &[old[0] ^ 1]).unwrap();
                }
                2 => {
                    let block = u32::try_from((offset + len - 1) / BLOCK_SIZE).unwrap();
                    let mut meta = region.view().block_meta(block).unwrap();
                    meta.generation += 1;
                    PersistentGcRegion::gc_write_block_meta(&mut region, block as usize, meta)
                        .unwrap();
                }
                _ => {
                    let CommittedScanEvent::Entry { entry, .. } = event else {
                        unreachable!()
                    };
                    let meta = region.view().block_meta(entry.data_block).unwrap();
                    let mut header = region.view().data_chunk_header(meta.chunk_start).unwrap();
                    header.tail_block_delta = 0;
                    header.tail_in_block = 0;
                    region
                        .write(meta.chunk_start as usize * BLOCK_SIZE, &header.as_bytes())
                        .unwrap();
                }
            }
            let view = region.view();
            assert!(
                capture_copy_certificates(&view, 0, &discover_streams(&view).unwrap()).is_err()
            );
            for bytes in [1, 56, u64::MAX] {
                let mut cursor = CertificateRecordCursor::new(scope, event).unwrap();
                let budget = ReadBudget { bytes, work: 1 };
                loop {
                    match cursor.step(&view, budget) {
                        Ok(progress) => assert!(!progress.done),
                        Err(_) => break,
                    }
                }
                assert!(cursor.step(&view, budget).is_err());
                assert!(cursor.finish().is_err());
            }
        }
    }

    #[test]
    fn ranged_certificate_group_order_scope_and_envelope_checks_match_old_capture() {
        for fault in 0..5 {
            let (_dir, mut region) = fixture();
            let mut certificates = group(&region, 2);
            match fault {
                0 => certificates[1].serial = certificates[0].serial,
                1 => certificates[1].epoch += 1,
                2 => {
                    certificates[1].origin.initial.region = 1;
                    certificates[1].expected.region = 1;
                    certificates[1].replacement.region = 1;
                }
                3 => certificates[0].serial = 3,
                _ => {}
            }
            let (scope, event, offset, len) = append(&mut region, &certificates);
            if fault == 4 {
                let mut bytes = region.view().read(offset, len).unwrap();
                bytes[24..32].copy_from_slice(&99u64.to_le_bytes());
                let crc = crc32fast::hash(&bytes[..len - 4]);
                bytes[len - 4..].copy_from_slice(&crc.to_le_bytes());
                region.write(offset, &bytes).unwrap();
            }
            let view = region.view();
            assert!(
                capture_copy_certificates(&view, 0, &discover_streams(&view).unwrap()).is_err()
            );
            for bytes in [1, 56, u64::MAX] {
                assert!(drain(&region, scope, event, ReadBudget { bytes, work: 1 }).is_err());
            }
        }
    }
}
