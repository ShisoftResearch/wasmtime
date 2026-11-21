//! Committed GCRL2 certificate capture. Only certificate bytes and log metadata
//! are read; original, expected and replacement object bodies are never read.
//! The caller holds quiescent admission and supplies complete relocation logs.
//! Returned certificates are evidence for the later join, not validated bodies
//! or reclamation authority. Any error discards the entire partial capture.

use super::committed_scan::{CommittedScanEvent, CommittedStreamCursor, ScanStatus};
use super::*;
use crate::runtime::transaction::GC_RELOCATION_STREAM;
use crate::runtime::transaction::persist::GcCopyCertificate;

mod ranged;
pub(crate) use ranged::{CertificateRecordCursor, GcRecordValidationCursor};

#[cfg(test)]
const RECORD_BYTES: usize = GcCopyCertificate::ENCODED_LEN + 40;

/// Capture committed certificate groups in physical commit order. Equal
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
                        <crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_COPIES_SURVIVORS,
                        "direct survivor witnesses require a selected main control seal"
                    );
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
                    let payload_len = usize::try_from(header.payload_len)?;
                    let record_len = payload_len
                        .checked_add(24)
                        .context("GC certificate record length overflow")?;
                    ensure!(
                        payload_len >= 16 + GcCopyCertificate::ENCODED_LEN
                            && (payload_len - 16) % GcCopyCertificate::ENCODED_LEN == 0
                            && offset
                                .checked_add(record_len)
                                .is_some_and(|end| end <= tail),
                        "invalid committed GCRL2 certificate group size"
                    );
                    validate_gc_record_blocks(view, entry, payload_len)?;
                    let record = RecoveredGcRecord::decode_record(
                        &view.read(offset, record_len)?,
                        GC_RELOCATION_STREAM,
                        entry,
                    )?;
                    let group = GcCopyCertificate::decode_group(&record.payload)?;
                    ensure!(
                        record.epoch == group[0].epoch && record.sequence == group[0].serial,
                        "certificate envelope epoch or serial mismatch"
                    );
                    ensure!(
                        group.iter().all(|certificate| !certificate.is_witness()),
                        "direct survivor witnesses require a selected main control seal"
                    );
                    for certificate in &group {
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
                    }
                    pending = Some(group);
                }
                CommittedScanEvent::Commit { .. } => {
                    let group = pending
                        .take()
                        .context("committed certificate transaction is empty")?;
                    let first = &group[0];
                    if let Some(previous) = certificates.last() {
                        ensure!(
                            first.serial >= previous.serial && first.epoch >= previous.epoch,
                            "certificates are not in monotonic commit order"
                        );
                    }
                    #[cfg(test)]
                    crate::runtime::transaction::recovery_measurement::certificate_group(
                        group.len(),
                    );
                    certificates.extend(group);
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
    fn certificates_file_backed_order_duplicates_multiblock_and_incomplete_tail_or_offset_selected_in_place()
     {
        #[cfg(feature = "transaction-address-offset")]
        {
            use super::super::object_metadata::carried_tests::offset_cases::{Case, check};
            return check(Case::OrderProvisional);
        }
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
    fn certificates_file_backed_reject_committed_bad_formats_envelopes_and_scope_or_offset_selected_in_place()
     {
        #[cfg(feature = "transaction-address-offset")]
        {
            use super::super::object_metadata::carried_tests::offset_cases::{Case, check};
            return check(Case::FormatsScope);
        }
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
    fn certificates_file_backed_reject_order_and_missing_committed_bytes_or_offset_selected_in_place()
     {
        #[cfg(feature = "transaction-address-offset")]
        {
            use super::super::object_metadata::carried_tests::offset_cases::{Case, check};
            return check(Case::OrderMissing);
        }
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

    fn group_payload(certificates: &[GcCopyCertificate]) -> Vec<u8> {
        certificates
            .iter()
            .flat_map(|c| c.encode().unwrap())
            .collect()
    }

    #[test]
    fn committed_certificate_groups_two_and_three_reopen_in_frame_order_or_offset_selected_in_place()
     {
        #[cfg(feature = "transaction-address-offset")]
        {
            use super::super::object_metadata::carried_tests::offset_cases::{Case, check};
            return check(Case::Groups);
        }
        let dir = tempfile::tempdir().unwrap();
        for count in [2, 3] {
            let path = dir.path().join(format!("group-{count}"));
            let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 64).unwrap();
            let first = certificate(&region.view(), 7, 11);
            let group = (0..count)
                .map(|index| GcCopyCertificate {
                    serial: first.serial + index * 7,
                    ..first
                })
                .collect::<Vec<_>>();
            append(
                &mut region,
                first,
                1,
                true,
                TxLogEntryRole::Gc,
                group_payload(&group),
                GC_RELOCATION_STREAM,
                first.serial,
            );
            assert_eq!(capture(&region, 7).unwrap(), group);
            assert!(capture(&region, 0).is_err());
            // Preserve the independent-wrapper exact replay behavior too.
            let last = *group.last().unwrap();
            append_cert(&mut region, last, 2);
            let mut expected = group;
            expected.push(last);
            region
                .flush(0, region.view().num_blocks() * region.view().block_size())
                .unwrap();
            region.fence().unwrap();
            drop(region);
            let reopened = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
            assert_eq!(capture(&reopened, 7).unwrap(), expected);
        }
    }

    #[test]
    fn committed_certificate_groups_reject_later_frames_with_valid_outer_crc_or_offset_selected_in_place()
     {
        #[cfg(feature = "transaction-address-offset")]
        {
            use super::super::object_metadata::carried_tests::offset_cases::{Case, check};
            return check(Case::LateFrames);
        }
        let dir = tempfile::tempdir().unwrap();
        for case in 0..14 {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(
                &dir.path().join(format!("group-bad-{case}")),
                64,
            )
            .unwrap();
            let earlier = certificate(&region.view(), 0, 1);
            append_cert(&mut region, earlier, 1);
            let first = GcCopyCertificate {
                serial: 11,
                ..earlier
            };
            let mut second = GcCopyCertificate {
                serial: 19,
                ..first
            };
            match case {
                1 => second.epoch += 1,
                2..=4 => {
                    for reference in [
                        &mut second.origin.initial,
                        &mut second.expected,
                        &mut second.replacement,
                    ] {
                        match case {
                            2 => reference.region += 1,
                            3 => reference.incarnation_high ^= 1,
                            4 => reference.incarnation_low ^= 1,
                            _ => unreachable!(),
                        }
                    }
                }
                5 => second.serial = first.serial,
                6 => second.serial = first.serial - 1,
                _ => {}
            }
            let mut payload = group_payload(&[first, second]);
            match case {
                0 => payload[GcCopyCertificate::ENCODED_LEN] ^= 1,
                8 => {
                    payload.pop();
                }
                9 => payload.push(0),
                10 => payload.clear(),
                11 => payload
                    [GcCopyCertificate::ENCODED_LEN + 8..GcCopyCertificate::ENCODED_LEN + 16]
                    .fill(0),
                _ => {}
            }
            let envelope = if case == 13 {
                GcCopyCertificate {
                    epoch: first.epoch + 1,
                    ..first
                }
            } else {
                first
            };
            let entry = append(
                &mut region,
                envelope,
                2,
                true,
                TxLogEntryRole::Gc,
                payload,
                GC_RELOCATION_STREAM,
                if case == 7 {
                    second.serial
                } else {
                    first.serial
                },
            );
            if case == 12 {
                // Claim one more complete frame, beyond the actual chunk tail.
                let at = entry.data_block as usize * region.view().block_size()
                    + entry.data_offset as usize;
                let mut header =
                    TxDataRecordHeader::from_bytes(region.view().read(at, 24).unwrap()).unwrap();
                header.payload_len += GcCopyCertificate::ENCODED_LEN as u32;
                region.write(at, &header.as_bytes()).unwrap();
            } else {
                // append() re-encoded the wrapper AFTER the body was damaged:
                // its full CRC is valid, including the malformed later frame.
                let (at, _) = DataChunkIndex
                    .locate_data_record_offset(&region.view(), entry.data_block, entry.data_offset)
                    .unwrap();
                let header =
                    TxDataRecordHeader::from_bytes(region.view().read(at, 24).unwrap()).unwrap();
                let record = region
                    .view()
                    .read(at, 24 + header.payload_len as usize)
                    .unwrap();
                RecoveredGcRecord::decode_record(&record, GC_RELOCATION_STREAM, entry).unwrap();
            }
            // Neither the valid first frame nor the earlier committed wrapper
            // can be returned as a partial successful capture.
            assert!(capture(&region, 0).is_err(), "case {case}");
        }
    }

    #[test]
    fn certificate_groups_require_one_final_lp_and_ignore_provisional_bodies_or_offset_selected_in_place()
     {
        #[cfg(feature = "transaction-address-offset")]
        {
            use super::super::object_metadata::carried_tests::offset_cases::{Case, check};
            return check(Case::SingletonProvisional);
        }
        let dir = tempfile::tempdir().unwrap();
        for committed in [false, true] {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(
                &dir.path().join(format!("group-provisional-{committed}")),
                64,
            )
            .unwrap();
            let first = certificate(&region.view(), 0, 1);
            append_cert(&mut region, first, 1);
            let second = GcCopyCertificate { serial: 7, ..first };
            let third = GcCopyCertificate {
                serial: 13,
                ..first
            };
            let mut payload = group_payload(&[second, third]);
            if !committed {
                payload[GcCopyCertificate::ENCODED_LEN] ^= 1;
            }
            append(
                &mut region,
                second,
                2,
                false,
                TxLogEntryRole::Gc,
                payload.clone(),
                GC_RELOCATION_STREAM,
                second.serial,
            );
            assert_eq!(capture(&region, 0).unwrap(), vec![first]);
            if committed {
                // A preceding provisional LP in this SAME transaction means
                // the final LP is not the required singleton publication.
                append(
                    &mut region,
                    second,
                    2,
                    true,
                    TxLogEntryRole::Gc,
                    payload,
                    GC_RELOCATION_STREAM,
                    second.serial,
                );
                assert!(capture(&region, 0).is_err());
            }
        }
    }

    #[test]
    fn certificate_group_crc_covers_every_frame_and_wrapper_length_or_offset_selected_in_place() {
        #[cfg(feature = "transaction-address-offset")]
        {
            use super::super::object_metadata::carried_tests::offset_cases::{Case, check};
            return check(Case::Crc);
        }
        let dir = tempfile::tempdir().unwrap();
        for case in 0..2 {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(
                &dir.path().join(format!("group-crc-{case}")),
                64,
            )
            .unwrap();
            let first = certificate(&region.view(), 0, 1);
            let second = GcCopyCertificate { serial: 7, ..first };
            let entry = append(
                &mut region,
                first,
                1,
                true,
                TxLogEntryRole::Gc,
                group_payload(&[first, second]),
                GC_RELOCATION_STREAM,
                first.serial,
            );
            let at =
                entry.data_block as usize * region.view().block_size() + entry.data_offset as usize;
            if case == 0 {
                // Alter a semantically valid later frame, without resealing.
                let offset = at + 24 + 12 + GcCopyCertificate::ENCODED_LEN + 64;
                let changed = region.view().read(offset, 1).unwrap()[0] ^ 1;
                region.write(offset, &[changed]).unwrap();
            } else {
                // A declared singleton prefix cannot reuse the group's CRC.
                let mut header =
                    TxDataRecordHeader::from_bytes(region.view().read(at, 24).unwrap()).unwrap();
                header.payload_len -= GcCopyCertificate::ENCODED_LEN as u32;
                region.write(at, &header.as_bytes()).unwrap();
            }
            assert!(capture(&region, 0).is_err(), "case {case}");
        }
    }

    #[test]
    fn certificate_group_recovery_has_no_producer_cap_and_checks_later_blocks_or_offset_selected_in_place()
     {
        #[cfg(feature = "transaction-address-offset")]
        {
            use super::super::object_metadata::carried_tests::offset_cases::{Case, check};
            return check(Case::Large);
        }
        use crate::runtime::vm::block_region::PersistentGcRegion;

        let dir = tempfile::tempdir().unwrap();
        for case in 0..3 {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(
                &dir.path().join(format!("group-multiblock-{case}")),
                64,
            )
            .unwrap();
            let first = certificate(&region.view(), 0, 1);
            let count = region.view().block_size() / GcCopyCertificate::ENCODED_LEN + 3;
            let group = (0..count)
                .map(|index| GcCopyCertificate {
                    serial: 1 + index as u64 * 7,
                    ..first
                })
                .collect::<Vec<_>>();
            let payload = group_payload(&group);
            assert!(payload.len() > 64 * 1024);
            assert_eq!(GcCopyCertificate::decode_group(&payload).unwrap(), group);
            let entry = append(
                &mut region,
                first,
                1,
                true,
                TxLogEntryRole::Gc,
                payload.clone(),
                GC_RELOCATION_STREAM,
                first.serial,
            );
            let streams = discover_streams(&region.view()).unwrap();
            assert_eq!(
                capture_copy_certificates(&region.view(), 0, &streams).unwrap(),
                group
            );
            let offset =
                entry.data_block as usize * region.view().block_size() + entry.data_offset as usize;
            let record_len = 40 + payload.len();
            let last = ((offset + record_len - 1) / region.view().block_size()) as u32;
            assert!(last > entry.data_block);
            match case {
                0 => continue,
                1 => {
                    let mut meta = region.view().block_meta(last).unwrap();
                    meta.generation += 1;
                    region.gc_write_block_meta(last as usize, meta).unwrap();
                }
                2 => {
                    // Alter the final frame while retaining a valid frame codec;
                    // only the full wrapper CRC can catch this changed ordinal.
                    let at = offset + 36 + (count - 1) * GcCopyCertificate::ENCODED_LEN + 64;
                    assert!(at / region.view().block_size() > entry.data_block as usize);
                    let changed = region.view().read(at, 1).unwrap()[0] ^ 1;
                    region.write(at, &[changed]).unwrap();
                }
                _ => unreachable!(),
            }
            assert!(
                capture_copy_certificates(&region.view(), 0, &streams).is_err(),
                "case {case}"
            );
        }
    }
}
