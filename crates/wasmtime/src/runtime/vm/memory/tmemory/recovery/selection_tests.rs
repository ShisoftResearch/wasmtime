//! Parser-isolated selection regressions with actual file-backed publications.
//! Reached-object checks explicitly inject root IDs into recovered metadata;
//! durable root publication semantics are covered by object_metadata tests.

use super::super::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};
use super::*;
use crate::runtime::transaction::{
    GC_COPY_STREAM, GC_RELOCATION_STREAM, GcCopyCertificate, GcObjectRecordRef, ObjectPayload,
    ObjectValue, encode_object_record_for_test, read_gc_object_ref_in_view,
};
use crate::runtime::vm::pack_object_granule_id;

#[path = "selection_tests/offset.rs"]
mod offset;

fn body(stream: u32, version: u32, value: i32) -> Vec<u8> {
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let bytes = encode_object_record_for_test(
        41,
        version,
        layout,
        &ObjectPayload::Struct(vec![ObjectValue::I32(value)]),
    )
    .unwrap();
    let bytes = super::test_support::scalar_object_body(&bytes);
    let record = TMemory::encode_publication_data_record(
        pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
        version,
        PackedGranuleDomain::TStruct as u16,
        layout,
        &bytes,
    )
    .unwrap();
    // These fixtures isolate winner/body selection, not complete chain replay.
    // Each independently selected version has explicit native member metadata.
    let allocation = super::test_support::object_allocation_record(
        record,
        stream,
        version,
        0,
        u64::from(version),
    );
    super::test_support::immutable_object_record(&allocation).to_vec()
}

fn append_object(
    region: &mut FileBackedMemoryBlockRegion,
    stream_id: u32,
    bytes: &[u8],
    logged: bool,
) -> GcObjectRecordRef {
    // Data and LP namespaces are distinct. A selected capture authenticates
    // the physical ObjectData stream header, not just the publication LP.
    let data_stream_id = 0x4000_0000 | stream_id;
    let data_stream = region.stream_cursor(data_stream_id);
    #[cfg(feature = "transaction-address-offset")]
    let allocation =
        crate::runtime::transaction::persist::direct_chain_format::allocation_from_immutable(bytes)
            .unwrap();
    #[cfg(not(feature = "transaction-address-offset"))]
    let allocation = bytes.to_vec();
    let location = region.append_data_record(data_stream, &allocation).unwrap();
    assert_eq!(
        region
            .data_chunk_header(location.chunk_start_block)
            .unwrap()
            .stream_id,
        data_stream_id
    );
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
        let log_stream = region.stream_cursor(stream_id);
        region.append_log_entry(log_stream, entry).unwrap();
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
        checksum: crate::runtime::transaction::persist::gc_record_checksum(bytes),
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
    recovered: &mut RecoveredRegion,
    source: GcObjectRecordRef,
    expected_bytes: &[u8],
) {
    assert_eq!(recovered.winners.len(), 1);
    // Explicit test-only root injection: this fixture isolates object selection.
    recovered.root_object_ids = vec![41];
    let live = recovered.materialize_reachable_objects().unwrap();
    assert_eq!(live.len(), 1);
    let winner = &live[0];
    assert_eq!((winner.object_id, winner.version), (41, source.version));
    assert_eq!(
        (winner.data_block, winner.data_offset),
        (source.block, source.offset)
    );
    winner
        .with_view_record_bytes(&region.view(), &mut |bytes| {
            let outer = TxDataRecordHeader::from_bytes(&expected_bytes[..24]).unwrap();
            assert_eq!(bytes, &expected_bytes[24..24 + outer.payload_len as usize]);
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

fn assert_dead_latest_then_reached_error(recovered: &mut RecoveredRegion, message: &str) {
    assert!(recovered.root_object_ids.is_empty());
    assert_eq!(recovered.winners.len(), 1);
    assert_eq!(recovered.winners[0].version, 2);
    assert!(
        recovered
            .materialize_reachable_objects()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        recovered.committed_object_floors().unwrap(),
        (42, BTreeMap::from([(41, 2)]))
    );
    // Explicit test-only root injection on the SAME metadata: no rescan or
    // earlier-version fallback can hide the selected damaged version.
    recovered.root_object_ids = vec![41];
    let error = recovered.materialize_reachable_objects().unwrap_err();
    assert!(
        format!("{error:#}").contains(message),
        "unexpected error: {error:#}"
    );
    assert_eq!(
        recovered.committed_object_floors().unwrap(),
        (42, BTreeMap::from([(41, 2)]))
    );
}

#[test]
fn selection_ordinary_latest_skips_corrupt_or_reused_older_body_with_retained_lp() {
    let directory = tempfile::tempdir().unwrap();
    for damage in ["corrupt", "reuse"] {
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join(damage), 64)
                .unwrap();
        let older = append_object(&mut region, 3, &body(3, 1, 111), true);
        let newest_bytes = body(4, 2, 222);
        let newest = append_object(&mut region, 4, &newest_bytes, true);
        assert_ne!(older.chunk, newest.chunk);
        if damage == "corrupt" {
            corrupt(&mut region, older);
        } else {
            region
                .retire_chunk_for_gc(older.chunk, BlockKind::ObjectData)
                .unwrap();
            let orphan = append_object(&mut region, 16, &body(16, 999, 999), false);
            assert_eq!(
                (orphan.chunk, orphan.block, orphan.offset),
                (older.chunk, older.block, older.offset)
            );
            assert!(orphan.generation > older.generation);
            assert_unreadable(&region, older);
        }
        let mut recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
        assert_selected(&region, &mut recovered, newest, &newest_bytes);
    }
}

#[test]
fn selection_dead_missing_latest_preserves_floors_and_reached_latest_never_falls_back() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("missing-latest"), 64)
            .unwrap();
    let older = append_object(&mut region, 3, &body(3, 1, 111), true);
    let newest = append_object(&mut region, 4, &body(4, 2, 222), true);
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
    let mut recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_dead_latest_then_reached_error(&mut recovered, "missing");
    assert_eq!(
        recovered.application_frontier,
        BTreeMap::from([(3, 1), (4, 1)])
    );
}

