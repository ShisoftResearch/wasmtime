use super::super::test_support as support;
use super::*;
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, PersistentGcRegion};

const BUDGETS: [ReadBudget; 3] = [
    ReadBudget { bytes: 1, work: 1 },
    ReadBudget { bytes: 56, work: 3 },
    ReadBudget {
        bytes: u64::MAX,
        work: u64::MAX,
    },
];

fn fixture(name: &str, blocks: u32) -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let directory = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join(name), blocks).unwrap();
    (directory, region)
}

fn append(
    region: &mut FileBackedMemoryBlockRegion,
    stream: u32,
    logical: u64,
    version: u32,
    txid: u32,
    committed: bool,
    payload: &[u8],
) -> TxLogEntry {
    let mut header = TxDataRecordHeader {
        logical_id: logical,
        version,
        kind: PackedGranuleDomain::TMemory as u16,
        role: 0,
        payload_len: u32::try_from(payload.len()).unwrap(),
        type_info: 0,
    };
    header.set_role(TxDataRecordRole::TMemoryUndo);
    let mut bytes = header.as_bytes().to_vec();
    bytes.extend_from_slice(payload);
    let data = region.stream_cursor(0x8000_0000 | stream);
    let location = region.append_data_record(data, &bytes).unwrap();
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (txid << 1) | u32::from(committed),
        location.data_block,
        location.data_offset,
    );
    entry.set_role(TxLogEntryRole::TMemoryUndo);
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
    let log = region.stream_cursor(stream);
    region.append_log_entry(log, entry).unwrap();
    entry
}

fn inventories(regions: &[&FileBackedMemoryBlockRegion]) -> Vec<Arc<PhysicalInventory>> {
    regions
        .iter()
        .enumerate()
        .map(|(i, r)| Arc::new(PhysicalInventory::scan(&r.view(), i as u32).unwrap()))
        .collect()
}

fn admit_committed(
    cursor: &mut UndoValidationCursor,
    reader: &GcPageReader,
    inventories: &[Arc<PhysicalInventory>],
) {
    // Supply actual committed events from the shared replay parser, including
    // the original final-LP identity. Do not classify a producer's claim.
    for inventory in inventories {
        for (&stream, index) in &inventory.streams {
            if !genesis_replayed_stream(stream) {
                continue;
            }
            reader
                .with_region_view(inventory.scope.region, |view| {
                    let mut replay =
                        CommittedStreamCursor::new(view.storage_incarnation()?, stream);
                    loop {
                        let p = replay.step(view, index, 64, &mut |event| {
                            cursor.admit_committed(inventory.scope, event)
                        })?;
                        if p.status != ScanStatus::More {
                            break;
                        }
                    }
                    Ok(())
                })
                .unwrap();
        }
    }
    cursor.seal_committed().unwrap();
}

fn step(
    cursor: &mut UndoValidationCursor,
    reader: &GcPageReader,
    inventories: &[Arc<PhysicalInventory>],
    sources: &[Arc<support::CountingSource>],
    budget: ReadBudget,
) -> Result<SourcePreparation> {
    let before = support::bytes(sources);
    let result = cursor.step(reader, inventories, None, budget);
    let bytes = support::bytes(sources) - before;
    assert!(bytes <= budget.bytes, "actual mapped bytes exceed slice");
    let progress = result?;
    assert_eq!(progress.bytes, bytes);
    assert!(progress.work <= budget.work);
    assert!(progress.done || progress.bytes > 0 || progress.work > 0);
    Ok(progress)
}

fn drain(
    cursor: &mut UndoValidationCursor,
    reader: &GcPageReader,
    inventories: &[Arc<PhysicalInventory>],
    sources: &[Arc<support::CountingSource>],
    budget: ReadBudget,
) -> Result<()> {
    for _ in 0..500_000 {
        if step(cursor, reader, inventories, sources, budget)?.done {
            return Ok(());
        }
    }
    panic!("finite undo payload capture did not finish");
}

