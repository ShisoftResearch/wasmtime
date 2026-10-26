//! Selection-stage tests only: roots/liveness are handled by the next stage.
//! All fixtures use actual file-backed logs and independently encoded bodies.

use super::super::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};
use super::*;
use crate::runtime::transaction::{
    GC_COPY_STREAM, GC_RELOCATION_STREAM, GcCopyCertificate, GcObjectRecordRef, ObjectPayload,
    ObjectValue, encode_object_record_for_test, read_gc_object_ref_in_view,
};
use crate::runtime::vm::pack_object_granule_id;

fn body(version: u32, value: i32) -> Vec<u8> {
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let bytes = encode_object_record_for_test(
        41,
        version,
        layout,
        &ObjectPayload::Struct(vec![ObjectValue::I32(value)]),
    )
    .unwrap();
    TMemory::encode_publication_data_record(
        pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
        version,
        PackedGranuleDomain::TStruct as u16,
        layout,
        &bytes,
    )
    .unwrap()
}

fn append_object(
    region: &mut FileBackedMemoryBlockRegion,
    stream_id: u32,
    bytes: &[u8],
    logged: bool,
) -> GcObjectRecordRef {
    let stream = region.stream_cursor(stream_id);
    let location = region.append_data_record(stream, bytes).unwrap();
    let header = TxDataRecordHeader::from_bytes(&bytes[..24]).unwrap();
    let (_, object) = unpack_object_granule_id(header.logical_id).unwrap();
    let incarnation = region.storage_incarnation().unwrap();
    let generation = region
        .view()
        .block_meta(location.data_block)
        .unwrap()
        .generation;
    if logged {
        let mut entry = TxLogEntry::new(
            header.logical_id,
            header.version,
            (header.version << 1) | 1,
            location.data_block,
            location.data_offset,
        );
        entry.set_data_block_generation(generation).unwrap();
        entry.seal_crc32();
        region.append_log_entry(stream, entry).unwrap();
    }
    GcObjectRecordRef {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
        chunk: location.chunk_start_block,
        block: location.data_block,
        generation,
        offset: location.data_offset,
        len: bytes.len() as u32,
        object,
        version: header.version,
        layout: header.type_info,
        checksum: crc32fast::hash(bytes),
    }
}

fn append_copy(
    region: &mut FileBackedMemoryBlockRegion,
    initial: GcObjectRecordRef,
    bytes: &[u8],
) -> GcObjectRecordRef {
    let view = region.view();
    let mut streams = discover_streams(&view).unwrap();
    streams.retain(|s| closed_cuts::is_application_log_stream(s.stream_id));
    let origins = copy_origins::capture_copy_origins(&view, 0, &streams).unwrap();
    let origin = origins[&(initial.object, initial.version)]
        .bind(initial, PackedGranuleDomain::TStruct as u32)
        .unwrap();
    let replacement = append_object(region, GC_COPY_STREAM, bytes, false);
    let certificate = GcCopyCertificate {
        serial: 1,
        epoch: 1,
        predecessor_serial: 0,
        kind: PackedGranuleDomain::TStruct as u32,
        origin,
        expected: initial,
        replacement,
    };
    let record = RecoveredGcRecord {
        stream_id: GC_RELOCATION_STREAM,
        txid: 1,
        epoch: certificate.epoch,
        sequence: certificate.serial,
        payload: certificate.encode().unwrap().to_vec(),
    };
    let stream = region.stream_cursor(GC_RELOCATION_STREAM);
    let location = region
        .append_data_record(stream, &record.encode().unwrap())
        .unwrap();
    let mut entry = TxLogEntry::new(1, 1, 3, location.data_block, location.data_offset);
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
    region.append_log_entry(stream, entry).unwrap();
    replacement
}

fn corrupt(region: &mut FileBackedMemoryBlockRegion, source: GcObjectRecordRef) {
    region
        .write(
            source.block as usize * BLOCK_SIZE + source.offset as usize,
            &[255; 24],
        )
        .unwrap();
    // Corruption preserves allocation identity, so generation filtering alone
    // cannot skip a premature read of this obsolete publication body.
    assert_eq!(
        region.view().block_meta(source.block).unwrap().generation,
        source.generation
    );
    assert_unreadable(region, source);
}

fn assert_unreadable(region: &FileBackedMemoryBlockRegion, source: GcObjectRecordRef) {
    assert!(
        read_gc_object_ref_in_view(
            &region.view(),
            region.storage_incarnation().unwrap(),
            source,
            false,
        )
        .is_err()
    );
}

