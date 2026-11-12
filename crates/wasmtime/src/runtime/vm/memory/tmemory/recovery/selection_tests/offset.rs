//! Selected GCIP1 equivalents of the table relocation selection regressions.
//! No carried witness is minted directly: actual CRC-valid carriers and a main
//! seal are scanned before the fixture damages an original in-place record.
use super::super::control::inventory::PhysicalInventory;
use super::super::control::{GC_CARRIER_STREAM, GC_CONTROL_STREAM};
use super::*;
use crate::runtime::transaction::persist::{GcPageReader, gc_control::*};

fn append_gc(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    txid: u32,
    epoch: u64,
    sequence: u64,
    payload: Vec<u8>,
) {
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
}

fn seal_original(
    region: &mut FileBackedMemoryBlockRegion,
    initial: GcObjectRecordRef,
    bytes: &[u8],
) {
    assert_eq!(
        read_gc_object_ref_in_view(
            &region.view(),
            region.storage_incarnation().unwrap(),
            initial,
            false
        )
        .unwrap(),
        bytes
    );
    let inventory = PhysicalInventory::scan(&region.view(), 0).unwrap();
    let scope = inventory.scope;
    let origin = copy_origins::capture_copy_origins(
        &region.view(),
        0,
        &discover_streams(&region.view()).unwrap(),
    )
    .unwrap()[&(initial.object, initial.version)]
        .bind(initial, PackedGranuleDomain::TStruct as u32)
        .unwrap();
    let certificate = GcCopyCertificate {
        serial: 1,
        epoch: 1,
        predecessor_serial: 0,
        kind: PackedGranuleDomain::TStruct as u32,
        origin,
        expected: initial,
        replacement: initial,
    };
    let encoded = certificate.encode().unwrap();
    assert_eq!(&encoded[..5], b"GCIP1");
    assert_eq!(GcCopyCertificate::decode(&encoded).unwrap(), certificate);
    // Format and lineage faults remain invalid; do not normalize malformed
    // GCRL2 copies into accepted GCIP1 witnesses.
    let mut wrong_format = encoded;
    wrong_format[..5].copy_from_slice(b"GCRL2");
    assert!(GcCopyCertificate::decode(&wrong_format).is_err());
    let mut moved = certificate;
    moved.replacement.block += 1;
    assert!(moved.encode().is_err());
    let mut successor = certificate;
    successor.serial = 2;
    successor.predecessor_serial = 1;
    assert!(successor.encode().is_err());

    // Keep all ordinary LPs. Their application counts are uncovered suffix
    // evidence, so the captured GenesisRetained baseline count is exactly zero.
    let mut streams = inventory
        .streams
        .iter()
        .map(|(&stream, physical)| CapturedStream {
            scope,
            stream,
            state: CapturedStreamState::GenesisRetained {
                first_log: physical.logs.first().map(|log| ControlLogPosition {
                    block: log.block,
                    generation: log.generation,
                    sequence: log.sequence,
                    entry: 0,
                }),
                next_log_sequence: physical.next_log_sequence,
                next_object_data_sequence: physical.next_object_sequence,
                next_undo_data_sequence: physical.next_undo_sequence,
            },
        })
        .collect::<Vec<_>>();
    for stream in [GC_CARRIER_STREAM, GC_CONTROL_STREAM] {
        assert!(!streams.iter().any(|s| s.stream == stream));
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
    streams.sort_by_key(|s| (s.scope, s.stream));
    let next_stream_id = inventory
        .streams
        .keys()
        .copied()
        .filter(|&stream| closed_cuts::is_application_log_stream(stream))
        .max()
        .unwrap()
        .checked_add(1)
        .unwrap();
    let payloads = vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams,
            dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        }),
        ControlPayload::Floors(ControlFloors {
            scope,
            next_object_id: 42,
            next_stream_id,
            next_copy_serial: 2,
            next_control_serial: 2,
            next_attempt_nonce: 11,
            next_gc_epoch: 2,
            application_commits: 0,
            forgotten_application_commits: 0,
        }),
        #[cfg(feature = "transaction-address-offset")]
        ControlPayload::ChainMember(super::super::test_support::chain_member(
            initial, bytes, true, // capture_copy_origins above validated its actual final LP.
            true,
        )),
        ControlPayload::Copy(encoded),
    ];
    let id = ControlBatchId {
        scope,
        serial: 1,
        nonce: 10,
    };
    let mut accumulator = ControlBatchAccumulator::new(id).unwrap();
    for (i, payload) in payloads.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: i as u64 + 1,
            payload,
        };
        append_gc(
            region,
            GC_CARRIER_STREAM,
            i as u32 + 1,
            id.nonce,
            carrier.ordinal,
            carrier.encode().unwrap(),
        );
        accumulator.push(carrier).unwrap();
    }
    let (envelope, _) = accumulator.finish().unwrap();
    append_gc(
        region,
        GC_CONTROL_STREAM,
        1,
        id.serial,
        id.serial,
        envelope.encode().unwrap(),
    );
    let selected = control::semantic::ValidatedControlBundle::read_selected(
        &GcPageReader::from_region_view(&region.view()).unwrap(),
        0,
    )
    .unwrap()
    .unwrap();
    assert_eq!(selected.id(), id);
    assert_eq!(selected.copies().count(), 1);
    assert_eq!(
        *selected.copies().next().unwrap().certificate(),
        certificate
    );
    assert_eq!(
        selected.roots().count(),
        0,
        "selection test must retain lazy dead-object validation"
    );
}

