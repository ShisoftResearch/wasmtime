//! Committed GCRL2 certificate capture. Only certificate bytes and log metadata
//! are read; original, expected and replacement object bodies are never read.
//! The caller holds quiescent admission and supplies complete relocation logs.
//! Returned certificates are evidence for the later join, not validated bodies
//! or reclamation authority. Any error discards the entire partial capture.

use super::committed_scan::{CommittedScanEvent, CommittedStreamCursor, ScanStatus};
use super::*;
use crate::runtime::transaction::GC_RELOCATION_STREAM;
use crate::runtime::transaction::persist::GcCopyCertificate;

const WRAPPED_BYTES: usize = GcCopyCertificate::ENCODED_LEN + 16;
const RECORD_BYTES: usize = WRAPPED_BYTES + 24;

/// Capture singleton committed certificates in physical commit order. Equal
/// serials are preserved for the caller's exact-duplicate/conflict validation;
/// decreasing serials or epochs are rejected here. Missing prefixes require a
/// separately certified boundary and are never silently skipped by this API.
pub(crate) fn capture_copy_certificates(
    view: &BlockRegionBackendView<'_>,
    region: u32,
    streams: &[RecoveredStream],
) -> Result<Vec<GcCopyCertificate>> {
    let mut selected = streams
        .iter()
        .filter(|s| s.stream_id == GC_RELOCATION_STREAM);
    let Some(stream) = selected.next() else {
        return Ok(Vec::new());
    };
    ensure!(
        selected.next().is_none(),
        "duplicate relocation stream index"
    );
    let incarnation = view.storage_incarnation()?;
    capture_copy_certificates_from_cursor(
        view,
        region,
        stream,
        CommittedStreamCursor::new(incarnation, GC_RELOCATION_STREAM),
    )
}

