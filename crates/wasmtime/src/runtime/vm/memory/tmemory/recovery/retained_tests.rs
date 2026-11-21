//! Real mapped images exercise final-LP cuts and metadata-only inventories.
use super::retained::{RetainedObjectCut, current_inventory, inventory_at};
use super::*;
use crate::runtime::transaction::persist::{GcObjectRecordRef, GcPageReader};
use crate::runtime::transaction::{ObjectPayload, ObjectValue, encode_object_record_for_test};
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};

fn scalar_record(id: u64, version: u32, layout: u32, value: i32) -> Vec<u8> {
    let bytes = encode_object_record_for_test(
        id,
        version,
        layout,
        &ObjectPayload::Struct(vec![ObjectValue::I32(value)]),
    )
    .unwrap();
    #[cfg(feature = "transaction-address-offset")]
    {
        let mut bytes = bytes;
        let mut header = TxObjectHeader::read_from_prefix(&bytes).unwrap();
        header.flags |= crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG;
        bytes[..size_of::<TxObjectHeader>()].copy_from_slice(&header.as_bytes());
        bytes
    }
    #[cfg(not(feature = "transaction-address-offset"))]
    bytes
}

fn object(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    txid: u32,
    id: u64,
    version: u32,
    value: i32,
    committed: bool,
) -> GcObjectRecordRef {
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let inner = scalar_record(id, version, layout, value);
    let logical =
        crate::runtime::vm::pack_object_granule_id(PackedGranuleDomain::TStruct, id).unwrap();
    let bytes = TMemory::encode_publication_data_record(
        logical,
        version,
        PackedGranuleDomain::TStruct as u16,
        layout,
        &inner,
    )
    .unwrap();
    let allocation =
        super::test_support::object_allocation_record(bytes, stream, txid, 0, u64::from(txid) + 1);
    let bytes = super::test_support::immutable_object_record(&allocation).to_vec();
    // Native data chunks use the ObjectPublication namespace; the LP stays
    // in the untagged transaction stream. Physical capture validates this tag.
    let data = region.stream_cursor(stream | 0x4000_0000);
    let at = region.append_data_record(data, &allocation).unwrap();
    let generation = region.view().block_meta(at.data_block).unwrap().generation;
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (txid << 1) | u32::from(committed),
        at.data_block,
        at.data_offset,
    );
    entry.set_data_block_generation(generation).unwrap();
    entry.seal_crc32();
    let log = region.stream_cursor(stream);
    region.append_log_entry(log, entry).unwrap();
    let inc = region.storage_incarnation().unwrap();
    GcObjectRecordRef {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
        chunk: at.chunk_start_block,
        block: at.data_block,
        generation,
        offset: at.data_offset,
        len: bytes.len() as u32,
        object: id,
        version,
        layout,
        checksum: crate::runtime::transaction::persist::gc_record_checksum(&bytes),
    }
}
fn scan(region: &FileBackedMemoryBlockRegion, index: u32) -> RecoveredRegion {
    recover_region_with_region_index(
        &region.view(),
        region.load_type_layout_metadata().unwrap(),
        RecoveryOptions::default(),
        index,
    )
    .unwrap()
}
fn input(region: &FileBackedMemoryBlockRegion, index: u32) -> RecoveredRegionInput {
    RecoveredRegionInput {
        recovered: scan(region, index),
        mapped_source: region.view().mapped_region_source().unwrap(),
        mapped_len: region.view().bytes_len(),
    }
}
fn reader(region: &FileBackedMemoryBlockRegion) -> GcPageReader {
    GcPageReader::from_region_view(&region.view()).unwrap()
}
fn value(inventory: &retained::RetainedObjectInventory, id: u64) -> i32 {
    let winner = inventory.materialize(id).unwrap();
    let source = inventory.mapped_source().unwrap();
    let mut table = crate::runtime::transaction::ObjectTable::default();
    table
        .rebuild_from_mapped_recovered_object_winners(
            &TypeLayoutRegistry::default(),
            &[winner],
            source,
        )
        .unwrap();
    let ObjectPayload::Struct(fields) = table
        .payload(crate::runtime::transaction::ObjectId { object_index: id })
        .unwrap()
    else {
        panic!("not a struct")
    };
    let ObjectValue::I32(result) = fields[0] else {
        panic!("not an i32")
    };
    result
}

