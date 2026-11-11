use super::*;
use crate::runtime::transaction::TransactionRegionRuntime;
use crate::runtime::vm::block_region::{
    ControlPhysicalInventory, GC_CARRIER_STREAM, GC_CONTROL_STREAM,
};
use gc_control::*;

fn empty_plan(
    log: &TxDurableLog,
    runtime: &TransactionRegionRuntime,
) -> Result<gc_control_writer::ControlPublicationPlan> {
    let reader = log.gc_page_reader()?;
    let mut regions = Vec::new();
    let mut streams = Vec::new();
    let mut floors = Vec::new();
    let frontier = reader.with_region_view(0, |view| {
        ControlPhysicalInventory::scan(view, 0)?.observe_control_frontiers(view, None)
    })?;
    for region in 0..reader.region_count()? {
        let scope = reader.with_region_view(region, |view| {
            Ok(ControlPhysicalInventory::scan(view, region)?.scope)
        })?;
        regions.push(scope);
        for stream in [GC_CONTROL_STREAM, GC_CARRIER_STREAM] {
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
            forgotten_application_commits: 0,
            scope,
            next_object_id: 100,
            next_stream_id: runtime.durable_stream_allocator_floor()?,
            next_copy_serial: 1,
            next_control_serial: frontier.next_control_serial + 1,
            next_attempt_nonce: frontier.next_attempt_nonce + 1,
            next_gc_epoch: 1,
            application_commits: 0,
        }));
    }
    streams.sort_by_key(|s| (s.scope, s.stream));
    let id = ControlBatchId {
        scope: regions[0],
        serial: frontier.next_control_serial,
        nonce: frontier.next_attempt_nonce,
    };
    let mut batch = ControlBatchAccumulator::new(id)?;
    let payloads = core::iter::once(ControlPayload::CaptureContract(CaptureContract {
        regions,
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
    gc_control_writer::ControlPublicationPlan::new(envelope, carriers, &frontier)
}

#[test]
fn control_publication_actual_two_region_install_and_stale_runtime_rejection() -> Result<()> {
    for change_issuance in [false, true] {
        let directory = tempfile::tempdir()?;
        let paths = [directory.path().join("zero"), directory.path().join("one")];
        let regions = paths
            .iter()
            .map(|path| FileBackedMemoryBlockRegion::create_for_test(path, 32))
            .collect::<Result<Vec<_>>>()?;
        let backend =
            MultiRegionDurableLogBackend::from_opened_file_backed_regions_for_test(regions)?;
        let mut log = TxDurableLog::with_backend(backend);
        let runtime = TransactionRegionRuntime::new_for_test();
        let _store = runtime.attach_store_for_test();
        log.bootstrap_publication_allocator(&runtime)?;
        let before = log.storage.publication_bootstrap_regions()?;
        let slots = before
            .iter()
            .map(|r| r.coordinator_slot().clone())
            .collect::<Vec<_>>();
        assert!(slots.iter().all(|slot| slot.policy().unwrap().is_none()));
        let permit = runtime.begin_durable_gc_for_test()?;
        runtime.set_durable_gc_pending(true)?;
        let plan = empty_plan(&log, &runtime)?;
        let expected = plan.envelope().clone();
        let mut preparation =
            log.begin_control_preparation(&permit, runtime.begin_capture_session(&permit)?)?;
        let mut barrier = Some(preparation.into_capture(&permit)?);
        let mut reservation =
            Some(log.reserve_control_publication(&mut barrier, plan, &BTreeMap::new())?);
        loop {
            if log.publish_control_step(reservation.as_mut().unwrap())?
                == ControlPublicationProgress::Written
            {
                break;
            }
        }
        let mut verified = Some(ControlReservation::verify_finish(&mut reservation)?);
        let mut installed = Some(
            crate::runtime::vm::block_region::VerifiedControlPublication::prepare_install(
                &mut verified,
                log.storage.control_writers()?,
            )?,
        );
        let revisions = installed.as_ref().unwrap().projected_revisions().to_vec();
        let prepared_runtime = runtime.prepare_control_runtime_authority(
            installed.as_ref().unwrap().session()?,
            installed.as_ref().unwrap().selected(),
            revisions.clone(),
        )?;
        let previous_authority = if change_issuance {
            runtime.replace_publication_authority_for_test(Some(revisions.clone()))?
        } else {
            None
        };
        let mut local_installed = false;
        let result = crate::runtime::vm::block_region::PreparedControlInstall::commit_with_runtime(
            &mut installed,
            prepared_runtime,
            || {
                local_installed = true;
            },
        );
        if change_issuance {
            assert!(result.is_err());
            assert!(!local_installed);
            for slot in &slots {
                assert!(slot.policy()?.is_none());
                assert_eq!(slot.revision()?.revision, 0);
            }
            runtime.replace_publication_authority_for_test(previous_authority)?;
            let native = installed.as_ref().unwrap();
            let prepared_runtime = runtime.prepare_control_runtime_authority(
                native.session()?,
                native.selected(),
                native.projected_revisions().to_vec(),
            )?;
            crate::runtime::vm::block_region::PreparedControlInstall::commit_with_runtime(
                &mut installed,
                prepared_runtime,
                || {
                    local_installed = true;
                },
            )?;
        } else {
            result?;
        }
        {
            drop(installed);
            assert!(local_installed);
            for slot in &slots {
                assert_eq!(slot.policy()?.unwrap().selected().envelope(), &expected);
            }
            runtime.validate_durable_stream_authority(
                Some(runtime.durable_stream_allocator_floor()?),
                &revisions,
            )?;
            runtime.set_durable_gc_pending(false)?;
            drop(permit);
            log.bootstrap_publication_allocator(&runtime)?;
            let _user = runtime.begin_user_transaction_region()?;
        }
    }
    Ok(())
}
