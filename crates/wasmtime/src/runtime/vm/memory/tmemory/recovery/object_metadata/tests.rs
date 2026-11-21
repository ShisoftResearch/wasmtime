use super::*;
use crate::runtime::transaction::{
    GcObjectRecordRef, ObjectId, ObjectPayload, ObjectValue, encode_object_record_for_test,
    read_gc_object_ref_in_view,
};
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};
use crate::runtime::vm::pack_object_granule_id;

// Explicit fixture outputs, never reconstructed from raw/pending LP scans.
// Entries are installed only after the fixture has published their exact LP.
struct FileFixture {
    native: FileBackedMemoryBlockRegion,
    committed: BTreeMap<u64, GcObjectRecordRef>,
}
impl core::ops::Deref for FileFixture {
    type Target = FileBackedMemoryBlockRegion;
    fn deref(&self) -> &Self::Target {
        &self.native
    }
}
impl core::ops::DerefMut for FileFixture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.native
    }
}
impl FileFixture {
    fn create_for_test(path: &std::path::Path, blocks: u32) -> Result<Self> {
        Ok(Self {
            native: FileBackedMemoryBlockRegion::create_for_test(path, blocks)?,
            committed: BTreeMap::new(),
        })
    }
    fn open_for_test(path: &std::path::Path) -> Result<Self> {
        Ok(Self {
            native: FileBackedMemoryBlockRegion::open_for_test(path)?,
            committed: BTreeMap::new(),
        })
    }
}
fn pointer(r: GcObjectRecordRef) -> crate::runtime::transaction::persist::DurableDataRecordPointer {
    crate::runtime::transaction::persist::DurableDataRecordPointer {
        chunk_start_block: r.chunk,
        data_block: r.block,
        data_offset: r.offset,
        data_block_generation: r.generation,
        durable_region_index: 0,
    }
}

fn publication(
    region: &mut FileFixture,
    stream_id: u32,
    logical: u64,
    version: u32,
    kind: u16,
    layout: u32,
    body: &[u8],
) -> GcObjectRecordRef {
    let bytes =
        TMemory::encode_publication_data_record(logical, version, kind, layout, body).unwrap();
    #[cfg(feature = "transaction-address-offset")]
    let data_stream_id = 0x4000_0000 | stream_id;
    #[cfg(not(feature = "transaction-address-offset"))]
    let data_stream_id = stream_id;
    let stream = region.stream_cursor(data_stream_id);
    let at = region.append_data_record(stream, &bytes).unwrap();
    append_at(region, stream_id, logical, version, layout, at, &bytes)
}
fn append_at(
    region: &mut FileFixture,
    stream_id: u32,
    logical: u64,
    version: u32,
    layout: u32,
    at: super::super::super::DataRecordLocation,
    bytes: &[u8],
) -> GcObjectRecordRef {
    let stream = region.stream_cursor(stream_id);
    let generation = region.view().block_meta(at.data_block).unwrap().generation;
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (version << 1) | 1,
        at.data_block,
        at.data_offset,
    );
    entry.set_data_block_generation(generation).unwrap();
    entry.seal_crc32();
    region.append_log_entry(stream, entry).unwrap();
    let incarnation = region.storage_incarnation().unwrap();
    let reference = GcObjectRecordRef {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
        chunk: at.chunk_start_block,
        block: at.data_block,
        generation,
        offset: at.data_offset,
        len: bytes.len() as u32,
        object: logical & ((1 << 60) - 1),
        version,
        layout,
        checksum: crate::runtime::transaction::persist::gc_record_checksum(&bytes),
    };
    if matches!(
        unpack_object_granule_id(logical),
        Ok((
            PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray,
            _
        ))
    ) {
        region.committed.insert(reference.object, reference);
    }
    reference
}

