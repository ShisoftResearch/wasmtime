//! Genuine selected-seal fixtures: no raw or test-only carried-witness minting.
use super::super::control::inventory::PhysicalInventory;
use super::super::control::semantic::{CarriedCopyWitness, ValidatedControlBundle};
use super::super::control::{GC_CARRIER_STREAM, GC_CONTROL_STREAM};
use super::*;
use crate::runtime::transaction::persist::gc_control::*;
use crate::runtime::transaction::persist::{GcCopyCertificate, GcObjectRecordRef, GcPageReader};
use crate::runtime::transaction::{
    GC_COPY_STREAM, GC_RELOCATION_STREAM, ObjectPayload, ObjectValue,
    encode_object_record_for_test, read_gc_object_ref_in_view,
};
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};
use crate::runtime::vm::pack_object_granule_id;
use alloc::sync::Arc;

fn append_gc(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    txid: u32,
    epoch: u64,
    sequence: u64,
    payload: Vec<u8>,
) -> (u32, u32) {
    let bytes = RecoveredGcRecord {
        stream_id: stream,
        txid,
        epoch,
        sequence,
        payload,
    }
    .encode()
    .unwrap();
    let cursor = region.stream_cursor(0x4000_0000 | stream);
    let at = region.append_data_record(cursor, &bytes).unwrap();
    let mut entry = TxLogEntry::new(epoch, txid, (txid << 1) | 1, at.data_block, at.data_offset);
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    region.flush_data_chunk(at.chunk_start_block).unwrap();
    region.fence().unwrap();
    let cursor = region.stream_cursor(stream);
    let log = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(log).unwrap();
    region.fence().unwrap();
    (at.chunk_start_block, log)
}

fn append_copy(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    bytes: &[u8],
    initial: GcObjectRecordRef,
) -> GcObjectRecordRef {
    let cursor = region.stream_cursor(0x4000_0000 | stream);
    // Certificates cover the immutable bundle. A native physical allocation
    // additionally needs its own mutable cell, even for an intentionally
    // conflicting equal-version ordinary publication below.
    #[cfg(feature = "transaction-address-offset")]
    let allocation =
        crate::runtime::transaction::persist::direct_chain_format::allocation_from_immutable(bytes)
            .unwrap();
    #[cfg(not(feature = "transaction-address-offset"))]
    let allocation = bytes.to_vec();
    let at = region.append_data_record(cursor, &allocation).unwrap();
    let reference = GcObjectRecordRef {
        chunk: at.chunk_start_block,
        block: at.data_block,
        offset: at.data_offset,
        generation: region.view().block_meta(at.data_block).unwrap().generation,
        ..initial
    };
    region.flush_data_chunk(at.chunk_start_block).unwrap();
    region.fence().unwrap();
    // Real complete body validation precedes the certificate publication.
    assert_eq!(
        read_gc_object_ref_in_view(
            &region.view(),
            region.storage_incarnation().unwrap(),
            reference,
            false
        )
        .unwrap(),
        bytes
    );
    reference
}