#[test]
fn retained_cut_selects_old_committed_version_and_ignores_aborted_reservations() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("versions"), 64)
            .unwrap();
    object(&mut region, 7, 1, 41, 1, 10, true);
    let recovered = scan(&region, 0);
    assert!(
        recovered
            .materialize_reachable_objects()
            .unwrap()
            .is_empty()
    );
    let cut = RetainedObjectCut::capture(&recovered, &reader(&region)).unwrap();
    assert_eq!(
        RetainedObjectCut::capture_current_snapshot(&recovered, &reader(&region)).unwrap(),
        cut
    );
    let encoded = cut.encode().unwrap();
    let cut = RetainedObjectCut::decode(&encoded).unwrap();
    object(&mut region, 7, 2, 41, 100, 99, false);
    object(&mut region, 7, 3, 41, 2, 20, true);
    let recovered = scan(&region, 0);
    cut.validate(&recovered, &reader(&region)).unwrap();
    let old = inventory_at(&recovered, &cut).unwrap();
    let current = current_inventory(&recovered).unwrap();
    assert_eq!(old.versions(), &BTreeMap::from([(41, 1)]));
    assert_eq!(current.versions(), &BTreeMap::from([(41, 2)]));
    assert_eq!(value(&old, 41), 10);
    assert_eq!(value(&current, 41), 20);
    let mut corrupt = encoded;
    corrupt[8] ^= 1;
    assert!(RetainedObjectCut::decode(&corrupt).is_err());
}

#[test]
fn retained_cut_classifies_whole_transaction_by_final_lp_not_first_entry() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("atomic"), 64).unwrap();
    object(&mut region, 7, 1, 1, 1, 1, true);
    object(&mut region, 7, 2, 2, 1, 2, false);
    let cut = RetainedObjectCut::capture(&scan(&region, 0), &reader(&region)).unwrap();
    object(&mut region, 7, 2, 3, 1, 3, true);
    let recovered = scan(&region, 0);
    let old = inventory_at(&recovered, &cut).unwrap();
    assert_eq!(old.versions(), &BTreeMap::from([(1, 1)]));
    assert_eq!(
        current_inventory(&recovered).unwrap().versions(),
        &BTreeMap::from([(1, 1), (2, 1), (3, 1)])
    );
}

#[test]
fn retained_cut_composite_scopes_and_fresh_streams_are_independent() {
    let directory = tempfile::tempdir().unwrap();
    let mut first =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("a"), 64).unwrap();
    let mut second =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("b"), 64).unwrap();
    object(&mut first, 7, 1, 1, 1, 11, true);
    object(&mut second, 7, 1, 2, 1, 22, true);
    let recovered =
        RecoveredRegion::merge_region_set(vec![input(&first, 0), input(&second, 1)]).unwrap();
    let mapped = GcPageReader::from_region_views_for_test(&[first.view(), second.view()]).unwrap();
    let cut = RetainedObjectCut::capture(&recovered, &mapped).unwrap();
    assert_eq!(
        RetainedObjectCut::capture_current_snapshot(&recovered, &mapped).unwrap(),
        cut
    );
    object(&mut second, 7, 2, 2, 2, 33, true);
    object(&mut first, 8, 1, 3, 1, 44, true);
    let recovered =
        RecoveredRegion::merge_region_set(vec![input(&first, 0), input(&second, 1)]).unwrap();
    let old = inventory_at(&recovered, &cut).unwrap();
    assert_eq!(old.versions(), &BTreeMap::from([(1, 1), (2, 1)]));
    assert_eq!(value(&old, 2), 22);
    assert!(old.materialize(2).unwrap().data_block >= first.view().num_blocks() as u32);
    let current = current_inventory(&recovered).unwrap();
    assert_eq!(
        current.versions(),
        &BTreeMap::from([(1, 1), (2, 2), (3, 1)])
    );
    assert_eq!(value(&current, 2), 33);
    let swapped =
        RecoveredRegion::merge_region_set(vec![input(&second, 0), input(&first, 1)]).unwrap();
    let swapped_reader =
        GcPageReader::from_region_views_for_test(&[second.view(), first.view()]).unwrap();
    assert!(cut.validate(&swapped, &swapped_reader).is_err());
}

