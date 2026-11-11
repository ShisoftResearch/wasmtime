use super::*;
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, io_measurement};
use crate::runtime::vm::pack_object_granule_id;

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("stream"), 64).unwrap();
    (dir, region)
}

fn append(
    region: &mut FileBackedMemoryBlockRegion,
    object: u64,
    version: u32,
    txid: u32,
    final_lp: bool,
) {
    let cursor = region.stream_cursor(7);
    // Metadata capture must work after an original data body has retired.
    let mut entry = TxLogEntry::new(
        pack_object_granule_id(PackedGranuleDomain::TStruct, object).unwrap(),
        version,
        (txid << 1) | u32::from(final_lp),
        u32::MAX - 2,
        32,
    );
    entry.set_role(TxLogEntryRole::TObjectPub);
    entry.set_data_block_generation(1).unwrap();
    entry.seal_crc32();
    region.append_log_entry(cursor, entry).unwrap();
}

fn drain(
    region: &FileBackedMemoryBlockRegion,
    stream: u32,
    baseline: u64,
    budget: ReadBudget,
) -> Result<RetainedStreamMetadata> {
    let physical = PhysicalInventory::scan(&region.view(), 0)?;
    let inc = region.view().storage_incarnation()?;
    let mut cursor = RetainedStreamCursor::new(
        physical.scope,
        stream,
        CommittedStreamCursor::new(inc, stream),
        baseline,
    )?;
    let _measurement = io_measurement::begin();
    loop {
        let before = io_measurement::snapshot();
        let p = cursor.step(&region.view(), &physical.streams[&stream], budget)?;
        let after = io_measurement::snapshot();
        assert_eq!(
            after.read_attempted_bytes - before.read_attempted_bytes,
            p.bytes
        );
        assert_eq!(after.write_attempted_calls, 0);
        assert!(p.bytes <= budget.bytes && p.work <= budget.work);
        assert!(p.work > 0 || p.bytes > 0 || p.done);
        if p.done {
            return cursor.finish();
        }
    }
}

#[test]
fn retained_stream_matches_ordinary_provenance_and_committed_boundaries() {
    let (_dir, mut region) = fixture();
    append(&mut region, 1, 1, 1, true);
    append(&mut region, 2, 1, 2, false);
    append(&mut region, 2, 2, 2, true);
    append(&mut region, 3, 1, 3, false);
    let view = region.view();
    let expected =
        copy_origins::capture_copy_origins(&view, 0, &discover_streams(&view).unwrap()).unwrap();
    for budget in [
        ReadBudget { bytes: 1, work: 1 },
        ReadBudget { bytes: 56, work: 3 },
        ReadBudget {
            bytes: u64::MAX,
            work: u64::MAX,
        },
    ] {
        let result = drain(&region, 7, 3, budget).unwrap();
        assert_eq!(result.ordinary, expected);
        assert_eq!(result.application_commits, 5);
        assert_eq!(result.last.unwrap().final_txid, 2);
        assert!(result.certificates.is_empty());
        assert!(!result.ordinary.contains_key(&(3, 1)));
    }
}

#[test]
fn retained_stream_unfinished_and_zero_byte_scan_grant_no_result() {
    let (_dir, mut region) = fixture();
    append(&mut region, 1, 1, 1, true);
    let physical = PhysicalInventory::scan(&region.view(), 0).unwrap();
    let inc = region.view().storage_incarnation().unwrap();
    let mut cursor =
        RetainedStreamCursor::new(physical.scope, 7, CommittedStreamCursor::new(inc, 7), 0)
            .unwrap();
    assert!(
        cursor
            .step(
                &region.view(),
                &physical.streams[&7],
                ReadBudget { bytes: 0, work: 1 }
            )
            .is_err()
    );
    assert!(cursor.finish().is_err());
}

#[test]
fn retained_stream_feeds_all_publication_domains_to_global_validation() {
    let (_dir, mut region) = fixture();
    let logical_ids = [(3u64 << 60) | 41, (2u64 << 60) | 17, (15u64 << 60) | 99];
    for (index, logical_id) in logical_ids.into_iter().enumerate() {
        let txid = index as u32 + 1;
        let mut entry = TxLogEntry::new(logical_id, 1, (txid << 1) | 1, u32::MAX - 2, 32);
        entry.set_role(TxLogEntryRole::TObjectPub);
        entry.set_data_block_generation(1).unwrap();
        entry.seal_crc32();
        let log = region.stream_cursor(7);
        region.append_log_entry(log, entry).unwrap();
    }
    let result = drain(&region, 7, 0, ReadBudget { bytes: 56, work: 1 }).unwrap();
    assert!(result.ordinary.is_empty());
    let seen = result
        .publications
        .into_values()
        .map(|event| {
            let CommittedScanEvent::Entry { entry, .. } = event else {
                unreachable!()
            };
            entry.logical_id
        })
        .collect::<Vec<_>>();
    assert_eq!(seen, logical_ids);
}

#[test]
#[cfg(not(feature = "transaction-address-offset"))]
fn retained_stream_commits_authenticated_certificate_groups_before_exposing_them() {
    use crate::runtime::transaction::persist::{GcObjectRecordRef, GcPublicationOrigin};
    let (_dir, mut region) = fixture();
    let inc = region.view().storage_incarnation().unwrap();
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
    let certificate = GcCopyCertificate {
        serial: 1,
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
    };
    let stream = crate::runtime::transaction::GC_RELOCATION_STREAM;
    for (txid, cert, final_lp) in [
        (1, certificate, true),
        (
            2,
            GcCopyCertificate {
                serial: 9,
                ..certificate
            },
            false,
        ),
    ] {
        let cursor = region.stream_cursor(stream);
        let bytes = RecoveredGcRecord {
            stream_id: stream,
            txid,
            epoch: cert.epoch,
            sequence: cert.serial,
            payload: cert.encode().unwrap().to_vec(),
        }
        .encode()
        .unwrap();
        let data = region.stream_cursor(stream | 0x4000_0000);
        let at = region.append_data_record(data, &bytes).unwrap();
        let mut entry = TxLogEntry::new(
            cert.epoch,
            txid,
            (txid << 1) | u32::from(final_lp),
            at.data_block,
            at.data_offset,
        );
        entry.set_role(TxLogEntryRole::Gc);
        entry
            .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
            .unwrap();
        entry.seal_crc32();
        region.append_log_entry(cursor, entry).unwrap();
    }
    let view = region.view();
    let expected = super::super::super::certificates::capture_copy_certificates(
        &view,
        0,
        &discover_streams(&view).unwrap(),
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
        let result = drain(&region, stream, 0, budget).unwrap();
        assert_eq!(
            result.certificates.into_values().collect::<Vec<_>>(),
            expected
        );
        assert_eq!(result.application_commits, 0);
        assert_eq!(result.last, None);
    }
}
