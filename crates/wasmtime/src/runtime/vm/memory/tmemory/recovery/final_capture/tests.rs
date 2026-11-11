use super::*;
use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;

fn append(
    region: &mut FileBackedMemoryBlockRegion,
    logical: u64,
    version: u32,
    txid: u32,
    undo: bool,
    payload: &[u8],
) {
    let mut header = TxDataRecordHeader {
        logical_id: logical,
        version,
        kind: packed_granule_domain(logical).unwrap() as u16,
        role: 0,
        payload_len: payload.len() as u32,
        type_info: 0,
    };
    header.set_role(if undo {
        TxDataRecordRole::TMemoryUndo
    } else {
        TxDataRecordRole::TObjectPub
    });
    let mut record = header.as_bytes().to_vec();
    record.extend_from_slice(payload);
    let data = region.stream_cursor(if undo { 0x8000_0007 } else { 0x4000_0007 });
    let at = region.append_data_record(data, &record).unwrap();
    let mut entry = TxLogEntry::new(
        logical,
        version,
        (txid << 1) | u32::from(!undo),
        at.data_block,
        at.data_offset,
    );
    entry.set_role(if undo {
        TxLogEntryRole::TMemoryUndo
    } else {
        TxLogEntryRole::TObjectPub
    });
    entry
        .set_data_block_generation(region.view().block_meta(at.data_block).unwrap().generation)
        .unwrap();
    entry.seal_crc32();
    let log = region.stream_cursor(7);
    region.append_log_entry(log, entry).unwrap();
}

fn legacy(regions: &[FileBackedMemoryBlockRegion]) -> Result<RecoveredRegion> {
    RecoveredRegion::merge_region_set(
        regions
            .iter()
            .enumerate()
            .map(|(i, region)| {
                Ok(RecoveredRegionInput {
                    recovered: recover_region_part(
                        &region.view(),
                        region.load_type_layout_metadata()?,
                        RecoveryOptions::default(),
                        i as u32,
                    )?,
                    mapped_source: region.view().mapped_region_source().unwrap(),
                    mapped_len: region.view().bytes_len(),
                })
            })
            .collect::<Result<Vec<_>>>()?,
    )
}

fn drain(reader: GcPageReader, budget: ReadBudget) -> Result<CompleteFinalCaptureFacts> {
    let mut cursor = FinalCaptureObservationCursor::new_for_test(reader)?;
    for _ in 0..2_000_000 {
        let p = cursor.step_for_test(budget)?;
        assert!(p.bytes <= budget.bytes && p.work <= budget.work);
        assert!(p.done || p.bytes > 0 || p.work > 0, "observation stalled");
        if p.done {
            return cursor.finish();
        }
    }
    panic!("finite native fixture did not finish");
}

#[test]
fn paired_final_facts_require_both_actual_capture_bindings_and_current_reader() -> Result<()> {
    use crate::runtime::transaction::TransactionRegionRuntime;
    let directory = tempfile::tempdir()?;
    let native = FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("bound"), 32)?;
    let foreign =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("foreign"), 32)?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let foreign_reader = GcPageReader::from_region_view(&foreign.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let foreign_runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let foreign_permit = foreign_runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let foreign_barrier =
        CaptureBarrier::acquire(&foreign_runtime, &foreign_permit, &foreign_reader)?;
    let observation = barrier.read_observation(&reader)?;
    let foreign_observation = foreign_barrier.read_observation(&foreign_reader)?;
    let budget = ReadBudget { bytes: 56, work: 3 };
    let mut cursor = FinalCaptureObservationCursor::new(reader.clone(), &barrier)?;
    let mut complete = false;
    for _ in 0..100_000 {
        if cursor.step(&barrier, budget)?.done {
            complete = true;
            break;
        }
    }
    ensure!(complete, "finite final observation did not complete");
    let facts = cursor.finish()?;
    facts.validate_with_observation(&observation, &barrier, &reader)?;
    assert!(
        facts
            .validate_with_observation(&foreign_observation, &barrier, &reader)
            .is_err()
    );
    assert!(
        facts
            .validate_with_observation(&foreign_observation, &foreign_barrier, &foreign_reader)
            .is_err()
    );
    assert!(
        facts
            .validate_with_observation(&observation, &barrier, &foreign_reader)
            .is_err()
    );
    // Complete decoding without a real capture is intentionally not proof.
    let unbound = drain(reader.clone(), budget)?;
    let error = unbound
        .validate_with_observation(&observation, &barrier, &reader)
        .unwrap_err();
    assert!(format!("{error:#}").contains("final facts lack capture authority"));
    let revision = barrier.revision(0)?;
    drop(barrier);
    let fresh = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    assert_eq!(fresh.revision(0)?, revision);
    let fresh_observation = fresh.read_observation(&reader)?;
    assert!(
        facts
            .validate_with_observation(&fresh_observation, &fresh, &reader)
            .is_err()
    );
    Ok(())
}