fn object(
    region: &mut FileFixture,
    stream: u32,
    id: u64,
    version: u32,
    fields: Vec<ObjectValue>,
) -> GcObjectRecordRef {
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let body =
        encode_object_record_for_test(id, version, layout, &ObjectPayload::Struct(fields)).unwrap();
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        publication(
            region,
            stream,
            pack_object_granule_id(PackedGranuleDomain::TStruct, id).unwrap(),
            version,
            PackedGranuleDomain::TStruct as u16,
            layout,
            &body,
        )
    }
    #[cfg(feature = "transaction-address-offset")]
    {
        use crate::runtime::transaction::persist::{
            DurableDataRecordPointer, PendingPublication,
            test_support::encode_persisted_publications_for_test,
        };
        let draft = PendingPublication {
            logical_id: pack_object_granule_id(PackedGranuleDomain::TStruct, id).unwrap(),
            version,
            kind: PackedGranuleDomain::TStruct as u16,
            type_layout_id: layout,
            payload: body,
            bumps_object_granule_version: true,
        };
        let cursor = region.stream_cursor(0x4000_0000 | stream);
        let predecessor = region
            .committed
            .get(&id)
            .map(|old| {
                crate::runtime::transaction::direct_address::PersistentDirectRef::new(
                    u64::from(old.block) * BLOCK_SIZE as u64 + u64::from(old.offset),
                    old.generation,
                )
                .unwrap()
                .as_raw()
            })
            .unwrap_or(0);
        let lengths = crate::runtime::transaction::persist::direct_graph::object_record_lengths(
            core::slice::from_ref(&draft),
        )
        .unwrap();
        let batch = region.prepare_direct_records(cursor, &lengths).unwrap();
        let assigned = batch
            .locations()
            .iter()
            .zip(batch.generations())
            .map(|(a, &generation)| DurableDataRecordPointer {
                chunk_start_block: a.chunk_start_block,
                data_block: a.data_block,
                data_offset: a.data_offset,
                data_block_generation: generation,
                durable_region_index: 0,
            })
            .collect::<Vec<_>>();
        let values = encode_persisted_publications_for_test(&[draft], &assigned, |id| {
            region
                .committed
                .get(&id.object_index)
                .copied()
                .map(pointer)
                .context("fixture requires explicit already-committed referent")
        })
        .unwrap();
        let value = &values[0];
        let bytes = TMemory::encode_publication_data_record(
            value.logical_id,
            version,
            value.kind,
            layout,
            &value.payload,
        )
        .unwrap();
        let allocation = super::super::test_support::object_allocation_record(
            bytes,
            stream,
            version,
            predecessor,
            u64::from(version),
        );
        let bytes = super::super::test_support::immutable_object_record(&allocation).to_vec();
        let locations = region.write_direct_records(batch, &[allocation]).unwrap();
        append_at(
            region,
            stream,
            value.logical_id,
            version,
            layout,
            locations[0],
            &bytes,
        )
    }
}

fn root(region: &mut FileFixture, version: u32, id: Option<u64>) {
    #[cfg(not(feature = "transaction-address-offset"))]
    let payload = id.map_or(0, |id| id + 1).to_le_bytes().to_vec();
    #[cfg(feature = "transaction-address-offset")]
    let payload = crate::runtime::transaction::persist::test_support::encode_root_slots_for_test(
        &[id.map(|id| {
            (
                ObjectId { object_index: id },
                pointer(
                    *region
                        .committed
                        .get(&id)
                        .expect("root fixture requires explicit committed target"),
                ),
            )
        })],
    )
    .unwrap();
    publication(
        region,
        20,
        (PackedGranuleDomain::TGlobal as u64) << 60,
        version,
        PackedGranuleDomain::TGlobal as u16,
        0,
        &payload,
    );
}

