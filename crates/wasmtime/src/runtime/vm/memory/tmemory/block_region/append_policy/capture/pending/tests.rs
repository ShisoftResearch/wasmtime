use super::*;
use crate::runtime::transaction::persist::{
    TxDurableLog, gc_control::*, gc_control_writer::ControlPublicationPlan,
};

fn plan(log: &TxDurableLog, runtime: &TransactionRegionRuntime) -> Result<ControlPublicationPlan> {
    let reader = log.gc_page_reader()?;
    let frontier = reader.with_region_view(0, |view| {
        PhysicalInventory::scan(view, 0)?.observe_control_frontiers(view, None)
    })?;
    let mut scopes = Vec::new();
    let mut streams = Vec::new();
    let mut floors = Vec::new();
    for region in 0..reader.region_count()? {
        let scope = reader.with_region_view(region, |view| {
            Ok(PhysicalInventory::scan(view, region)?.scope)
        })?;
        scopes.push(scope);
        for stream in [GC_CARRIER_STREAM, GC_CONTROL_STREAM] {
            streams.push(CapturedStream {
                scope,
                stream,
                state: CapturedStreamState::GenesisRetained {
                    first_log: None,
                    next_log_sequence: 0,
                    next_object_data_sequence: 0,
                    next_undo_data_sequence: 0,
                },
            });
        }
        floors.push(ControlPayload::Floors(ControlFloors {
            scope,
            next_object_id: 100,
            next_stream_id: runtime.durable_stream_allocator_floor()?.max(8),
            next_copy_serial: 1,
            next_control_serial: frontier.next_control_serial + 1,
            next_attempt_nonce: frontier.next_attempt_nonce + 1,
            next_gc_epoch: 1,
            application_commits: 0,
            forgotten_application_commits: 0,
        }));
    }
    streams.sort_by_key(|s| (s.scope, s.stream));
    let id = ControlBatchId {
        scope: scopes[0],
        serial: frontier.next_control_serial,
        nonce: frontier.next_attempt_nonce,
    };
    let mut batch = ControlBatchAccumulator::new(id)?;
    let payloads = std::iter::once(ControlPayload::CaptureContract(CaptureContract {
        regions: scopes,
        streams,
        dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
    }))
    .chain(floors);
    for (index, payload) in payloads.enumerate() {
        batch.push(ControlCarrier {
            id,
            ordinal: index as u64 + 1,
            payload,
        })?;
    }
    let (envelope, carriers) = batch.finish()?;
    ControlPublicationPlan::new(envelope, carriers, &frontier)
}
fn research_dax(
    path: &std::path::Path,
    owner: Arc<StorageExecutionOwner>,
    create: bool,
) -> Result<DaxPmemBlockRegion> {
    let mapping = if create {
        FileBackedMapping::new_path_with_execution_owner(
            path.to_path_buf(),
            32 * BLOCK_SIZE,
            Some(owner),
        )?
    } else {
        FileBackedMapping::open_existing_path_with_execution_owner(path.to_path_buf(), Some(owner))?
    };
    mapping.inner.measurement.exclude_dax();
    let mut native = DaxPmemBlockRegion::with_mapping(
        DaxPmemMapping {
            mapping,
            persist: PersistEngine::for_mode(PersistenceMode::ResearchPretendDaxPmem)?,
            require_fsdax: false,
        },
        32,
    )?;
    if create {
        native.initialize_region_image()?;
    } else {
        let header = native.region_header()?;
        native.validate_region_header(header)?;
        native.load_block_meta_table(header)?;
        native.rebuild_state_from_image()?;
    }
    Ok(native)
}
fn pins(paths: &[std::path::PathBuf]) -> Result<Vec<Arc<StorageBackingPin>>> {
    paths
        .iter()
        .map(|path| StorageBackingPin::open_existing(path))
        .collect()
}

