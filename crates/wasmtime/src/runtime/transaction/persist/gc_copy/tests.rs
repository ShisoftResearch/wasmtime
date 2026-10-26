use super::*;
use crate::runtime::transaction::object_heap::encode_object_record_for_test;
use crate::runtime::transaction::type_layout::{StructTraceField, TraceSlotKind};
use crate::runtime::transaction::{ObjectId, ObjectPayload, ObjectValue};
use crate::runtime::vm::block_region::BLOCK_SIZE;

fn validated(log: &TxDurableLog, reference: GcObjectRecordRef) -> Result<GcValidatedObject> {
    let mut validation = GcObjectValidation::from_reference(reference, false)?;
    while !log.validate_gc_object_step(&mut validation, 4096, 1)?.done {}
    validation.finish()
}
fn begin_copy(log: &mut TxDurableLog, reference: GcObjectRecordRef) -> GcObjectCopy {
    let proof = validated(log, reference).unwrap();
    log.begin_gc_object_copy(proof).unwrap()
}
fn finish_copy(
    log: &mut TxDurableLog,
    copy: &mut GcObjectCopy,
) -> (GcObjectRecordRef, PersistentObjectRecordSource) {
    while !log.verify_gc_copy_step(copy, 4096, 1).unwrap().done {}
    let (proof, source) = log.finish_gc_object_copy(copy).unwrap();
    (proof.reference(), source)
}
fn publish_copy(log: &mut TxDurableLog, certificate: GcCopyCertificate) -> Result<()> {
    let source = validated(log, certificate.expected)?;
    let replacement = validated(log, certificate.replacement)?;
    log.publish_gc_copy_certificate(certificate, &source, &replacement)
}

fn publish_object(
    log: &mut TxDurableLog,
    id: u64,
    fields: usize,
) -> PersistentRecoveredRecordLocation {
    let payload = encode_object_record_for_test(
        id,
        1,
        101,
        &ObjectPayload::Struct(vec![ObjectValue::I32(7); fields]),
    )
    .unwrap();
    let record = PendingPublication::persistent_object(
        PackedGranuleDomain::TStruct,
        id,
        1,
        101,
        payload.clone(),
    )
    .unwrap();
    let mut sink = log.stream_sink(7);
    let mut publisher = StreamPublisher::new(&mut sink, 7, id as u32);
    let marker = publisher
        .publish_object_publication_before_commit(&record)
        .unwrap();
    publisher.publish_commit_lp(marker).unwrap();
    PersistentRecoveredRecordLocation {
        object_id: ObjectId { object_index: id },
        version: 1,
        data_block: marker.data_block,
        data_offset: marker.data_offset,
        record_len: payload.len() as u64,
    }
}

fn rotate_source(path: &Path) {
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path).unwrap();
    let chunk = region.alloc_data_chunk(0x4000_0007, 1, 65536).unwrap();
    region.flush_data_chunk(chunk).unwrap();
    region.fence().unwrap();
}

fn layout(log: &mut TxDurableLog) {
    log.storage
        .ensure_type_layout(&PersistentTypeLayout::Struct {
            id: TypeLayoutId::new(101).unwrap(),
            fingerprint: 101,
            body_size: 20,
            fields: vec![StructTraceField {
                field_index: 0,
                field_offset: 0,
                value_size: 20,
                kind: TraceSlotKind::Scalar,
            }],
        })
        .unwrap();
}

#[test]
fn gc_copy_backend_unpublished_tail_at_former_encoded_cap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    // 24 outer bytes + 32 object header + 3274 * 20 scalar bytes = 65536.
    let location = publish_object(&mut log, 1, 3274);
    let source = log.describe_gc_object_source(location).unwrap();
    assert_eq!(source.len as usize, 65536);
    assert!(
        log.describe_gc_object_source(PersistentRecoveredRecordLocation {
            record_len: location.record_len + 1,
            ..location
        })
        .is_err()
    );
    let mut copy = begin_copy(&mut log, source);
    assert!(log.finish_gc_object_copy(&mut copy).is_err());
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let initial = region.data_chunk_header(copy.destination.chunk).unwrap();
    assert_eq!(
        initial.tail_in_block as usize,
        core::mem::size_of_val(&initial)
    );
    drop(region);
    assert!(!log.gc_copy_object_step(&mut copy, 2048).unwrap());
    assert_eq!(copy.written, 2048);
    assert!(log.gc_copy_object_step(&mut copy, 4097).is_err());
    let unfinished = copy.destination;
    drop(copy);
    drop(log);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    assert!(
        read_gc_object_record_in_view(
            &region.view(),
            region.storage_incarnation().unwrap(),
            unfinished
        )
        .is_err()
    );
    let recovered = log.recover_region_snapshot().unwrap().unwrap();
    let objects = recovered
        .materialize_objects_for_diagnostics(&region.view())
        .unwrap();
    assert_eq!(objects[0].data_block, source.block);
    assert_eq!(objects[0].data_offset, source.offset);
    drop(region);
    // The unpublished extent can be overwritten/restarted from the original.
    let mut copy = begin_copy(&mut log, source);
    while !log.gc_copy_object_step(&mut copy, 2048).unwrap() {}
    let (destination, mapped) = finish_copy(&mut log, &mut copy);
    assert_eq!(mapped.location.record_len + 24, destination.len as u64);
    assert_eq!(destination.checksum, source.checksum);
    let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    assert_eq!(
        read_gc_object_record_in_view(
            &region.view(),
            region.storage_incarnation().unwrap(),
            destination
        )
        .unwrap()
        .len(),
        65536
    );
    let mut recovered = log
        .scan_gc_manifests_step(&mut GcManifestScanCursor::default(), 64)
        .unwrap();
    assert!(recovered.candidates.is_empty());
    recovered.candidates.clear();
    drop(log);
    drop(region);
    // No relocation decision: source LP remains authoritative after restart.
    let log = TxDurableLog::open_file_backed(&path).unwrap();
    assert!(log.storage.validate_gc_object_ref(source).is_ok());
}

