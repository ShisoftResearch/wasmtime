use super::super::super::super::durable_log::{LogBlockHeader, RecoveredGcRecord};
use super::super::super::closed_cuts::ClosedLogPosition;
use super::super::super::committed_scan::CertifiedReplayCursorBuilder;
use super::super::super::control::inventory::{PhysicalInventory, PhysicalStream};
use super::super::super::control::{CertifiedResume, CertifiedStreamStart};
use super::*;
use crate::runtime::transaction::persist::GcPublicationOrigin;
use crate::runtime::vm::block_region::{BLOCK_SIZE, FileBackedMemoryBlockRegion};
use crate::runtime::vm::pack_object_granule_id;
use core::mem::size_of;

fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let dir = tempfile::tempdir().unwrap();
    let r =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("copy-read"), 128).unwrap();
    (dir, r)
}
fn scope(r: &FileBackedMemoryBlockRegion) -> ControlScope {
    let inc = r.view().storage_incarnation().unwrap();
    ControlScope {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
    }
}
fn object(id: u64, tx: u32, final_lp: bool) -> TxLogEntry {
    let mut e = TxLogEntry::new(
        pack_object_granule_id(PackedGranuleDomain::TStruct, id).unwrap(),
        1,
        (tx << 1) | u32::from(final_lp),
        u32::MAX,
        u32::MAX - 1,
    );
    e.set_data_block_generation(19).unwrap();
    e.set_role(TxLogEntryRole::TObjectPub);
    e.seal_crc32();
    e
}
fn genesis(r: &FileBackedMemoryBlockRegion, stream: u32) -> CommittedStreamCursor {
    CommittedStreamCursor::new(r.view().storage_incarnation().unwrap(), stream)
}
fn drive(
    cursor: &mut CopyContextStreamCursor,
    r: &FileBackedMemoryBlockRegion,
    index: &PhysicalStream,
    bytes: u64,
) -> Result<Vec<CopyContextStreamEvent>> {
    let mut events = Vec::new();
    loop {
        let before = events.len();
        let p = cursor.step(&r.view(), index, ReadBudget { bytes, work: 1 }, &mut |e| {
            events.push(e);
            Ok(())
        })?;
        assert!(p.bytes <= bytes && p.work <= 1);
        assert!(events.len() - before <= 1);
        if p.done {
            return Ok(events);
        }
        assert!(p.work > 0);
    }
}
#[test]
fn ordinary_adapter_matches_capture_at_one_byte_with_ordinals_and_uncommitted_tail() {
    let (_dir, mut r) = fixture();
    let stream = r.stream_cursor(7);
    let mut other = object(99, 3, false);
    other.logical_id = (PackedGranuleDomain::TGlobal as u64) << 60;
    other.set_role(TxLogEntryRole::TMemoryUndo);
    other.seal_crc32();
    for e in [
        other,
        object(1, 3, false),
        object(2, 3, true),
        object(3, 3, true),
        object(4, 9, false),
    ] {
        r.append_log_entry(stream, e).unwrap();
    }
    let view = r.view();
    let recovered = super::super::super::discover_streams(&view).unwrap();
    let expected = capture_copy_origins(&view, 0, &recovered).unwrap();
    assert_eq!(expected.len(), 3);
    assert_eq!(expected[&(1, 1)].publication.ordinal, 1);
    let inv = PhysicalInventory::scan(&view, 0).unwrap();
    for mode in [
        CopyContextStreamMode::Genesis,
        CopyContextStreamMode::Selected,
    ] {
        for bytes in [1, 56, 4096] {
            let mut cursor =
                CopyContextStreamCursor::new(scope(&r), 7, genesis(&r, 7), mode).unwrap();
            let got = drive(&mut cursor, &r, &inv.streams[&7], bytes).unwrap();
            let actual = got
                .into_iter()
                .map(|e| match e {
                    CopyContextStreamEvent::Ordinary(o) => {
                        (unpack_object_granule_id(o.entry.logical_id).unwrap().1, o)
                    }
                    _ => panic!("ordinary stream emitted certificate"),
                })
                .map(|(id, o)| ((id, o.entry.version), o))
                .collect::<BTreeMap<_, _>>();
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn empty_adapter_rejects_foreign_scope_or_mismatched_actual_scanner() {
    let (_dir, r) = fixture();
    let mut foreign = scope(&r);
    foreign.incarnation_low ^= 1;
    assert!(
        CopyContextStreamCursor::new(foreign, 7, genesis(&r, 7), CopyContextStreamMode::Genesis)
            .is_err()
    );
    assert!(
        CopyContextStreamCursor::new(scope(&r), 8, genesis(&r, 7), CopyContextStreamMode::Genesis)
            .is_err()
    );
    let mut cursor =
        CopyContextStreamCursor::new(scope(&r), 7, genesis(&r, 7), CopyContextStreamMode::Genesis)
            .unwrap();
    assert!(
        drive(&mut cursor, &r, &PhysicalStream::default(), 1)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn ordinary_callback_failure_poisons_and_never_resumes_partial_capture() {
    let (_dir, mut r) = fixture();
    let stream = r.stream_cursor(7);
    r.append_log_entry(stream, object(1, 3, true)).unwrap();
    let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let mut cursor =
        CopyContextStreamCursor::new(scope(&r), 7, genesis(&r, 7), CopyContextStreamMode::Genesis)
            .unwrap();
    let mut calls = 0;
    let error = loop {
        match cursor.step(
            &r.view(),
            &inv.streams[&7],
            ReadBudget { bytes: 1, work: 1 },
            &mut |_| {
                calls += 1;
                bail!("injected ordinary sink failure")
            },
        ) {
            Ok(p) => assert!(!p.done),
            Err(e) => break e,
        }
    };
    assert!(error.to_string().contains("injected ordinary sink failure"));
    assert_eq!(calls, 1);
    assert!(
        cursor
            .step(
                &r.view(),
                &inv.streams[&7],
                ReadBudget { bytes: 56, work: 1 },
                &mut |_| {
                    calls += 1;
                    Ok(())
                }
            )
            .is_err()
    );
    assert_eq!(calls, 1);
}

fn certificate(r: &FileBackedMemoryBlockRegion, serial: u64) -> GcCopyCertificate {
    let s = scope(r);
    let initial = GcObjectRecordRef {
        incarnation_high: s.incarnation_high,
        incarnation_low: s.incarnation_low,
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
    GcCopyCertificate {
        serial,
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
        replacement: if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            initial
        } else {
            GcObjectRecordRef {
                chunk: u32::MAX - 1,
                block: u32::MAX - 1,
                ..initial
            }
        },
    }
}
fn append_group(
    r: &mut FileBackedMemoryBlockRegion,
    certificates: &[GcCopyCertificate],
    tx: u32,
) -> (usize, usize) {
    let first = certificates[0];
    let payload = certificates
        .iter()
        .flat_map(|c| c.encode().unwrap())
        .collect();
    let record = RecoveredGcRecord {
        stream_id: GC_RELOCATION_STREAM,
        txid: tx,
        epoch: first.epoch,
        sequence: first.serial,
        payload,
    }
    .encode()
    .unwrap();
    let data = r.stream_cursor(0x4000_0000 | GC_RELOCATION_STREAM);
    let at = r.append_data_record(data, &record).unwrap();
    r.flush_data_chunk(at.chunk_start_block).unwrap();
    r.fence().unwrap();
    let mut e = TxLogEntry::new(
        first.epoch,
        tx,
        (tx << 1) | 1,
        at.data_block,
        at.data_offset,
    );
    e.set_role(TxLogEntryRole::Gc);
    e.set_data_block_generation(r.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    e.seal_crc32();
    let stream = r.stream_cursor(GC_RELOCATION_STREAM);
    r.append_log_entry(stream, e).unwrap();
    (
        at.data_block as usize * BLOCK_SIZE + at.data_offset as usize,
        record.len(),
    )
}

#[test]
fn certificate_group_waits_for_crc_and_commit_then_emits_one_per_work_or_refuses_direct() {
    let (_dir, mut r) = fixture();
    let a = certificate(&r, 1);
    let b = certificate(&r, 2);
    append_group(&mut r, &[a, b], 1);
    append_group(&mut r, &[b], 2);
    let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let index = &inv.streams[&GC_RELOCATION_STREAM];
    let mut cursor = CopyContextStreamCursor::new(
        scope(&r),
        GC_RELOCATION_STREAM,
        genesis(&r, GC_RELOCATION_STREAM),
        CopyContextStreamMode::Genesis,
    )
    .unwrap();
    let mut got = Vec::new();
    let mut authenticated_before_commit = false;
    loop {
        let before = got.len();
        let result = cursor.step(
            &r.view(),
            index,
            ReadBudget { bytes: 1, work: 1 },
            &mut |e| {
                got.push(e);
                Ok(())
            },
        );
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            match result {
                Ok(p) => {
                    assert!(!p.done);
                    continue;
                }
                Err(e) => {
                    assert!(e.to_string().contains(
                        "direct survivor witnesses require a selected main control seal"
                    ));
                    assert!(got.is_empty());
                    return;
                }
            }
        }
        let p = result.unwrap();
        assert!(p.bytes <= 1 && p.work <= 1);
        assert!(got.len() - before <= 1);
        if cursor.authenticated.is_some() {
            authenticated_before_commit = true;
            assert!(cursor.emitting.is_none());
            assert!(cursor.expected_commit.is_some());
            assert_eq!(
                got.len(),
                if cursor.previous_certificate.is_some() {
                    2
                } else {
                    0
                }
            );
        }
        if got.len() != before {
            assert_eq!(p.bytes, 0);
            assert_eq!(p.work, 1);
        }
        if p.done {
            break;
        }
    }
    assert!(authenticated_before_commit);
    assert_eq!(
        got,
        vec![
            CopyContextStreamEvent::Certificate(a),
            CopyContextStreamEvent::Certificate(b),
            CopyContextStreamEvent::Certificate(b)
        ]
    );
    let old = super::super::super::certificates::capture_copy_certificates(
        &r.view(),
        0,
        &super::super::super::discover_streams(&r.view()).unwrap(),
    )
    .unwrap();
    assert_eq!(old, vec![a, b, b]);
}

#[test]
fn certificate_crc_and_physical_order_errors_never_become_complete_or_direct_authority() {
    for corrupt_crc in [false, true] {
        let (_dir, mut r) = fixture();
        let a = certificate(&r, 2);
        let (at, len) = append_group(&mut r, &[a], 1);
        if corrupt_crc {
            let byte = r.view().read(at + len - 1, 1).unwrap()[0] ^ 1;
            r.write(at + len - 1, &[byte]).unwrap();
        } else {
            let b = certificate(&r, 1);
            append_group(&mut r, &[b], 2);
        }
        let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
        let index = &inv.streams[&GC_RELOCATION_STREAM];
        let mut cursor = CopyContextStreamCursor::new(
            scope(&r),
            GC_RELOCATION_STREAM,
            genesis(&r, GC_RELOCATION_STREAM),
            CopyContextStreamMode::Genesis,
        )
        .unwrap();
        let mut emitted = Vec::new();
        let error = loop {
            match cursor.step(
                &r.view(),
                index,
                ReadBudget { bytes: 56, work: 1 },
                &mut |e| {
                    emitted.push(e);
                    Ok(())
                },
            ) {
                Ok(p) => assert!(!p.done),
                Err(e) => break e,
            }
        };
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            assert!(
                error
                    .to_string()
                    .contains("direct survivor witnesses require a selected main control seal")
            );
            assert!(emitted.is_empty());
        } else if corrupt_crc {
            assert!(error.to_string().contains("GC record checksum mismatch"));
            assert!(emitted.is_empty());
        } else {
            assert!(
                error
                    .to_string()
                    .contains("certificates are not in monotonic commit order")
            );
            assert_eq!(emitted, vec![CopyContextStreamEvent::Certificate(a)]);
        }
        assert!(
            cursor
                .step(
                    &r.view(),
                    index,
                    ReadBudget { bytes: 56, work: 1 },
                    &mut |_| Ok(())
                )
                .is_err()
        );
    }
}

#[test]
fn selected_adapter_uses_actual_certified_start_and_does_not_read_covered_entries() {
    let (_dir, mut r) = fixture();
    let block = r.alloc_log_block(7, 8).unwrap();
    let mut covered = object(1, 3, true);
    covered.crc32 ^= 1;
    let suffix = object(2, 4, true);
    let mut h = r.view().log_block_header(block).unwrap();
    h.entry_count = 2;
    r.write(block as usize * BLOCK_SIZE, &h.as_bytes()).unwrap();
    for (i, e) in [covered, suffix].into_iter().enumerate() {
        let mut raw = [0u8; 32];
        raw[..8].copy_from_slice(&e.logical_id.to_le_bytes());
        for (j, x) in [
            e.version,
            e.tx_meta,
            e.data_block,
            e.data_offset,
            e.crc32,
            e.entry_meta,
        ]
        .into_iter()
        .enumerate()
        {
            raw[8 + j * 4..12 + j * 4].copy_from_slice(&x.to_le_bytes());
        }
        r.write(
            block as usize * BLOCK_SIZE + size_of::<LogBlockHeader>() + i * 32,
            &raw,
        )
        .unwrap();
    }
    let inv = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let index = &inv.streams[&7];
    let s = scope(&r);
    let start = CertifiedStreamStart::for_test(
        ClosedLogPosition {
            incarnation_high: s.incarnation_high,
            incarnation_low: s.incarnation_low,
            region: 0,
            stream: 7,
            log_block: block,
            log_generation: r.view().block_meta(block).unwrap().generation,
            block_sequence: 8,
            next_entry: 1,
            final_txid: 3,
        },
        2,
        21,
        CertifiedResume::RetainedBoundary,
    )
    .unwrap();
    let mut builder = CertifiedReplayCursorBuilder::from_start(start, 0);
    while builder
        .step_ranged(&r.view(), index, ReadBudget { bytes: 1, work: 1 })
        .unwrap()
        .status
        != ScanStatus::Exhausted
    {}
    let mut cursor = CopyContextStreamCursor::new(
        s,
        7,
        builder.finish().unwrap(),
        CopyContextStreamMode::Selected,
    )
    .unwrap();
    let result = drive(&mut cursor, &r, index, 1).unwrap();
    assert_eq!(result.len(), 1);
    let CopyContextStreamEvent::Ordinary(origin) = result[0] else {
        panic!("ordinary suffix")
    };
    assert_eq!(origin.entry, suffix);
    assert_eq!(origin.publication.final_lp.entry, 1);
    assert_eq!(origin.publication.ordinal, 0);
    assert!(
        drive(
            &mut CopyContextStreamCursor::new(s, 7, genesis(&r, 7), CopyContextStreamMode::Genesis)
                .unwrap(),
            &r,
            index,
            1
        )
        .is_err()
    );
}

#[test]
fn certificate_non_singleton_transaction_is_rejected_before_payload_or_direct_authority() {
    let (_dir, mut r) = fixture();
    let stream = r.stream_cursor(GC_RELOCATION_STREAM);
    for final_lp in [false, true] {
        // Absent payload addresses are intentional. Singleton framing must
        // reject the first entry before attempting to read certificate bytes.
        let mut entry = TxLogEntry::new(5, 1, 2 | u32::from(final_lp), u32::MAX, 0);
        entry.set_role(TxLogEntryRole::Gc);
        entry.seal_crc32();
        r.append_log_entry(stream, entry).unwrap();
    }
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let index = &inventory.streams[&GC_RELOCATION_STREAM];
    let mut cursor = CopyContextStreamCursor::new(
        scope(&r),
        GC_RELOCATION_STREAM,
        genesis(&r, GC_RELOCATION_STREAM),
        CopyContextStreamMode::Genesis,
    )
    .unwrap();
    let error = drive(&mut cursor, &r, index, 1).unwrap_err();
    let expected = if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        "direct survivor witnesses require a selected main control seal"
    } else {
        "certificate transaction must be a singleton GC final LP"
    };
    assert!(error.to_string().contains(expected), "{error:#}");
}

#[test]
fn corrupt_uncommitted_ordinary_metadata_is_not_silently_ignored() {
    let (_dir, mut r) = fixture();
    let mut entry = object(1, 3, false);
    entry.crc32 ^= 1;
    let stream = r.stream_cursor(7);
    r.append_log_entry(stream, entry).unwrap();
    let inventory = PhysicalInventory::scan(&r.view(), 0).unwrap();
    let legacy = capture_copy_origins(
        &r.view(),
        0,
        &super::super::super::discover_streams(&r.view()).unwrap(),
    )
    .unwrap_err();
    for mode in [
        CopyContextStreamMode::Genesis,
        CopyContextStreamMode::Selected,
    ] {
        let mut cursor = CopyContextStreamCursor::new(scope(&r), 7, genesis(&r, 7), mode).unwrap();
        let mut emitted = 0;
        let error = loop {
            match cursor.step(
                &r.view(),
                &inventory.streams[&7],
                ReadBudget { bytes: 1, work: 1 },
                &mut |_| {
                    emitted += 1;
                    Ok(())
                },
            ) {
                Ok(p) => assert!(!p.done),
                Err(e) => break e,
            }
        };
        assert_eq!(error.to_string(), legacy.to_string());
        assert_eq!(emitted, 0);
        assert!(
            cursor
                .step(
                    &r.view(),
                    &inventory.streams[&7],
                    ReadBudget { bytes: 56, work: 1 },
                    &mut |_| Ok(())
                )
                .is_err()
        );
    }
}