#[test]
fn required_payloads_match_legacy_bytes_positions_and_pending_order_at_every_budget() {
    let (_d, mut region) = fixture("payloads", 32);
    let bytes: Vec<_> = (0..8193).map(|i| (i % 251) as u8).collect();
    // Physical append order differs from stream order. Same-key pending
    // versions deliberately remain in their original transaction order.
    let other = append(&mut region, 9, 66, 1, 1, false, &[0x31; 17]);
    let first = append(&mut region, 7, 55, 3, 1, false, &bytes);
    let second = append(&mut region, 7, 55, 1, 2, false, &[0xff, 0, 0x7f]);
    let tail = append(&mut region, 7, 55, 2, 3, false, &[]);
    let inventory = inventories(&[&region]);
    let mut legacy = UndoMetadata::default();
    for entry in [first, second, tail, other] {
        legacy.note_pending(0, entry);
    }
    let expected = legacy.materialize_region(&region.view(), 0).unwrap();
    assert_eq!(expected[0].old_granule_bytes, bytes);
    assert_eq!(
        expected
            .iter()
            .map(|r| (r.logical_id, r.version))
            .collect::<Vec<_>>(),
        [(55, 3), (55, 1), (55, 2), (66, 1)]
    );
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&region]);
        let mut cursor = UndoValidationCursor::new_with_facts();
        admit_committed(&mut cursor, &reader, &inventory);
        drain(&mut cursor, &reader, &inventory, &sources, budget).unwrap();
        assert_eq!(cursor.finish_facts().unwrap(), expected);
    }
}

#[test]
fn cohort_floors_skip_obsolete_bodies_but_materialize_newer_pending_with_composite_offsets() {
    let (_a, mut a) = fixture("pending", 32);
    let (_b, b) = fixture("empty-middle", 16);
    let (_c, mut c) = fixture("floor-and-required", 48);
    let obsolete = append(&mut a, 7, 55, 1, 1, false, &[0x11; 64]);
    let abandoned = append(&mut a, 7, 55, 2, 2, false, &[0x22; 64]);
    let required = append(&mut a, 7, 55, 4, 3, false, &[0xa5; 113]);
    let committed = append(&mut c, 8, 55, 3, 1, true, &[0x33; 64]);
    let last = append(&mut c, 8, 77, 1, 2, false, &[0xc3; 71]);
    let inventory = inventories(&[&a, &b, &c]);
    let mut legacy = UndoMetadata::default();
    for entry in [obsolete, abandoned, required] {
        legacy.note_pending(0, entry);
    }
    legacy.note_committed(2, committed);
    legacy.note_pending(2, last);
    let mut backends = BTreeMap::new();
    for (i, region) in [&a, &b, &c].iter().enumerate() {
        backends.insert(
            i as u32,
            MappedGcReadBackend::from_view(&region.view()).unwrap(),
        );
    }
    let last_base = u32::try_from(a.view().num_blocks() + b.view().num_blocks()).unwrap();
    let bases = BTreeMap::from([(0, 0), (1, a.view().num_blocks() as u32), (2, last_base)]);
    let expected = legacy.materialize_backends(&backends, &bases).unwrap();
    assert_eq!(expected.len(), 2);
    assert_eq!(expected[1].data_block, last.data_block + last_base);
    assert_eq!(expected[1].data_offset, last.data_offset);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&a, &b, &c]);
        let mut cursor = UndoValidationCursor::new_with_facts();
        admit_committed(&mut cursor, &reader, &inventory);
        for entry in [obsolete, abandoned] {
            sources[0].forbid(
                entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize,
                24 + 64,
            );
        }
        sources[2].forbid(
            committed.data_block as usize * BLOCK_SIZE + committed.data_offset as usize + 24,
            64,
        );
        drain(&mut cursor, &reader, &inventory, &sources, budget).unwrap();
        assert_eq!(cursor.finish_facts().unwrap(), expected);
    }
}

#[test]
fn no_payload_authority_from_header_only_or_partial_capture() {
    let (_d, mut region) = fixture("partial", 32);
    append(&mut region, 7, 55, 2, 1, false, &[0xa5; 113]);
    let inventory = inventories(&[&region]);
    assert!(
        UndoValidationCursor::new_with_facts()
            .finish_facts()
            .is_err()
    );
    let (reader, sources) = support::reader(&[&region]);
    let mut headers = UndoValidationCursor::new();
    admit_committed(&mut headers, &reader, &inventory);
    drain(&mut headers, &reader, &inventory, &sources, BUDGETS[2]).unwrap();
    assert!(headers.finish_facts().is_err());

    for budget in &BUDGETS[..2] {
        let (reader, sources) = support::reader(&[&region]);
        let mut cursor = UndoValidationCursor::new_with_facts();
        admit_committed(&mut cursor, &reader, &inventory);
        for _ in 0..500_000 {
            let progress = step(&mut cursor, &reader, &inventory, &sources, *budget).unwrap();
            assert!(!progress.done);
            assert!(cursor.rollbacks.is_empty());
            if cursor.payload.as_ref().is_some_and(|p| !p.bytes.is_empty()) {
                break;
            }
        }
        let payload = cursor
            .payload
            .as_ref()
            .expect("partially read required payload");
        assert!(!payload.bytes.is_empty() && payload.bytes.len() < payload.frame.payload_len);
        assert!(cursor.finish_facts().is_err());
    }
}

