//! Scenario-specific OFFSET equivalents. GCIP codec checks below do not claim
//! raw relocation-stream publication support. Authority checks always use the
//! actual complete selected C and its real retained in-place object.
use super::*;

#[derive(Clone, Copy)]
pub(in crate::runtime::vm::memory::tmemory::recovery) enum Case {
    OrderProvisional,
    FormatsScope,
    OrderMissing,
    Groups,
    LateFrames,
    SingletonProvisional,
    Crc,
    Large,
    RetiredOriginCarry,
    StaleExpectedAndDuplicate,
    ForgedOriginBeforeBody,
    MissingCurrentBody,
}
fn selected_identity(f: &Fixture) {
    let bundle = ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&f.region.view()).unwrap(),
        0,
    )
    .unwrap()
    .unwrap();
    assert_eq!(bundle.id().serial, 2);
    assert_eq!(*bundle.copies().next().unwrap().certificate(), f.last);
    let members = bundle.chain_members().copied().collect::<Vec<_>>();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].reference, f.last.replacement);
    assert_eq!(
        members[0].publication.stream,
        f.ordinary.publication.final_lp.stream
    );
    assert_eq!(
        members[0].publication.transaction,
        f.ordinary.publication.txid
    );
    assert_eq!(members[0].timestamp, 3);
    assert_eq!(members[0].predecessor, 0);
    assert!(members[0].committed && members[0].current_chain);
    let recovered = recover_region(&f.region.view(), TypeLayoutRegistry::default()).unwrap();
    let live = recovered.materialize_reachable_objects().unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!((live[0].object_id, live[0].version), (41, 3));
    let outer = TxDataRecordHeader::from_bytes(&f.bytes[..24]).unwrap();
    live[0]
        .with_view_record_bytes(&f.region.view(), &mut |body| {
            assert_eq!(body, &f.bytes[24..24 + outer.payload_len as usize]);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        read_gc_object_ref_in_view(
            &f.region.view(),
            f.region.storage_incarnation().unwrap(),
            f.last.replacement,
            false,
        )
        .unwrap(),
        f.bytes,
        "the complete immutable certificate bundle must also match"
    );
}
fn image(f: &Fixture) -> Vec<u8> {
    f.region
        .view()
        .read(0, f.region.view().bytes_len())
        .unwrap()
}
fn selected_error_unchanged(f: &Fixture, needle: &str) {
    let before = image(f);
    let error = ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&f.region.view()).unwrap(),
        0,
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains(needle), "{error:#}");
    assert_eq!(image(f), before);
}
fn selected_carrier(f: &Fixture) -> (TxLogEntry, usize, RecoveredGcRecord) {
    let bundle = ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&f.region.view()).unwrap(),
        0,
    )
    .unwrap()
    .unwrap();
    let refs = bundle.protection_refs_for_test();
    let (_, _, entry) = *refs.last().unwrap();
    let at = entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize;
    let h = TxDataRecordHeader::from_bytes(f.region.view().read(at, 24).unwrap()).unwrap();
    let bytes = f
        .region
        .view()
        .read(at, 24 + h.payload_len as usize)
        .unwrap();
    (
        entry,
        at,
        RecoveredGcRecord::decode_record(&bytes, GC_CARRIER_STREAM, entry).unwrap(),
    )
}
fn codec_group(f: &Fixture, n: u64) -> Vec<u8> {
    (1..=n)
        .flat_map(|serial| GcCopyCertificate { serial, ..f.last }.encode().unwrap())
        .collect()
}
fn raw_relocation_refused(f: &mut Fixture) {
    append_gc(
        &mut f.region,
        GC_RELOCATION_STREAM,
        91,
        f.last.epoch,
        f.last.serial,
        f.last.encode().unwrap().to_vec(),
    );
    let before = image(f);
    let error = certificates::capture_copy_certificates(
        &f.region.view(),
        0,
        &discover_streams(&f.region.view()).unwrap(),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("direct survivor witnesses require a selected main control seal")
    );
    assert_eq!(image(f), before);
}
fn provisional(f: &mut Fixture, stream: u32, serial: u64, txid: u32) {
    // Deliberately malformed payload: a provisional attempt must not decode it.
    let record = RecoveredGcRecord {
        stream_id: stream,
        txid,
        epoch: serial,
        sequence: serial,
        payload: vec![0xff; 97],
    }
    .encode()
    .unwrap();
    let data = f.region.stream_cursor(0x4000_0000 | stream);
    let at = f.region.append_data_record(data, &record).unwrap();
    let mut entry = TxLogEntry::new(serial, txid, txid << 1, at.data_block, at.data_offset);
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(
            f.region
                .view()
                .block_meta(at.data_block)
                .unwrap()
                .generation,
        )
        .unwrap();
    entry.seal_crc32();
    f.region.flush_data_chunk(at.chunk_start_block).unwrap();
    f.region.fence().unwrap();
    let log = f.region.stream_cursor(stream);
    let block = f.region.append_log_entry(log, entry).unwrap();
    f.region.flush_log_block(block).unwrap();
    f.region.fence().unwrap();
}
fn publish_large_selected(f: &mut Fixture) {
    let prior = ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&f.region.view()).unwrap(),
        0,
    )
    .unwrap()
    .unwrap();
    let id = ControlBatchId {
        scope: prior.id().scope,
        serial: 3,
        nonce: 13,
    };
    let mut floor = prior.floors().next().unwrap().clone();
    let root_count = BLOCK_SIZE / size_of::<u64>() + 1;
    floor.next_object_id = root_count as u64 + 1;
    let mut values = vec![
        ControlPayload::CaptureContract(prior.contract().clone()),
        ControlPayload::Floors(floor),
        ControlPayload::Global {
            instance: None,
            index: 0,
            version: 1,
            roots: vec![41],
        },
    ];
    // Carry the selected member outcomes exactly into the larger replacement
    // seal, just as the in-place certificate itself is carried unchanged.
    values.extend(
        prior
            .chain_members()
            .copied()
            .map(ControlPayload::ChainMember),
    );
    values.extend([
        ControlPayload::Copy(f.last.encode().unwrap()),
        ControlPayload::Table {
            instance: None,
            table: 5,
            element: 0,
            version: 1,
            roots: (1..=root_count as u64).collect(),
        },
    ]);
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (i, payload) in values.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: i as u64 + 1,
            payload,
        };
        let encoded = carrier.encode().unwrap();
        if matches!(carrier.payload, ControlPayload::Table { .. }) {
            assert!(encoded.len() > BLOCK_SIZE);
        }
        append_gc(
            &mut f.region,
            GC_CARRIER_STREAM,
            200 + i as u32,
            id.nonce,
            carrier.ordinal,
            encoded,
        );
        batch.push(carrier).unwrap();
    }
    let envelope = batch.finish().unwrap().0;
    append_gc(
        &mut f.region,
        GC_CONTROL_STREAM,
        203,
        id.serial,
        id.serial,
        envelope.encode().unwrap(),
    );
    let selected = ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&f.region.view()).unwrap(),
        0,
    )
    .unwrap()
    .unwrap();
    assert_eq!(selected.id(), id);
    assert_eq!(
        selected.chain_members().collect::<Vec<_>>(),
        prior.chain_members().collect::<Vec<_>>(),
    );
    assert_eq!(
        selected
            .roots()
            .find(|r| matches!(
                r.key(),
                crate::runtime::transaction::PersistentRootKey::TableElement(_)
            ))
            .unwrap()
            .roots()
            .len(),
        root_count
    );
}

