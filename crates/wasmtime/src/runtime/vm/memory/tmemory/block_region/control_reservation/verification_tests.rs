use super::*;
use crate::runtime::transaction::persist::{GcPageReader, gc_control::*};
use crate::runtime::transaction::{PersistentGcRegionPermit, TransactionRegionRuntime};

pub(super) fn full_plan(
    native: &FileBackedMemoryBlockRegion,
    object_floor: u64,
) -> Result<ControlPublicationPlan> {
    let inc = native.storage_incarnation()?;
    let scope = ControlScope {
        incarnation_high: inc.high,
        incarnation_low: inc.low,
        region: 0,
    };
    let physical =
        super::super::super::recovery::control::PhysicalInventory::scan(&native.view(), 0)?;
    let mut cursor =
        super::super::super::recovery::control::attempts::ControlAttemptCursor::default();
    while !cursor.step(&native.view(), &physical, 256)? {}
    let frontier = cursor.finish()?.allocation_frontiers(None)?;
    let id = ControlBatchId {
        scope,
        serial: frontier.next_control_serial,
        nonce: frontier.next_attempt_nonce,
    };
    let mut accumulator = ControlBatchAccumulator::new(id)?;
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
    for (ordinal, payload) in [
        ControlPayload::CaptureContract(CaptureContract {
            regions: vec![scope],
            streams: vec![
                genesis(7),
                genesis(GC_CARRIER_STREAM),
                genesis(GC_CONTROL_STREAM),
            ],
            dependencies: CaptureDependencyPolicy::RetainImmutableLayoutsAndPgc,
        }),
        ControlPayload::Floors(ControlFloors {
            forgotten_application_commits: 0,
            scope,
            next_object_id: object_floor,
            next_stream_id: 8,
            next_copy_serial: 1,
            next_control_serial: id.serial + 1,
            next_attempt_nonce: id.nonce + 1,
            next_gc_epoch: 1,
            application_commits: 0,
        }),
    ]
    .into_iter()
    .enumerate()
    {
        accumulator.push(ControlCarrier {
            id,
            ordinal: ordinal as u64 + 1,
            payload,
        })?;
    }
    let (envelope, carriers) = accumulator.finish()?;
    ControlPublicationPlan::new(envelope, carriers, &frontier)
}
pub(super) fn reserve(
    native: &mut FileBackedMemoryBlockRegion,
    runtime: &TransactionRegionRuntime,
    permit: &PersistentGcRegionPermit,
    plan: ControlPublicationPlan,
) -> Result<ControlReservation<'static>> {
    runtime.set_durable_gc_pending(true)?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let mut prep =
        PreparationExclusion::acquire(runtime.begin_capture_session(permit)?, permit, &reader)?;
    prep.bind_primary_file(native)?;
    let barrier = prep.into_capture(permit)?;
    ControlReservation::reserve(
        &mut Some(barrier),
        reader,
        plan,
        &[ControlReservationRegion::File {
            region: 0,
            native,
            successors: &[],
        }],
    )
}
pub(super) fn write_all(
    reservation: &mut ControlReservation<'_>,
    native: &mut FileBackedMemoryBlockRegion,
) -> Result<()> {
    while reservation.next_extent().is_some() {
        reservation.initialize_next_extent(ControlRegionWriter::File(native))?;
    }
    while reservation.next_record_scope().is_some() {
        reservation.append_next_record(ControlRegionWriter::File(native))?;
    }
    Ok(())
}
pub(super) fn fixture() -> Result<(
    tempfile::TempDir,
    FileBackedMemoryBlockRegion,
    TransactionRegionRuntime,
)> {
    let dir = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let native = FileBackedMemoryBlockRegion::create_for_execution_owner(
        &dir.path().join("verification"),
        32,
        runtime.storage_execution_owner()?,
    )?;
    Ok((dir, native, runtime))
}