#[test]
fn retained_inventory_keeps_missing_and_corrupt_selected_records_without_body_fallback() {
    let directory = tempfile::tempdir().unwrap();
    for retire in [false, true] {
        let mut region = FileBackedMemoryBlockRegion::create_for_test(
            &directory.path().join(format!("damage-{retire}")),
            64,
        )
        .unwrap();
        let initial = object(&mut region, 7, 1, 41, 1, 10, true);
        let cut = RetainedObjectCut::capture(&scan(&region, 0), &reader(&region)).unwrap();
        let latest = object(&mut region, 8, 1, 41, 2, 20, true);
        if retire {
            region
                .retire_chunk_for_gc(latest.chunk, BlockKind::ObjectData)
                .unwrap();
        } else {
            region
                .write(
                    latest.block as usize * BLOCK_SIZE + latest.offset as usize,
                    &[255; 24],
                )
                .unwrap();
        }
        let recovered = scan(&region, 0);
        let inventory = current_inventory(&recovered).unwrap();
        assert!(inventory.contains(41));
        assert_eq!(inventory.versions()[&41], 2);
        assert!(inventory.materialize(41).is_err());
        let old = inventory_at(&recovered, &cut).unwrap();
        assert_eq!(old.versions()[&41], initial.version);
        assert_eq!(value(&old, 41), 10);
    }
}

#[test]
fn retained_inventory_checks_conflicting_old_versions_before_latest_selection() {
    let directory = tempfile::tempdir().unwrap();
    let mut first =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("a"), 64).unwrap();
    let mut second =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("b"), 64).unwrap();
    object(&mut first, 7, 1, 41, 1, 11, true);
    object(&mut first, 7, 2, 41, 2, 22, true);
    object(&mut second, 8, 1, 41, 1, 11, true);
    let mut recovered = scan(&first, 0);
    recovered
        .object_metadata
        .append_region_set(
            scan(&second, 1).object_metadata,
            1,
            first.view().bytes_len(),
        )
        .unwrap();
    assert!(current_inventory(&recovered).is_err());
}

fn append_control_record(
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
    let data = region.stream_cursor(stream | 0x4000_0000);
    let at = region.append_data_record(data, &bytes).unwrap();
    let mut entry = TxLogEntry::new(epoch, txid, (txid << 1) | 1, at.data_block, at.data_offset);
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    region.flush_data_chunk(at.chunk_start_block).unwrap();
    region.fence().unwrap();
    let log = region.stream_cursor(stream);
    let block = region.append_log_entry(log, entry).unwrap();
    region.flush_log_block(block).unwrap();
    region.fence().unwrap();
}