pub(in crate::runtime::vm::memory::tmemory::recovery) fn check(case: Case) {
    let mut f = in_place_fixture(|_| {});
    selected_identity(&f);
    match case {
        Case::OrderProvisional => {
            let capacity = (BLOCK_SIZE - size_of::<LogBlockHeader>()) / size_of::<TxLogEntry>();
            for i in 0..capacity + 3 {
                provisional(&mut f, GC_CONTROL_STREAM, 10 + i as u64, 1000 + i as u32);
            }
            // Generic recovery discovery deliberately retains only the latest
            // control block. This assertion needs the full physical inventory.
            let inventory = PhysicalInventory::scan(&f.region.view(), 0).unwrap();
            assert!(inventory.streams[&GC_CONTROL_STREAM].logs.len() > 1);
            selected_identity(&f); // No high provisional attempt became the head.
        }
        Case::FormatsScope => {
            for fault in 0..4 {
                let mut f = in_place_fixture(|_| {});
                let (_, at, mut record) = selected_carrier(&f);
                let start = record.payload.len() - GcCopyCertificate::ENCODED_LEN;
                match fault {
                    0 => record.payload[start] ^= 1,
                    1 => {
                        record.payload.pop();
                    }
                    2 => record.payload[start + 72] ^= 1, // original scope differs, outer CRC restored
                    _ => {
                        record.payload[start + 32..start + 36].copy_from_slice(&0u32.to_le_bytes())
                    }
                }
                let bytes = record.encode().unwrap();
                f.region.write(at, &bytes).unwrap();
                selected_error_unchanged(
                    &f,
                    match fault {
                        0 => "framing",
                        1 => "truncated",
                        2 => "GCIP1 requires",
                        _ => "object kind",
                    },
                );
            }
        }
        Case::OrderMissing => {
            let mut bytes = codec_group(&f, 3);
            let first = bytes[..264].to_vec();
            let last = bytes[528..].to_vec();
            bytes[..264].copy_from_slice(&last);
            bytes[528..].copy_from_slice(&first);
            assert!(
                GcCopyCertificate::decode_group(&bytes)
                    .unwrap_err()
                    .to_string()
                    .contains("strictly increasing")
            );
            let (entry, _, _) = selected_carrier(&f);
            let mut meta = f.region.view().block_meta(entry.data_block).unwrap();
            meta.generation += 1;
            PersistentGcRegion::gc_write_block_meta(&mut f.region, entry.data_block as usize, meta)
                .unwrap();
            selected_error_unchanged(&f, "missing or reused");
        }
        Case::Groups => {
            for n in [2, 3] {
                let bytes = codec_group(&f, n);
                let decoded = GcCopyCertificate::decode_group(&bytes).unwrap();
                assert_eq!(decoded.len(), n as usize);
                assert_eq!(
                    decoded.iter().map(|c| c.serial).collect::<Vec<_>>(),
                    (1..=n).collect::<Vec<_>>()
                );
            }
            selected_identity(&f);
            raw_relocation_refused(&mut f);
        }
        Case::LateFrames => {
            let valid = codec_group(&f, 3);
            for at in [264, 528] {
                let mut bad = valid.clone();
                bad[at] ^= 1;
                assert!(GcCopyCertificate::decode_group(&bad).is_err());
            }
            let (_, at, mut record) = selected_carrier(&f);
            let replacement_offset =
                record.payload.len() - GcCopyCertificate::ENCODED_LEN + 200 + 32;
            record.payload[replacement_offset] ^= 4;
            // Valid outer CRC cannot hide a later invalid typed certificate.
            f.region.write(at, &record.encode().unwrap()).unwrap();
            selected_error_unchanged(&f, "GCIP1 requires");
        }
        Case::SingletonProvisional => {
            provisional(&mut f, GC_CARRIER_STREAM, 13, 71);
            provisional(&mut f, GC_CONTROL_STREAM, 99, 72);
            selected_identity(&f);
            raw_relocation_refused(&mut f);
        }
        Case::Crc => {
            let group = codec_group(&f, 3);
            let record = RecoveredGcRecord {
                stream_id: GC_RELOCATION_STREAM,
                txid: 9,
                epoch: f.last.epoch,
                sequence: 1,
                payload: group,
            };
            let encoded = record.encode().unwrap();
            let mut entry = TxLogEntry::new(record.epoch, 9, 19, 0, 0);
            entry.set_role(TxLogEntryRole::Gc);
            entry.seal_crc32();
            for offset in [24 + 12, 24 + 12 + 264, 24 + 12 + 528, encoded.len() - 1] {
                let mut bad = encoded.clone();
                bad[offset] ^= 1;
                assert!(
                    RecoveredGcRecord::decode_record(&bad, GC_RELOCATION_STREAM, entry)
                        .unwrap_err()
                        .to_string()
                        .contains("checksum")
                );
            }
            let (_, at, record) = selected_carrier(&f);
            let n = record.encode().unwrap().len();
            let mut byte = f.region.view().read(at + n - 1, 1).unwrap();
            byte[0] ^= 1;
            f.region.write(at + n - 1, &byte).unwrap();
            selected_error_unchanged(&f, "checksum");
        }
        Case::RetiredOriginCarry => {
            let before = image(&f);
            let relocated = GcCopyCertificate {
                replacement: GcObjectRecordRef {
                    offset: f.last.replacement.offset + 8,
                    ..f.last.replacement
                },
                ..f.last
            };
            assert!(
                relocated
                    .encode()
                    .unwrap_err()
                    .to_string()
                    .contains("GCIP1")
            );
            assert_eq!(image(&f), before);
            // The fixture cold-reopened after wiping the covered ordinary LP.
            // GCIP1 retains the original body; both complete seals carry exactly
            // the same certificate instead of inventing a relocation chain.
            assert_eq!(f.first, f.last);
            assert_ne!(f.first_witness, f.last_witness);
            let origins = copy_origins::capture_copy_origins(
                &f.region.view(),
                0,
                &discover_streams(&f.region.view()).unwrap(),
            )
            .unwrap();
            assert!(!origins.contains_key(&(41, 3)));
            let first = ObjectCandidate::from_carried(f.first_witness).unwrap();
            let last = ObjectCandidate::from_carried(f.last_witness).unwrap();
            let data = metadata(&f, vec![first, last, last]);
            assert_eq!(data.materialize_selected_records(&[41]).unwrap().len(), 1);
            selected_identity(&f);
        }
        Case::StaleExpectedAndDuplicate => {
            let before = image(&f);
            let stale = GcCopyCertificate {
                expected: GcObjectRecordRef {
                    offset: f.last.expected.offset + 8,
                    ..f.last.expected
                },
                ..f.last
            };
            assert!(stale.encode().unwrap_err().to_string().contains("GCIP1"));
            assert_eq!(image(&f), before);
            let candidate = ObjectCandidate::from_carried(f.last_witness).unwrap();
            assert_eq!(
                candidate.with_committed_successor(f.last).unwrap(),
                candidate
            );
            assert_eq!(
                metadata(&f, vec![candidate, candidate])
                    .materialize_selected_records(&[41])
                    .unwrap()
                    .len(),
                1
            );
            // A genuinely new ordinary LP for the same version remains a
            // conflict with the selected canonical origin, despite equal bytes.
            // Cold reopen requires reinstalling policy from the complete seal
            // before any append; recovery never grants an unsealed fallback.
            install_selected_policy(&mut f.region);
            let stream_id = 1001;
            let bytes = f.bytes.clone();
            let initial = f.last.replacement;
            let duplicate = append_copy(&mut f.region, stream_id, &bytes, initial);
            let mut entry = TxLogEntry::new(
                f.ordinary.entry.logical_id,
                3,
                3,
                duplicate.block,
                duplicate.offset,
            );
            entry
                .set_data_block_generation(duplicate.generation)
                .unwrap();
            entry.seal_crc32();
            let stream = f.region.stream_cursor(stream_id);
            let log = f.region.append_log_entry(stream, entry).unwrap();
            f.region.flush_log_block(log).unwrap();
            f.region.fence().unwrap();
            let before = image(&f);
            let error =
                recover_region(&f.region.view(), TypeLayoutRegistry::default()).unwrap_err();
            assert!(
                format!("{error:#}").contains("ordinary origin initial body reference mismatch"),
                "{error:#}"
            );
            assert_eq!(image(&f), before);
        }
        Case::ForgedOriginBeforeBody => {
            // Corrupt only after the complete fixture and witnesses exist.
            // Candidate construction must reject provenance without a body read.
            let at =
                f.last.replacement.block as usize * BLOCK_SIZE + f.last.replacement.offset as usize;
            f.region.write(at, &[255; 24]).unwrap();
            let before = image(&f);
            assert!(
                read_gc_object_ref_in_view(
                    &f.region.view(),
                    f.region.storage_incarnation().unwrap(),
                    f.last.replacement,
                    false
                )
                .is_err()
            );
            for fault in 0..4 {
                let mut forged = f.last;
                match fault {
                    0 => forged.origin.publication_ordinal += 1,
                    1 => forged.origin.txid += 1,
                    2 => forged.origin.final_log_entry += 1,
                    _ => forged.kind = PackedGranuleDomain::TArray as u32,
                }
                // Valid GCIP framing is insufficient to authenticate an LP.
                forged.validate().unwrap();
                let error = ObjectCandidate::from_ordinary(f.ordinary, Some(forged)).unwrap_err();
                let needle = if fault == 3 {
                    "log domain"
                } else {
                    "canonical ordinary publication"
                };
                assert!(
                    error.to_string().contains(needle),
                    "fault {fault}: {error:#}"
                );
                assert_eq!(image(&f), before);
            }
        }
        Case::MissingCurrentBody => {
            f.region
                .retire_chunk_for_gc(f.last.replacement.chunk, BlockKind::ObjectData)
                .unwrap();
            let before = image(&f);
            let recovered =
                recover_region(&f.region.view(), TypeLayoutRegistry::default()).unwrap();
            assert_eq!(recovered.root_object_ids, vec![41]);
            let error = recovered.materialize_reachable_objects().unwrap_err();
            assert!(
                format!("{error:#}").contains("GC object chunk generation or extent mismatch"),
                "{error:#}"
            );
            // Empty-root metadata inspection may omit the body; requested current
            // roots cannot become dead or fall back to an older carried seal.
            let candidate = ObjectCandidate::from_carried(f.last_witness).unwrap();
            let data = metadata(&f, vec![candidate]);
            assert!(
                data.materialize_reachable(
                    &TypeLayoutRegistry::default(),
                    &[],
                    f.region.view().mapped_region_source().as_deref()
                )
                .unwrap()
                .is_empty()
            );
            assert_eq!(image(&f), before);
        }
        Case::Large => {
            let count = BLOCK_SIZE / GcCopyCertificate::ENCODED_LEN + 1;
            let bytes = codec_group(&f, count as u64);
            assert!(bytes.len() > BLOCK_SIZE);
            assert_eq!(
                GcCopyCertificate::decode_group(&bytes).unwrap().len(),
                count
            );
            publish_large_selected(&mut f);
        }
    }
}
