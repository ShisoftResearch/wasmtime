use super::*;
use crate::runtime::transaction::type_layout::{PersistentTypeKind, PersistentTypeLayout};
use crate::runtime::transaction::{ObjectPayload, ObjectValue, encode_object_record_for_test};
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;

fn object(region: &mut FileBackedMemoryBlockRegion, id: u64, version: u32, txid: u32) {
    let layout = TypeLayoutId::DEFAULT_STRUCT.get();
    let mut inner = encode_object_record_for_test(
        id,
        version,
        layout,
        &ObjectPayload::Struct(vec![ObjectValue::I32(version as i32)]),
    )
    .unwrap();
    #[cfg(feature = "transaction-address-offset")]
    {
        let mut header = TxObjectHeader::read_from_prefix(&inner).unwrap();
        header.flags |= crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG;
        inner[..size_of::<TxObjectHeader>()].copy_from_slice(&header.as_bytes());
    }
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
    let data = region.stream_cursor(7 | 0x4000_0000);
    let at = region.append_data_record(data, &bytes).unwrap();
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (txid << 1) | 1,
        at.data_block,
        at.data_offset,
    );
    entry
        .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    let log = region.stream_cursor(7);
    region.append_log_entry(log, entry).unwrap();
}

#[test]
fn retained_snapshot_matches_genesis_inventory_cut_frontier_and_cohort_layouts() {
    for count in [1, 2] {
        let directory = tempfile::tempdir().unwrap();
        let mut regions = (0..count)
            .map(|index| {
                FileBackedMemoryBlockRegion::create_for_test(
                    &directory.path().join(index.to_string()),
                    64,
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        object(&mut regions[0], 41, 1, 1);
        object(&mut regions[0], 41, 2, 2);
        if count == 2 {
            object(&mut regions[1], 99, 3, 1);
        }
        let inputs = regions
            .iter()
            .enumerate()
            .map(|(index, region)| {
                let mut type_layouts = region.load_type_layout_metadata().unwrap();
                type_layouts
                    .insert(PersistentTypeLayout::Scalar {
                        id: TypeLayoutId::new(100 + index as u32).unwrap(),
                        fingerprint: 42,
                        kind: PersistentTypeKind::Extern,
                    })
                    .unwrap();
                ControlRegionRecoveryInput {
                    type_layouts,
                    options: RecoveryOptions::default(),
                }
            })
            .collect::<Vec<_>>();
        let recovered = RecoveredRegion::merge_region_set(
            regions
                .iter()
                .enumerate()
                .map(|(index, region)| RecoveredRegionInput {
                    recovered: recover_region_with_region_index(
                        &region.view(),
                        inputs[index].type_layouts.clone(),
                        RecoveryOptions::default(),
                        index as u32,
                    )
                    .unwrap(),
                    mapped_source: region.view().mapped_region_source().unwrap(),
                    mapped_len: region.view().bytes_len(),
                })
                .collect(),
        )
        .unwrap();
        let expected = current_inventory(&recovered).unwrap();
        let reader = GcPageReader::from_region_views_for_test(
            &regions.iter().map(|r| r.view()).collect::<Vec<_>>(),
        )
        .unwrap();
        let cut = RetainedObjectCut::capture_current_snapshot(&recovered, &reader).unwrap();
        for budget in [
            ReadBudget { bytes: 1, work: 1 },
            ReadBudget {
                bytes: 1,
                work: 128,
            },
            ReadBudget { bytes: 56, work: 3 },
            ReadBudget {
                bytes: u64::MAX,
                work: u64::MAX,
            },
        ] {
            let mut cursor = RetainedSnapshotCursor::begin(reader.clone(), inputs.clone()).unwrap();
            loop {
                let p = cursor.step(budget).unwrap();
                assert!(p.bytes <= budget.bytes && p.work <= budget.work);
                assert!(p.bytes > 0 || p.work > 0 || p.done);
                if p.done {
                    break;
                }
            }
            let actual = cursor.finish().unwrap();
            assert_eq!(actual.inventory.versions(), expected.versions());
            assert_eq!(actual.cut, cut);
            assert_eq!(actual.cut_bytes, cut.encode().unwrap());
            assert_eq!(actual.application_frontier, recovered.application_frontier);
            assert_eq!(
                actual.forgotten_application_commits,
                recovered.forgotten_application_commits
            );
            assert_eq!(
                actual.layouts.encode_all().unwrap(),
                recovered.type_layouts.encode_all().unwrap()
            );
            for &id in expected.versions().keys() {
                assert_eq!(
                    actual.inventory.materialize(id).unwrap(),
                    expected.materialize(id).unwrap()
                );
            }
            assert!(actual.selection.selected().is_none());
        }
    }
}

#[test]
fn retained_snapshot_selection_yields_when_bytes_finish_before_work() {
    let directory = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("tiny"), 64).unwrap();
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    let inputs = vec![ControlRegionRecoveryInput {
        type_layouts: region.load_type_layout_metadata().unwrap(),
        options: RecoveryOptions::default(),
    }];
    let mut cursor = RetainedSnapshotCursor::begin(reader, inputs).unwrap();
    for _ in 0..3 {
        let p = cursor
            .step(ReadBudget {
                bytes: 1,
                work: 128,
            })
            .unwrap();
        assert_eq!(p.bytes, 1);
        assert!(p.work > 0 && p.work <= 128);
        assert!(!p.done);
    }
    assert!(cursor.finish().is_err());
}

#[test]
fn retained_snapshot_rejects_conflicting_old_origin_across_cohort() {
    let directory = tempfile::tempdir().unwrap();
    let mut a =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("a"), 64).unwrap();
    let mut b =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("b"), 64).unwrap();
    object(&mut a, 41, 1, 1);
    object(&mut a, 41, 9, 2);
    object(&mut b, 41, 1, 1);
    let reader = GcPageReader::from_region_views_for_test(&[a.view(), b.view()]).unwrap();
    let inputs = [&a, &b]
        .into_iter()
        .map(|region| ControlRegionRecoveryInput {
            type_layouts: region.load_type_layout_metadata().unwrap(),
            options: RecoveryOptions::default(),
        })
        .collect();
    let mut cursor = RetainedSnapshotCursor::begin(reader, inputs).unwrap();
    loop {
        match cursor.step(ReadBudget { bytes: 56, work: 1 }) {
            Ok(p) => assert!(!p.done),
            Err(_) => break,
        }
    }
    assert!(cursor.finish().is_err());
}

