use super::*;

#[test]
fn mapping_io_fault_before_after_real_operations_and_attempts() -> Result<()> {
    for timing in [MappingIoFaultTiming::Before, MappingIoFaultTiming::After] {
        for kind in [
            MappingIoFaultKind::Write,
            MappingIoFaultKind::Flush,
            MappingIoFaultKind::FenceData,
            MappingIoFaultKind::FenceAll,
        ] {
            let mut mapping = FileBackedMapping::new_temp(8192)?;
            let key = mapping.storage_coordination_key()?;
            let _run = io_measurement::begin();
            let _fault = inject_mapping_io_fault(key, kind, 1, timing);
            let result = match kind {
                MappingIoFaultKind::Write => mapping.write(0, &[71]),
                MappingIoFaultKind::Flush => mapping.flush(0, 1),
                MappingIoFaultKind::FenceData => mapping.fence_data(),
                MappingIoFaultKind::FenceAll => mapping.fence_all(),
            };
            assert!(result.is_err(), "{kind:?} {timing:?}");
            let seen = io_measurement::snapshot();
            let (attempts, successes) = match kind {
                MappingIoFaultKind::Write => {
                    (seen.write_attempted_calls, seen.write_successful_calls)
                }
                MappingIoFaultKind::Flush => {
                    (seen.flush_attempted_calls, seen.flush_successful_calls)
                }
                MappingIoFaultKind::FenceData => (
                    seen.fence_data_attempted_calls,
                    seen.fence_data_successful_calls,
                ),
                MappingIoFaultKind::FenceAll => (
                    seen.fence_all_attempted_calls,
                    seen.fence_all_successful_calls,
                ),
            };
            assert_eq!(attempts, 1);
            assert_eq!(successes, u64::from(timing == MappingIoFaultTiming::After));
            if kind == MappingIoFaultKind::Write {
                assert_eq!(
                    mapping.read(0, 1)?,
                    vec![if timing == MappingIoFaultTiming::After {
                        71
                    } else {
                        0
                    }]
                );
            }
        }
    }
    Ok(())
}
#[test]
fn mapping_io_fault_actual_key_nth_and_guard_restoration() -> Result<()> {
    let mut first = FileBackedMapping::new_temp(8192)?;
    let mut other = FileBackedMapping::new_temp(8192)?;
    let key = first.storage_coordination_key()?;
    let guard = inject_mapping_io_fault(
        key.clone(),
        MappingIoFaultKind::Write,
        2,
        MappingIoFaultTiming::Before,
    );
    other.write(0, &[3])?; // Equal offsets on another actual backing don't count.
    first.flush(0, 1)?; // Nor does another operation on the correct backing.
    first.write(0, &[5])?;
    {
        let _nested = inject_mapping_io_fault(
            key,
            MappingIoFaultKind::Flush,
            1,
            MappingIoFaultTiming::After,
        );
        assert!(first.flush(0, 1).is_err());
    }
    assert!(first.write(0, &[7]).is_err()); // Restores original count of one.
    assert_eq!(first.read(0, 1)?, vec![5]);
    drop(guard);
    first.write(0, &[11])?;
    assert_eq!(first.read(0, 1)?, vec![11]);
    Ok(())
}