#[test]
fn gc_copy_backend_relocation_replays_after_source_retired_and_reused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    layout(&mut log);
    let location = publish_object(&mut log, 1, 1);
    publish_object(&mut log, 2, 1);
    let source = log.describe_gc_object_source(location).unwrap();
    drop(log);
    rotate_source(&path);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    let mut copy = begin_copy(&mut log, source);
    while !log.gc_copy_object_step(&mut copy, 32).unwrap() {}
    let (replacement, _) = finish_copy(&mut log, &mut copy);
    let ordinary = log
        .gc_page_reader()
        .unwrap()
        .capture_ordinary_copy_origins()
        .unwrap();
    let origin = ordinary[0][&(1, 1)]
        .bind(source, PackedGranuleDomain::TStruct as u32)
        .unwrap();
    let certificate = GcCopyCertificate {
        serial: 1,
        epoch: 1,
        predecessor_serial: 0,
        kind: PackedGranuleDomain::TStruct as u32,
        origin,
        expected: source,
        replacement,
    };
    assert_eq!(
        GcCopyCertificate::decode(&certificate.encode().unwrap()).unwrap(),
        certificate
    );
    publish_copy(&mut log, certificate).unwrap();
    let mut scan = GcObjectChunkScanCursor::default();
    let mut selected = None;
    while !scan.done {
        let result = log.next_gc_object_chunk(&mut scan, 1).unwrap();
        if let Some(chunk) = result.chunk {
            if chunk.chunk == source.chunk {
                selected = Some(chunk);
                break;
            }
        }
    }
    let mut cursor = GcMixedRetirementCursor::new(selected.unwrap());
    // The caller supplies the completed-dead proof for id2 and the committed
    // relocation proof for id1. Both source records are now dispensable.
    let mut retired = false;
    while !cursor.done {
        retired |= log
            .retire_mixed_object_chunk_step(&mut cursor, 1, &mut |_| Ok(false))
            .unwrap()
            .retired;
    }
    assert!(retired);
    assert!(log.storage.validate_gc_object_ref(source).is_err());
    drop(log);
    let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let reused = region.alloc_data_chunk(0x4000_0008, 0, 65536).unwrap();
    assert_eq!(reused, source.chunk);
    assert_ne!(region.block_generation(reused).unwrap(), source.generation);
    region.flush_data_chunk(reused).unwrap();
    region.fence().unwrap();
    drop(region);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    let recovered = log.recover_region_snapshot().unwrap().unwrap();
    assert_eq!(recovered.application_frontier.get(&7), Some(&2));
    // Select the copied live object explicitly; the other original in the
    // retired chunk is dead and must not be materialized during recovery.
    let objects = recovered
        .materialize_reachable_objects_with_roots(&[1])
        .unwrap();
    assert_eq!(objects.len(), 1);
    let winner = &objects[0];
    assert_eq!(
        (winner.object_id, winner.version, winner.type_layout_id),
        (1, 1, 101)
    );
    assert_eq!(
        (winner.data_block, winner.data_offset),
        (replacement.block, replacement.offset)
    );
    // Reopened publication identities advance from the durable tail.
    assert_eq!(log.storage.gc_next_relocation_txid(0).unwrap(), 2);
    drop(log);
    // A later GC may consider the relocated identity dead. Seal its copy tail
    // so safety must come from retention, rather than writable-tail refusal.
    let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let tail = region
        .alloc_data_chunk(0x4000_0000 | GC_COPY_STREAM, 1, 65536)
        .unwrap();
    assert_ne!(tail, replacement.chunk);
    region.flush_data_chunk(tail).unwrap();
    region.fence().unwrap();
    drop(region);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    let mut cursor = GcObjectRetirementCursor::default();
    while !cursor.done {
        let report = log
            .retire_dead_object_chunks_step(&mut cursor, 1, &mut |_| Ok(false))
            .unwrap();
        assert!(!report.retired_data_chunks.contains(&replacement.chunk));
    }
    assert!(log.storage.validate_gc_object_ref(replacement).is_ok());
    // The legacy whole-dead API must honor the same protection.
    let destination = PersistentRecoveredRecordLocation {
        object_id: ObjectId {
            object_index: replacement.object,
        },
        version: replacement.version,
        data_block: replacement.block,
        data_offset: replacement.offset,
        record_len: replacement.len as u64 - 24,
    };
    assert!(
        !log.retire_whole_dead_object_chunks(&[], &[destination])
            .unwrap()
            .contains(&replacement.chunk)
    );
    drop(log);
    let log = TxDurableLog::open_file_backed(&path).unwrap();
    let recovered = log.recover_region_snapshot().unwrap().unwrap();
    let objects = recovered
        .materialize_reachable_objects_with_roots(&[1])
        .unwrap();
    assert_eq!(objects[0].data_block, replacement.block);
}

#[test]
fn gc_copy_backend_known_corrupt_tail_is_an_error_not_new_allocation() {
    let dir = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("copy"), 64).unwrap();
    let (chunk, _, _, _) = region.gc_reserve_copy_extent(65536).unwrap();
    assert!(region.gc_reserve_copy_extent(65537).is_ok());
    region
        .write(chunk as usize * BLOCK_SIZE + 20, &u32::MAX.to_le_bytes())
        .unwrap();
    assert!(region.gc_reserve_copy_extent(56).is_err());
}