fn assert_selected(
    region: &FileBackedMemoryBlockRegion,
    recovered: &RecoveredRegion,
    source: GcObjectRecordRef,
    expected_bytes: &[u8],
) {
    assert_eq!(recovered.winners.len(), 1);
    assert_eq!(recovered.object_winners.len(), 1);
    let winner = &recovered.object_winners[0];
    assert_eq!((winner.object_id, winner.version), (41, source.version));
    assert_eq!(
        (winner.data_block, winner.data_offset),
        (source.block, source.offset)
    );
    winner
        .with_view_record_bytes(&region.view(), &mut |bytes| {
            assert_eq!(bytes, &expected_bytes[24..]);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        read_gc_object_ref_in_view(
            &region.view(),
            region.storage_incarnation().unwrap(),
            source,
            false,
        )
        .unwrap(),
        expected_bytes
    );
    assert_eq!(
        recovered.application_frontier,
        BTreeMap::from([(3, 1), (4, 1)])
    );
}

#[test]
fn selection_ordinary_latest_skips_corrupt_or_reused_older_body_with_retained_lp() {
    let directory = tempfile::tempdir().unwrap();
    for damage in ["corrupt", "reuse"] {
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join(damage), 64)
                .unwrap();
        let older = append_object(&mut region, 3, &body(1, 111), true);
        let newest_bytes = body(2, 222);
        let newest = append_object(&mut region, 4, &newest_bytes, true);
        assert_ne!(older.chunk, newest.chunk);
        if damage == "corrupt" {
            corrupt(&mut region, older);
        } else {
            region
                .retire_chunk_for_gc(older.chunk, BlockKind::ObjectData)
                .unwrap();
            let orphan = append_object(&mut region, 16, &body(999, 999), false);
            assert_eq!(
                (orphan.chunk, orphan.block, orphan.offset),
                (older.chunk, older.block, older.offset)
            );
            assert!(orphan.generation > older.generation);
            assert_unreadable(&region, older);
        }
        let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
        assert_selected(&region, &recovered, newest, &newest_bytes);
    }
}

#[test]
fn selection_missing_latest_ordinary_is_omitted_without_older_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("missing-latest"), 64)
            .unwrap();
    let older = append_object(&mut region, 3, &body(1, 111), true);
    let newest = append_object(&mut region, 4, &body(2, 222), true);
    region
        .retire_chunk_for_gc(newest.chunk, BlockKind::ObjectData)
        .unwrap();
    assert_unreadable(&region, newest);
    assert!(
        read_gc_object_ref_in_view(
            &region.view(),
            region.storage_incarnation().unwrap(),
            older,
            false
        )
        .is_ok()
    );
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    // Exact selection-stage behavior. Root tracing will later decide whether
    // this missing selected identity is required; v1 must never become current.
    assert!(recovered.winners.is_empty());
    assert!(recovered.object_winners.is_empty());
    assert_eq!(
        recovered.application_frontier,
        BTreeMap::from([(3, 1), (4, 1)])
    );
}

#[test]
fn selection_corrupt_latest_ordinary_errors_without_older_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("corrupt-latest"), 64)
            .unwrap();
    let older = append_object(&mut region, 3, &body(1, 111), true);
    let newest = append_object(&mut region, 4, &body(2, 222), true);
    corrupt(&mut region, newest);
    assert!(
        read_gc_object_ref_in_view(
            &region.view(),
            region.storage_incarnation().unwrap(),
            older,
            false
        )
        .is_ok()
    );
    assert!(recover_region(&region.view(), TypeLayoutRegistry::default()).is_err());
}

#[test]
fn selection_newer_ordinary_skips_missing_obsolete_copy_destination() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("obsolete-copy"), 64)
            .unwrap();
    let older_bytes = body(1, 111);
    let older = append_object(&mut region, 3, &older_bytes, true);
    let copied = append_copy(&mut region, older, &older_bytes);
    let newest_bytes = body(2, 222);
    let newest = append_object(&mut region, 4, &newest_bytes, true);
    corrupt(&mut region, older);
    region
        .retire_chunk_for_gc(copied.chunk, BlockKind::ObjectData)
        .unwrap();
    assert_unreadable(&region, copied);
    let recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_selected(&region, &recovered, newest, &newest_bytes);
    assert!(recovered.gc_records.is_empty());
}

#[test]
fn selection_missing_latest_copy_destination_errors_without_ordinary_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("selected-copy"), 64)
            .unwrap();
    append_object(&mut region, 3, &body(1, 111), true);
    let newest_bytes = body(2, 222);
    let newest = append_object(&mut region, 4, &newest_bytes, true);
    let copied = append_copy(&mut region, newest, &newest_bytes);
    region
        .retire_chunk_for_gc(copied.chunk, BlockKind::ObjectData)
        .unwrap();
    assert_unreadable(&region, copied);
    let error = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("GC object chunk generation or extent mismatch")
    );
}

#[test]
fn selection_newer_version_does_not_hide_older_canonical_conflict_before_body_read() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("older-conflict"), 64)
            .unwrap();
    let older = append_object(&mut region, 3, &body(1, 111), true);
    let newest = append_object(&mut region, 4, &body(2, 222), true);
    let streams = discover_streams(&region.view()).unwrap();
    let log = streams
        .iter()
        .find(|s| s.stream_id == 3)
        .unwrap()
        .log_blocks[0];
    let entry = region.view().log_block_entry(log, 0).unwrap();
    let stream = region.stream_cursor(3);
    // Identical source and log bits still have two different final-LP positions.
    region.append_log_entry(stream, entry).unwrap();
    corrupt(&mut region, older);
    corrupt(&mut region, newest);
    let error = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("distinct committed ordinary origins"),
        "older conflict was not rejected before body access: {error:#}"
    );
}