#[test]
fn pending_recovery_two_region_research_dax_all_handles_closed_replay_and_allocate() -> Result<()> {
    // Research DAX exercises the real mapped DAX transport without asserting
    // hardware CLWB/power-loss guarantees for an ordinary temporary filesystem.
    for fully_written in [false, true] {
        let dir = tempfile::tempdir()?;
        let paths = vec![dir.path().join("dax0"), dir.path().join("dax1")];
        let runtime = TransactionRegionRuntime::new_for_test();
        let attached = runtime.attach_store_for_test();
        let mut log = TxDurableLog::from_pending_native_regions(
            paths
                .iter()
                .map(|path| {
                    research_dax(path, runtime.storage_execution_owner().unwrap(), true)
                        .map(PendingNativeRegion::Dax)
                })
                .collect::<Result<Vec<_>>>()?,
        )?;
        log.bootstrap_publication_allocator(&runtime)?;
        let expected = plan(&log, &runtime)?;
        let envelope = expected.envelope().clone();
        let permit = runtime.begin_durable_gc_for_test()?;
        runtime.set_durable_gc_pending(true)?;
        let mut preparation =
            log.begin_control_preparation(&permit, runtime.begin_capture_session(&permit)?)?;
        let mut barrier = Some(preparation.into_capture(&permit)?);
        let mut reservation =
            Some(log.reserve_control_publication(&mut barrier, expected, &BTreeMap::new())?);
        if fully_written {
            while reservation.as_ref().unwrap().next_extent().is_some()
                || reservation.as_ref().unwrap().next_record_scope().is_some()
            {
                log.publish_control_step(reservation.as_mut().unwrap())?;
            }
        } else {
            let _fault = inject_mapping_io_fault(
                pins(&paths)?[0].key().clone(),
                MappingIoFaultKind::Write,
                2,
                MappingIoFaultTiming::After,
            );
            assert!(
                log.publish_control_step(reservation.as_mut().unwrap())
                    .is_err()
            );
        }
        drop(reservation);
        drop(barrier);
        drop(preparation);
        drop(permit);
        drop(log);
        drop(attached);
        drop(runtime);
        let runtime_b = TransactionRegionRuntime::new_for_test();
        assert!(
            runtime_b
                .storage_execution_owner()?
                .claim(pins(&paths)?)
                .is_err()
        );
        let adoption =
            lookup_pending_control_cohort(pins(&paths)?)?.expect("registered pending attempt");
        let runtime_a = adoption.runtime().clone();
        let attachment = runtime_a.attach_store_for_pending_recovery(adoption.session())?;
        assert!(
            runtime_a
                .attach_store_for_pending_recovery(adoption.session())
                .is_err()
        );
        let permit = runtime_a.begin_durable_gc_for_test()?;
        let mut recovery = adoption.resume(&permit)?;
        assert!(adoption.resume(&permit).is_err());
        for _ in 0..64 {
            if recovery.run_steps(&permit, 1)? {
                break;
            }
        }
        recovery.verify(&permit)?;
        recovery.install_noop(&permit)?;
        assert_eq!(recovery.installed_selected().unwrap().envelope(), &envelope);
        let birth_floor = recovery.installed_selected().unwrap().birth_floor();
        let mut regions = recovery.take_installed_regions()?;
        drop(recovery);
        drop(adoption);
        runtime_a.set_durable_gc_pending(false)?;
        drop(permit);
        // New user data must allocate outside every previously used control
        // block; reconstructing only stream maps would overwrite those blocks.
        for (region, native) in regions.iter_mut().enumerate() {
            let PendingNativeRegion::Dax(native) = native else {
                unreachable!()
            };
            let stream = birth_floor
                .checked_add(region as u32)
                .expect("fixture stream namespace");
            let bytes = TMemory::encode_publication_data_record(
                0,
                1,
                PackedGranuleDomain::TMemory as u16,
                0,
                &[17; 8],
            )?;
            let cursor = native.stream_cursor(0x4000_0000 | stream);
            let location = native.append_data_record(cursor, &bytes)?;
            native.flush_data_chunk(location.chunk_start_block)?;
            native.fence()?;
            let mut entry = TxLogEntry::new(0, 1, 3, location.data_block, location.data_offset);
            entry.set_data_block_generation(
                native.current_block_meta(location.data_block)?.generation,
            )?;
            entry.seal_crc32();
            let cursor = native.stream_cursor(stream);
            let block = native.append_log_entry(cursor, entry)?;
            native.flush_log_block(block)?;
            native.fence()?;
        }
        let log = TxDurableLog::from_pending_native_regions(regions)?;
        assert_eq!(log.gc_page_reader()?.region_count()?, 2);
        assert!(lookup_pending_control_cohort(pins(&paths)?)?.is_none());
        drop(log);
        let reopened = paths
            .iter()
            .map(|path| {
                research_dax(path, runtime_a.storage_execution_owner().unwrap(), false)
                    .map(PendingNativeRegion::Dax)
            })
            .collect::<Result<Vec<_>>>()?;
        let log = TxDurableLog::from_pending_native_regions(reopened)?;
        let reader = log.gc_page_reader()?;
        assert_eq!(
            ValidatedControlBundle::read_selected(&reader, 0)?
                .unwrap()
                .envelope(),
            &envelope
        );
        for region in 0..2 {
            reader.with_region_view(region, |view| {
                let physical = PhysicalInventory::scan(view, region)?;
                assert_eq!(
                    physical.streams[&birth_floor
                        .checked_add(region)
                        .expect("fixture stream namespace")]
                        .logs
                        .len(),
                    1
                );
                Ok(())
            })?;
        }
        drop(log);
        drop(attachment);
    }
    Ok(())
}

