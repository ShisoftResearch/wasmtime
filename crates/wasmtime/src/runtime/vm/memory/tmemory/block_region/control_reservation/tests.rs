use super::*;
use crate::runtime::transaction::persist::gc_control::{
    ControlBatchAccumulator, ControlBatchId, ControlCarrier, ControlPayload,
};

fn publication(region: &FileBackedMemoryBlockRegion, roots: usize) -> ControlPublicationPlan {
    let inc = region.storage_incarnation().unwrap();
    let scope = ControlScope {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
    };
    let physical =
        super::super::super::recovery::control::PhysicalInventory::scan(&region.view(), 0).unwrap();
    let mut cursor =
        super::super::super::recovery::control::attempts::ControlAttemptCursor::default();
    while !cursor.step(&region.view(), &physical, 1024).unwrap() {}
    let policy = region.raw_append_policy_slot().unwrap().policy().unwrap();
    let frontiers = cursor
        .finish()
        .unwrap()
        .allocation_frontiers(policy.as_deref().map(|p| p.selected()))
        .unwrap();
    let id = ControlBatchId {
        scope,
        serial: frontiers.next_control_serial,
        nonce: frontiers.next_attempt_nonce,
    };
    let mut batch = ControlBatchAccumulator::new(id).unwrap();
    batch
        .push(ControlCarrier {
            id,
            ordinal: 1,
            payload: ControlPayload::Table {
                instance: None,
                table: 0,
                element: 0,
                version: 1,
                roots: (0..roots as u64).collect(),
            },
        })
        .unwrap();
    let (envelope, carriers) = batch.finish().unwrap();
    ControlPublicationPlan::new(envelope, carriers, &frontiers).unwrap()
}
fn fixture() -> (tempfile::TempDir, FileBackedMemoryBlockRegion) {
    let directory = tempfile::tempdir().unwrap();
    let region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("reservation"), 16)
            .unwrap();
    (directory, region)
}
fn prepare(
    region: &FileBackedMemoryBlockRegion,
    plan: &ControlPublicationPlan,
) -> Result<ControlRegionPlan> {
    ControlRegionPlan::prepare(
        &region.view(),
        0,
        &region.streams,
        &region.block_entries,
        plan,
        &[],
    )
}
fn no_io(action: impl FnOnce()) {
    let _run = io_measurement::begin();
    action();
    let s = io_measurement::snapshot();
    assert_eq!(s.write_attempted_calls, 0);
    assert_eq!(s.flush_attempted_calls, 0);
    assert_eq!(s.fence_data_attempted_calls, 0);
    assert_eq!(s.fence_all_attempted_calls, 0);
}
fn free(region: &FileBackedMemoryBlockRegion) -> usize {
    region
        .block_metas
        .iter()
        .filter(|m| m.state().unwrap() == BlockState::Free)
        .count()
}

#[test]
fn control_reservation_geometry_plans_complete_fresh_carrier_seal_without_mutation() {
    let (_directory, region) = fixture();
    let plan = publication(&region, 1);
    let before = region.read(0, region.view().bytes_len()).unwrap();
    no_io(|| {
        let geometry = prepare(&region, &plan).unwrap();
        assert_eq!(geometry.record_count(), 2);
        assert_eq!(geometry.claimed_blocks(), 4);
        for (i, a) in geometry.claims().iter().enumerate() {
            assert_eq!(a.generation(), 0);
            for b in &geometry.claims()[i + 1..] {
                assert!(a.start() + a.blocks() <= b.start() || b.start() + b.blocks() <= a.start());
            }
        }
    });
    assert_eq!(region.read(0, region.view().bytes_len()).unwrap(), before);
}

#[test]
fn control_reservation_geometry_actual_file_one_block_short_fails_before_preparation() {
    let (_directory, mut region) = fixture();
    let n = free(&region);
    assert!(n >= 4);
    for sequence in 0..n - 3 {
        region
            .alloc_data_chunk(0x4000_0003, sequence as u32, 64)
            .unwrap();
    }
    region.flush(0, region.view().bytes_len()).unwrap();
    region.fence().unwrap();
    region.refresh_from_image().unwrap();
    let plan = publication(&region, 1);
    let before = region.read(0, region.view().bytes_len()).unwrap();
    let streams = region.streams.clone();
    no_io(|| {
        let error = prepare(&region, &plan).unwrap_err();
        assert!(error.downcast_ref::<ControlSpaceDeficit>().is_some());
    });
    assert_eq!(region.streams, streams);
    assert_eq!(region.read(0, region.view().bytes_len()).unwrap(), before);
}

#[test]
fn control_reservation_geometry_fragmentation_rejects_large_frame_despite_free_block_total() {
    let (_directory, mut region) = fixture();
    let n = free(&region);
    let mut chunks = Vec::new();
    for sequence in 0..n {
        chunks.push(
            region
                .alloc_data_chunk(0x4000_0003, sequence as u32, 64)
                .unwrap(),
        );
    }
    for (index, &chunk) in chunks.iter().enumerate() {
        if index % 2 == 0 {
            region
                .retire_chunk_for_gc(chunk, BlockKind::ObjectData)
                .unwrap();
        }
    }
    region.fence().unwrap();
    region.refresh_from_image().unwrap();
    assert!(
        chunks
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 2 == 0)
            .count()
            >= 2
    );
    let plan = publication(&region, 70_000);
    assert!(plan.records()[0].encoded_data().len() > BLOCK_SIZE);
    no_io(|| {
        let error = prepare(&region, &plan).unwrap_err();
        let deficit = error.downcast_ref::<ControlSpaceDeficit>().unwrap();
        assert_eq!(deficit.required_contiguous_blocks, 2);
    });
}