#[test]
fn required_payload_read_error_poisoning_does_not_export_partial_rollback() {
    let (_d, mut region) = fixture("failed-payload", 32);
    let entry = append(&mut region, 7, 55, 2, 1, false, &[0xa5; 113]);
    let inventory = inventories(&[&region]);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&region]);
        let mut cursor = UndoValidationCursor::new_with_facts();
        admit_committed(&mut cursor, &reader, &inventory);
        sources[0].forbid(
            entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize + 24 + 112,
            1,
        );
        assert!(drain(&mut cursor, &reader, &inventory, &sources, budget).is_err());
        assert!(cursor.rollbacks.is_empty());
        assert!(cursor.step(&reader, &inventory, None, budget).is_err());
        assert!(cursor.finish_facts().is_err());
    }
}

#[test]
fn required_headers_reject_same_corruptions_as_legacy_materialization() {
    let (_d, mut region) = fixture("bad-header", 32);
    let entry = append(&mut region, 7, 55, 2, 1, false, &[0xa5; 113]);
    let inventory = inventories(&[&region]);
    let at = entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize;
    let original = region.view().read(at, 24).unwrap();
    for fault in 0..5 {
        let mut header = TxDataRecordHeader::from_bytes(&original).unwrap();
        match fault {
            0 => header.logical_id += 1,
            1 => header.version += 1,
            2 => header.kind = 0,
            3 => header.set_role(TxDataRecordRole::TObjectPub),
            4 => header.payload_len = u32::MAX,
            _ => unreachable!(),
        }
        region.write(at, &header.as_bytes()).unwrap();
        let mut legacy = UndoMetadata::default();
        legacy.note_pending(0, entry);
        assert!(legacy.materialize_region(&region.view(), 0).is_err());
        for budget in BUDGETS {
            let (reader, sources) = support::reader(&[&region]);
            let mut cursor = UndoValidationCursor::new_with_facts();
            admit_committed(&mut cursor, &reader, &inventory);
            assert!(drain(&mut cursor, &reader, &inventory, &sources, budget).is_err());
            assert!(cursor.finish_facts().is_err());
        }
    }
}

#[test]
fn reused_committed_body_is_allowed_but_required_reused_body_rejects_without_reading_it() {
    for committed in [true, false] {
        let (_d, mut region) = fixture("reused", 32);
        let entry = append(&mut region, 7, 55, 2, 1, committed, &[0xa5; 113]);
        let inventory = inventories(&[&region]);
        let mut meta = region.view().block_meta(entry.data_block).unwrap();
        let header = super::super::super::super::durable_log::RegionHeader::from_bytes(
            region.view().read(0, 48).unwrap(),
        )
        .unwrap();
        let at =
            header.block_table_start_block as usize * BLOCK_SIZE + entry.data_block as usize * 32;
        meta.generation += 1;
        region.write(at, &meta.as_bytes()).unwrap();
        for budget in BUDGETS {
            let (reader, sources) = support::reader(&[&region]);
            let mut cursor = UndoValidationCursor::new_with_facts();
            admit_committed(&mut cursor, &reader, &inventory);
            sources[0].forbid(
                entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize,
                24 + 113,
            );
            if committed {
                drain(&mut cursor, &reader, &inventory, &sources, budget).unwrap();
                assert!(cursor.finish_facts().unwrap().is_empty());
            } else {
                assert!(drain(&mut cursor, &reader, &inventory, &sources, budget).is_err());
                assert!(cursor.finish_facts().is_err());
            }
        }
    }
}

#[test]
fn no_control_copy_and_reserved_streams_materialize_required_undo() {
    for stream in [crate::runtime::transaction::GC_COPY_STREAM, 0x1fff_fffe] {
        let (_d, mut region) = fixture("nonapplication", 32);
        let entry = append(&mut region, stream, 55, 2, 1, false, &[0x19; 71]);
        let inventory = inventories(&[&region]);
        let mut legacy = UndoMetadata::default();
        legacy.note_pending(0, entry);
        let expected = legacy.materialize_region(&region.view(), 0).unwrap();
        for budget in BUDGETS {
            let (reader, sources) = support::reader(&[&region]);
            let mut cursor = UndoValidationCursor::new_with_facts();
            admit_committed(&mut cursor, &reader, &inventory);
            drain(&mut cursor, &reader, &inventory, &sources, budget).unwrap();
            assert_eq!(cursor.finish_facts().unwrap(), expected);
        }
    }
}

