use super::*;
use crate::runtime::transaction::object_heap::encode_object_record_for_test;
use crate::runtime::transaction::type_layout::{StructTraceField, TraceSlotKind};
use crate::runtime::transaction::{ObjectId, ObjectPayload, ObjectValue};
use crate::runtime::vm::block_region::BLOCK_SIZE;

pub(super) fn validated(
    log: &TxDurableLog,
    reference: GcObjectRecordRef,
) -> Result<GcValidatedObject> {
    let mut validation = GcObjectValidation::from_reference(reference, false)?;
    while !log.validate_gc_object_step(&mut validation, 4096, 1)?.done {}
    validation.finish()
}
pub(super) fn begin_copy(log: &mut TxDurableLog, reference: GcObjectRecordRef) -> GcObjectCopy {
    let proof = validated(log, reference).unwrap();
    log.begin_gc_object_copy(proof).unwrap()
}
pub(super) fn finish_copy(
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

/// The low-level copier has no Store root rewrite authority, even in a
/// moving-capable build. Check its real admission boundary with a validated
/// direct source; a proposed GCIP1 witness is valid but not a standalone LP.
pub(super) fn assert_copy_refused_without_effects(
    log: &mut TxDurableLog,
    source: GcObjectRecordRef,
) {
    use crate::runtime::vm::block_region::io_measurement;
    let reader = log.gc_page_reader().unwrap();
    let snapshot = || {
        reader
            .with_region_view(source.region, |view| {
                Ok(view.read(0, view.bytes_len())?.to_vec())
            })
            .unwrap()
    };
    let before = snapshot();
    let proof = validated(log, source).unwrap();
    let mut context = reader.capture_copy_context().unwrap();
    let provenance = context.prepare_source(source, proof.kind()).unwrap();
    let certificate = super::certificate::selected_certificate_for_test(GcCopyCertificate {
        serial: 1,
        epoch: 1,
        predecessor_serial: 0,
        kind: proof.kind(),
        origin: provenance.origin,
        expected: source,
        replacement: source,
    });
    assert_eq!(
        GcCopyCertificate::decode(&certificate.encode().unwrap()).unwrap(),
        certificate
    );
    {
        let _measurement = io_measurement::begin();
        let measured = io_measurement::snapshot();
        let error = log.begin_gc_object_copy(proof.clone()).err().unwrap();
        assert!(format!("{error:#}").contains("without Store root authority"));
        let error = log
            .publish_gc_copy_certificate(certificate, &proof, &proof)
            .unwrap_err();
        assert!(format!("{error:#}").contains("selected main control seal"));
        let after = io_measurement::snapshot();
        assert_eq!(after.write_attempted_calls, measured.write_attempted_calls);
        assert_eq!(after.flush_attempted_calls, measured.flush_attempted_calls);
        assert_eq!(
            after.fence_data_attempted_calls,
            measured.fence_data_attempted_calls
        );
        assert_eq!(
            after.fence_all_attempted_calls,
            measured.fence_all_attempted_calls
        );
    }
    assert_eq!(
        snapshot(),
        before,
        "refusal changed source, roots, LPs or allocation geometry"
    );
    assert_eq!(validated(log, source).unwrap().reference(), source);
    assert_eq!(
        context.prepare_source(source, proof.kind()).unwrap(),
        provenance
    );
    assert!(
        log.log_entries_for_region_for_test(source.region as usize, GC_RELOCATION_STREAM)
            .is_empty()
    );
}

pub(super) fn publish_object(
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
    let marker =
        crate::runtime::transaction::persist::test_support::publish_raw_publications_for_test(
            log,
            7,
            id as u32,
            &[record],
        )
        .unwrap()[0];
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
    // Direct reservations issue a fresh chunk per batch; ordinary appends may
    // share a tail. Derive the next sequence from actual issued native headers.
    let view = region.view();
    let mut next_sequence = 0;
    for block in 0..u32::try_from(view.num_blocks()).unwrap() {
        let meta = view.block_meta(block).unwrap();
        if meta.is_active_or_sealed().unwrap()
            && meta.kind().unwrap() == BlockKind::ObjectData
            && meta.chunk_start == block
        {
            let header = view.data_chunk_header(block).unwrap();
            if header.stream_id == 0x4000_0007 {
                next_sequence = next_sequence.max(header.chunk_seq.checked_add(1).unwrap());
            }
        }
    }
    let chunk = region
        .alloc_data_chunk(0x4000_0007, next_sequence, 65536)
        .unwrap();
    assert_eq!(
        region.data_chunk_header(chunk).unwrap().chunk_seq,
        next_sequence
    );
    region.flush_data_chunk(chunk).unwrap();
    region.fence().unwrap();
}

pub(super) fn layout(log: &mut TxDurableLog) {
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
    #[cfg(feature = "transaction-address-offset")]
    let immutable_len = 65536 + direct_chain_format::AUX_IMMUTABLE_BYTES;
    #[cfg(not(feature = "transaction-address-offset"))]
    let immutable_len = 65536;
    assert_eq!(source.len as usize, immutable_len);
    assert!(
        log.describe_gc_object_source(PersistentRecoveredRecordLocation {
            record_len: location.record_len + 1,
            ..location
        })
        .is_err()
    );
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        assert_copy_refused_without_effects(&mut log, source);
        return;
    }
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
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        assert_copy_refused_without_effects(&mut log, source);
        return;
    }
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
    let runtime = crate::runtime::transaction::TransactionRegionRuntime::default();
    let _store = runtime.attach_store();
    runtime.set_durable_gc_pending(true).unwrap();
    let admission = runtime.begin_durable_gc_with_policy().unwrap();
    let authority = runtime
        .source_retirement_authority(admission.permit())
        .unwrap();
    while !cursor.done {
        let report = log
            .retire_dead_object_chunks_step(&mut cursor, 1, &mut |_| Ok(false), &authority)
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
    let first = region.gc_reserve_copy_extent(65536).unwrap();
    assert!(region.gc_reserve_copy_extent(65537).is_err());
    drop(first);
    region.refresh_from_image().unwrap();
    let second = region.gc_reserve_copy_extent(65537).unwrap();
    let chunk = second.extent().chunk;
    drop(second);
    region.refresh_from_image().unwrap();
    region
        .write(chunk as usize * BLOCK_SIZE + 20, &u32::MAX.to_le_bytes())
        .unwrap();
    assert!(region.gc_reserve_copy_extent(56).is_err());
}