#[test]
fn control_reservation_geometry_large_frame_and_counter_exhaustion_are_explicit() {
    let (_directory, region) = fixture();
    let large = publication(&region, 70_000);
    let geometry = prepare(&region, &large).unwrap();
    assert_eq!(geometry.claimed_blocks(), 5);
    assert_eq!(geometry.claims()[0].blocks(), 2);
    let mut streams = region.streams.clone();
    streams
        .entry(large.records()[0].data_stream())
        .or_default()
        .next_data_chunk_seq = u32::MAX;
    no_io(|| {
        let error = ControlRegionPlan::prepare(
            &region.view(),
            0,
            &streams,
            &region.block_entries,
            &large,
            &[],
        )
        .unwrap_err();
        assert!(error.downcast_ref::<ControlSpaceDeficit>().is_none());
        assert!(error.to_string().contains("sequence exhausted"));
    });
}

#[test]
fn control_reservation_geometry_nonpublisher_successors_need_no_fake_control_plan() {
    let (_directory, region) = fixture();
    let publication = publication(&region, 1);
    assert!(
        ControlRegionPlan::prepare(
            &region.view(),
            1,
            &region.streams,
            &region.block_entries,
            &publication,
            &[]
        )
        .is_err()
    );
    let requests = [
        ControlSuccessorRequest {
            kind: BlockKind::Log,
            stream: 3,
            sequence: 0,
            data_bytes: 0,
        },
        ControlSuccessorRequest {
            kind: BlockKind::ObjectData,
            stream: 0x4000_0003,
            sequence: 0,
            data_bytes: 64,
        },
        ControlSuccessorRequest {
            kind: BlockKind::LinearUndo,
            stream: 0x8000_0003,
            sequence: 0,
            data_bytes: 64,
        },
    ];
    no_io(|| {
        let geometry = ControlRegionPlan::prepare_successors(
            &region.view(),
            1,
            &region.streams,
            &region.block_entries,
            &requests,
        )
        .unwrap();
        assert_eq!(geometry.scope().region, 1);
        assert_eq!(geometry.record_count(), 0);
        assert_eq!(geometry.claimed_blocks(), 3);
        assert_eq!(geometry.successors.len(), 3);
        assert_eq!(geometry.final_streams[&3].next_log_block_seq, 1);
        assert_eq!(geometry.final_streams[&0x4000_0003].next_data_chunk_seq, 1);
        assert_eq!(geometry.final_streams[&0x8000_0003].next_data_chunk_seq, 1);
    });
}

#[test]
fn control_reservation_geometry_old_authority_stays_allocated_even_with_spare_tail_capacity() {
    let (_directory, region, _selected) = selected_known_fixture();
    let plan = publication(&region, 1);
    let old = region.block_metas.clone();
    no_io(|| {
        let geometry = prepare(&region, &plan).unwrap();
        // Deliberate fresh-tail overhead: never claim old carrier/control spare
        // bytes or count anticipated old-head/history retirement as capacity.
        assert_eq!(geometry.claimed_blocks(), 4);
        for claim in geometry.claims() {
            for block in claim.start()..claim.start() + claim.blocks() {
                assert!(!old[block as usize].is_active_or_sealed().unwrap());
            }
        }
    });
}

#[test]
fn control_reservation_geometry_generation_exhaustion_cannot_wrap() {
    let (_directory, mut region) = fixture();
    let block = region
        .block_metas
        .iter()
        .position(|m| m.state().unwrap() == BlockState::Free)
        .unwrap();
    let mut retired = BlockMeta::active(
        BlockKind::ObjectData,
        TxEntryMeta::MAX_DATA_BLOCK_GENERATION,
        3,
        block as u32,
        1,
    );
    retired.state = BlockState::Retired as u8;
    region.write_block_meta(block, retired).unwrap();
    region.flush_block_meta_range(block, 1).unwrap();
    region.fence().unwrap();
    let plan = publication(&region, 1);
    let before = region.read(0, region.view().bytes_len()).unwrap();
    no_io(|| {
        // An unencodable retired extent is permanently ineligible in every
        // build (the log entry's generation limit, and with offsets also the
        // reference word's); spare eligible extents must still allow the
        // whole reservation to fit.
        let geometry = prepare(&region, &plan).unwrap();
        assert_eq!(geometry.claimed_blocks(), 4);
        for claim in geometry.claims() {
            assert!(
                (block as u32) < claim.start() || (block as u32) >= claim.start() + claim.blocks()
            );
        }
    });
    assert_eq!(region.read(0, region.view().bytes_len()).unwrap(), before);
}