fn seal(
    region: &mut FileBackedMemoryBlockRegion,
    certificate: GcCopyCertificate,
    serial: u64,
    retire: bool,
) {
    let inventory = PhysicalInventory::scan(&region.view(), 0).unwrap();
    let scope = inventory.scope;
    let mut streams = Vec::new();
    for (&stream, physical) in &inventory.streams {
        let state = if stream == 7 || stream == GC_RELOCATION_STREAM {
            let (cut, commits) = inventory
                .untrimmed_boundary(&region.view(), stream)
                .unwrap();
            let cut = cut.unwrap();
            let closed = ControlLogPosition {
                block: cut.log_block,
                generation: cut.log_generation,
                sequence: cut.block_sequence,
                entry: cut.next_entry,
            };
            CapturedStreamState::Closed(ControlCut {
                scope,
                stream,
                closed,
                final_txid: cut.final_txid,
                application_commits: if stream == 7 { commits } else { 0 },
                next_object_data_sequence: physical.next_object_sequence,
                next_undo_data_sequence: physical.next_undo_sequence,
                resume: if retire {
                    ControlResume::FullyRetiredEmpty {
                        next_log_sequence: closed.sequence + 1,
                    }
                } else {
                    ControlResume::RetainedBoundary(closed)
                },
            })
        } else {
            CapturedStreamState::GenesisRetained {
                first_log: physical.logs.first().map(|log| ControlLogPosition {
                    block: log.block,
                    generation: log.generation,
                    sequence: log.sequence,
                    entry: 0,
                }),
                next_log_sequence: physical.next_log_sequence,
                next_object_data_sequence: physical.next_object_sequence,
                next_undo_data_sequence: physical.next_undo_sequence,
            }
        };
        streams.push(CapturedStream {
            scope,
            stream,
            state,
        });
    }
    for stream in [GC_CARRIER_STREAM, GC_CONTROL_STREAM] {
        if !streams.iter().any(|s| s.stream == stream) {
            streams.push(CapturedStream {
                scope,
                stream,
                state: CapturedStreamState::GenesisRetained {
                    first_log: None,
                    next_log_sequence: 0,
                    next_object_data_sequence: 0,
                    next_undo_data_sequence: 0,
                },
            });
        }
    }
    streams.sort_by_key(|s| (s.scope, s.stream));
    let values = vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams,
            dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        }),
        ControlPayload::Floors(ControlFloors {
            forgotten_application_commits: 0,
            scope,
            next_object_id: 100,
            next_stream_id: inventory
                .streams
                .keys()
                .copied()
                .filter(|&stream| {
                    crate::runtime::vm::block_region::is_application_log_stream(stream)
                })
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .unwrap()
                .max(100),
            next_copy_serial: 100,
            next_control_serial: 100,
            next_attempt_nonce: 100,
            next_gc_epoch: 100,
            application_commits: 1,
        }),
        ControlPayload::Global {
            instance: None,
            index: 0,
            version: 1,
            roots: vec![41],
        },
        #[cfg(feature = "transaction-address-offset")]
        ControlPayload::ChainMember(super::super::test_support::chain_member(
            certificate.replacement,
            &read_gc_object_ref_in_view(
                &region.view(),
                region.storage_incarnation().unwrap(),
                certificate.replacement,
                false,
            )
            .unwrap(),
            true, // This survivor's ordinary final LP was committed.
            true,
        )),
        ControlPayload::Copy(certificate.encode().unwrap()),
    ];
    let id = ControlBatchId {
        scope,
        serial,
        nonce: serial + 10,
    };
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (i, payload) in values.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: i as u64 + 1,
            payload,
        };
        append_gc(
            region,
            GC_CARRIER_STREAM,
            (serial * 10 + i as u64) as u32,
            id.nonce,
            carrier.ordinal,
            carrier.encode().unwrap(),
        );
        batch.push(carrier).unwrap();
    }
    let (envelope, _) = batch.finish().unwrap();
    append_gc(
        region,
        GC_CONTROL_STREAM,
        serial as u32,
        serial,
        serial,
        envelope.encode().unwrap(),
    );
}

/// Install only authority scanned from the actual committed seal. The policy
/// authenticates the complete incarnation/region scope and physical inventory;
/// a refresh installs its log/data exclusions before any ordinary append.
fn install_selected_policy(
    region: &mut FileBackedMemoryBlockRegion,
) -> Arc<ValidatedControlBundle> {
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let selected = Arc::new(
        ValidatedControlBundle::read_selected(&reader, 0)
            .unwrap()
            .unwrap(),
    );
    let policy = region.prepare_append_policy(selected.clone(), 0).unwrap();
    region.install_append_policy(policy).unwrap();
    region.refresh_from_image().unwrap();
    selected
}

fn witness(region: &FileBackedMemoryBlockRegion) -> CarriedCopyWitness {
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let bundle = ValidatedControlBundle::read_selected(&reader, 0)
        .unwrap()
        .unwrap();
    assert_eq!(bundle.copies().count(), 1);
    let witness = *bundle.copies().next().unwrap();
    witness
}

struct Fixture {
    _directory: tempfile::TempDir,
    region: FileBackedMemoryBlockRegion,
    ordinary: copy_origins::OrdinaryCopyOrigin,
    first: GcCopyCertificate,
    last: GcCopyCertificate,
    first_witness: CarriedCopyWitness,
    last_witness: CarriedCopyWitness,
    bytes: Vec<u8>,
}

fn fixture() -> Fixture {
    fixture_with_retirement_check(|_| {})
}