/// The cursor is constructed by selected semantic membership or explicit
/// untrimmed discovery. No raw cut or caller boolean grants a replay prefix.
pub(crate) fn capture_copy_certificates_from_cursor(
    view: &BlockRegionBackendView<'_>,
    region: u32,
    stream: &dyn committed_scan::RecoveryLogIndex,
    mut cursor: CommittedStreamCursor,
) -> Result<Vec<GcCopyCertificate>> {
    let incarnation = view.storage_incarnation()?;
    let mut certificates: Vec<GcCopyCertificate> = Vec::new();
    let mut pending = None;
    loop {
        let progress = cursor.step(view, stream, 1024, &mut |event| {
            match event {
                CommittedScanEvent::Begin { .. } => {
                    ensure!(pending.is_none(), "unfinished certificate transaction");
                }
                CommittedScanEvent::Entry {
                    entry,
                    position,
                    publication,
                } => {
                    ensure!(
                        entry.role()? == TxLogEntryRole::Gc
                            && is_final_lp(entry)
                            && publication.ordinal == 0
                            && position == publication.final_lp
                            && pending.is_none(),
                        "certificate transaction must be a singleton GC final LP"
                    );
                    ensure!(
                        validate_entry_data_block(view, entry)?,
                        "committed certificate data is missing"
                    );
                    let (offset, tail) = DataChunkIndex.locate_data_record_offset(
                        view,
                        entry.data_block,
                        entry.data_offset,
                    )?;
                    let header = TxDataRecordHeader::from_bytes(view.read(offset, 24)?)?;
                    ensure!(
                        header.payload_len as usize == WRAPPED_BYTES
                            && offset
                                .checked_add(RECORD_BYTES)
                                .is_some_and(|end| end <= tail),
                        "invalid committed GCRL2 certificate size"
                    );
                    validate_gc_record_blocks(view, entry, WRAPPED_BYTES)?;
                    let record = RecoveredGcRecord::decode_record(
                        &view.read(offset, RECORD_BYTES)?,
                        GC_RELOCATION_STREAM,
                        entry,
                    )?;
                    let certificate = GcCopyCertificate::decode(&record.payload)?;
                    ensure!(
                        record.epoch == certificate.epoch && record.sequence == certificate.serial,
                        "certificate envelope epoch or serial mismatch"
                    );
                    for source in [
                        certificate.origin.initial,
                        certificate.expected,
                        certificate.replacement,
                    ] {
                        ensure!(
                            source.region == region
                                && source.incarnation_high == incarnation.high
                                && source.incarnation_low == incarnation.low,
                            "certificate storage scope mismatch"
                        );
                    }
                    pending = Some(certificate);
                }
                CommittedScanEvent::Commit { .. } => {
                    let certificate = pending
                        .take()
                        .context("committed certificate transaction is empty")?;
                    if let Some(previous) = certificates.last() {
                        ensure!(
                            certificate.serial >= previous.serial
                                && certificate.epoch >= previous.epoch,
                            "certificates are not in monotonic commit order"
                        );
                    }
                    certificates.push(certificate);
                }
            }
            Ok(())
        })?;
        match progress.status {
            ScanStatus::More => {}
            ScanStatus::Exhausted | ScanStatus::AwaitingCommit => {
                ensure!(pending.is_none(), "certificate scan ended before commit");
                return Ok(certificates);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::block_region::FileBackedMemoryBlockRegion;
    use super::*;
    use crate::runtime::transaction::persist::{GcObjectRecordRef, GcPublicationOrigin};

    fn certificate(
        view: &BlockRegionBackendView<'_>,
        region: u32,
        serial: u64,
    ) -> GcCopyCertificate {
        let inc = view.storage_incarnation().unwrap();
        // Impossible object addresses establish that capture does not read bodies.
        let initial = GcObjectRecordRef {
            incarnation_high: inc.high,
            incarnation_low: inc.low,
            region,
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
            replacement: GcObjectRecordRef {
                chunk: u32::MAX - 1,
                block: u32::MAX - 1,
                ..initial
            },
        }
    }

    fn append(
        region: &mut FileBackedMemoryBlockRegion,
        cert: GcCopyCertificate,
        txid: u32,
        final_lp: bool,
        role: TxLogEntryRole,
        payload: Vec<u8>,
        envelope_stream: u32,
        envelope_serial: u64,
    ) -> TxLogEntry {
        let stream = region.stream_cursor(GC_RELOCATION_STREAM);
        let bytes = RecoveredGcRecord {
            stream_id: envelope_stream,
            txid,
            epoch: cert.epoch,
            sequence: envelope_serial,
            payload,
        }
        .encode()
        .unwrap();
        let at = region.append_data_record(stream, &bytes).unwrap();
        let mut entry = TxLogEntry::new(
            cert.epoch,
            txid,
            (txid << 1) | u32::from(final_lp),
            at.data_block,
            at.data_offset,
        );
        entry.set_role(role);
        entry
            .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
            .unwrap();
        entry.seal_crc32();
        region.append_log_entry(stream, entry).unwrap();
        entry
    }
    fn append_cert(
        region: &mut FileBackedMemoryBlockRegion,
        cert: GcCopyCertificate,
        txid: u32,
    ) -> TxLogEntry {
        append(
            region,
            cert,
            txid,
            true,
            TxLogEntryRole::Gc,
            cert.encode().unwrap().to_vec(),
            GC_RELOCATION_STREAM,
            cert.serial,
        )
    }
    fn capture(region: &FileBackedMemoryBlockRegion, index: u32) -> Result<Vec<GcCopyCertificate>> {
        let view = region.view();
        capture_copy_certificates(&view, index, &discover_streams(&view)?)
    }

    #[test]
    fn certificates_file_backed_order_duplicates_multiblock_and_incomplete_tail() {
        let dir = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("certificates"), 128)
                .unwrap();
        let first = certificate(&region.view(), 7, 1);
        append_cert(&mut region, first, 1);
        append_cert(&mut region, first, 2);
        let conflict = GcCopyCertificate {
            origin: GcPublicationOrigin {
                publication_ordinal: 12,
                ..first.origin
            },
            ..first
        };
        append_cert(&mut region, conflict, 3);
        let mut expected = vec![first, first, conflict];
        let capacity =
            (region.view().block_size() - size_of::<LogBlockHeader>()) / size_of::<TxLogEntry>();
        for txid in 4..=capacity as u32 + 4 {
            append_cert(&mut region, first, txid);
            expected.push(first);
        }
        let second = GcCopyCertificate { serial: 2, ..first };
        append_cert(&mut region, second, capacity as u32 + 5);
        expected.push(second);
        let streams = discover_streams(&region.view()).unwrap();
        assert!(
            streams
                .iter()
                .find(|s| s.stream_id == GC_RELOCATION_STREAM)
                .unwrap()
                .log_blocks
                .len()
                > 1
        );
        // Bad certificate bytes in an incomplete transaction must not be read.
        append(
            &mut region,
            second,
            capacity as u32 + 6,
            false,
            TxLogEntryRole::Gc,
            vec![0],
            GC_RELOCATION_STREAM,
            3,
        );
        assert_eq!(capture(&region, 7).unwrap(), expected);
        assert!(capture(&region, 0).is_err());
    }

    #[test]
    fn certificates_file_backed_reject_committed_bad_formats_envelopes_and_scope() {
        let dir = tempfile::tempdir().unwrap();
        for case in 0..10 {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(
                &dir.path().join(format!("bad-{case}")),
                32,
            )
            .unwrap();
            let mut cert = certificate(&region.view(), 0, 1);
            if case == 6 {
                cert.origin.initial.incarnation_low ^= 1;
                cert.expected.incarnation_low ^= 1;
                cert.replacement.incarnation_low ^= 1;
            }
            let mut payload = cert.encode().unwrap().to_vec();
            match case {
                0 => {
                    payload = vec![0; 136];
                    payload[..5].copy_from_slice(b"GCRL1");
                }
                1 => {
                    payload.pop();
                }
                2 => payload.push(0),
                3 => payload[0] ^= 1,
                _ => {}
            }
            let role = if case == 7 {
                TxLogEntryRole::TObjectPub
            } else {
                TxLogEntryRole::Gc
            };
            let envelope = if case == 4 { 3 } else { GC_RELOCATION_STREAM };
            let serial = if case == 5 { 9 } else { cert.serial };
            if case == 8 {
                append(
                    &mut region,
                    cert,
                    1,
                    false,
                    TxLogEntryRole::Gc,
                    payload.clone(),
                    envelope,
                    serial,
                );
            }
            let entry = append(&mut region, cert, 1, true, role, payload, envelope, serial);
            if case == 9 {
                let at = entry.data_block as usize * region.view().block_size()
                    + entry.data_offset as usize;
                let damaged = region.view().read(at + RECORD_BYTES - 1, 1).unwrap()[0] ^ 1;
                region.write(at + RECORD_BYTES - 1, &[damaged]).unwrap();
            }
            assert!(capture(&region, 0).is_err(), "case {case}");
        }
    }

    #[test]
    fn certificates_file_backed_reject_order_and_missing_committed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        for case in 0..3 {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(
                &dir.path().join(format!("order-{case}")),
                32,
            )
            .unwrap();
            let first = certificate(&region.view(), 0, 2);
            append_cert(&mut region, first, 1);
            if case < 2 {
                let next = if case == 0 {
                    GcCopyCertificate { serial: 1, ..first }
                } else {
                    GcCopyCertificate {
                        serial: 3,
                        epoch: 4,
                        ..first
                    }
                };
                append_cert(&mut region, next, 2);
            } else {
                let stream = region.stream_cursor(GC_RELOCATION_STREAM);
                let mut missing = TxLogEntry::new(5, 2, 5, u32::MAX, 0);
                missing.set_role(TxLogEntryRole::Gc);
                missing.seal_crc32();
                region.append_log_entry(stream, missing).unwrap();
            }
            assert!(capture(&region, 0).is_err(), "case {case}");
        }
    }
}