/// The first-fit scan skips a Retired span at the last encodable generation
/// in every build: it can never be reused, so it is not an allocation error.
#[test]
fn reusable_chunk_generation_skips_an_exhausted_retired_span() {
    let max = TxEntryMeta::MAX_DATA_BLOCK_GENERATION;
    let retired = |generation| BlockMeta {
        state: BlockState::Retired as u8,
        ..BlockMeta::active(BlockKind::ObjectData, generation, 3, 0, 1)
    };
    assert_eq!(
        reusable_chunk_generation(&[retired(max)], 0, 1).unwrap(),
        None
    );
    // Below the limit the span is reused at the next generation, unless the
    // offset reference word cannot encode that.
    let below = reusable_chunk_generation(&[retired(max - 1)], 0, 1).unwrap();
    assert!(below.is_none_or(|generation| generation == max));
}

/// The native allocator skips the exhausted span and allocates elsewhere.
#[test]
fn native_chunk_allocation_skips_an_exhausted_retired_span() {
    let (_directory, mut region) = fixture();
    let block = region
        .block_metas
        .iter()
        .position(|m| m.state().unwrap() == BlockState::Free)
        .unwrap();
    let mut retired = BlockMeta::active(
        BlockKind::ObjectData,
        TxEntryMeta::MAX_DATA_BLOCK_GENERATION,
        3,
        block as u32,
        1,
    );
    retired.state = BlockState::Retired as u8;
    region.write_block_meta(block, retired).unwrap();
    region.flush_block_meta_range(block, 1).unwrap();
    region.fence().unwrap();
    region.refresh_from_image().unwrap();
    let chunk = region.alloc_chunk(1).unwrap();
    assert_ne!(chunk.start_block(), block);
    assert_eq!(region.block_metas[block], retired);
}

#[test]
fn control_reservation_geometry_all_regions_fit_before_any_physical_preparation() {
    let (_publisher_directory, publisher) = fixture();
    let (_other_directory, mut other) = fixture();
    let n = free(&other);
    for sequence in 0..n - 1 {
        other
            .alloc_data_chunk(0x4000_0003, sequence as u32, 64)
            .unwrap();
    }
    other.fence().unwrap();
    other.refresh_from_image().unwrap();
    let requests = [
        ControlSuccessorRequest {
            kind: BlockKind::Log,
            stream: 4,
            sequence: 0,
            data_bytes: 0,
        },
        ControlSuccessorRequest {
            kind: BlockKind::ObjectData,
            stream: 0x4000_0004,
            sequence: 0,
            data_bytes: 64,
        },
    ];
    let before_publisher = publisher.read(0, publisher.view().bytes_len()).unwrap();
    let before_other = other.read(0, other.view().bytes_len()).unwrap();
    let plan = publication(&publisher, 1);
    no_io(|| {
        let inputs = [
            ControlPlanningRegion {
                view: publisher.view(),
                region: 0,
                streams: &publisher.streams,
                entries: &publisher.block_entries,
                successors: &[],
            },
            ControlPlanningRegion {
                view: other.view(),
                region: 1,
                streams: &other.streams,
                entries: &other.block_entries,
                successors: &requests,
            },
        ];
        let error = ControlCohortPlan::prepare(plan, &inputs).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<ControlSpaceDeficit>()
                .unwrap()
                .scope
                .region,
            1
        );
    });
    assert_eq!(
        publisher.read(0, publisher.view().bytes_len()).unwrap(),
        before_publisher
    );
    assert_eq!(
        other.read(0, other.view().bytes_len()).unwrap(),
        before_other
    );
}

#[test]
fn control_reservation_geometry_snapshot_detects_same_chunk_and_same_log_block_appends() {
    for log_change in [false, true] {
        let (_directory, mut region) = fixture();
        let data = region.stream_cursor(0x4000_0003);
        let bytes =
            TMemory::encode_publication_data_record(0x1000_0000_0000_002a, 1, 1, 0, &[5; 8])
                .unwrap();
        let at = region.append_data_record(data, &bytes).unwrap();
        let log = region.stream_cursor(3);
        let mut entry = TxLogEntry::new(0x1000_0000_0000_002a, 1, 3, at.data_block, at.data_offset);
        entry
            .set_data_block_generation(region.block_meta(at.data_block).unwrap().generation)
            .unwrap();
        entry.seal_crc32();
        region.append_log_entry(log, entry).unwrap();
        let publication = publication(&region, 1);
        let geometry = prepare(&region, &publication).unwrap();
        geometry
            .validate_snapshot(&region.view(), &region.streams, &region.block_entries)
            .unwrap();
        let metas = region.block_metas.clone();
        let streams = region.streams.clone();
        if log_change {
            region.append_log_entry(log, entry).unwrap();
        } else {
            region.append_data_record(data, &bytes).unwrap();
        }
        assert_eq!(metas, region.block_metas);
        assert_eq!(streams, region.streams);
        no_io(|| {
            assert!(
                geometry
                    .validate_snapshot(&region.view(), &region.streams, &region.block_entries)
                    .is_err()
            );
        });
    }
}

#[test]
fn control_reservation_reserved_free_metadata_is_rejected_before_io() {
    let (_directory, mut region) = fixture();
    let plan = publication(&region, 1);
    // Deliberate corruption: PhysicalInventory skips Free, but reserved metadata
    // must never become a reusable allocation candidate.
    region.write_block_meta(1, BlockMeta::free()).unwrap();
    region.block_entries[1].used = 0;
    let before = region.read(0, region.view().bytes_len()).unwrap();
    no_io(|| {
        let error = prepare(&region, &plan).unwrap_err();
        assert!(error.to_string().contains("reserved metadata"));
    });
    assert_eq!(region.read(0, region.view().bytes_len()).unwrap(), before);
}