#[test]
fn retained_carried_baseline_without_original_lp_and_no_suffix_then_fresh_stream() {
    use super::control::{GC_CARRIER_STREAM, GC_CONTROL_STREAM};
    use crate::runtime::transaction::GC_COPY_STREAM;
    use crate::runtime::transaction::persist::{
        GcCopyCertificate, GcPublicationOrigin, gc_control::*,
    };
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("carried"), 128)
            .unwrap();
    let inc = region.storage_incarnation().unwrap();
    let scope = ControlScope {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
    };
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let inner = scalar_record(41, 3, layout, 17);
    let logical =
        crate::runtime::vm::pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
    let bytes = TMemory::encode_publication_data_record(
        logical,
        3,
        PackedGranuleDomain::TStruct as u16,
        layout,
        &inner,
    )
    .unwrap();
    let source_stream = if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        7
    } else {
        GC_COPY_STREAM
    };
    let allocation = super::test_support::object_allocation_record(bytes, 7, 1, 0, 3);
    let bytes = super::test_support::immutable_object_record(&allocation).to_vec();
    let data = region.stream_cursor(0x4000_0000 | source_stream);
    let at = region.append_data_record(data, &allocation).unwrap();
    let replacement = GcObjectRecordRef {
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
    // C authenticates the retired original LP. Table mode carries a copied
    // destination; direct mode carries the original in-place survivor.
    #[cfg(feature = "transaction-address-offset")]
    let initial = replacement;
    #[cfg(not(feature = "transaction-address-offset"))]
    let initial = GcObjectRecordRef {
        chunk: 90,
        block: 90,
        offset: 32,
        generation: 0,
        ..replacement
    };
    let certificate = GcCopyCertificate {
        serial: 1,
        epoch: 1,
        predecessor_serial: 0,
        kind: PackedGranuleDomain::TStruct as u32,
        origin: GcPublicationOrigin {
            stream: 7,
            txid: 1,
            final_log_block: 80,
            final_log_generation: 0,
            final_log_sequence: 0,
            final_log_entry: 0,
            publication_ordinal: 0,
            initial,
        },
        expected: initial,
        replacement,
    };
    let genesis = |stream| CapturedStream {
        scope,
        stream,
        state: CapturedStreamState::GenesisRetained {
            first_log: None,
            next_log_sequence: 0,
            next_object_data_sequence: 0,
            next_undo_data_sequence: 0,
        },
    };
    let mut values = vec![
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams: vec![
                CapturedStream {
                    scope,
                    stream: 7,
                    state: CapturedStreamState::Closed(ControlCut {
                        scope,
                        stream: 7,
                        closed: ControlLogPosition {
                            block: 80,
                            generation: 0,
                            sequence: 0,
                            entry: 1,
                        },
                        final_txid: 1,
                        application_commits: 1,
                        next_object_data_sequence: 1,
                        next_undo_data_sequence: 0,
                        resume: ControlResume::FullyRetiredEmpty {
                            next_log_sequence: 1,
                        },
                    }),
                },
                genesis(GC_COPY_STREAM),
                genesis(GC_CARRIER_STREAM),
                genesis(GC_CONTROL_STREAM),
            ],
            dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        }),
        ControlPayload::Floors(ControlFloors {
            scope,
            next_object_id: 100,
            next_stream_id: 8,
            next_copy_serial: 2,
            next_control_serial: 2,
            next_attempt_nonce: 2,
            next_gc_epoch: 2,
            application_commits: 1,
            forgotten_application_commits: 0,
        }),
        #[cfg(feature = "transaction-address-offset")]
        ControlPayload::ChainMember(super::test_support::chain_member(
            replacement,
            &bytes,
            true, // The selected checkpoint carries the retired committed LP.
            true,
        )),
        ControlPayload::Copy(certificate.encode().unwrap()),
    ];
    if let ControlPayload::CaptureContract(contract) = &mut values[0] {
        contract
            .streams
            .sort_by_key(|stream| (stream.scope, stream.stream));
    }
    let id = ControlBatchId {
        scope,
        serial: 1,
        nonce: 1,
    };
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    for (i, payload) in values.into_iter().enumerate() {
        let carrier = ControlCarrier {
            id,
            ordinal: i as u64 + 1,
            payload,
        };
        append_control_record(
            &mut region,
            GC_CARRIER_STREAM,
            i as u32 + 1,
            id.nonce,
            carrier.ordinal,
            carrier.encode().unwrap(),
        );
        batch.push(carrier).unwrap();
    }
    let (envelope, _) = batch.finish().unwrap();
    append_control_record(
        &mut region,
        GC_CONTROL_STREAM,
        1,
        id.serial,
        id.serial,
        envelope.encode().unwrap(),
    );
    let recover = |region: &FileBackedMemoryBlockRegion| {
        super::control_activation::recover_selected(
            &reader(region),
            0,
            &[super::control_activation::ControlRegionRecoveryInput {
                type_layouts: region.load_type_layout_metadata().unwrap(),
                options: RecoveryOptions::default(),
            }],
        )
        .unwrap()
        .unwrap()
        .into_parts()
        .0
    };
    let recovered = recover(&region);
    let cut = RetainedObjectCut::capture(&recovered, &reader(&region)).unwrap();
    assert_eq!(
        RetainedObjectCut::capture_current_snapshot(&recovered, &reader(&region)).unwrap(),
        cut
    );
    assert_eq!(
        inventory_at(&recovered, &cut).unwrap().versions(),
        &BTreeMap::from([(41, 3)])
    );
    assert_eq!(value(&inventory_at(&recovered, &cut).unwrap(), 41), 17);
    let selected = recovered.selected_control.clone().unwrap();
    let policy = region.prepare_append_policy(selected, 0).unwrap();
    region.install_append_policy(policy).unwrap();
    region.refresh_from_image().unwrap();
    object(&mut region, 8, 1, 41, 4, 29, true);
    let recovered = recover(&region);
    assert_eq!(
        RetainedObjectCut::capture_current_snapshot(&recovered, &reader(&region)).unwrap(),
        RetainedObjectCut::capture(&recovered, &reader(&region)).unwrap()
    );
    let old = inventory_at(&recovered, &cut).unwrap();
    let current = current_inventory(&recovered).unwrap();
    assert_eq!(old.versions()[&41], 3);
    assert_eq!(current.versions()[&41], 4);
    assert_eq!(value(&old, 41), 17);
    assert_eq!(value(&current, 41), 29);
    let mut encoded = cut.encode().unwrap();
    encoded[60] ^= 1; // baseline digest; restore framing CRC only
    let end = encoded.len() - 4;
    let crc = crc32fast::hash(&encoded[..end]);
    encoded[end..].copy_from_slice(&crc.to_le_bytes());
    let wrong = RetainedObjectCut::decode(&encoded).unwrap();
    assert!(wrong.validate(&recovered, &reader(&region)).is_err());
}