fn publish_array(log: &mut TxDurableLog, elements: usize) -> PersistentRecoveredRecordLocation {
    log.storage
        .ensure_type_layout(&PersistentTypeLayout::Array {
            id: TypeLayoutId::new(101).unwrap(),
            fingerprint: 101,
            element_size: 20,
            element_kind: TraceSlotKind::Scalar,
        })
        .unwrap();
    let payload = encode_object_record_for_test(
        1,
        1,
        101,
        &ObjectPayload::Array(vec![ObjectValue::I32(7); elements]),
    )
    .unwrap();
    let record_len = payload.len() as u64;
    let publication =
        PendingPublication::persistent_object(PackedGranuleDomain::TArray, 1, 1, 101, payload)
            .unwrap();
    let marker =
        crate::runtime::transaction::persist::test_support::publish_raw_publications_for_test(
            log,
            7,
            1,
            &[publication],
        )
        .unwrap()[0];
    PersistentRecoveredRecordLocation {
        object_id: ObjectId { object_index: 1 },
        version: 1,
        data_block: marker.data_block,
        data_offset: marker.data_offset,
        record_len,
    }
}

fn copy_stream_chunks(log: &TxDurableLog) -> Vec<u32> {
    log.gc_page_reader()
        .unwrap()
        .with_region_view(0, |view| {
            let mut chunks = Vec::new();
            for block in 0..u32::try_from(view.num_blocks()).unwrap() {
                let meta = view.block_meta(block)?;
                if meta.is_active_or_sealed()?
                    && meta.kind()? == BlockKind::ObjectData
                    && meta.chunk_start == block
                    && view.data_chunk_header(block)?.stream_id == (0x4000_0000 | GC_COPY_STREAM)
                {
                    chunks.push(block);
                }
            }
            Ok(chunks)
        })
        .unwrap()
}

fn captured_certificates(log: &TxDurableLog) -> Vec<GcCopyCertificate> {
    use crate::runtime::vm::block_region::{capture_copy_certificates, discover_streams};
    log.gc_page_reader()
        .unwrap()
        .with_region_view(0, |view| {
            capture_copy_certificates(view, 0, &discover_streams(view)?)
        })
        .unwrap()
}