#[cfg(feature = "transaction-address-offset")]
fn in_place_fixture(before_close: impl FnOnce(&mut FileBackedMemoryBlockRegion)) -> Fixture {
    // GCIP1 preserves the one current source, and carries the EXACT certificate
    // into the next C. There is no relocation predecessor/successor chain.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("carried");
    let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 128).unwrap();
    let inc = region.storage_incarnation().unwrap();
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let logical = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
    let body = super::super::test_support::scalar_object_body(
        &encode_object_record_for_test(
            41,
            3,
            layout,
            &ObjectPayload::Struct(vec![ObjectValue::I32(712)]),
        )
        .unwrap(),
    );
    let bytes = TMemory::encode_publication_data_record(
        logical,
        3,
        PackedGranuleDomain::TStruct as u16,
        layout,
        &body,
    )
    .unwrap();
    let allocation = super::super::test_support::object_allocation_record(bytes, 7, 1, 0, 3);
    let bytes = super::super::test_support::immutable_object_record(&allocation).to_vec();
    let cursor = region.stream_cursor(0x4000_0007);
    let at = region.append_data_record(cursor, &allocation).unwrap();
    let initial = GcObjectRecordRef {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
        chunk: at.chunk_start_block,
        block: at.data_block,
        generation: region.view().block_meta(at.data_block).unwrap().generation,
        offset: at.data_offset,
        len: bytes.len() as u32,
        object: 41,
        version: 3,
        layout,
        checksum: crate::runtime::transaction::persist::gc_record_checksum(&bytes),
    };
    let mut entry = TxLogEntry::new(logical, 3, 3, initial.block, initial.offset);
    entry.set_data_block_generation(initial.generation).unwrap();
    entry.seal_crc32();
    region.flush_data_chunk(initial.chunk).unwrap();
    region.fence().unwrap();
    let stream = region.stream_cursor(7);
    let log = region.append_log_entry(stream, entry).unwrap();
    region.flush_log_block(log).unwrap();
    region.fence().unwrap();
    let ordinary = copy_origins::capture_copy_origins(
        &region.view(),
        0,
        &discover_streams(&region.view()).unwrap(),
    )
    .unwrap()[&(41, 3)];
    let certificate = GcCopyCertificate {
        serial: 1,
        epoch: 1,
        predecessor_serial: 0,
        kind: PackedGranuleDomain::TStruct as u32,
        origin: ordinary
            .bind(initial, PackedGranuleDomain::TStruct as u32)
            .unwrap(),
        expected: initial,
        replacement: initial,
    };
    seal(&mut region, certificate, 1, false);
    let first_witness = witness(&region);
    install_selected_policy(&mut region);
    seal(&mut region, certificate, 2, true);
    install_selected_policy(&mut region);
    // Retire/wipe only covered ordinary LPs. The original in-place body is the
    // current body and MUST remain; removing it would be corruption in GCIP1.
    region.retire_chunk_for_gc(log, BlockKind::Log).unwrap();
    region
        .write(log as usize * BLOCK_SIZE, &vec![0; BLOCK_SIZE])
        .unwrap();
    region.flush(0, region.view().bytes_len()).unwrap();
    region.fence().unwrap();
    before_close(&mut region);
    drop(region);
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    assert_eq!(
        read_gc_object_ref_in_view(&region.view(), inc, initial, false).unwrap(),
        bytes
    );
    let last_witness = witness(&region);
    assert_eq!(*last_witness.certificate(), certificate);
    Fixture {
        _directory: directory,
        region,
        ordinary,
        first: certificate,
        last: certificate,
        first_witness,
        last_witness,
        bytes,
    }
}