pub(super) fn newer_ordinary_skips_obsolete_original() {
    let directory = tempfile::tempdir().unwrap();
    for damage in ["missing", "corrupt"] {
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join(damage), 64)
                .unwrap();
        let older_bytes = body(3, 1, 111);
        let older = append_object(&mut region, 3, &older_bytes, true);
        seal_original(&mut region, older, &older_bytes);
        // A real selected seal closes unsealed append admission. Install the
        // policy scanned from that exact complete seal before issuing a born
        // ordinary stream; keep its native sequence/allocation floors intact.
        let selected = alloc::sync::Arc::new(
            control::semantic::ValidatedControlBundle::read_selected(
                &GcPageReader::from_region_view(&region.view()).unwrap(),
                0,
            )
            .unwrap()
            .unwrap(),
        );
        let policy = region.prepare_append_policy(selected.clone(), 0).unwrap();
        region.install_append_policy(policy).unwrap();
        region.refresh_from_image().unwrap();
        assert_eq!(
            selected
                .copies()
                .next()
                .unwrap()
                .certificate()
                .origin
                .initial,
            older
        );
        let newest_bytes = body(4, 2, 222);
        let newest = append_object(&mut region, 4, &newest_bytes, true);
        assert_ne!(older.chunk, newest.chunk);
        if damage == "missing" {
            region
                .retire_chunk_for_gc(older.chunk, BlockKind::ObjectData)
                .unwrap();
            assert_unreadable(&region, older);
        } else {
            corrupt(&mut region, older);
        }
        let (reader, sources) = super::super::undo_recovery::test_support::reader(&[&region]);
        sources[0].forbid(
            older.block as usize * BLOCK_SIZE + older.offset as usize,
            older.len as usize,
        );
        let mut recovered = reader
            .with_region_view(0, |view| {
                recover_region(view, TypeLayoutRegistry::default())
            })
            .unwrap();
        assert_selected(&region, &mut recovered, newest, &newest_bytes);
        assert!(sources[0].bytes() > 0);
        assert_eq!(recovered.selected_control().unwrap().copies().count(), 1);
        assert!(recovered.gc_records.is_empty());
    }
}

pub(super) fn missing_current_original_never_falls_back() {
    let directory = tempfile::tempdir().unwrap();
    let mut region = FileBackedMemoryBlockRegion::create_for_test(
        &directory.path().join("selected-original"),
        64,
    )
    .unwrap();
    let older_bytes = body(3, 1, 111);
    let older = append_object(&mut region, 3, &older_bytes, true);
    let newest_bytes = body(4, 2, 222);
    let newest = append_object(&mut region, 4, &newest_bytes, true);
    seal_original(&mut region, newest, &newest_bytes);
    region
        .retire_chunk_for_gc(newest.chunk, BlockKind::ObjectData)
        .unwrap();
    assert_unreadable(&region, newest);
    assert_eq!(
        read_gc_object_ref_in_view(
            &region.view(),
            region.storage_incarnation().unwrap(),
            older,
            false
        )
        .unwrap(),
        older_bytes
    );
    let mut recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_eq!(recovered.selected_control().unwrap().copies().count(), 1);
    assert_dead_latest_then_reached_error(
        &mut recovered,
        "GC object chunk generation or extent mismatch",
    );
    assert_eq!(
        recovered.application_frontier,
        BTreeMap::from([(3, 1), (4, 1)])
    );
}