#[test]
fn gc_copy_backend_large_array_17_block_chunk_publish_retire_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("large-copy");
    let mut log = TxDurableLog::create_file_backed(&path, 96).unwrap();
    let location = publish_array(&mut log, 16 * BLOCK_SIZE / 20 + 1);
    let source = log.describe_gc_object_source(location).unwrap();
    assert!(source.len as usize > 16 * BLOCK_SIZE);
    drop(log);
    rotate_source(&path);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    let mut scan = GcObjectChunkScanCursor::default();
    let chunk = loop {
        let found = log.next_gc_object_chunk(&mut scan, 1).unwrap();
        if let Some(chunk) = found.chunk {
            if chunk.chunk == source.chunk {
                break chunk;
            }
        }
        assert!(!found.done, "large source was omitted by chunk selection");
    };
    assert!(chunk.blocks > 16);
    let extent = match log.gc_object_chunk_record(chunk, 0).unwrap() {
        GcObjectChunkRead::Record { extent, .. } => extent,
        other => panic!("large record not described: {other:?}"),
    };
    let mut validation = GcObjectValidation::from_extent(extent).unwrap();
    let mut validated_bytes = 0;
    loop {
        let progress = log
            .validate_gc_object_step(&mut validation, 4096, 1)
            .unwrap();
        assert!(progress.bytes <= 4096 && progress.blocks <= 1);
        validated_bytes += progress.bytes;
        if progress.done {
            break;
        }
    }
    assert_eq!(validated_bytes, source.len as usize + 56);
    let source_proof = validation.finish().unwrap();
    assert_eq!(source_proof.reference(), source);
    let mut context = log
        .gc_page_reader()
        .unwrap()
        .capture_copy_context()
        .unwrap();
    let provenance = context.prepare_source(source, 7).unwrap();
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        assert_eq!(provenance.origin.initial, source);
        assert_eq!(provenance.predecessor_serial, 0);
        assert_copy_refused_without_effects(&mut log, source);
        drop(log);
        let reopened = TxDurableLog::open_file_backed(&path).unwrap();
        let recovered = reopened.recover_region_snapshot().unwrap().unwrap();
        let winners = recovered.materialize_selected_object_records(&[1]).unwrap();
        assert_eq!(winners.len(), 1);
        assert_eq!(
            (winners[0].data_block, winners[0].data_offset),
            (source.block, source.offset)
        );
        assert_eq!(validated(&reopened, source).unwrap().reference(), source);
        return;
    }
    let mut copy = log.begin_gc_object_copy(source_proof).unwrap();
    let short_last = loop {
        let before = copy.written;
        let done = log.gc_copy_object_step(&mut copy, 4096).unwrap();
        let count = copy.written - before;
        assert!((1..=4096).contains(&count));
        if done {
            break count < 4096;
        }
    };
    assert!(short_last);
    assert!(log.finish_gc_object_copy(&mut copy).is_err());
    let mut readback_bytes = 0;
    loop {
        let progress = log.verify_gc_copy_step(&mut copy, 4096, 1).unwrap();
        assert!(progress.bytes <= 4096 && progress.blocks <= 1);
        readback_bytes += progress.bytes;
        if progress.done {
            break;
        }
    }
    assert_eq!(readback_bytes, source.len as usize + 56);
    let (replacement_proof, _) = log.finish_gc_object_copy(&mut copy).unwrap();
    let replacement = replacement_proof.reference();
    let certificate = GcCopyCertificate {
        serial: 1,
        epoch: 1,
        predecessor_serial: 0,
        kind: 7,
        origin: provenance.origin,
        expected: source,
        replacement,
    };
    log.publish_gc_copy_certificate(certificate, copy.source_proof(), &replacement_proof)
        .unwrap();
    // Simulate losing the acknowledgment/local install: context is deliberately
    // NOT updated. Reopening must learn the committed source from the log.
    assert_eq!(
        context
            .prepare_source(source, 7)
            .unwrap()
            .predecessor_serial,
        0
    );
    drop(context);
    drop(copy);
    let mut cursor = GcMixedRetirementCursor::new(chunk);
    let mut retired = false;
    while !cursor.done {
        retired |= log
            .retire_mixed_object_chunk_step(&mut cursor, 1, &mut |_| Ok(false))
            .unwrap()
            .retired;
    }
    assert!(retired);
    drop(log);
    let log = TxDurableLog::open_file_backed(&path).unwrap();
    let mut context = log
        .gc_page_reader()
        .unwrap()
        .capture_copy_context()
        .unwrap();
    assert!(context.prepare_source(source, 7).is_err());
    let provenance = context.prepare_source(replacement, 7).unwrap();
    assert_eq!(provenance.origin, certificate.origin);
    assert_eq!(provenance.predecessor_serial, 1);
    assert!(log.storage.validate_gc_object_ref(replacement).is_ok());
    let recovered = log.recover_region_snapshot().unwrap().unwrap();
    let selected = recovered
        .materialize_reachable_objects_with_roots(&[1])
        .unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(
        (selected[0].data_block, selected[0].data_offset),
        (replacement.block, replacement.offset)
    );
}

#[test]
fn gc_copy_backend_late_span_generation_fails_before_crc_or_allocation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("late-generation");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let location = publish_object(&mut log, 1, BLOCK_SIZE / 20 + 13);
    let source = log.describe_gc_object_source(location).unwrap();
    let chunks_before = copy_stream_chunks(&log);
    let last = (source.block as usize * BLOCK_SIZE + source.offset as usize + source.len as usize
        - 1)
        / BLOCK_SIZE;
    assert!(last > source.block as usize);
    let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let header = image.read(0, 48).unwrap();
    let table = u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize * BLOCK_SIZE;
    let mut late = image.view().block_meta(last as u32).unwrap();
    late.generation += 1;
    let at = table + last * 32;
    image.write(at, &late.as_bytes()).unwrap();
    image.flush(at, 32).unwrap();
    image.fence().unwrap();
    let mut validation = GcObjectValidation::from_reference(source, false).unwrap();
    let error = loop {
        match log.validate_gc_object_step(&mut validation, 4096, 1) {
            Ok(progress) => {
                assert!(!progress.done);
                assert_eq!(validation.read, 0);
            }
            Err(error) => break error,
        }
    };
    assert!(format!("{error:#}").contains("span generation mismatch"));
    assert_eq!(validation.read, 0);
    assert!(validation.finish().is_err());
    assert_eq!(copy_stream_chunks(&log), chunks_before);
    assert!(captured_certificates(&log).is_empty());
}