#[test]
fn pending_lookup_exact_fd_cohort_rejects_foreign_missing_and_reordered_backings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = vec![dir.path().join("file0"), dir.path().join("file1")];
    let runtime = TransactionRegionRuntime::new_for_test();
    let attached = runtime.attach_store_for_test();
    let mut log = TxDurableLog::from_pending_native_regions(
        paths
            .iter()
            .map(|path| {
                FileBackedMemoryBlockRegion::create_for_execution_owner(
                    path,
                    32,
                    runtime.storage_execution_owner().unwrap(),
                )
                .map(PendingNativeRegion::File)
            })
            .collect::<Result<Vec<_>>>()?,
    )?;
    log.bootstrap_publication_allocator(&runtime)?;
    let expected = plan(&log, &runtime)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    runtime.set_durable_gc_pending(true)?;
    let mut preparation =
        log.begin_control_preparation(&permit, runtime.begin_capture_session(&permit)?)?;
    let mut barrier = Some(preparation.into_capture(&permit)?);
    let mut reservation =
        log.reserve_control_publication(&mut barrier, expected, &BTreeMap::new())?;
    log.publish_control_step(&mut reservation)?;
    drop(reservation);
    drop(preparation);
    drop(permit);
    drop(log);
    drop(attached);
    drop(runtime);
    assert!(
        lookup_pending_control_cohort(vec![StorageBackingPin::open_existing(&paths[0])?]).is_err()
    );
    assert!(
        lookup_pending_control_cohort(vec![
            StorageBackingPin::open_existing(&paths[1])?,
            StorageBackingPin::open_existing(&paths[0])?
        ])
        .is_err()
    );
    let foreign = dir.path().join("copied-incarnation");
    std::fs::copy(&paths[0], &foreign)?;
    assert!(
        lookup_pending_control_cohort(vec![
            StorageBackingPin::open_existing(&foreign)?,
            StorageBackingPin::open_existing(&paths[1])?
        ])
        .is_err()
    );
    let hard_link = dir.path().join("same-backing");
    std::fs::hard_link(&paths[0], &hard_link)?;
    assert!(
        lookup_pending_control_cohort(vec![
            StorageBackingPin::open_existing(&hard_link)?,
            StorageBackingPin::open_existing(&paths[1])?
        ])?
        .is_some()
    );
    assert!(lookup_pending_control_cohort(pins(&paths)?)?.is_some());
    Ok(())
}
