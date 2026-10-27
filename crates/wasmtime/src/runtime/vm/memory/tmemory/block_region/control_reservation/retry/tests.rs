//! Unlinked until shared native I/O routes Initial/Retry modes.
use super::super::verification_tests::{fixture, full_plan, reserve, write_all};
use super::*;

#[derive(Clone, Copy, Debug)]
enum Stage {
    Extent,
    Carrier,
    Seal,
}

#[test]
fn control_retry_actual_file_all_extent_carrier_seal_io_boundaries() -> Result<()> {
    for stage in [Stage::Extent, Stage::Carrier, Stage::Seal] {
        for kind in [
            MappingIoFaultKind::Write,
            MappingIoFaultKind::Flush,
            MappingIoFaultKind::FenceData,
        ] {
            let count = match (stage, kind) {
                (Stage::Extent, _) => 2,
                (_, MappingIoFaultKind::Write) => 4,
                _ => 3,
            };
            for nth in 1..=count {
                for timing in [MappingIoFaultTiming::Before, MappingIoFaultTiming::After] {
                    let (directory, mut native, runtime) = fixture()?;
                    let _store = runtime.attach_store_for_test();
                    let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
                        &directory.path().join("verification"),
                        Some(runtime.storage_execution_owner()?),
                    )?;
                    let plan = full_plan(&native, 100)?;
                    let expected = plan.envelope().clone();
                    let permit = runtime.begin_persistent_gc_for_test()?;
                    let mut reservation = reserve(&mut native, &runtime, &permit, plan)?;
                    if !matches!(stage, Stage::Extent) {
                        while reservation.next_extent().is_some() {
                            reservation
                                .initialize_next_extent(ControlRegionWriter::File(&mut native))?;
                        }
                    }
                    if matches!(stage, Stage::Seal) {
                        while reservation.next_record + 1
                            < reservation.publication().records().len()
                        {
                            reservation
                                .append_next_record(ControlRegionWriter::File(&mut native))?;
                        }
                    }
                    let before_extent = reservation.next_extent;
                    let before_record = reservation.next_record;
                    {
                        let _fault = inject_mapping_io_fault(
                            native.storage_coordination_key()?,
                            kind,
                            nth,
                            timing,
                        );
                        let result = if matches!(stage, Stage::Extent) {
                            reservation
                                .initialize_next_extent(ControlRegionWriter::File(&mut native))
                        } else {
                            reservation
                                .append_next_record(ControlRegionWriter::File(&mut native))
                                .map(|_| ())
                        };
                        assert!(result.is_err(), "{stage:?} {kind:?} #{nth} {timing:?}");
                    }
                    assert!(reservation.failed);
                    assert_eq!(reservation.next_extent, before_extent);
                    assert_eq!(reservation.next_record, before_record);
                    assert!(alias.refresh_from_image().is_err());
                    reservation.retry_current_step(ControlRegionWriter::File(&mut native))?;
                    assert!(!reservation.failed);
                    assert_eq!(
                        reservation.next_extent,
                        before_extent + usize::from(matches!(stage, Stage::Extent))
                    );
                    assert_eq!(
                        reservation.next_record,
                        before_record + usize::from(!matches!(stage, Stage::Extent))
                    );
                    write_all(&mut reservation, &mut native)?;
                    let verified = ControlReservation::verify_finish(&mut Some(reservation))?;
                    assert_eq!(verified.selected().envelope(), &expected);
                }
            }
        }
    }
    Ok(())
}