#[test]
fn gc_copy_backend_inner_kind_with_valid_crc_cannot_mint_source_proof() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("wrong-kind");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let location = publish_object(&mut log, 1, 1);
    let mut source = log.describe_gc_object_source(location).unwrap();
    let chunks_before = copy_stream_chunks(&log);
    let absolute = source.block as usize * BLOCK_SIZE + source.offset as usize;
    let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    // Outer header 24 bytes; inner kind is at byte20 of the object header.
    image
        .write(
            absolute + 44,
            &(crate::runtime::transaction::ObjectKind::Array as u16).to_le_bytes(),
        )
        .unwrap();
    image.flush(absolute + 44, 2).unwrap();
    image.fence().unwrap();
    source.checksum = crate::runtime::transaction::persist::gc_record_checksum(&image.read(absolute, source.len as usize).unwrap());
    let mut validation = GcObjectValidation::from_reference(source, false).unwrap();
    let error = log
        .validate_gc_object_step(&mut validation, 4096, 1)
        .unwrap_err();
    assert!(format!("{error:#}").contains("object header mismatch"));
    assert!(validation.finish().is_err());
    assert_eq!(copy_stream_chunks(&log), chunks_before);
    assert!(captured_certificates(&log).is_empty());
}

#[test]
fn gc_copy_backend_late_source_crc_failure_never_allocates_destination() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source-crc");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let location = publish_object(&mut log, 1, 6554);
    let source = log.describe_gc_object_source(location).unwrap();
    // Corrupt the last application byte. The native immutable suffix has its
    // own envelope checks, which must stay valid to reach the full-body CRC
    // failure asserted below after the final bounded read.
    let last = source.block as usize * BLOCK_SIZE
        + source.offset as usize
        + core::mem::size_of::<crate::runtime::vm::TxDataRecordHeader>()
        + location.record_len as usize
        - 1;
    let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let byte = image.read(last, 1).unwrap()[0] ^ 0x80;
    image.write(last, &[byte]).unwrap();
    image.flush(last, 1).unwrap();
    image.fence().unwrap();
    let mut validation = GcObjectValidation::from_reference(source, false).unwrap();
    if !crate::runtime::transaction::components::derived::GC_CERTIFIES_PAYLOAD {
        // In-place homes: a proof certifies the record frame, not the payload
        // later commits overwrite in place, so a changed payload byte still
        // validates (in-place offset design, risk R8).
        while !log
            .validate_gc_object_step(&mut validation, 4096, 1)
            .unwrap()
            .done
        {}
        assert_eq!(validation.finish().unwrap().reference(), source);
        return;
    }
    loop {
        match log.validate_gc_object_step(&mut validation, 4096, 1) {
            Ok(progress) => assert!(!progress.done),
            Err(error) => {
                assert!(format!("{error:#}").contains("checksum mismatch"));
                break;
            }
        }
    }
    assert_eq!(validation.read, source.len as usize);
    assert!(validation.finish().is_err());
    assert!(copy_stream_chunks(&log).is_empty());
    assert!(captured_certificates(&log).is_empty());
}

#[test]
fn gc_copy_backend_readback_crc_failure_leaves_tail_unpublished() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("readback-crc");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let location = publish_object(&mut log, 1, 6554);
    let source = log.describe_gc_object_source(location).unwrap();
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        assert_copy_refused_without_effects(&mut log, source);
        return;
    }
    let mut copy = begin_copy(&mut log, source);
    while !log.gc_copy_object_step(&mut copy, 4096).unwrap() {}
    assert!(log.finish_gc_object_copy(&mut copy).is_err());
    let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let tail = image.data_chunk_header(copy.destination.chunk).unwrap();
    let at = copy.destination.block as usize * BLOCK_SIZE
        + copy.destination.offset as usize
        + source.len as usize
        - 1;
    let byte = image.read(at, 1).unwrap()[0] ^ 0x80;
    image.write(at, &[byte]).unwrap();
    image.flush(at, 1).unwrap();
    image.fence().unwrap();
    loop {
        match log.verify_gc_copy_step(&mut copy, 4096, 1) {
            Ok(progress) => assert!(!progress.done),
            Err(error) => {
                assert!(format!("{error:#}").contains("checksum mismatch"));
                break;
            }
        }
    }
    assert!(log.finish_gc_object_copy(&mut copy).is_err());
    let after = image.data_chunk_header(copy.destination.chunk).unwrap();
    assert_eq!(
        (after.tail_block_delta, after.tail_in_block),
        (tail.tail_block_delta, tail.tail_in_block)
    );
    assert!(captured_certificates(&log).is_empty());
}