#[test]
fn selected_cohort_global_floor_and_required_suffix_match_full_selected_recovery() {
    // Undo images under a selected append policy: a build whose image log
    // is the Redo image stream (`LoggingScheme::IMAGE_LOG`) never writes one,
    // and its append policy refuses the undo role.
    if crate::runtime::transaction::logging::IMAGE_LOG_STREAM_TAG
        != crate::runtime::transaction::persist::DurableDataStream::TMemoryUndo.stream_tag()
    {
        return;
    }
    use super::super::super::control::semantic::birth_tests::selected_two_region_fixture;
    use super::super::super::control_activation::{ControlRegionRecoveryInput, recover_selected};

    let (_directory, [mut first, mut second], _old) = selected_two_region_fixture();
    // The real selected contract retains genesis for stream 7; stream 12 is a
    // genuine post-seal birth in the other region. Its committed floor must
    // suppress the older abandoned undo in region zero before reading bodies.
    let obsolete = append(&mut first, 7, 55, 1, 1, false, &[0x11; 71]);
    let required = append(&mut first, 7, 55, 4, 2, false, &[0x44; 113]);
    let committed = append(&mut second, 12, 55, 3, 1, true, &[0x33; 71]);
    let last = append(&mut second, 12, 77, 1, 2, false, &[0x77; 57]);
    let ordinary_reader =
        GcPageReader::from_region_views_for_test(&[first.view(), second.view()]).unwrap();
    let inputs = [
        ControlRegionRecoveryInput {
            type_layouts: TypeLayoutRegistry::default(),
            options: RecoveryOptions::default(),
        },
        ControlRegionRecoveryInput {
            type_layouts: TypeLayoutRegistry::default(),
            options: RecoveryOptions::default(),
        },
    ];
    let (legacy, bundle) = recover_selected(&ordinary_reader, 0, &inputs)
        .unwrap()
        .unwrap()
        .into_parts();
    let expected = legacy.tmemory_undo_rollbacks;
    assert_eq!(expected.len(), 2);
    assert_eq!(expected[0].data_block, required.data_block);
    assert_eq!(expected[0].old_granule_bytes, [0x44; 113]);
    assert_eq!(
        expected[1].data_block,
        last.data_block + first.view().num_blocks() as u32
    );
    let inventory = inventories(&[&first, &second]);
    for budget in BUDGETS {
        let (reader, sources) = support::reader(&[&first, &second]);
        let mut cursor = UndoValidationCursor::new_with_facts();
        for plan in bundle.replay_streams().filter(|plan| {
            super::super::super::closed_cuts::is_application_log_stream(plan.stream())
        }) {
            if plan.is_discharged() {
                continue;
            }
            reader
                .with_region_view(plan.scope().region, |view| {
                    let empty = PhysicalStream::default();
                    let index = inventory[plan.scope().region as usize]
                        .streams
                        .get(&plan.stream())
                        .unwrap_or(&empty);
                    let mut scan = plan.cursor(&bundle, view)?;
                    loop {
                        let progress = scan.step(view, index, 64, &mut |event| {
                            cursor.admit_committed(plan.scope(), event)
                        })?;
                        if progress.status != ScanStatus::More {
                            break;
                        }
                    }
                    Ok(())
                })
                .unwrap();
        }
        cursor.seal_committed().unwrap();
        sources[0].forbid(
            obsolete.data_block as usize * BLOCK_SIZE + obsolete.data_offset as usize,
            24 + 71,
        );
        sources[1].forbid(
            committed.data_block as usize * BLOCK_SIZE + committed.data_offset as usize + 24,
            71,
        );
        for _ in 0..500_000 {
            let before = support::bytes(&sources);
            let progress = cursor
                .step(&reader, &inventory, Some(&bundle), budget)
                .unwrap();
            assert_eq!(progress.bytes, support::bytes(&sources) - before);
            assert!(progress.bytes <= budget.bytes && progress.work <= budget.work);
            assert!(progress.done || progress.bytes > 0 || progress.work > 0);
            if progress.done {
                break;
            }
        }
        assert_eq!(cursor.finish_facts().unwrap(), expected);
    }
}