fn gc(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    epoch: u64,
    sequence: u64,
) -> (usize, usize) {
    let bytes = RecoveredGcRecord {
        stream_id: stream,
        txid: 1,
        epoch,
        sequence,
        payload: vec![0x5a; BLOCK_SIZE + 17],
    }
    .encode()
    .unwrap();
    let data = region.stream_cursor(stream | 0x4000_0000);
    let at = region.append_data_record(data, &bytes).unwrap();
    let mut entry = TxLogEntry::new(epoch, 1, 3, at.data_block, at.data_offset);
    entry.set_role(TxLogEntryRole::Gc);
    entry
        .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    let log = region.stream_cursor(stream);
    region.append_log_entry(log, entry).unwrap();
    (
        at.data_block as usize * BLOCK_SIZE + at.data_offset as usize,
        bytes.len(),
    )
}

fn expect_snapshot_error(regions: &[&FileBackedMemoryBlockRegion]) {
    for budget in [
        ReadBudget { bytes: 1, work: 1 },
        ReadBudget { bytes: 56, work: 3 },
        ReadBudget {
            bytes: u64::MAX,
            work: u64::MAX,
        },
    ] {
        let reader = GcPageReader::from_region_views_for_test(
            &regions.iter().map(|r| r.view()).collect::<Vec<_>>(),
        )
        .unwrap();
        let inputs = regions
            .iter()
            .map(|r| ControlRegionRecoveryInput {
                type_layouts: r.load_type_layout_metadata().unwrap(),
                options: RecoveryOptions::default(),
            })
            .collect();
        let mut cursor = RetainedSnapshotCursor::begin(reader, inputs).unwrap();
        loop {
            match cursor.step(budget) {
                Ok(p) => {
                    assert!(!p.done);
                    assert!(p.work > 0 || p.bytes > 0);
                }
                Err(_) => break,
            }
        }
        assert!(cursor.finish().is_err());
    }
}