fn fixture_with_retirement_check(
    before_close: impl FnOnce(&mut FileBackedMemoryBlockRegion),
) -> Fixture {
    #[cfg(feature = "transaction-address-offset")]
    {
        return in_place_fixture(before_close);
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("carried");
    let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 128).unwrap();
    let inc = region.storage_incarnation().unwrap();
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let logical = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
    let body = encode_object_record_for_test(
        41,
        3,
        layout,
        &ObjectPayload::Struct(vec![ObjectValue::I32(712)]),
    )
    .unwrap();
    let bytes = TMemory::encode_publication_data_record(
        logical,
        3,
        PackedGranuleDomain::TStruct as u16,
        layout,
        &body,
    )
    .unwrap();
    let cursor = region.stream_cursor(0x4000_0000 | 7);
    let at = region.append_data_record(cursor, &bytes).unwrap();
    let initial = GcObjectRecordRef {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
        chunk: at.chunk_start_block,
        block: at.data_block,
        generation: region.view().block_meta(at.data_block).unwrap().generation,
        offset: at.data_offset,
        len: bytes.len() as u32,
        object: 41,
        version: 3,
        layout,
        checksum: crate::runtime::transaction::persist::gc_record_checksum(&bytes),
    };
    let mut entry = TxLogEntry::new(logical, 3, 3, initial.block, initial.offset);
    entry.set_data_block_generation(initial.generation).unwrap();
    entry.seal_crc32();
    region.flush_data_chunk(initial.chunk).unwrap();
    region.fence().unwrap();
    let cursor = region.stream_cursor(7);
    let app_log = region.append_log_entry(cursor, entry).unwrap();
    region.flush_log_block(app_log).unwrap();
    region.fence().unwrap();
    let ordinary = copy_origins::capture_copy_origins(
        &region.view(),
        0,
        &discover_streams(&region.view()).unwrap(),
    )
    .unwrap()[&(41, 3)];
    let replacement = append_copy(&mut region, GC_COPY_STREAM, &bytes, initial);
    let first = GcCopyCertificate {
        serial: 1,
        epoch: 1,
        predecessor_serial: 0,
        kind: PackedGranuleDomain::TStruct as u32,
        origin: ordinary
            .bind(initial, PackedGranuleDomain::TStruct as u32)
            .unwrap(),
        expected: initial,
        replacement,
    };
    let (proof_data, proof_log) = append_gc(
        &mut region,
        GC_RELOCATION_STREAM,
        1,
        1,
        1,
        first.encode().unwrap().to_vec(),
    );
    seal(&mut region, first, 1, false);
    let first_witness = witness(&region);
    let selected = install_selected_policy(&mut region);
    // This is a real untrimmed birth in the selected full scope, not reuse of
    // an uncaptured pre-floor name. The destination remains a body-only stream.
    let copy_stream = selected.birth_floor();
    let replacement = append_copy(&mut region, copy_stream, &bytes, initial);
    let last = GcCopyCertificate {
        serial: 2,
        epoch: 2,
        predecessor_serial: 1,
        expected: first.replacement,
        replacement,
        ..first
    };
    let second_proof = append_gc(
        &mut region,
        GC_RELOCATION_STREAM,
        2,
        2,
        2,
        last.encode().unwrap().to_vec(),
    );
    // The retained boundary permits an LP suffix in the same log block, but
    // selected data floors prohibit appending to its covered object-data tail.
    assert_ne!(second_proof.0, proof_data);
    assert_eq!(second_proof.1, proof_log);
    assert_eq!(
        certificates::capture_copy_certificates(
            &region.view(),
            0,
            &discover_streams(&region.view()).unwrap()
        )
        .unwrap(),
        [first, last]
    );
    seal(&mut region, last, 2, true);
    let latest = install_selected_policy(&mut region);
    assert_eq!(latest.id().serial, 2);
    assert!(latest.birth_floor() > copy_stream);
    // Explicit fixture retirement after authority transfer, before reopen.
    // Wipe the actual retired bytes too: neither LP nor source/predecessor body
    // nor prior certificate log remains usable as an accidental proof source.
    for chunk in [
        initial.chunk,
        first.replacement.chunk,
        proof_data,
        second_proof.0,
    ] {
        region
            .retire_chunk_for_gc(chunk, BlockKind::ObjectData)
            .unwrap();
        region
            .write(chunk as usize * BLOCK_SIZE, &vec![0; BLOCK_SIZE])
            .unwrap();
    }
    for log in [app_log, proof_log] {
        region.retire_chunk_for_gc(log, BlockKind::Log).unwrap();
        region
            .write(log as usize * BLOCK_SIZE, &vec![0; BLOCK_SIZE])
            .unwrap();
    }
    region.flush(0, region.view().bytes_len()).unwrap();
    region.fence().unwrap();
    before_close(&mut region);
    drop(region);
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    assert!(read_gc_object_ref_in_view(&region.view(), inc, initial, false).is_err());
    assert!(read_gc_object_ref_in_view(&region.view(), inc, first.replacement, false).is_err());
    assert!(
        !region
            .view()
            .block_meta(app_log)
            .unwrap()
            .is_active_or_sealed()
            .unwrap()
    );
    let last_witness = witness(&region);
    assert_eq!(last_witness.batch().serial, 2);
    assert_eq!(*last_witness.certificate(), last);
    Fixture {
        _directory: directory,
        region,
        ordinary,
        first,
        last,
        first_witness,
        last_witness,
        bytes,
    }
}

fn metadata(f: &Fixture, candidates: Vec<ObjectCandidate>) -> RecoveredObjectMetadata {
    RecoveredObjectMetadata::from_region(&f.region.view(), 0, candidates).unwrap()
}

#[test]
fn carried_candidate_materializes_after_original_and_predecessor_proofs_are_removed() {
    let f = fixture_with_retirement_check(|region| {
        // Exercise the still-open mapping with its installed latest policy,
        // after actual retirement/wiping and before closing every Native alias.
        // Reopening alone could discard stale process-local policy state.
        region.refresh_from_image().expect(
            "live append-policy refresh must accept the selected certificate's retained replacement after authorized predecessor retirement",
        );
    });
    let candidate = ObjectCandidate::from_carried(f.last_witness).unwrap();
    assert!(candidate.ordinary_origin().is_none());
    assert_eq!(candidate.carried_witness(), Some(&f.last_witness));
    let records = metadata(&f, vec![candidate])
        .materialize_selected_records(&[41])
        .unwrap();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(
        (
            record.object_id,
            record.version,
            record.data_block,
            record.data_offset
        ),
        (41, 3, f.last.replacement.block, f.last.replacement.offset)
    );
    assert_eq!(
        read_gc_object_ref_in_view(
            &f.region.view(),
            f.region.storage_incarnation().unwrap(),
            f.last.replacement,
            false
        )
        .unwrap(),
        f.bytes
    );
}