#[test]
fn retained_f_capture_keeps_last_commit_before_pending_tail() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("f-suffix"), 64)
            .unwrap();
    object(&mut region, 7, 1, 1, 1, 10, true);
    object(&mut region, 7, 2, 1, 2, 20, true);
    object(&mut region, 7, 3, 1, 3, 30, false);
    let data_only = region.alloc_data_chunk(0x4000_0008, 0, 64).unwrap();
    region.flush_data_chunk(data_only).unwrap();
    region.fence().unwrap();
    let recovered = scan(&region, 0);
    let mapped = reader(&region);
    let expected = RetainedObjectCut::capture(&recovered, &mapped).unwrap();
    assert_eq!(
        RetainedObjectCut::capture_current_snapshot(&recovered, &mapped).unwrap(),
        expected
    );
    assert_eq!(
        inventory_at(&recovered, &expected).unwrap().versions(),
        &BTreeMap::from([(1, 2)])
    );
}

#[test]
fn retained_source_description_and_span_checks_do_not_materialize_payload() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("source"), 64).unwrap();
    let record = object(&mut region, 7, 1, 41, 1, 17, true);
    let recovered = scan(&region, 0);
    let inventory = current_inventory(&recovered).unwrap();
    let mut source = inventory.source(41).unwrap();
    assert!(source.validate_block(record.block).is_err());
    let described = source.describe().unwrap();
    assert_eq!(described.winner.object_id, 41);
    assert_eq!(described.winner.version, 1);
    assert!(described.certificate.is_none());
    for block in described.first_block..=described.last_block {
        source.validate_block(block).unwrap();
    }
    assert!(source.validate_block(described.last_block + 1).is_err());
    region
        .retire_chunk_for_gc(record.chunk, BlockKind::ObjectData)
        .unwrap();
    assert!(source.validate_block(described.first_block).is_err());
}