#[test]
fn control_verified_exact_readback_prepares_all_native_state_without_io() -> Result<()> {
    let (_dir, mut native, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let plan = full_plan(&native, 100)?;
    let expected = plan.envelope().clone();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut reservation = reserve(&mut native, &runtime, &permit, plan)?;
    write_all(&mut reservation, &mut native)?;
    let _run = io_measurement::begin();
    let verified = ControlReservation::verify_finish(&mut Some(reservation))?;
    assert_eq!(verified.selected().envelope(), &expected);
    let prepared = VerifiedControlPublication::prepare_install(
        &mut Some(verified),
        vec![ControlRegionWriter::File(&mut native)],
    )?;
    prepared.session()?.validate()?;
    assert_eq!(prepared.projected_revisions().len(), 1);
    assert_eq!(prepared.projected_revisions()[0].1.revision, 1);
    let observed = io_measurement::snapshot();
    assert_eq!(observed.write_attempted_calls, 0);
    assert_eq!(observed.flush_attempted_calls, 0);
    assert_eq!(observed.fence_all_attempted_calls, 0);
    assert_eq!(observed.fence_data_attempted_calls, 0);
    drop(prepared);
    // Prepared is not installed: dropping it cannot discharge pending writes.
    assert!(native.refresh_from_image().is_err());
    Ok(())
}

#[test]
fn control_verified_lost_ack_rediscovery_needs_no_fabricated_append_receipt() -> Result<()> {
    let (_dir, mut native, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let plan = full_plan(&native, 100)?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut reservation = reserve(&mut native, &runtime, &permit, plan)?;
    write_all(&mut reservation, &mut native)?;
    // Discard the acknowledgement of the real, flushed final append. Physical
    // readback must independently find precisely the reserved final LP.
    reservation.failed = true;
    reservation.next_record -= 1;
    reservation.last_receipt = None;
    reservation.stabilize_final_seal(ControlRegionWriter::File(&mut native))?;
    let verified = ControlReservation::verify_finish(&mut Some(reservation))?;
    assert_eq!(
        verified.selected().floors().next().unwrap().next_object_id,
        100
    );
    Ok(())
}

#[test]
fn control_verified_rejects_same_batch_different_expected_full_envelope() -> Result<()> {
    let (_dir, mut native, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let plan = full_plan(&native, 100)?;
    let other = full_plan(&native, 101)?;
    assert_eq!(plan.id(), other.id());
    assert_ne!(plan.envelope(), other.envelope());
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut reservation = reserve(&mut native, &runtime, &permit, plan)?;
    write_all(&mut reservation, &mut native)?;
    // A forged replacement token is rejected against its registered immutable
    // plan before it can grant any authority.
    let wrong = Arc::new(ControlCohortPlan {
        publication: other,
        regions: BTreeMap::new(),
    });
    reservation.cohort = wrong;
    let mut retained = Some(reservation);
    assert!(ControlReservation::verify_finish(&mut retained).is_err());
    assert!(retained.is_some());
    assert!(native.refresh_from_image().is_err());
    Ok(())
}

#[test]
fn control_verified_rejects_actual_receipt_from_another_appended_record() -> Result<()> {
    let (_dir, mut native, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let plan = full_plan(&native, 100)?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut reservation = reserve(&mut native, &runtime, &permit, plan)?;
    while reservation.next_extent().is_some() {
        reservation.initialize_next_extent(ControlRegionWriter::File(&mut native))?;
    }
    let first = reservation.append_next_record(ControlRegionWriter::File(&mut native))?;
    write_all(&mut reservation, &mut native)?;
    reservation.last_receipt = Some(first);
    let mut retained = Some(reservation);
    assert!(ControlReservation::verify_finish(&mut retained).is_err());
    assert!(retained.is_some());
    assert!(native.refresh_from_image().is_err());
    Ok(())
}

#[test]
fn control_verified_failed_stabilization_keeps_quarantine_until_successful_fence() -> Result<()> {
    let (_dir, mut native, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let plan = full_plan(&native, 100)?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut reservation = reserve(&mut native, &runtime, &permit, plan)?;
    write_all(&mut reservation, &mut native)?;
    reservation.failed = true;
    reservation.next_record -= 1;
    reservation.last_receipt = None;
    for after_flush in [false, true] {
        SEAL_STABILIZE_FAULT.with(|f| f.set(Some(after_flush)));
        let _run = io_measurement::begin();
        assert!(
            reservation
                .stabilize_final_seal(ControlRegionWriter::File(&mut native))
                .is_err()
        );
        assert!(!reservation.seal_stabilized);
        assert!(native.refresh_from_image().is_err());
        let seen = io_measurement::snapshot();
        assert_eq!(seen.write_attempted_calls, 0);
        assert_eq!(seen.flush_attempted_calls, u64::from(after_flush));
        assert_eq!(seen.fence_all_attempted_calls, 0);
    }
    reservation.stabilize_final_seal(ControlRegionWriter::File(&mut native))?;
    ControlReservation::verify_finish(&mut Some(reservation))?;
    Ok(())
}
#[test]
fn control_verified_dirty_visible_final_count_without_stabilization_is_not_durability() -> Result<()>
{
    let (_dir, mut native, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let plan = full_plan(&native, 100)?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut reservation = reserve(&mut native, &runtime, &permit, plan)?;
    write_all(&mut reservation, &mut native)?;
    reservation.failed = true;
    reservation.next_record -= 1;
    reservation.last_receipt = None;
    let mut retained = Some(reservation);
    assert!(ControlReservation::verify_finish(&mut retained).is_err());
    assert!(retained.is_some());
    assert!(native.refresh_from_image().is_err());
    retained
        .as_mut()
        .unwrap()
        .stabilize_final_seal(ControlRegionWriter::File(&mut native))?;
    ControlReservation::verify_finish(&mut retained)?;
    assert!(retained.is_none());
    Ok(())
}

#[test]
fn control_verified_prepare_error_retains_same_verified_barrier_for_retry() -> Result<()> {
    let (_dir, mut native, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let plan = full_plan(&native, 100)?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut reservation = Some(reserve(&mut native, &runtime, &permit, plan)?);
    write_all(reservation.as_mut().unwrap(), &mut native)?;
    let mut verified = Some(ControlReservation::verify_finish(&mut reservation)?);
    assert!(reservation.is_none());
    assert!(VerifiedControlPublication::prepare_install(&mut verified, Vec::new()).is_err());
    assert!(verified.is_some());
    assert!(native.refresh_from_image().is_err());
    let prepared = VerifiedControlPublication::prepare_install(
        &mut verified,
        vec![ControlRegionWriter::File(&mut native)],
    )?;
    assert!(verified.is_none());
    prepared.session()?.validate()?;
    Ok(())
}

#[test]
fn control_verified_prepared_detach_retains_exact_plan_across_gc_calls() -> Result<()> {
    let (_dir, mut native, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let plan = full_plan(&native, 100)?;
    let expected = plan.envelope().clone();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut reservation = Some(reserve(&mut native, &runtime, &permit, plan)?);
    write_all(reservation.as_mut().unwrap(), &mut native)?;
    let mut verified = Some(ControlReservation::verify_finish(&mut reservation)?);
    let prepared = VerifiedControlPublication::prepare_install(
        &mut verified,
        vec![ControlRegionWriter::File(&mut native)],
    )?;
    assert!(verified.is_none());
    verified = Some(prepared.into_verified());
    assert_eq!(
        verified
            .as_ref()
            .unwrap()
            .reservation
            .publication()
            .envelope(),
        &expected
    );
    let before = native.read(0, native.view().bytes_len())?;
    assert!(native.refresh_from_image().is_err());
    drop(permit);
    assert!(runtime.begin_user_transaction_region_for_test().is_err());
    let _resumed = runtime.begin_durable_gc_for_test()?;
    let prepared = VerifiedControlPublication::prepare_install(
        &mut verified,
        vec![ControlRegionWriter::File(&mut native)],
    )?;
    assert_eq!(prepared.selected().envelope(), &expected);
    prepared.session()?.validate()?;
    verified = Some(prepared.into_verified());
    assert_eq!(native.read(0, native.view().bytes_len())?, before);
    assert_eq!(
        verified
            .as_ref()
            .unwrap()
            .reservation
            .publication()
            .envelope(),
        &expected
    );
    Ok(())
}