#[test]
fn carried_candidate_joins_table_chain_or_exact_in_place_reuse_in_either_order() {
    let f = fixture();
    let ordinary = ObjectCandidate::from_ordinary(f.ordinary, None).unwrap();
    let first = ObjectCandidate::from_carried(f.first_witness).unwrap();
    let last = ObjectCandidate::from_carried(f.last_witness).unwrap();
    for candidates in [
        vec![ordinary, first, last],
        vec![last, first, ordinary],
        vec![last, last],
    ] {
        let data = metadata(&f, candidates);
        let selected = data.selected().unwrap();
        assert_eq!(selected[&41].1.certificate().unwrap().serial, f.last.serial);
        assert_eq!(
            data.materialize_selected_records(&[41]).unwrap()[0].data_block,
            f.last.replacement.block
        );
        assert_eq!(
            data.committed_floors().unwrap(),
            (42, BTreeMap::from([(41, 3)]))
        );
    }
}

#[test]
fn carried_candidate_distinct_lp_and_ordinal_conflicts_fail_before_liveness() {
    let f = fixture();
    for change in 0..3 {
        let mut origin = f.ordinary;
        match change {
            0 => origin.publication.final_lp.entry += 1,
            1 => origin.publication.ordinal += 1,
            _ => {
                origin.entry.logical_id =
                    pack_object_granule_id(PackedGranuleDomain::TArray, 41).unwrap()
            }
        }
        origin.entry.seal_crc32();
        let data = metadata(
            &f,
            vec![
                ObjectCandidate::from_ordinary(origin, None).unwrap(),
                ObjectCandidate::from_carried(f.last_witness).unwrap(),
            ],
        );
        assert!(data.validate_global_origins().is_err());
        assert!(
            data.materialize_reachable(
                &f.region.load_type_layout_metadata().unwrap(),
                &[],
                f.region.view().mapped_region_source().as_deref()
            )
            .is_err()
        );
    }
}

#[test]
fn carried_candidate_same_serial_different_destination_is_an_error() {
    let f = fixture();
    #[cfg(feature = "transaction-address-offset")]
    {
        let mut unsupported = f.last;
        unsupported.replacement.block += 1;
        let before = f
            .region
            .view()
            .read(0, f.region.view().bytes_len())
            .unwrap();
        assert!(
            unsupported
                .validate()
                .unwrap_err()
                .to_string()
                .contains("GCIP1 requires")
        );
        let current = ObjectCandidate::from_carried(f.last_witness).unwrap();
        assert_eq!(
            metadata(&f, vec![current, current])
                .materialize_selected_records(&[41])
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            f.region
                .view()
                .read(0, f.region.view().bytes_len())
                .unwrap(),
            before
        );
        return;
    }

    let mut altered = f.last;
    altered.replacement = f.first.replacement;
    // Different physically valid-shaped copy, same serial, same original.
    // Ensure expected != replacement, so this reaches the serial-union check.
    altered.expected = altered.origin.initial;
    let ordinary = ObjectCandidate::from_ordinary(f.ordinary, Some(altered)).unwrap();
    let data = metadata(
        &f,
        vec![
            ordinary,
            ObjectCandidate::from_carried(f.last_witness).unwrap(),
        ],
    );
    assert!(
        data.validate_global_origins()
            .unwrap_err()
            .to_string()
            .contains("serial")
    );
}