#[test]
fn gc_copy_backend_range_budgets_account_header_and_short_final_crc_read() {
    use crate::runtime::vm::block_region::io_measurement;
    let directory = tempfile::tempdir().unwrap();
    let mut log =
        TxDurableLog::create_file_backed(&directory.path().join("range-budget"), 64).unwrap();
    let location = publish_object(&mut log, 1, 6554);
    let source = log.describe_gc_object_source(location).unwrap();
    let mut validation = GcObjectValidation::from_reference(source, false).unwrap();
    let _guard = io_measurement::begin();
    let mut total = 0;
    let mut first = true;
    let short_final = loop {
        let before = io_measurement::snapshot();
        let progress = log
            .validate_gc_object_step(&mut validation, 257, 1)
            .unwrap();
        let after = io_measurement::snapshot();
        assert!(progress.bytes <= 257 && progress.blocks <= 1);
        // Include fixed region/chunk/block metadata reads in this spy bound.
        // A hidden whole-record CRC/read would exceed it by over 100 KiB.
        assert!(after.read_successful_bytes - before.read_successful_bytes <= 257 + 1024);
        assert!(after.read_successful_calls - before.read_successful_calls <= 32);
        assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
        if first {
            assert_eq!(progress.bytes, 56);
            first = false;
        }
        total += progress.bytes;
        if progress.done {
            break progress.bytes < 257;
        }
    };
    assert!(short_final);
    assert_eq!(total, source.len as usize + 56);
    assert_eq!(validation.finish().unwrap().reference(), source);
}

#[test]
fn gc_copy_backend_invalid_budgets_and_unrepresentable_extents_do_not_allocate() {
    use crate::runtime::vm::block_region::io_measurement;
    let directory = tempfile::tempdir().unwrap();
    let mut log =
        TxDurableLog::create_file_backed(&directory.path().join("invalid-budget"), 64).unwrap();
    let location = publish_object(&mut log, 1, 1);
    let source = log.describe_gc_object_source(location).unwrap();
    let _guard = io_measurement::begin();
    let mut validation = GcObjectValidation::from_reference(source, false).unwrap();
    for (bytes, blocks) in [(0, 1), (55, 1), (4096, 0)] {
        let before = io_measurement::snapshot();
        assert!(
            log.validate_gc_object_step(&mut validation, bytes, blocks)
                .is_err()
        );
        let after = io_measurement::snapshot();
        assert_eq!(after.read_attempted_calls, before.read_attempted_calls);
        assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
    }
    for bad in [
        GcObjectRecordRef { len: 55, ..source },
        GcObjectRecordRef {
            len: u32::MAX,
            ..source
        },
        GcObjectRecordRef {
            offset: BLOCK_SIZE as u32,
            ..source
        },
        GcObjectRecordRef {
            block: u32::MAX,
            ..source
        },
    ] {
        match GcObjectValidation::from_reference(bad, false) {
            Err(_) => {}
            Ok(mut validation) => {
                assert!(
                    log.validate_gc_object_step(&mut validation, 4096, 1)
                        .is_err()
                );
                assert!(validation.finish().is_err());
            }
        }
    }
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        drop(_guard);
        assert_copy_refused_without_effects(&mut log, source);
        return;
    }
    let mut copy = begin_copy(&mut log, source);
    for bytes in [0, 4097] {
        let before = io_measurement::snapshot();
        assert!(log.gc_copy_object_step(&mut copy, bytes).is_err());
        assert_eq!(copy.written, 0);
        let after = io_measurement::snapshot();
        assert_eq!(after.read_attempted_calls, before.read_attempted_calls);
        assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
    }
    for (bytes, blocks) in [(0, 1), (55, 1), (4096, 0)] {
        assert!(log.verify_gc_copy_step(&mut copy, bytes, blocks).is_err());
        assert!(copy.readback.is_none());
    }
    assert!(captured_certificates(&log).is_empty());
}