#[test]
fn final_observation_matches_complete_recovery_and_raw_endpoints_across_cohort() {
    for count in [1, 2] {
        let directory = tempfile::tempdir().unwrap();
        let mut regions = (0..count)
            .map(|i| {
                FileBackedMemoryBlockRegion::create_for_test(
                    &directory.path().join(i.to_string()),
                    64,
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        for (i, region) in regions.iter_mut().enumerate() {
            let root = ((PackedGranuleDomain::TGlobal as u64) << 60) | i as u64;
            let size = crate::runtime::vm::pack_tmemory_size_logical_id(Some(i as u32), 0).unwrap();
            append(
                region,
                root,
                1,
                1,
                false,
                &super::super::test_support::null_root(),
            );
            append(region, size, 1, 2, false, &(4 + i as u64).to_le_bytes());
            let undo = ((PackedGranuleDomain::TMemory as u64) << 60) | (32 + i as u64);
            append(region, undo, 3, 3, true, &vec![0xa0 + i as u8; 256]);
        }
        let expected = legacy(&regions).unwrap();
        let reader = GcPageReader::from_region_views_for_test(
            &regions.iter().map(|r| r.view()).collect::<Vec<_>>(),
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
            let facts = drain(reader.clone(), budget).unwrap();
            assert_eq!(facts.rollbacks(), expected.tmemory_undo_rollbacks);
            assert_eq!(
                facts.nonobjects().facts().sizes,
                expected.tmemory_size_winners
            );
            let roots = &facts.nonobjects().facts().roots;
            assert_eq!(roots.len(), expected.root_winners.len());
            for (actual, old) in roots.iter().zip(&expected.root_winners) {
                assert_eq!(
                    (actual.logical_id, actual.version, &actual.roots),
                    (old.logical_id, old.version, &old.roots)
                );
            }
            for (i, region) in regions.iter().enumerate() {
                let inventory = super::super::control::inventory::PhysicalInventory::scan(
                    &region.view(),
                    i as u32,
                )
                .unwrap();
                let endpoint = inventory
                    .observe_capture_endpoint(&region.view(), 7, None)
                    .unwrap();
                let actual = &facts.endpoints()[&(inventory.scope, 7)];
                assert_eq!(actual.endpoint, endpoint.endpoint);
                assert_eq!(actual.last_committed, endpoint.last_committed);
                assert_eq!(actual.uncommitted_transactions, 1);
                assert_eq!(actual.previous_discharge, endpoint.previous_discharge);
                assert!(facts.frontiers().contains_key(&inventory.scope));
            }
        }
    }
}

#[test]
fn final_observation_never_exposes_partial_or_conflicting_old_facts() {
    let directory = tempfile::tempdir().unwrap();
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("conflict"), 64)
            .unwrap();
    let root = (PackedGranuleDomain::TGlobal as u64) << 60;
    for (version, txid) in [(1, 1), (1, 2), (2, 3)] {
        append(
            &mut region,
            root,
            version,
            txid,
            false,
            &super::super::test_support::null_root(),
        );
    }
    let reader = GcPageReader::from_region_view(&region.view()).unwrap();
    assert!(
        FinalCaptureObservationCursor::new_for_test(reader.clone())
            .unwrap()
            .finish()
            .is_err()
    );
    assert!(legacy(&[region]).is_err());
    for budget in [
        ReadBudget { bytes: 1, work: 1 },
        ReadBudget {
            bytes: u64::MAX,
            work: u64::MAX,
        },
    ] {
        let mut cursor = FinalCaptureObservationCursor::new_for_test(reader.clone()).unwrap();
        for _ in 0..2_000_000 {
            match cursor.step_for_test(budget) {
                Err(_) => break,
                Ok(p) => assert!(!p.done, "old canonical conflict was hidden"),
            }
        }
        assert!(
            cursor.step_for_test(budget).is_err(),
            "failed cursor must stay poisoned"
        );
        assert!(cursor.finish().is_err());
    }
}