#[test]
fn carried_candidate_newest_missing_never_falls_back_and_dead_body_is_not_read() {
    let mut f = fixture();
    f.region
        .retire_chunk_for_gc(f.last.replacement.chunk, BlockKind::ObjectData)
        .unwrap();
    let data = metadata(
        &f,
        vec![
            ObjectCandidate::from_ordinary(f.ordinary, None).unwrap(),
            ObjectCandidate::from_carried(f.first_witness).unwrap(),
            ObjectCandidate::from_carried(f.last_witness).unwrap(),
        ],
    );
    assert_eq!(
        data.selected().unwrap()[&41]
            .1
            .certificate()
            .unwrap()
            .serial,
        f.last.serial
    );
    assert!(data.materialize_selected_records(&[41]).is_err());
    assert!(
        data.materialize_reachable(
            &f.region.load_type_layout_metadata().unwrap(),
            &[],
            f.region.view().mapped_region_source().as_deref()
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn carried_candidate_older_origin_conflict_survives_newer_version_and_empty_roots() {
    let f = fixture();
    let mut conflict = f.ordinary;
    conflict.publication.ordinal += 1;
    let mut newer = f.ordinary;
    newer.entry.version += 1;
    newer.entry.seal_crc32();
    let data = metadata(
        &f,
        vec![
            ObjectCandidate::from_carried(f.last_witness).unwrap(),
            ObjectCandidate::from_ordinary(newer, None).unwrap(),
            ObjectCandidate::from_ordinary(conflict, None).unwrap(),
        ],
    );
    assert!(data.committed_floors().is_err());
    assert!(
        data.materialize_reachable(
            &f.region.load_type_layout_metadata().unwrap(),
            &[],
            f.region.view().mapped_region_source().as_deref()
        )
        .is_err()
    );
}

#[test]
fn carried_candidate_validates_table_chain_or_refuses_offset_successor_and_reuses_in_place() {
    let f = fixture();
    #[cfg(feature = "transaction-address-offset")]
    {
        let mut unsupported = f.last;
        unsupported.predecessor_serial = unsupported.serial;
        unsupported.serial += 1;
        let before = f
            .region
            .view()
            .read(0, f.region.view().bytes_len())
            .unwrap();
        assert!(
            unsupported
                .validate()
                .unwrap_err()
                .to_string()
                .contains("GCIP1 requires")
        );
        let current = ObjectCandidate::from_carried(f.last_witness).unwrap();
        assert_eq!(
            metadata(&f, vec![current, current])
                .materialize_selected_records(&[41])
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            f.region
                .view()
                .read(0, f.region.view().bytes_len())
                .unwrap(),
            before
        );
        return;
    }

    let latest = ObjectCandidate::from_carried(f.last_witness).unwrap();
    // A lone certified suffix requires no fabricated initial certificate.
    assert!(metadata(&f, vec![latest]).validate_global_origins().is_ok());
    for fault in 0..3 {
        let mut certificate = f.last;
        certificate.serial = 3;
        certificate.replacement = f.first.replacement;
        match fault {
            0 => {
                // Known serial 2 is claimed with the wrong physical predecessor.
                certificate.predecessor_serial = 2;
                certificate.expected = certificate.origin.initial;
            }
            1 => {
                // Both serial 2 and serial 3 claim successor of serial 1.
                certificate.predecessor_serial = 1;
                certificate.expected = certificate.origin.initial;
            }
            _ => {
                // Restarting a known chain at the original is not a copy join.
                certificate.predecessor_serial = 0;
                certificate.expected = certificate.origin.initial;
            }
        }
        let injected = ObjectCandidate::from_ordinary(f.ordinary, Some(certificate)).unwrap();
        for candidates in [vec![latest, injected], vec![injected, latest]] {
            assert!(
                metadata(&f, candidates).validate_global_origins().is_err(),
                "fault {fault}"
            );
        }
    }
    // Missing intermediate proof is permitted, without ignoring any observed
    // predecessor. This is metadata-only: selection must still validate a body.
    let suffix = GcCopyCertificate {
        serial: 4,
        predecessor_serial: 3,
        ..f.last
    };
    let sparse = ObjectCandidate::from_ordinary(f.ordinary, Some(suffix)).unwrap();
    assert!(
        metadata(
            &f,
            vec![
                ObjectCandidate::from_carried(f.first_witness).unwrap(),
                sparse
            ]
        )
        .validate_global_origins()
        .is_ok()
    );
}

#[test]
fn carried_candidate_serial_and_known_predecessor_are_scoped_across_objects() {
    let f = fixture();
    for fault in 0..2 {
        let mut ordinary = f.ordinary;
        ordinary.entry.logical_id =
            pack_object_granule_id(PackedGranuleDomain::TStruct, 42).unwrap();
        ordinary.entry.seal_crc32();
        let initial = GcObjectRecordRef {
            object: 42,
            ..f.first.origin.initial
        };
        let expected = GcObjectRecordRef {
            object: 42,
            ..f.first.replacement
        };
        let replacement = GcObjectRecordRef {
            object: 42,
            ..f.last.replacement
        };
        let certificate = GcCopyCertificate {
            serial: if fault == 0 { f.last.serial } else { 3 },
            epoch: 3,
            predecessor_serial: if fault == 0 { 0 } else { 2 },
            origin: ordinary.bind(initial, f.last.kind).unwrap(),
            expected: if fault == 0 { initial } else { expected },
            replacement,
            ..f.last
        };
        #[cfg(feature = "transaction-address-offset")]
        if fault == 1 {
            assert!(
                certificate
                    .validate()
                    .unwrap_err()
                    .to_string()
                    .contains("GCIP1 requires")
            );
            continue;
        }
        let foreign = ObjectCandidate::from_ordinary(ordinary, Some(certificate)).unwrap();
        let carried = ObjectCandidate::from_carried(f.last_witness).unwrap();
        for candidates in [vec![foreign, carried], vec![carried, foreign]] {
            assert!(
                metadata(&f, candidates).validate_global_origins().is_err(),
                "fault {fault}"
            );
        }
    }
}

#[test]
fn selected_recovery_reopens_after_ordinary_and_predecessor_history_is_physically_deleted() {
    let f = fixture();
    // fixture() cold-reopened after retiring and zeroing ordinary LP, original
    // body, intermediate body and both certificate publications. The selected
    // complete carrier closure is the remaining commit authority.
    let recovered = recover_region(&f.region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(recovered.selected_control().unwrap().id().serial, 2);
    assert_eq!(recovered.application_frontier, BTreeMap::from([(7, 1)]));
    assert_eq!(recovered.committed_object_floors().unwrap().0, 100);
    assert_eq!(recovered.root_winners.len(), 1);
    assert_eq!(recovered.root_winners[0].version, 1);
    assert_eq!(recovered.root_winners[0].roots, vec![41]);
    let winners = recovered.materialize_reachable_objects().unwrap();
    assert_eq!(winners.len(), 1);
    assert_eq!((winners[0].object_id, winners[0].version), (41, 3));
    assert_eq!(
        (winners[0].data_block, winners[0].data_offset),
        (f.last.replacement.block, f.last.replacement.offset)
    );
    assert_eq!(
        read_gc_object_ref_in_view(
            &f.region.view(),
            f.region.storage_incarnation().unwrap(),
            f.last.replacement,
            false
        )
        .unwrap(),
        f.bytes
    );
}

#[test]
fn selected_recovery_joins_table_suffix_certificate_or_refuses_offset_relocation_suffix() {
    let mut f = fixture();
    #[cfg(feature = "transaction-address-offset")]
    {
        let baseline = recover_region(&f.region.view(), TypeLayoutRegistry::default()).unwrap();
        assert_eq!(baseline.materialize_reachable_objects().unwrap().len(), 1);
        let unsupported = f.last;
        append_gc(
            &mut f.region,
            GC_RELOCATION_STREAM,
            3,
            unsupported.epoch,
            unsupported.serial,
            unsupported.encode().unwrap().to_vec(),
        );
        let before = f
            .region
            .view()
            .read(0, f.region.view().bytes_len())
            .unwrap();
        let error = recover_region(&f.region.view(), TypeLayoutRegistry::default()).unwrap_err();
        assert!(
            error.to_string().contains(
                "visible stream absent from capture contract and ineligible for untrimmed birth"
            ),
            "{error:#}"
        );
        // The independent raw relocation decoder also refuses GCIP1 as a source
        // of authority. Recovery's earlier contract gate must remain intact.
        let raw = certificates::capture_copy_certificates(
            &f.region.view(),
            0,
            &discover_streams(&f.region.view()).unwrap(),
        )
        .unwrap_err();
        assert!(
            raw.to_string()
                .contains("direct survivor witnesses require a selected main control seal")
        );
        assert_eq!(
            f.region
                .view()
                .read(0, f.region.view().bytes_len())
                .unwrap(),
            before
        );
        return;
    }

    install_selected_policy(&mut f.region);
    let copy_stream = 1001;
    let replacement = append_copy(&mut f.region, copy_stream, &f.bytes, f.last.origin.initial);
    let successor = GcCopyCertificate {
        serial: 3,
        epoch: 3,
        predecessor_serial: f.last.serial,
        expected: f.last.replacement,
        replacement,
        ..f.last
    };
    append_gc(
        &mut f.region,
        GC_RELOCATION_STREAM,
        3,
        3,
        3,
        successor.encode().unwrap().to_vec(),
    );
    // The certificate is a committed suffix after the selected seal. It does
    // not turn the missing ordinary publication into a fabricated final LP.
    let recovered = recover_region(&f.region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(recovered.application_frontier, BTreeMap::from([(7, 1)]));
    let winners = recovered.materialize_reachable_objects().unwrap();
    assert_eq!(winners.len(), 1);
    assert_eq!(
        (winners[0].data_block, winners[0].data_offset),
        (replacement.block, replacement.offset)
    );
    assert_eq!(
        read_gc_object_ref_in_view(
            &f.region.view(),
            f.region.storage_incarnation().unwrap(),
            replacement,
            false
        )
        .unwrap(),
        f.bytes
    );
    let path = f._directory.path().join("carried");
    drop(recovered);
    drop(f.region);
    let reopened = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let recovered = recover_region(&reopened.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(
        recovered.materialize_reachable_objects().unwrap()[0].data_block,
        replacement.block
    );
}

fn append_suffix_undo(
    f: &mut Fixture,
    stream: u32,
    txid: u32,
    version: u32,
    committed: bool,
) -> (TxLogEntry, usize) {
    let logical = super::super::super::durable_log::pack_tmemory_granule_id(None, 0, 0).unwrap();
    let bytes = TMemory::encode_granule_undo_data_record(
        logical,
        version,
        PackedGranuleDomain::TMemory as u16,
        0,
        &vec![version as u8; crate::runtime::transaction::TMEMORY_GRANULE_SIZE],
    )
    .unwrap();
    let data = f.region.stream_cursor(0x8000_0000 | stream);
    let at = f.region.append_data_record(data, &bytes).unwrap();
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (txid << 1) | u32::from(committed),
        at.data_block,
        at.data_offset,
    );
    entry.set_role(TxLogEntryRole::TMemoryUndo);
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
    (
        entry,
        at.data_block as usize * BLOCK_SIZE + at.data_offset as usize,
    )
}

#[test]
fn selected_recovery_preserves_actual_uncommitted_suffix_undo_and_rejects_missing_body() {
    // Undo images under a selected append policy: a build whose image log
    // is the Redo image stream (`LoggingScheme::IMAGE_LOG`) never writes one,
    // and its append policy refuses the undo role.
    if crate::runtime::transaction::logging::IMAGE_LOG_STREAM_TAG
        != crate::runtime::transaction::persist::DurableDataStream::TMemoryUndo.stream_tag()
    {
        return;
    }
    let mut f = fixture();
    install_selected_policy(&mut f.region);
    let (entry, at) = append_suffix_undo(&mut f, 1001, 17, 1, false);
    let recovered = recover_region(&f.region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(recovered.application_frontier, BTreeMap::from([(7, 1)]));
    assert_eq!(recovered.tmemory_undo_rollbacks.len(), 1);
    assert_eq!(
        recovered.tmemory_undo_rollbacks[0].logical_id,
        entry.logical_id
    );
    assert_eq!(
        recovered.tmemory_undo_rollbacks[0].old_granule_bytes,
        vec![1; crate::runtime::transaction::TMEMORY_GRANULE_SIZE]
    );
    // Corruption injection, not authorized reclamation: the actual selected
    // suffix still requires these bytes and must not infer a discharge.
    f.region.write(at, &[0; 24]).unwrap();
    f.region.fence().unwrap();
    assert!(
        loose_end_tmemory_undo_rollbacks(&f.region.view(), &DataChunkIndex, vec![entry]).is_err()
    );
    assert!(recover_region(&f.region.view(), TypeLayoutRegistry::default()).is_err());
}

#[test]
fn selected_recovery_does_not_replay_interior_abort_over_later_committed_granule() {
    // Undo images under a selected append policy: a build whose image log
    // is the Redo image stream (`LoggingScheme::IMAGE_LOG`) never writes one,
    // and its append policy refuses the undo role.
    if crate::runtime::transaction::logging::IMAGE_LOG_STREAM_TAG
        != crate::runtime::transaction::persist::DurableDataStream::TMemoryUndo.stream_tag()
    {
        return;
    }
    let mut f = fixture();
    install_selected_policy(&mut f.region);
    let (old, at) = append_suffix_undo(&mut f, 1001, 17, 1, false);
    append_suffix_undo(&mut f, 1001, 18, 2, true);
    // Make reading the obsolete aborted record fail. Its classification remains
    // in the valid LP metadata; the later real final LP discharges this version.
    f.region.write(at, &[0; 24]).unwrap();
    f.region.fence().unwrap();
    assert!(
        loose_end_tmemory_undo_rollbacks(&f.region.view(), &DataChunkIndex, vec![old]).is_err()
    );
    let recovered = recover_region(&f.region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(
        recovered.application_frontier,
        BTreeMap::from([(7, 1), (1001, 1)])
    );
    assert!(recovered.tmemory_undo_rollbacks.is_empty());
    assert_eq!(
        recovered.materialize_reachable_objects().unwrap()[0].object_id,
        41
    );
}

#[cfg(feature = "transaction-address-offset")]
pub(in crate::runtime::vm::memory::tmemory::recovery) mod offset_cases;