fn damage(region: &mut FileFixture, source: GcObjectRecordRef, retire: bool) {
    if retire {
        region
            .retire_chunk_for_gc(source.chunk, BlockKind::ObjectData)
            .unwrap();
    } else {
        region
            .write(
                source.block as usize * BLOCK_SIZE + source.offset as usize,
                &[255; 24],
            )
            .unwrap();
        assert_eq!(
            region.view().block_meta(source.block).unwrap().generation,
            source.generation
        );
    }
    assert!(
        read_gc_object_ref_in_view(
            &region.view(),
            region.storage_incarnation().unwrap(),
            source,
            false
        )
        .is_err()
    );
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

#[test]
fn metadata_root_trace_skips_dead_missing_and_corrupt_bodies_but_rejects_reached_ones() {
    let directory = tempfile::tempdir().unwrap();
    for retire in [false, true] {
        for reached in [false, true] {
            let path = directory.path().join(format!("damage-{retire}-{reached}"));
            let mut region = FileFixture::create_for_test(&path, 64).unwrap();
            let dead = object(&mut region, 3, 90, 19, vec![ObjectValue::I32(9)]);
            object(&mut region, 4, 1, 2, vec![ObjectValue::I32(2)]);
            root(&mut region, 1, Some(if reached { 90 } else { 1 }));
            damage(&mut region, dead, retire);
            region.flush(0, region.view().bytes_len()).unwrap();
            region.fence().unwrap();
            drop(region);
            let region = FileFixture::open_for_test(&path).unwrap();
            if matches!(
                crate::TransactionBuildComponents::compiled().addressing,
                crate::TransactionAddressingMode::PersistentOffset
            ) && reached
            {
                // OFFSET validates the reached durable root's physical prefix
                // before exposing recovery. TABLE defers object reads below.
                assert!(
                    recover_region_with_region_index(
                        &region.view(),
                        region.load_type_layout_metadata().unwrap(),
                        RecoveryOptions::default(),
                        0
                    )
                    .is_err()
                );
                continue;
            }
            let recovered = scan(&region, 0); // Unreached object bytes stay unread.
            let (frontier, floors) = recovered.committed_object_floors().unwrap();
            assert_eq!(frontier, 91);
            assert_eq!(floors[&90], 19);
            let result = recovered.materialize_reachable_objects();
            if reached {
                assert!(result.is_err());
            } else {
                let live = result.unwrap();
                assert_eq!(
                    live.iter()
                        .map(|w| (w.object_id, w.version))
                        .collect::<Vec<_>>(),
                    [(1, 2)]
                );
            }
        }
    }
}

#[test]
fn metadata_root_trace_rejects_dangling_child_and_missing_newest_without_fallback() {
    let directory = tempfile::tempdir().unwrap();
    for missing_newest in [false, true] {
        let mut region = FileFixture::create_for_test(
            &directory.path().join(format!("missing-{missing_newest}")),
            64,
        )
        .unwrap();
        let newest = if missing_newest {
            object(&mut region, 3, 2, 1, vec![ObjectValue::I32(1)]);
            Some(object(&mut region, 4, 2, 2, vec![ObjectValue::I32(2)]))
        } else {
            None
        };
        #[cfg(not(feature = "transaction-address-offset"))]
        object(
            &mut region,
            5,
            1,
            1,
            vec![ObjectValue::Ref(Some(ObjectId { object_index: 2 }))],
        );
        #[cfg(feature = "transaction-address-offset")]
        {
            if missing_newest {
                object(
                    &mut region,
                    5,
                    1,
                    1,
                    vec![ObjectValue::Ref(Some(ObjectId { object_index: 2 }))],
                );
            } else {
                // Raw dangling-edge injection: no target allocation/publication.
                let parent = object(&mut region, 5, 1, 1, vec![ObjectValue::Ref(None)]);
                let at = parent.block as usize * BLOCK_SIZE
                    + parent.offset as usize
                    + 24
                    + size_of::<crate::runtime::transaction::TxObjectHeader>();
                let missing =
                    crate::runtime::transaction::direct_address::PersistentDirectRef::new(
                        63 * BLOCK_SIZE as u64 + 28,
                        0,
                    )
                    .unwrap()
                    .as_raw();
                let mut slot = Vec::new();
                slot.extend_from_slice(&9u32.to_le_bytes());
                slot.extend_from_slice(&missing.to_le_bytes());
                slot.extend_from_slice(&3u64.to_le_bytes());
                region.write(at, &slot).unwrap();
            }
        }
        root(&mut region, 1, Some(1));
        if let Some(newest) = newest {
            damage(&mut region, newest, true);
        }
        let recovered = scan(&region, 0);
        assert!(recovered.materialize_reachable_objects().is_err());
    }
}

#[test]
fn metadata_root_trace_empty_replacement_does_not_resurrect_older_bodies() {
    let directory = tempfile::tempdir().unwrap();
    let mut region = FileFixture::create_for_test(&directory.path().join("empty"), 64).unwrap();
    let old = object(&mut region, 3, 1, 1, vec![ObjectValue::I32(1)]);
    root(&mut region, 1, Some(1));
    root(&mut region, 2, None);
    damage(&mut region, old, false);
    let recovered = scan(&region, 0);
    assert!(recovered.root_object_ids.is_empty());
    assert!(
        recovered
            .materialize_reachable_objects()
            .unwrap()
            .is_empty()
    );
    assert_eq!(recovered.committed_object_floors().unwrap().0, 2);
}

#[test]
fn metadata_root_trace_merges_regions_or_refuses_offset_cross_region_and_traces_local_cycle() {
    #[cfg(feature = "transaction-address-offset")]
    {
        use crate::runtime::transaction::persist::{
            DurableDataRecordPointer, PendingPublication,
            test_support::{encode_persisted_publications_for_test, encode_root_slots_for_test},
        };
        let directory = tempfile::tempdir().unwrap();
        let mut local =
            FileFixture::create_for_test(&directory.path().join("local-cycle"), 64).unwrap();
        let mut foreign =
            FileFixture::create_for_test(&directory.path().join("foreign"), 64).unwrap();
        let target = object(&mut foreign, 4, 2, 1, vec![ObjectValue::I32(2)]);
        let foreign_pointer = DurableDataRecordPointer {
            durable_region_index: 1,
            ..pointer(target)
        };
        let before_local = local.view().read(0, local.view().bytes_len()).unwrap();
        let before_foreign = foreign.view().read(0, foreign.view().bytes_len()).unwrap();
        let error =
            encode_root_slots_for_test(&[Some((ObjectId { object_index: 2 }, foreign_pointer))])
                .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("direct test record requires region-local outer record coordinates")
        );
        assert_eq!(
            local.view().read(0, local.view().bytes_len()).unwrap(),
            before_local
        );
        assert_eq!(
            foreign.view().read(0, foreign.view().bytes_len()).unwrap(),
            before_foreign
        );
        // Supported OFFSET equivalent: reserve both actual local destinations
        // before serializing either edge of the cycle, then publish exact LPs.
        let layout = TypeLayoutId::DEFAULT_STRUCT.get();
        let drafts = [(1, 2), (2, 1)]
            .into_iter()
            .map(|(id, child)| PendingPublication {
                logical_id: pack_object_granule_id(PackedGranuleDomain::TStruct, id).unwrap(),
                version: 1,
                kind: PackedGranuleDomain::TStruct as u16,
                type_layout_id: layout,
                payload: encode_object_record_for_test(
                    id,
                    1,
                    layout,
                    &ObjectPayload::Struct(vec![ObjectValue::Ref(Some(ObjectId {
                        object_index: child,
                    }))]),
                )
                .unwrap(),
                bumps_object_granule_version: true,
            })
            .collect::<Vec<_>>();
        let cursor = local.stream_cursor(0x4000_0003);
        let lengths =
            crate::runtime::transaction::persist::direct_graph::object_record_lengths(&drafts)
                .unwrap();
        let batch = local.prepare_direct_records(cursor, &lengths).unwrap();
        let assigned = batch
            .locations()
            .iter()
            .zip(batch.generations())
            .map(|(at, &generation)| DurableDataRecordPointer {
                chunk_start_block: at.chunk_start_block,
                data_block: at.data_block,
                data_offset: at.data_offset,
                data_block_generation: generation,
                durable_region_index: 0,
            })
            .collect::<Vec<_>>();
        let encoded = encode_persisted_publications_for_test(&drafts, &assigned, |_| {
            bail!("cycle has no external referents")
        })
        .unwrap();
        let records = encoded
            .iter()
            .map(|d| {
                let record = TMemory::encode_publication_data_record(
                    d.logical_id,
                    d.version,
                    d.kind,
                    d.type_layout_id,
                    &d.payload,
                )
                .unwrap();
                super::super::test_support::object_allocation_record(
                    record,
                    3,
                    d.version,
                    0,
                    u64::from(d.version),
                )
            })
            .collect::<Vec<_>>();
        let locations = local.write_direct_records(batch, &records).unwrap();
        for ((d, at), bytes) in encoded.iter().zip(locations).zip(&records) {
            append_at(
                &mut local,
                3,
                d.logical_id,
                d.version,
                d.type_layout_id,
                at,
                super::super::test_support::immutable_object_record(bytes),
            );
        }
        root(&mut local, 1, Some(1));
        let recovered = scan(&local, 0);
        let live = recovered.materialize_reachable_objects().unwrap();
        assert_eq!(live.iter().map(|w| w.object_id).collect::<Vec<_>>(), [1, 2]);
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut first = FileFixture::create_for_test(&directory.path().join("first"), 64).unwrap();
    let mut second = FileFixture::create_for_test(&directory.path().join("second"), 64).unwrap();
    object(
        &mut first,
        3,
        1,
        1,
        vec![ObjectValue::Ref(Some(ObjectId { object_index: 2 }))],
    );
    object(
        &mut second,
        4,
        2,
        1,
        vec![ObjectValue::Ref(Some(ObjectId { object_index: 1 }))],
    );
    root(&mut second, 1, Some(1));
    let recovered =
        RecoveredRegion::merge_region_set(vec![input(&first, 0), input(&second, 1)]).unwrap();
    let live = recovered.materialize_reachable_objects().unwrap();
    assert_eq!(live.iter().map(|w| w.object_id).collect::<Vec<_>>(), [1, 2]);
    assert!(live[1].data_block >= first.view().num_blocks() as u32);
}

#[test]
fn metadata_global_conflicts_in_older_versions_are_not_hidden_by_newer_candidates() {
    let directory = tempfile::tempdir().unwrap();
    let mut first = FileFixture::create_for_test(&directory.path().join("first"), 64).unwrap();
    let mut second = FileFixture::create_for_test(&directory.path().join("second"), 64).unwrap();
    object(&mut first, 3, 1, 1, vec![ObjectValue::I32(1)]);
    object(&mut second, 4, 1, 1, vec![ObjectValue::I32(1)]);
    object(&mut second, 5, 1, 2, vec![ObjectValue::I32(2)]);
    let error =
        RecoveredRegion::merge_region_set(vec![input(&first, 0), input(&second, 1)]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("distinct committed ordinary origins")
    );
}

#[test]
fn metadata_global_newest_missing_never_falls_back_to_valid_other_region() {
    let directory = tempfile::tempdir().unwrap();
    let mut first = FileFixture::create_for_test(&directory.path().join("first"), 64).unwrap();
    let mut second = FileFixture::create_for_test(&directory.path().join("second"), 64).unwrap();
    object(&mut first, 3, 1, 1, vec![ObjectValue::I32(1)]);
    root(&mut first, 1, Some(1));
    let newest = object(&mut second, 4, 1, 2, vec![ObjectValue::I32(2)]);
    damage(&mut second, newest, true);
    let recovered =
        RecoveredRegion::merge_region_set(vec![input(&first, 0), input(&second, 1)]).unwrap();
    assert!(recovered.materialize_reachable_objects().is_err());
    assert_eq!(recovered.committed_object_floors().unwrap().1[&1], 2);
}

#[test]
fn metadata_root_trace_requires_body_layout_only_when_reached() {
    let directory = tempfile::tempdir().unwrap();
    for reached in [false, true] {
        let mut region =
            FileFixture::create_for_test(&directory.path().join(format!("layout-{reached}")), 64)
                .unwrap();
        let layout = 777;
        let body = encode_object_record_for_test(
            1,
            1,
            layout,
            &ObjectPayload::Struct(vec![ObjectValue::I32(1)]),
        )
        .unwrap();
        let body = super::super::test_support::scalar_object_body(&body);
        publication(
            &mut region,
            3,
            pack_object_granule_id(PackedGranuleDomain::TStruct, 1).unwrap(),
            1,
            PackedGranuleDomain::TStruct as u16,
            layout,
            &body,
        );
        if reached {
            root(&mut region, 1, Some(1));
        }
        let recovered = scan(&region, 0);
        let result = recovered.materialize_reachable_objects();
        if reached {
            assert!(result.is_err());
        } else {
            assert!(result.unwrap().is_empty());
        }
    }
}

#[test]
fn metadata_resume_root_union_retains_past_snapshot_closure_and_durable_roots() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileFixture::create_for_test(&directory.path().join("resume-union"), 64).unwrap();
    object(&mut region, 3, 1, 1, vec![ObjectValue::I32(1)]);
    let dependency = object(&mut region, 5, 3, 1, vec![ObjectValue::I32(3)]);
    object(
        &mut region,
        4,
        2,
        1,
        vec![ObjectValue::Ref(Some(ObjectId { object_index: 3 }))],
    );
    root(&mut region, 1, Some(1));
    let recovered = scan(&region, 0);
    assert_eq!(
        recovered
            .materialize_reachable_objects()
            .unwrap()
            .iter()
            .map(|w| w.object_id)
            .collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(
        recovered
            .materialize_reachable_objects_with_roots(&[2, 2])
            .unwrap()
            .iter()
            .map(|w| w.object_id)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    damage(&mut region, dependency, false);
    let recovered = scan(&region, 0);
    assert!(recovered.materialize_reachable_objects().is_ok());
    assert!(
        recovered
            .materialize_reachable_objects_with_roots(&[2])
            .is_err()
    );
}

#[test]
fn metadata_resume_roots_never_suppress_missing_current_durable_root() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileFixture::create_for_test(&directory.path().join("missing-current-root"), 64).unwrap();
    object(&mut region, 3, 2, 1, vec![ObjectValue::I32(2)]);
    #[cfg(feature = "transaction-address-offset")]
    {
        let physical = crate::runtime::transaction::direct_address::PersistentDirectRef::new(
            63 * BLOCK_SIZE as u64 + 28,
            0,
        )
        .unwrap()
        .as_raw();
        let mut slots = physical.to_le_bytes().to_vec();
        slots.extend_from_slice(&2u64.to_le_bytes());
        publication(
            &mut region,
            20,
            (PackedGranuleDomain::TGlobal as u64) << 60,
            1,
            PackedGranuleDomain::TGlobal as u16,
            0,
            &slots,
        );
        let before = region.view().read(0, region.view().bytes_len()).unwrap();
        let error = recover_region_with_region_index(
            &region.view(),
            region.load_type_layout_metadata().unwrap(),
            RecoveryOptions::default(),
            0,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("direct root physical generation or allocation mismatch")
        );
        assert_eq!(
            region.view().read(0, region.view().bytes_len()).unwrap(),
            before
        );
        return;
    }
    #[cfg(not(feature = "transaction-address-offset"))]
    root(&mut region, 1, Some(1));
    let recovered = scan(&region, 0);
    let error = recovered
        .materialize_reachable_objects_with_roots(&[2])
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("missing reachable committed object 1")
    );
}

