use super::*;
use crate::runtime::transaction::persist::gc_control::{
    ControlBatchAccumulator, ControlBatchId, ControlCarrier, ControlPayload,
};
use crate::runtime::transaction::persist::gc_control_writer::ControlPublicationPlan;
use crate::runtime::vm::block_region::control_reservation::{
    ControlCohortPlan, ControlPlanningRegion, ControlReservationRegion, PendingControlRegistration,
};

fn fixture() -> Result<(tempfile::TempDir, FileBackedMemoryBlockRegion)> {
    let dir = tempfile::tempdir()?;
    let native = FileBackedMemoryBlockRegion::create_for_test(&dir.path().join("capture"), 32)?;
    Ok((dir, native))
}

#[test]
fn capture_read_observation_reuses_exact_capture_with_actual_alias_reader() -> Result<()> {
    let (dir, native) = fixture()?;
    let alias_path = dir.path().join("alias");
    std::fs::hard_link(dir.path().join("capture"), &alias_path)?;
    let alias = FileBackedMemoryBlockRegion::open_for_test(&alias_path)?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let alias_reader = GcPageReader::from_region_view(&alias.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let observation = barrier.read_observation(&reader)?;
    let paired = barrier.read_observation(&alias_reader)?;
    for _ in 0..4 {
        observation.validate(&barrier, &alias_reader)?;
        observation.validate_pair(&paired, &barrier, &alias_reader)?;
        barrier
            .read_observation(&alias_reader)?
            .validate(&barrier, &reader)?;
    }
    // Same incarnation and geometry on a different physical file is insufficient.
    let copy_path = dir.path().join("copied");
    std::fs::copy(dir.path().join("capture"), &copy_path)?;
    let copied = FileBackedMemoryBlockRegion::open_for_test(&copy_path)?;
    let copy_reader = GcPageReader::from_region_view(&copied.view())?;
    assert!(observation.validate(&barrier, &copy_reader).is_err());
    assert!(
        observation
            .validate_pair(&paired, &barrier, &copy_reader)
            .is_err()
    );
    assert!(barrier.read_observation(&copy_reader).is_err());
    Ok(())
}

#[test]
fn capture_read_observation_rejects_fresh_capture_on_unchanged_backing() -> Result<()> {
    let (_dir, native) = fixture()?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let first = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let observation = first.read_observation(&reader)?;
    let revision = first.revision(0)?;
    drop(first);
    let second = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    assert_eq!(second.revision(0)?, revision);
    let current = second.read_observation(&reader)?;
    assert!(
        observation
            .validate_pair(&current, &second, &reader)
            .is_err()
    );
    assert!(
        current
            .validate_pair(&observation, &second, &reader)
            .is_err()
    );
    current.validate_pair(&current, &second, &reader)?;
    let error = observation.validate(&second, &reader).unwrap_err();
    assert!(format!("{error:#}").contains("another capture"));
    second
        .read_observation(&reader)?
        .validate(&second, &reader)?;
    Ok(())
}

#[test]
fn capture_read_observation_checks_live_revision_and_captured_geometry() -> Result<()> {
    let (_dir, native) = fixture()?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let observation = barrier.read_observation(&reader)?;
    let slot = barrier.participants[0].slot.clone();
    // Inject a coordinator authority change without touching storage bytes.
    let original = slot.lock()?.revision;
    slot.lock()?.revision.revision += 1;
    assert!(observation.validate(&barrier, &reader).is_err());
    assert!(barrier.read_observation(&reader).is_err());
    slot.lock()?.revision = original;
    // Corrupt the captured geometry, leaving the actual reader unchanged.
    barrier.participants[0].blocks += 1;
    assert!(observation.validate(&barrier, &reader).is_err());
    assert!(barrier.read_observation(&reader).is_err());
    barrier.participants[0].blocks -= 1;
    observation.validate(&barrier, &reader)?;
    Ok(())
}

#[test]
fn capture_read_observation_file_write_even_same_bytes_ends_read_phase() -> Result<()> {
    let (_dir, mut native) = fixture()?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let observation = barrier.read_observation(&reader)?;
    let bytes = native.read(0, 8)?;
    native.write_for_capture(&barrier.access(0)?, 0, &bytes)?;
    assert_eq!(native.read(0, 8)?, bytes);
    assert!(observation.validate(&barrier, &reader).is_err());
    assert!(barrier.read_observation(&reader).is_err());
    // Ordinary barrier authority remains valid for its separate write phase.
    barrier.validate_reader(&reader)?;
    Ok(())
}

#[test]
fn capture_read_observation_failed_file_write_never_restores_read_phase() -> Result<()> {
    use crate::runtime::vm::block_region::{
        MappingIoFaultKind, MappingIoFaultTiming, inject_mapping_io_fault,
    };
    for timing in [MappingIoFaultTiming::Before, MappingIoFaultTiming::After] {
        let (_dir, mut native) = fixture()?;
        let reader = GcPageReader::from_region_view(&native.view())?;
        let runtime = TransactionRegionRuntime::new_for_test();
        let permit = runtime.begin_persistent_gc_for_test()?;
        let mut barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
        let observation = barrier.read_observation(&reader)?;
        let bytes = native.read(0, 8)?;
        let fault = inject_mapping_io_fault(
            native.storage_coordination_key()?,
            MappingIoFaultKind::Write,
            1,
            timing,
        );
        let error = native
            .write_for_capture(&barrier.access(0)?, 0, &bytes)
            .unwrap_err();
        assert!(format!("{error:#}").contains("injected actual mapping"));
        drop(fault);
        assert!(observation.validate(&barrier, &reader).is_err());
        assert!(barrier.read_observation(&reader).is_err());
        barrier.validate_reader(&reader)?;
    }
    Ok(())
}

#[test]
fn capture_read_observation_dax_scoped_write_uses_same_invalidation() -> Result<()> {
    // Research mapping exercises the real DAX adapter's write_for_capture;
    // this is not a hardware persistence qualification.
    let mut native = DaxPmemBlockRegion::new_for_test(32)?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let observation = barrier.read_observation(&reader)?;
    let bytes = native.read(0, 8)?;
    native.write_for_capture(&barrier.access(0)?, 0, &bytes)?;
    assert!(observation.validate(&barrier, &reader).is_err());
    assert!(barrier.read_observation(&reader).is_err());
    barrier.validate_reader(&reader)?;
    Ok(())
}

#[test]
fn capture_read_observation_control_registration_invalidates_before_any_write() -> Result<()> {
    let (_dir, native) = fixture()?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    let observation = barrier.read_observation(&reader)?;
    let paired = barrier.read_observation(&reader)?;
    let bytes = native.read(0, native.view().bytes_len())?;
    barrier.register_frame_plan_for_test(&native)?;
    assert!(!barrier.identity.preparing.load(Ordering::Acquire));
    assert!(observation.validate(&barrier, &reader).is_err());
    assert!(
        observation
            .validate_pair(&paired, &barrier, &reader)
            .is_err()
    );
    assert!(barrier.read_observation(&reader).is_err());
    barrier.validate_reader(&reader)?;
    assert_eq!(native.read(0, native.view().bytes_len())?, bytes);
    Ok(())
}

// Test-only framing plan: exercise real native registration invalidation,
// not semantic capture completeness or a graph with object referents.
impl CaptureBarrier<'_> {
    pub(crate) fn register_frame_plan_for_test(
        &self,
        native: &FileBackedMemoryBlockRegion,
    ) -> Result<()> {
        let reader = GcPageReader::from_region_view(&native.view())?;
        let scope = self.scopes().next().unwrap();
        let physical = super::super::super::super::recovery::control::PhysicalInventory::scan(
            &native.view(),
            0,
        )?;
        let mut cursor =
            super::super::super::super::recovery::control::attempts::ControlAttemptCursor::default(
            );
        while !cursor.step(&native.view(), &physical, 1024)? {}
        let frontiers = cursor.finish()?.allocation_frontiers(None)?;
        let id = ControlBatchId {
            scope,
            serial: frontiers.next_control_serial,
            nonce: frontiers.next_attempt_nonce,
        };
        let mut batch = ControlBatchAccumulator::new(id)?;
        batch.push(ControlCarrier {
            id,
            ordinal: 1,
            payload: ControlPayload::Table {
                instance: None,
                table: 0,
                element: 0,
                version: 1,
                roots: vec![41],
            },
        })?;
        let (envelope, carriers) = batch.finish()?;
        let publication = ControlPublicationPlan::new(envelope, carriers, &frontiers)?;
        let cohort = Arc::new(ControlCohortPlan::prepare(
            publication,
            &[ControlPlanningRegion {
                view: native.view(),
                region: 0,
                streams: &native.streams,
                entries: &native.block_entries,
                successors: &[],
            }],
        )?);
        let participants = [ControlReservationRegion::File {
            region: 0,
            native,
            successors: &[],
        }];
        let registration = PendingControlRegistration::new(
            cohort,
            reader.clone(),
            &participants,
            &[(scope, self.revision(0)?)],
        )?;
        self.register_control_plan(registration)
    }
}