#[test]
fn gc_copy_backend_crossblock_fixed_prefix_requires_both_generations_before_proof() {
    let directory = tempfile::tempdir().unwrap();
    let mut image =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("cross-prefix"), 64)
            .unwrap();
    let reservation = image
        .gc_reserve_copy_extent(BLOCK_SIZE as u32 + 128)
        .unwrap();
    let chunk = reservation.extent().chunk;
    let generation = reservation.extent().generation;
    let payload =
        encode_object_record_for_test(1, 1, 101, &ObjectPayload::Struct(vec![ObjectValue::I32(7)]))
            .unwrap();
    let publication =
        PendingPublication::persistent_object(PackedGranuleDomain::TStruct, 1, 1, 101, payload)
            .unwrap();
    let offset = BLOCK_SIZE - 24;
    let pointer = DurableDataRecordPointer {
        chunk_start_block: chunk,
        data_block: chunk,
        data_offset: offset as u32,
        data_block_generation: generation,
        durable_region_index: 0,
    };
    let persisted =
        crate::runtime::transaction::persist::test_support::encode_persisted_publications_for_test(
            &[publication],
            &[pointer],
            |_| bail!("scalar fixture has no external reference"),
        )
        .unwrap();
    let bytes = crate::runtime::transaction::persist::encode_data_record(&persisted[0]).unwrap();
    #[cfg(feature = "transaction-address-offset")]
    let allocation = direct_chain_format::encode_version_record(
        bytes,
        direct_chain_format::VersionMetadata {
            predecessor: 0,
            timestamp: 1,
            publication: crate::runtime::transaction::direct_chain::DirectPublicationKey {
                stream: 7,
                transaction: 1,
            },
        },
    )
    .unwrap();
    #[cfg(not(feature = "transaction-address-offset"))]
    let allocation = bytes;
    #[cfg(feature = "transaction-address-offset")]
    let bytes = &allocation[..allocation.len()
        - (direct_chain_format::AUX_ALLOCATION_BYTES - direct_chain_format::AUX_IMMUTABLE_BYTES)];
    #[cfg(not(feature = "transaction-address-offset"))]
    let bytes = allocation.as_slice();
    let offset = BLOCK_SIZE - 24; // Outer header ends at the block boundary.
    let absolute = chunk as usize * BLOCK_SIZE + offset;
    image.write(absolute, &allocation).unwrap();
    image.flush(absolute, allocation.len()).unwrap();
    image.fence().unwrap();
    let incarnation = image.storage_incarnation().unwrap();
    let reference = GcObjectRecordRef {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
        chunk,
        block: chunk,
        generation,
        offset: offset as u32,
        len: bytes.len() as u32,
        object: 1,
        version: 1,
        layout: 101,
        checksum: crate::runtime::transaction::persist::gc_record_checksum(&bytes),
    };
    let mapped =
        crate::runtime::vm::block_region::MappedGcReadBackend::from_view(&image.view()).unwrap();
    let view = BlockRegionBackendView::new(&mapped);
    let mut validation = GcObjectValidation::from_reference(reference, true).unwrap();
    let first = validation.step(&view, 56, 1).unwrap();
    assert_eq!((first.bytes, first.blocks, first.done), (56, 1, false));
    assert_eq!(validation.next_block, u64::from(chunk) + 1);
    assert_eq!(validation.read, 0);
    let second = validation.step(&view, 56, 1).unwrap();
    assert_eq!((second.bytes, second.blocks, second.done), (0, 1, false));
    assert_eq!(validation.read, 0); // Neither CRC nor proof before both spans pass.
    let third = validation.step(&view, 56, 1).unwrap();
    assert_eq!(third.bytes, 24); // Range stops at the same physical boundary.
    assert!(!third.done);
    let mut progress = validation.step(&view, 56, 1).unwrap();
    #[cfg(not(feature = "transaction-address-offset"))]
    assert!(progress.done);
    #[cfg(feature = "transaction-address-offset")]
    assert!(
        !progress.done,
        "the immutable chain auxiliary frame remains to be validated"
    );
    let mut increments = 0;
    while !progress.done {
        progress = validation.step(&view, 56, 1).unwrap();
        assert!(progress.bytes <= 56 && progress.blocks <= 1);
        increments += 1;
        assert!(
            increments <= 4,
            "small immutable fixture must complete in bounded increments"
        );
    }
    assert_eq!(validation.finish().unwrap().kind(), 6);
    // Corrupt only the second span's generation. The prefix bytes and CRC are
    // unchanged, but the next validation must never yield a verified token.
    let header = image.read(0, 48).unwrap();
    let table = u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize * BLOCK_SIZE;
    let mut meta = view.block_meta(chunk + 1).unwrap();
    meta.generation += 1;
    let at = table + (chunk as usize + 1) * 32;
    image.write(at, &meta.as_bytes()).unwrap();
    image.flush(at, 32).unwrap();
    image.fence().unwrap();
    let mut validation = GcObjectValidation::from_reference(reference, true).unwrap();
    assert!(!validation.step(&view, 56, 1).unwrap().done);
    assert!(validation.step(&view, 56, 1).is_err());
    assert!(validation.finish().is_err());
}

#[test]
fn gc_copy_backend_partial_large_copy_crash_preserves_original_and_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("interrupted-large");
    let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
    let location = publish_array(&mut log, 6554);
    let source = log.describe_gc_object_source(location).unwrap();
    assert!(source.len > 65536);
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        assert_copy_refused_without_effects(&mut log, source);
        return;
    }
    let mut copy = begin_copy(&mut log, source);
    for _ in 0..17 {
        assert!(!log.gc_copy_object_step(&mut copy, 4096).unwrap());
    }
    assert!(log.finish_gc_object_copy(&mut copy).is_err());
    let abandoned = copy.destination;
    drop(copy);
    drop(log);
    let mut log = TxDurableLog::open_file_backed(&path).unwrap();
    assert!(log.storage.validate_gc_object_ref(abandoned).is_err());
    let recovered = log.recover_region_snapshot().unwrap().unwrap();
    let selected = recovered
        .materialize_reachable_objects_with_roots(&[1])
        .unwrap();
    assert_eq!(
        (selected[0].data_block, selected[0].data_offset),
        (source.block, source.offset)
    );
    let mut copy = begin_copy(&mut log, source);
    while !log.gc_copy_object_step(&mut copy, 4096).unwrap() {}
    let (destination, _) = finish_copy(&mut log, &mut copy);
    assert_eq!(destination.checksum, source.checksum);
    assert!(log.storage.validate_gc_object_ref(destination).is_ok());
    assert!(captured_certificates(&log).is_empty());
}