#[test]
fn metadata_explicit_record_requests_are_current_only_without_root_or_graph_substitution() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileFixture::create_for_test(&directory.path().join("explicit-records"), 64).unwrap();
    object(&mut region, 3, 1, 1, vec![ObjectValue::I32(1)]);
    object(&mut region, 5, 2, 1, vec![ObjectValue::I32(2)]);
    object(&mut region, 6, 90, 1, vec![ObjectValue::I32(90)]);
    let newest = object(&mut region, 7, 90, 2, vec![ObjectValue::I32(91)]);
    object(
        &mut region,
        4,
        1,
        2,
        vec![ObjectValue::Ref(Some(ObjectId { object_index: 90 }))],
    );
    root(&mut region, 1, Some(2));
    damage(&mut region, newest, false);
    let recovered = scan(&region, 0);
    assert!(
        recovered
            .materialize_selected_object_records(&[])
            .unwrap()
            .is_empty()
    );
    // Object 1 is unrooted and references damaged object90. Explicit record
    // selection must read neither the unrelated root nor the selected child's body.
    let selected = recovered.materialize_selected_object_records(&[1]).unwrap();
    assert_eq!(
        selected
            .iter()
            .map(|w| (w.object_id, w.version))
            .collect::<Vec<_>>(),
        [(1, 2)]
    );
    let selected = recovered
        .materialize_selected_object_records(&[2, 1, 1])
        .unwrap();
    assert_eq!(
        selected.iter().map(|w| w.object_id).collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(
        recovered
            .materialize_selected_object_records(&[90])
            .is_err()
    );
    assert!(
        recovered
            .materialize_selected_object_records(&[999])
            .is_err()
    );
    assert!(
        recovered
            .materialize_reachable_objects_with_roots(&[1])
            .is_err()
    );
    assert_eq!(
        recovered
            .materialize_reachable_objects()
            .unwrap()
            .iter()
            .map(|w| w.object_id)
            .collect::<Vec<_>>(),
        [2]
    );
}