#[test]
fn retained_snapshot_gc_identities_are_unique_across_streams_and_regions() {
    for cross_region in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let mut a =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("a"), 64).unwrap();
        let mut b =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("b"), 64).unwrap();
        gc(&mut a, 7, 5, 11);
        if cross_region {
            gc(&mut b, 8, 5, 11);
        } else {
            gc(&mut a, 8, 5, 11);
        }
        expect_snapshot_error(&[&a, &b]);
    }
}

#[test]
fn retained_snapshot_no_c_checks_reserved_and_copy_stream_gc_crc() {
    for stream in [
        super::super::stream::GENESIS_RESERVED_STREAM,
        crate::runtime::transaction::GC_COPY_STREAM,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("reserved"), 64)
                .unwrap();
        let (offset, len) = gc(&mut region, stream, 5, 11);
        let old = region.view().read(offset + len - 1, 1).unwrap();
        region.write(offset + len - 1, &[old[0] ^ 1]).unwrap();
        assert!(
            recover_region_with_region_index(
                &region.view(),
                region.load_type_layout_metadata().unwrap(),
                RecoveryOptions::default(),
                0
            )
            .is_err()
        );
        expect_snapshot_error(&[&region]);
    }
}

#[test]
fn retained_snapshot_reserved_object_replay_needs_exact_regional_app_entry() {
    use crate::runtime::vm::block_region::PersistentGcRegion;
    use crate::runtime::vm::memory::tmemory::durable_log::BlockState;
    for orphan in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("replay"), 64)
                .unwrap();
        object(&mut region, 41, 1, 1);
        let inventory = PhysicalInventory::scan(&region.view(), 0).unwrap();
        let app_log = inventory.streams[&7].logs[0].block;
        let entry = region.view().log_block_entries(app_log).unwrap()[0];
        let reserved = super::super::stream::GENESIS_RESERVED_STREAM;
        let log = region.stream_cursor(reserved);
        region.append_log_entry(log, entry).unwrap();
        if orphan {
            let mut meta = region.view().block_meta(app_log).unwrap();
            meta.state = BlockState::Retired as u8;
            PersistentGcRegion::gc_write_block_meta(&mut region, app_log as usize, meta).unwrap();
            assert!(
                recover_region_with_region_index(
                    &region.view(),
                    region.load_type_layout_metadata().unwrap(),
                    RecoveryOptions::default(),
                    0
                )
                .is_err()
            );
            expect_snapshot_error(&[&region]);
        } else {
            let layouts = region.load_type_layout_metadata().unwrap();
            let old = recover_region_with_region_index(
                &region.view(),
                layouts.clone(),
                RecoveryOptions::default(),
                0,
            )
            .unwrap();
            for budget in [
                ReadBudget { bytes: 1, work: 1 },
                ReadBudget { bytes: 56, work: 3 },
                ReadBudget {
                    bytes: u64::MAX,
                    work: u64::MAX,
                },
            ] {
                let reader = GcPageReader::from_region_view(&region.view()).unwrap();
                let mut cursor = RetainedSnapshotCursor::begin(
                    reader,
                    vec![ControlRegionRecoveryInput {
                        type_layouts: layouts.clone(),
                        options: RecoveryOptions::default(),
                    }],
                )
                .unwrap();
                while !cursor.step(budget).unwrap().done {}
                let result = cursor.finish().unwrap();
                assert_eq!(result.application_frontier, old.application_frontier);
                assert_eq!(result.inventory.versions(), &BTreeMap::from([(41, 1)]));
            }
        }
    }
}