#[test]
fn gc_copy_backend_large_retirement_checks_late_physical_span_before_any_write() {
    use crate::runtime::vm::block_region::{PersistentGcRegion, io_measurement};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("large-retirement-spans");
    let mut image = FileBackedMemoryBlockRegion::create_for_test(&path, 64).unwrap();
    let chunk = image
        .alloc_data_chunk(0x4000_0007, 0, 16 * BLOCK_SIZE + 1)
        .unwrap();
    let original = image.view().block_meta(chunk).unwrap();
    assert!(original.chunk_blocks > 16);
    let tail = image.alloc_data_chunk(0x4000_0007, 1, 64).unwrap();
    image.flush_data_chunk(chunk).unwrap();
    image.flush_data_chunk(tail).unwrap();
    image.fence().unwrap();
    drop(image);
    // Reopening reconstructs the stream tail, so source is sealed for this
    // protocol while the new writable tail still must refuse retirement.
    let mut image = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
    let header = image.read(0, 48).unwrap();
    let table = u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize * BLOCK_SIZE;
    let bytes = image.num_blocks() * 32;
    let late = chunk + original.chunk_blocks - 1;
    let original_span = image.view().block_meta(late).unwrap();
    let late_at = table + late as usize * 32;
    for variant in 0..3 {
        let mut changed = original_span;
        match variant {
            0 => changed.generation += 1,
            1 => changed.chunk_start += 1,
            _ => changed.chunk_blocks -= 1,
        }
        // Raw write intentionally leaves allocator cache unchanged. The GC
        // retirement preflight must read and reject the actual image state.
        image.write(late_at, &changed.as_bytes()).unwrap();
        image.flush(late_at, 32).unwrap();
        image.fence().unwrap();
        let before_image = image.read(table, bytes).unwrap();
        {
            let _guard = io_measurement::begin();
            let before = io_measurement::snapshot();
            let error = PersistentGcRegion::gc_retire_generation(
                &mut image,
                chunk,
                original.generation,
                false,
            )
            .unwrap_err();
            assert!(format!("{error:#}").contains("retirement span"));
            let after = io_measurement::snapshot();
            assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
            assert_eq!(after.flush_attempted_calls, before.flush_attempted_calls);
        }
        assert_eq!(image.read(table, bytes).unwrap(), before_image);
        assert_eq!(image.block_meta_for_test(chunk as usize).unwrap(), original);
        image.write(late_at, &original_span.as_bytes()).unwrap();
        image.flush(late_at, 32).unwrap();
        image.fence().unwrap();
    }
    {
        let _guard = io_measurement::begin();
        let before = io_measurement::snapshot();
        assert!(
            !PersistentGcRegion::gc_retire_generation(
                &mut image,
                chunk,
                original.generation + 1,
                false
            )
            .unwrap()
        );
        let tail_generation = image.view().block_meta(tail).unwrap().generation;
        assert!(
            !PersistentGcRegion::gc_retire_generation(&mut image, tail, tail_generation, false)
                .unwrap()
        );
        let after = io_measurement::snapshot();
        assert_eq!(after.write_attempted_calls, before.write_attempted_calls);
    }
    // Restore a coherent span and prove the >16-block retirement itself works.
    assert!(
        PersistentGcRegion::gc_retire_generation(&mut image, chunk, original.generation, false)
            .unwrap()
    );
    for block in chunk..chunk + original.chunk_blocks {
        let retired = image.view().block_meta(block).unwrap();
        assert!(!retired.is_active_or_sealed().unwrap());
        assert_eq!(retired.kind, original.kind);
        assert_eq!(retired.generation, original.generation);
        assert_eq!(retired.chunk_start, chunk);
        assert_eq!(retired.chunk_blocks, original.chunk_blocks);
    }
}

#[test]
fn gc_copy_abandoned_increment_requires_rebuild_before_restart() {
    let directory = tempfile::tempdir().unwrap();
    let mut log =
        TxDurableLog::create_file_backed(&directory.path().join("abandoned"), 64).unwrap();
    layout(&mut log);
    let location = publish_object(&mut log, 1, 1);
    let source = log.describe_gc_object_source(location).unwrap();
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        assert_copy_refused_without_effects(&mut log, source);
        return;
    }
    let mut copy = begin_copy(&mut log, source);
    assert!(!log.gc_copy_object_step(&mut copy, 1).unwrap());
    drop(copy);
    let proof = validated(&log, source).unwrap();
    assert!(log.begin_gc_object_copy(proof).is_err());
    log.refresh_after_gc_failure().unwrap();
    let mut replacement = begin_copy(&mut log, source);
    while !log.gc_copy_object_step(&mut replacement, 4096).unwrap() {}
    let (finished, _) = finish_copy(&mut log, &mut replacement);
    assert_eq!(finished.object, source.object);
    assert_eq!(finished.version, source.version);
    assert_eq!(finished.checksum, source.checksum);
    // Completing raw bytes is not publication: no relocation certificate exists.
    assert!(captured_certificates(&log).is_empty());
}

#[cfg(not(feature = "transaction-address-offset"))]
mod object_table_addressing {
    use super::*;