#[test]
fn selection_dead_corrupt_latest_preserves_floors_and_reached_latest_never_falls_back() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("corrupt-latest"), 64)
            .unwrap();
    let older = append_object(&mut region, 3, &body(3, 1, 111), true);
    let newest = append_object(&mut region, 4, &body(4, 2, 222), true);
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
    let mut recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_dead_latest_then_reached_error(&mut recovered, "invalid reachable object");
}

#[test]
fn selection_newer_ordinary_skips_missing_obsolete_copy_destination() {
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        offset::newer_ordinary_skips_obsolete_original();
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("obsolete-copy"), 64)
            .unwrap();
    let older_bytes = body(3, 1, 111);
    let older = append_object(&mut region, 3, &older_bytes, true);
    let copied = append_copy(&mut region, older, &older_bytes);
    let newest_bytes = body(4, 2, 222);
    let newest = append_object(&mut region, 4, &newest_bytes, true);
    corrupt(&mut region, older);
    region
        .retire_chunk_for_gc(copied.chunk, BlockKind::ObjectData)
        .unwrap();
    assert_unreadable(&region, copied);
    let mut recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_selected(&region, &mut recovered, newest, &newest_bytes);
    assert!(recovered.gc_records.is_empty());
}

#[test]
fn selection_missing_latest_copy_destination_errors_without_ordinary_fallback() {
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        offset::missing_current_original_never_falls_back();
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("selected-copy"), 64)
            .unwrap();
    append_object(&mut region, 3, &body(3, 1, 111), true);
    let newest_bytes = body(4, 2, 222);
    let newest = append_object(&mut region, 4, &newest_bytes, true);
    let copied = append_copy(&mut region, newest, &newest_bytes);
    region
        .retire_chunk_for_gc(copied.chunk, BlockKind::ObjectData)
        .unwrap();
    assert_unreadable(&region, copied);
    let mut recovered = recover_region(&region.view(), TypeLayoutRegistry::default()).unwrap();
    assert_dead_latest_then_reached_error(
        &mut recovered,
        "GC object chunk generation or extent mismatch",
    );
}

#[test]
fn selection_newer_version_does_not_hide_older_canonical_conflict_before_body_read() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("older-conflict"), 64)
            .unwrap();
    let older = append_object(&mut region, 3, &body(3, 1, 111), true);
    let newest = append_object(&mut region, 4, &body(4, 2, 222), true);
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

#[test]
fn selection_cross_region_newest_does_not_hide_older_origin_conflict() {
    let directory = tempfile::tempdir().unwrap();
    let mut first =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("first"), 64).unwrap();
    let mut second =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("second"), 64).unwrap();
    let old_a = append_object(&mut first, 3, &body(3, 1, 111), true);
    let latest = append_object(&mut first, 4, &body(4, 2, 222), true);
    let old_b = append_object(&mut second, 5, &body(5, 1, 111), true);
    corrupt(&mut first, old_a);
    corrupt(&mut first, latest);
    corrupt(&mut second, old_b);
    let mut inputs = Vec::new();
    for (index, region) in [&first, &second].into_iter().enumerate() {
        let view = region.view();
        let recovered = recover_region_with_region_index(
            &view,
            TypeLayoutRegistry::default(),
            RecoveryOptions::default(),
            index as u32,
        )
        .unwrap();
        inputs.push(RecoveredRegionInput {
            recovered,
            mapped_source: view.mapped_region_source().unwrap(),
            mapped_len: view.bytes_len(),
        });
    }
    let error = RecoveredRegion::merge_region_set(inputs).unwrap_err();
    assert!(
        format!("{error:#}").contains("distinct committed ordinary origins"),
        "global conflict must precede body reads: {error:#}"
    );
}