#[test]
fn control_reservation_respects_native_used_entries_even_when_metadata_free() {
    let (_directory, mut region) = fixture();
    let plan = publication(&region, 1);
    for (meta, entry) in region.block_metas.iter().zip(&mut region.block_entries) {
        if meta.state().unwrap() == BlockState::Free {
            entry.used = 1;
        }
    }
    let before = region.read(0, region.view().bytes_len()).unwrap();
    no_io(|| {
        let error = prepare(&region, &plan).unwrap_err();
        assert!(error.downcast_ref::<ControlSpaceDeficit>().is_some());
    });
    assert_eq!(region.read(0, region.view().bytes_len()).unwrap(), before);
}

use super::super::append_policy::CaptureBarrier;
use crate::runtime::transaction::TransactionRegionRuntime;
use crate::runtime::transaction::persist::GcPageReader;

#[test]
fn control_reservation_real_barrier_capacity_failure_has_no_effects_and_releases() -> Result<()> {
    let (_directory, mut region) = fixture();
    let n = free(&region);
    for sequence in 0..n - 3 {
        region.alloc_data_chunk(0x4000_0003, sequence as u32, 64)?;
    }
    region.flush(0, region.view().bytes_len())?;
    region.fence()?;
    region.refresh_from_image()?;
    let reader = GcPageReader::from_region_view(&region.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let plan = publication(&region, 1);
    let before = region.read(0, region.view().bytes_len())?;
    no_io(|| {
        let result = ControlReservation::reserve(
            &mut Some(barrier),
            reader,
            plan,
            &[ControlReservationRegion::File {
                region: 0,
                native: &region,
                successors: &[],
            }],
        );
        assert!(matches!(result, Err(ref e) if e.downcast_ref::<ControlSpaceDeficit>().is_some()));
    });
    assert_eq!(region.read(0, region.view().bytes_len())?, before);
    // Failure before preparation must not quarantine an otherwise usable file.
    region.refresh_from_image()?;
    region.alloc_log_block(10, 0)?;
    Ok(())
}

#[test]
fn control_reservation_exact_native_extents_records_and_seal_last() -> Result<()> {
    let (_directory, mut region) = fixture();
    let reader = GcPageReader::from_region_view(&region.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let plan = publication(&region, 1);
    let mut reservation = ControlReservation::reserve(
        &mut Some(barrier),
        reader,
        plan,
        &[ControlReservationRegion::File {
            region: 0,
            native: &region,
            successors: &[],
        }],
    )?;
    no_io(|| {
        assert!(
            reservation
                .append_next_record(ControlRegionWriter::File(&mut region))
                .is_err()
        );
    });
    while let Some((_scope, claim)) = reservation.next_extent() {
        reservation.initialize_next_extent(ControlRegionWriter::File(&mut region))?;
        assert_eq!(
            region.current_block_meta(claim.start)?,
            BlockMeta::active(
                claim.kind,
                claim.generation,
                claim.stream,
                claim.start,
                claim.blocks
            )
        );
    }
    for ordinal in 0..reservation.publication().records().len() {
        let expected = reservation.publication().records()[ordinal]
            .encoded_data()
            .to_vec();
        let receipt = reservation.append_next_record(ControlRegionWriter::File(&mut region))?;
        let entry = receipt.preimage();
        assert_eq!(receipt.entry(), 0);
        assert_eq!(receipt.generation(), 0); // Real initial allocator generation.
        assert_eq!(
            region.read(
                entry.data_block as usize * BLOCK_SIZE + entry.data_offset as usize,
                expected.len()
            )?,
            expected
        );
        let mut seals = super::super::super::recovery::control::ControlSealCursor::default();
        while !seals.step(&region.view(), 0, 32)? {}
        if ordinal + 1 < reservation.publication().records().len() {
            assert!(seals.latest()?.is_none());
        } else {
            let seal = seals
                .latest()?
                .context("last record did not publish seal")?;
            assert_eq!(
                seal.read_envelope(&region.view(), 0)?,
                *reservation.publication().envelope()
            );
        }
    }
    assert!(reservation.next_record_scope().is_none());
    assert_eq!(reservation.records_written(), 2);
    // Physical completion is not semantic installation. Dropping this token
    // must leave shared aliases blocked until real authority recovery resolves.
    drop(reservation);
    no_io(|| {
        assert!(region.alloc_log_block(10, 0).is_err());
        assert!(region.refresh_from_image().is_err());
    });
    Ok(())
}

#[test]
fn control_reservation_all_aliases_excluded_and_unused_drop_is_reversible() -> Result<()> {
    let (directory, mut region) = fixture();
    let mut alias =
        FileBackedMemoryBlockRegion::open_for_test(&directory.path().join("reservation"))?;
    let reader = GcPageReader::from_region_view(&region.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let reservation = ControlReservation::reserve(
        &mut Some(barrier),
        reader,
        publication(&region, 1),
        &[ControlReservationRegion::File {
            region: 0,
            native: &region,
            successors: &[],
        }],
    )?;
    let before = region.read(0, region.view().bytes_len())?;
    no_io(|| {
        assert!(alias.alloc_log_block(12, 0).is_err());
        assert!(alias.grow_to_blocks(17).is_err());
        assert!(alias.refresh_from_image().is_err());
        assert!(alias.write(0, &before[..8]).is_err());
    });
    assert_eq!(region.read(0, region.view().bytes_len())?, before);
    drop(reservation);
    alias.refresh_from_image()?;
    alias.alloc_log_block(12, 0)?;
    // A foreign alias allocation may make this cached allocator stale; normal
    // refresh, not the abandoned token, restores it after a clean release.
    region.refresh_from_image()?;
    Ok(())
}

#[test]
fn control_reservation_wrong_native_backing_rejected_despite_copied_incarnation() -> Result<()> {
    let (directory, region) = fixture();
    region.flush(0, region.view().bytes_len())?;
    region.fence()?;
    let copied_path = directory.path().join("copied");
    std::fs::copy(directory.path().join("reservation"), &copied_path)?;
    let copy = FileBackedMemoryBlockRegion::open_for_test(&copied_path)?;
    assert_eq!(region.storage_incarnation()?, copy.storage_incarnation()?);
    let reader = GcPageReader::from_region_view(&region.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    no_io(|| {
        assert!(
            ControlReservation::reserve(
                &mut Some(barrier),
                reader,
                publication(&region, 1),
                &[ControlReservationRegion::File {
                    region: 0,
                    native: &copy,
                    successors: &[]
                }]
            )
            .is_err()
        );
    });
    Ok(())
}

#[test]
fn control_reservation_rejects_plan_reusing_observed_abandoned_attempt_before_io() -> Result<()> {
    let (_directory, mut region) = fixture();
    let plan = publication(&region, 1);
    let record = &plan.records()[0];
    let cursor = region.stream_cursor(record.data_stream());
    let at = region.append_data_record(cursor, record.encoded_data())?;
    region.flush_data_chunk(at.chunk_start_block)?;
    region.fence()?;
    let lp = record.lp_metadata();
    let mut entry = TxLogEntry::new(
        lp.logical_id(),
        lp.version(),
        lp.tx_meta() & !1,
        at.data_block,
        at.data_offset,
    );
    entry.set_role(lp.role());
    entry.set_data_block_generation(region.block_meta(at.data_block)?.generation)?;
    entry.seal_crc32();
    let cursor = region.stream_cursor(record.stream());
    let log = region.append_log_entry(cursor, entry)?;
    region.flush_log_block(log)?;
    region.fence()?;
    let reader = GcPageReader::from_region_view(&region.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let before = region.read(0, region.view().bytes_len())?;
    no_io(|| {
        let result = ControlReservation::reserve(
            &mut Some(barrier),
            reader,
            plan,
            &[ControlReservationRegion::File {
                region: 0,
                native: &region,
                successors: &[],
            }],
        );
        assert!(matches!(result, Err(ref e) if e.to_string().contains("allocation frontiers")));
    });
    assert_eq!(region.read(0, region.view().bytes_len())?, before);
    Ok(())
}

#[test]
fn control_reservation_real_cohort_nonpublisher_capacity_failure_before_any_preparation()
-> Result<()> {
    let (_directory, [first, mut second], _selected) = selected_two_region_fixture();
    let n = free(&second);
    let payload =
        vec![0; BLOCK_SIZE - size_of::<DataChunkHeader>() - size_of::<TxDataRecordHeader>()];
    let bytes = TMemory::encode_publication_data_record(0x1000_0000_0000_002a, 1, 1, 0, &payload)?;
    assert_eq!(bytes.len() + size_of::<DataChunkHeader>(), BLOCK_SIZE);
    let cursor = second.stream_cursor(0x4000_000f);
    for _ in 0..n - 1 {
        // The real append advances the selected policy's sequence frontier;
        // each complete record occupies exactly one new chunk.
        second.append_data_record(cursor, &bytes)?;
    }
    second.flush(0, second.view().bytes_len())?;
    second.fence()?;
    second.refresh_from_image()?;
    let reader = GcPageReader::from_region_views_for_test(&[first.view(), second.view()])?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let requests = [
        ControlSuccessorRequest {
            kind: BlockKind::Log,
            stream: 16,
            sequence: 0,
            data_bytes: 0,
        },
        ControlSuccessorRequest {
            kind: BlockKind::ObjectData,
            stream: 0x4000_0010,
            sequence: 0,
            data_bytes: 64,
        },
    ];
    let plan = publication(&first, 1);
    let before = [
        first.read(0, first.view().bytes_len())?,
        second.read(0, second.view().bytes_len())?,
    ];
    no_io(|| {
        let result = ControlReservation::reserve(
            &mut Some(barrier),
            reader,
            plan,
            &[
                ControlReservationRegion::File {
                    region: 0,
                    native: &first,
                    successors: &[],
                },
                ControlReservationRegion::File {
                    region: 1,
                    native: &second,
                    successors: &requests,
                },
            ],
        );
        assert!(
            matches!(result, Err(ref e) if e.downcast_ref::<ControlSpaceDeficit>().is_some_and(|d| d.scope.region == 1))
        );
    });
    assert_eq!(first.read(0, first.view().bytes_len())?, before[0]);
    assert_eq!(second.read(0, second.view().bytes_len())?, before[1]);
    Ok(())
}

#[test]
fn control_reservation_nonpublisher_successor_precedes_publisher_carrier_initialization()
-> Result<()> {
    let (_directory, [mut first, mut second], _selected) = selected_two_region_fixture();
    let reader = GcPageReader::from_region_views_for_test(&[first.view(), second.view()])?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let request = [ControlSuccessorRequest {
        kind: BlockKind::Log,
        stream: 16,
        sequence: 0,
        data_bytes: 0,
    }];
    let plan = publication(&first, 1);
    let old = first.block_metas.clone();
    let mut reservation = ControlReservation::reserve(
        &mut Some(barrier),
        reader,
        plan,
        &[
            ControlReservationRegion::File {
                region: 0,
                native: &first,
                successors: &[],
            },
            ControlReservationRegion::File {
                region: 1,
                native: &second,
                successors: &request,
            },
        ],
    )?;
    let (scope, claim) = reservation
        .next_extent()
        .context("missing successor claim")?;
    assert_eq!(scope.region, 1);
    assert_eq!(claim.stream, 16);
    reservation.initialize_next_extent(ControlRegionWriter::File(&mut second))?;
    assert_eq!(first.block_metas, old);
    assert_eq!(second.view().log_block_header(claim.start)?.block_seq, 0);
    assert_eq!(reservation.next_extent().unwrap().0.region, 0);
    while reservation.next_extent().is_some() {
        reservation.initialize_next_extent(ControlRegionWriter::File(&mut first))?;
    }
    assert_eq!(first.streams, reservation.cohort.regions[&0].final_streams);
    assert_eq!(second.streams, reservation.cohort.regions[&1].final_streams);
    Ok(())
}

#[test]
fn control_reservation_exact_lp_fence_precedes_count_exposing_reused_committed_slot() -> Result<()>
{
    let (_directory, mut region, selected) = selected_known_fixture();
    // This fixture returns validated authority without installing writer state.
    // Reserve must observe that same genuine selected policy and refreshed
    // allocation floors; never weaken its installed-head admission check.
    let selected = Arc::new(selected);
    let policy = region.prepare_append_policy(selected.clone(), 0)?;
    region.install_append_policy(policy)?;
    region.refresh_from_image()?;
    let plan = publication(&region, 1);
    let geometry = prepare(&region, &plan)?;
    let placement = geometry.records[0];
    let claim = geometry.claims[placement.log_claim];
    let slot = claim.start as usize * BLOCK_SIZE
        + size_of::<LogBlockHeader>()
        + placement.log_entry as usize * size_of::<TxLogEntry>();
    let old_log = region.streams[&GC_CARRIER_STREAM]
        .current_log_block_start
        .context("fixture lacks a committed carrier log")?;
    let old = region.view().log_block_entry(old_log, 0)?;
    assert!(old.validate_crc32() && old.tx_meta & 1 == 1);
    // Real old committed bytes and their still-valid body. This is reusable
    // space; the new empty header must hide these bytes during initialization.
    region.write(slot, &encode_tx_log_entry(old))?;
    let reader = GcPageReader::from_region_view(&region.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let mut reservation = ControlReservation::reserve(
        &mut Some(barrier),
        reader,
        plan,
        &[ControlReservationRegion::File {
            region: 0,
            native: &region,
            successors: &[],
        }],
    )?;
    while reservation.next_extent().is_some() {
        reservation.initialize_next_extent(ControlRegionWriter::File(&mut region))?;
    }
    assert_eq!(region.log_block_header(claim.start)?.entry_count, 0);
    assert_eq!(
        decode_tx_log_entry(region.read(slot, size_of::<TxLogEntry>())?)?,
        old
    );
    let before = region.read(0, region.view().bytes_len())?;
    let receipt = {
        let _measure = io_measurement::begin();
        let receipt = reservation.append_next_record(ControlRegionWriter::File(&mut region))?;
        let io = io_measurement::snapshot();
        // Distinct data, exact-LP and visible-count durability boundaries.
        assert_eq!(io.flush_successful_calls, 3);
        assert_eq!(io.fence_data_successful_calls, 3);
        assert_eq!(io.fence_all_successful_calls, 0);
        receipt
    };
    assert_eq!(receipt.block(), claim.start);
    assert_eq!(receipt.entry(), placement.log_entry);
    assert_ne!(receipt.preimage(), old);
    let after = region.read(0, region.view().bytes_len())?;
    let header_at = claim.start as usize * BLOCK_SIZE;
    let header_end = header_at + size_of::<LogBlockHeader>();
    let slot_end = slot + size_of::<TxLogEntry>();
    let data = reservation.cohort.regions[&0].claims[placement.data_claim];
    let data_at = data.start as usize * BLOCK_SIZE;
    let data_end = data_at + data.blocks as usize * BLOCK_SIZE;
    let snapshots = tempfile::tempdir()?;
    let recover = |name: &str, bytes: &[u8]| -> Result<()> {
        let path = snapshots.path().join(name);
        std::fs::write(&path, bytes)?;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?
            .sync_all()?;
        let image = FileBackedMemoryBlockRegion::open_for_test(&path)?;
        let reader = GcPageReader::from_region_view(&image.view())?;
        let recovered = ValidatedControlBundle::read_selected(&reader, 0)?
            .context("retained authority disappeared after LP/count cut")?;
        ensure!(
            recovered.id() == selected.id(),
            "LP/count cut selected a different authority"
        );
        Ok(())
    };
    // Independent fsync'ed image cuts mirror the concrete write/fence
    // boundaries. They are not syscall fault injection or byte-tear tests.
    for (name, lp_persisted, count_persisted) in [
        ("data-fenced-old-slot", false, false),
        ("lp-write-old-persists", false, false),
        ("lp-write-new-persists", true, false),
        ("lp-flush", true, false),
        ("lp-fence", true, false),
        ("count-write-old-persists", true, false),
        ("count-write-new-persists", true, true),
        ("count-flush", true, true),
        ("count-fence", true, true),
    ] {
        let mut bytes = before.clone();
        bytes[data_at..data_end].copy_from_slice(&after[data_at..data_end]);
        if lp_persisted {
            bytes[slot..slot_end].copy_from_slice(&after[slot..slot_end]);
        }
        if count_persisted {
            bytes[header_at..header_end].copy_from_slice(&after[header_at..header_end]);
        }
        recover(name, &bytes).with_context(|| format!("legal persistence cut {name}"))?;
    }
    // Negative control: the old implementation's one shared flush/fence
    // allowed this image. A new visible count exposes a real old selected
    // carrier twice; its valid CRC/body must not make that safe or ignorable.
    let mut count_before_lp = before.clone();
    count_before_lp[data_at..data_end].copy_from_slice(&after[data_at..data_end]);
    count_before_lp[header_at..header_end].copy_from_slice(&after[header_at..header_end]);
    assert_eq!(
        decode_tx_log_entry(count_before_lp[slot..slot_end].to_vec())?,
        old
    );
    let error = recover("FAULT-count-before-lp", &count_before_lp).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("duplicate or zero control ordinal"),
        "wrong fault outcome: {error:#}"
    );
    Ok(())
}

#[test]
fn control_reservation_capacity_refusal_retains_owned_session_and_retries_without_recopy()
-> Result<()> {
    let (directory, mut region) = fixture();
    let runtime = TransactionRegionRuntime::new_for_test();
    let _store = runtime.attach_store_for_test();
    region.bind_execution_owner(Some(runtime.storage_execution_owner()?))?;
    let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
        &directory.path().join("reservation"),
        Some(runtime.storage_execution_owner()?),
    )?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    runtime.set_durable_gc_pending(true)?;
    let reader = GcPageReader::from_region_view(&region.view())?;
    let mut preparation =
        PreparationExclusion::acquire(runtime.begin_capture_session(&permit)?, &permit, &reader)?;
    preparation.bind_primary_file(&mut region)?;
    let body = crate::runtime::transaction::encode_object_record_for_test(
        41,
        1,
        TypeLayoutId::DEFAULT_STRUCT.get(),
        &ObjectPayload::Struct(vec![crate::runtime::transaction::ObjectValue::I32(17)]),
    )?;
    let bytes = TMemory::encode_publication_data_record(
        pack_object_granule_id(PackedGranuleDomain::TStruct, 41)?,
        1,
        PackedGranuleDomain::TStruct as u16,
        TypeLayoutId::DEFAULT_STRUCT.get(),
        &body,
    )?;
    let mut copy = region.gc_reserve_copy_extent(u32::try_from(bytes.len())?)?;
    let extent = copy.extent();
    region.gc_write_copy_extent(&mut copy, 0, &bytes)?;
    region.gc_finish_copy_extent(copy)?;
    let mut empty = None;
    for sequence in 0..free(&region) - 3 {
        empty = Some(region.alloc_data_chunk(0x4000_0003, sequence as u32, 64)?);
    }
    region.flush(0, region.view().bytes_len())?;
    region.fence()?;
    region.refresh_from_image()?;
    let plan = publication(&region, 1);
    let mut barrier = Some(preparation.into_capture(&permit)?);
    let revision = barrier.as_ref().unwrap().revision(0)?;
    let before = region.read(0, region.view().bytes_len())?;
    let streams = region.streams.clone();
    no_io(|| {
        let result = ControlReservation::reserve(
            &mut barrier,
            GcPageReader::from_region_view(&region.view()).unwrap(),
            plan,
            &[ControlReservationRegion::File {
                region: 0,
                native: &region,
                successors: &[],
            }],
        );
        assert!(matches!(result, Err(ref e) if e.downcast_ref::<ControlSpaceDeficit>().is_some()));
        assert!(barrier.is_some());
        assert!(alias.refresh_from_image().is_err());
        assert!(alias.alloc_log_block(10, 0).is_err());
    });
    assert_eq!(region.read(0, region.view().bytes_len())?, before);
    assert_eq!(region.streams, streams);
    assert_eq!(barrier.as_ref().unwrap().revision(0)?, revision);
    // A second session cannot replace the retained identity after refusal.
    assert!(runtime.begin_capture_session(&permit).is_err());
    assert!(runtime.set_durable_gc_pending(false).is_err());

    // Test-only maintenance supplies one block of capacity: retire a precisely
    // identified EMPTY chunk, not application/copy evidence. This uses scoped
    // capture I/O, never an ordinary alias or a production permission bypass.
    let empty = empty.unwrap();
    let meta = region.current_block_meta(empty)?;
    let header = region.data_chunk_header(empty)?;
    assert_eq!(meta.chunk_blocks, 1);
    assert_eq!(meta.chunk_start, empty);
    assert_eq!(meta.kind()?, BlockKind::ObjectData);
    assert_eq!(
        header.tail_block_delta as usize * BLOCK_SIZE + header.tail_in_block as usize,
        size_of::<DataChunkHeader>()
    );
    let mut retired = meta;
    retired.state = BlockState::Retired as u8;
    {
        let access = barrier.as_mut().unwrap().access(0)?;
        let offset = region.block_meta_offset(empty as usize)?;
        region.write_for_capture(&access, offset, &retired.as_bytes())?;
        region.flush_for_capture(&access, offset, BlockMeta::BYTE_LEN)?;
        region.fence_for_capture(&access)?;
    }
    region.block_metas[empty as usize] = retired;
    region.block_entries[empty as usize].used = 0;
    region.block_entries[empty as usize].list_num = ListKind::SmallFree as i16;
    let plan = publication(&region, 1);
    let reservation = ControlReservation::reserve(
        &mut barrier,
        GcPageReader::from_region_view(&region.view())?,
        plan,
        &[ControlReservationRegion::File {
            region: 0,
            native: &region,
            successors: &[],
        }],
    )?;
    assert!(barrier.is_none());
    assert_eq!(reservation.records_written(), 0);
    let offset = extent.block as usize * BLOCK_SIZE + extent.offset as usize;
    assert_eq!(region.read(offset, bytes.len())?, bytes);
    assert!(alias.refresh_from_image().is_err());
    drop(reservation);
    // The fixture supplied capacity through a scoped physical metadata write.
    // Dropping after that write correctly quarantines the capture; only the
    // authenticated outcome path may release it, even before record append.
    assert!(alias.refresh_from_image().is_err());
    Ok(())
}

#[cfg(feature = "transaction-address-offset")]
mod offset {
    use super::*;

    // These additional cases exercise the direct codec's smaller generation field;
    // the original test above retains the table allocator's exhaustion assertion.
    #[test]
    fn control_reservation_geometry_all_direct_generations_exhausted_refuses_without_io() {
        use crate::runtime::transaction::direct_address::MAX_DIRECT_GENERATION;
        let (_directory, mut region) = fixture();
        let candidates = region
            .block_metas
            .iter()
            .enumerate()
            .filter_map(|(block, meta)| {
                (meta.state().unwrap() == BlockState::Free).then_some(block)
            })
            .collect::<Vec<_>>();
        assert!(candidates.len() >= 4);
        for &block in &candidates {
            let mut retired = BlockMeta::active(
                BlockKind::ObjectData,
                MAX_DIRECT_GENERATION,
                3,
                block as u32,
                1,
            );
            retired.state = BlockState::Retired as u8;
            region.write_block_meta(block, retired).unwrap();
            region.flush_block_meta_range(block, 1).unwrap();
        }
        region.fence().unwrap();
        let plan = publication(&region, 1);
        let before = region.read(0, region.view().bytes_len()).unwrap();
        let streams = region.streams.clone();
        no_io(|| {
            let error = prepare(&region, &plan).unwrap_err();
            assert!(error.downcast_ref::<ControlSpaceDeficit>().is_some());
        });
        assert_eq!(region.streams, streams);
        assert_eq!(region.read(0, region.view().bytes_len()).unwrap(), before);
        for block in candidates {
            assert_eq!(region.block_metas[block].generation, MAX_DIRECT_GENERATION);
            assert_eq!(
                region.block_metas[block].state().unwrap(),
                BlockState::Retired
            );
        }
    }

    #[test]
    fn control_reservation_geometry_last_direct_generation_is_usable_once_then_excluded() {
        use crate::runtime::transaction::direct_address::MAX_DIRECT_GENERATION;
        let (_directory, mut region) = fixture();
        let block = region
            .block_metas
            .iter()
            .position(|meta| meta.state().unwrap() == BlockState::Free)
            .unwrap();
        let mut retired = BlockMeta::active(
            BlockKind::ObjectData,
            MAX_DIRECT_GENERATION - 1,
            3,
            block as u32,
            1,
        );
        retired.state = BlockState::Retired as u8;
        region.write_block_meta(block, retired).unwrap();
        region.flush_block_meta_range(block, 1).unwrap();
        region.fence().unwrap();
        let plan = publication(&region, 1);
        let before = region.read(0, region.view().bytes_len()).unwrap();
        no_io(|| {
            let geometry = prepare(&region, &plan).unwrap();
            let claim = geometry
                .claims()
                .iter()
                .find(|claim| claim.start() == block as u32)
                .unwrap();
            assert_eq!(claim.blocks(), 1);
            assert_eq!(claim.generation(), MAX_DIRECT_GENERATION);
        });
        assert_eq!(region.read(0, region.view().bytes_len()).unwrap(), before);
        // Model that final claim's subsequent retirement. No generation reset or
        // wrapping claim may be used after the last encodable allocation.
        retired.generation = MAX_DIRECT_GENERATION;
        region.write_block_meta(block, retired).unwrap();
        region.flush_block_meta_range(block, 1).unwrap();
        region.fence().unwrap();
        let before = region.read(0, region.view().bytes_len()).unwrap();
        no_io(|| {
            let geometry = prepare(&region, &plan).unwrap();
            for claim in geometry.claims() {
                assert!(
                    (block as u32) < claim.start()
                        || (block as u32) >= claim.start() + claim.blocks()
                );
                assert!(claim.generation() <= MAX_DIRECT_GENERATION);
            }
        });
        assert_eq!(region.read(0, region.view().bytes_len()).unwrap(), before);
    }
}