    #[test]
    fn gc_small_copy_batch_requires_every_readback_before_finishing_tail() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("small-copy");
        let mut log = TxDurableLog::create_file_backed(&path, 64)?;
        layout(&mut log);
        let mut sources = Vec::new();
        let mut buffer = Vec::new();
        for id in [1, 2] {
            let location = publish_object(&mut log, id, 1);
            let reference = log.describe_gc_object_source(location)?;
            log.buffer_small_gc_copy(&validated(&log, reference)?, &mut buffer)?;
            sources.push(reference);
        }
        let mut damaged = buffer.clone();
        *damaged.last_mut().unwrap() ^= 1;
        let mut batch = GcSmallCopyBatch::new(sources.clone(), damaged)?;
        log.gc_small_copy_step(&mut batch, 4096)?;
        log.gc_small_copy_step(&mut batch, 4096)?;
        let error = loop {
            match log.gc_small_copy_step(&mut batch, 56) {
                Ok(progress) => assert!(progress.completed.is_none()),
                Err(error) => break error,
            }
        };
        assert!(format!("{error:#}").contains("checksum mismatch"));
        drop(batch);
        let mut retry = GcSmallCopyBatch::new(sources.clone(), buffer.clone())?;
        assert!(log.gc_small_copy_step(&mut retry, 56).is_err());
        log.refresh_after_gc_failure()?;
        assert!(log.gc_small_copy_step(&mut retry, 56).is_err());
        let mut retry = GcSmallCopyBatch::new(sources.clone(), buffer)?;
        let finished = (0..32)
            .find_map(|_| {
                let progress = log.gc_small_copy_step(&mut retry, 56).unwrap();
                assert!(progress.bytes <= 56);
                progress.completed
            })
            .context("batched copy made no progress")?;
        assert_eq!(finished.len(), 2);
        let first = finished[0].0.reference();
        let second = finished[1].0.reference();
        assert_eq!(first.chunk, second.chunk);
        assert_eq!(first.generation, second.generation);
        assert_eq!(
            finished[0].1.location.data_record_offset + u64::from(first.len),
            finished[1].1.location.data_record_offset
        );
        for ((proof, _), original) in finished.iter().zip(&sources) {
            let reference = proof.reference();
            assert_eq!(reference.object, original.object);
            assert_eq!(reference.checksum, original.checksum);
            log.storage.validate_gc_object_ref(reference)?;
        }
        drop(log);
        let log = TxDurableLog::open_file_backed(&path)?;
        let recovered = log
            .recover_region_snapshot()?
            .context("missing recovered region")?;
        let winners = recovered.materialize_reachable_objects_with_roots(&[1, 2])?;
        assert_eq!(winners.len(), sources.len());
        for (winner, source) in winners.iter().zip(sources) {
            assert_eq!(winner.object_id, source.object);
            assert_eq!(
                (winner.data_block, winner.data_offset),
                (source.block, source.offset)
            );
        }
        assert!(captured_certificates(&log).is_empty());
        Ok(())
    }

    #[test]
    fn gc_small_copy_batch_failed_finish_cannot_reserve_again() -> Result<()> {
        use crate::runtime::vm::block_region::{
            MappingIoFaultKind, MappingIoFaultTiming, inject_mapping_io_fault, io_measurement,
        };
        for timing in [MappingIoFaultTiming::Before, MappingIoFaultTiming::After] {
            let directory = tempfile::tempdir()?;
            let path = directory.path().join("small-copy-finish");
            let mut log = TxDurableLog::create_file_backed(&path, 64)?;
            layout(&mut log);
            let location = publish_object(&mut log, 1, 1);
            let source = log.describe_gc_object_source(location)?;
            let mut buffer = Vec::new();
            log.buffer_small_gc_copy(&validated(&log, source)?, &mut buffer)?;
            let mut batch = GcSmallCopyBatch::new(vec![source], buffer)?;
            log.gc_small_copy_step(&mut batch, 4096)?;
            log.gc_small_copy_step(&mut batch, 4096)?;
            let reader = log.gc_page_reader()?;
            let key = reader.with_region_view(0, |view| {
                let mapped = view
                    .mapped_region_source()
                    .context("missing test mapping")?;
                Ok(mapped.storage_coordination_key_for_range(0, 0)?.unwrap().0)
            })?;
            let fault = inject_mapping_io_fault(key, MappingIoFaultKind::Flush, 1, timing);
            let error = loop {
                match log.gc_small_copy_step(&mut batch, 4096) {
                    Ok(progress) => assert!(progress.completed.is_none()),
                    Err(error) => break error,
                }
            };
            assert!(format!("{error:#}").contains("injected actual mapping Flush"));
            drop(fault);
            {
                let _run = io_measurement::begin();
                assert!(log.gc_small_copy_step(&mut batch, 4096).is_err());
                let io = io_measurement::snapshot();
                assert_eq!(io.write_attempted_calls, 0);
                assert_eq!(io.flush_attempted_calls, 0);
            }
            drop(batch);
            log.refresh_after_gc_failure()?;
            let recovered = log.recover_region_snapshot()?.unwrap();
            let winners = recovered.materialize_reachable_objects_with_roots(&[1])?;
            assert_eq!(winners.len(), 1);
            assert_eq!(
                (winners[0].data_block, winners[0].data_offset),
                (source.block, source.offset)
            );
            assert!(captured_certificates(&log).is_empty());
        }
        Ok(())
    }
}
