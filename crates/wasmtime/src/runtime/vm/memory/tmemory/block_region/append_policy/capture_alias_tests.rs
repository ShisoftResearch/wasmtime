//! Cross-handle capture checks use actual file identity, not copied incarnation
//! bytes. These cover existing tails as well as allocator entry points.
use super::*;
use crate::runtime::transaction::TransactionRegionRuntime;
use crate::runtime::transaction::persist::GcPageReader;

fn record(value: i32) -> Result<Vec<u8>> {
    let body = crate::runtime::transaction::encode_object_record_for_test(
        41,
        1,
        TypeLayoutId::DEFAULT_STRUCT.get(),
        &ObjectPayload::Struct(vec![crate::runtime::transaction::ObjectValue::I32(value)]),
    )?;
    TMemory::encode_publication_data_record(
        pack_object_granule_id(PackedGranuleDomain::TStruct, 41)?,
        1,
        PackedGranuleDomain::TStruct as u16,
        TypeLayoutId::DEFAULT_STRUCT.get(),
        &body,
    )
}

#[test]
fn capture_alias_blocks_existing_tail_and_raw_write_then_clean_drop_releases() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("original");
    let alias_path = directory.path().join("hard-link");
    let mut original = FileBackedMemoryBlockRegion::create_for_test(&path, 32)?;
    let cursor = original.stream_cursor(0x4000_0007);
    let location = original.append_data_record(cursor, &record(17)?)?;
    original.flush_data_chunk(location.chunk_start_block)?;
    original.fence()?;
    std::fs::hard_link(&path, &alias_path)?;
    let mut alias = FileBackedMemoryBlockRegion::open_for_test(&alias_path)?;
    let reader = GcPageReader::from_region_view(&original.view())?;
    let alias_reader = GcPageReader::from_region_view(&alias.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    barrier.validate_reader(&alias_reader)?;
    let before = alias.read(0, alias.view().bytes_len())?;
    {
        let _measurement = io_measurement::begin();
        let cursor = alias.stream_cursor(0x4000_0007);
        assert!(alias.append_data_record(cursor, &record(29)?).is_err());
        assert!(alias.alloc_log_block(8, 0).is_err());
        assert!(alias.refresh_from_image().is_err());
        // Even a byte-for-byte write must not bypass the capture capability.
        assert!(alias.write(0, &before[..8]).is_err());
        let observed = io_measurement::snapshot();
        assert_eq!(observed.write_attempted_calls, 0);
        assert_eq!(observed.flush_attempted_calls, 0);
        assert_eq!(observed.fence_all_attempted_calls, 0);
        assert_eq!(observed.fence_data_attempted_calls, 0);
    }
    assert_eq!(alias.read(0, alias.view().bytes_len())?, before);
    drop(barrier);
    // A capture that prepared no bytes is reversible without quarantine.
    alias.refresh_from_image()?;
    let cursor = alias.stream_cursor(0x4000_0007);
    alias.append_data_record(cursor, &record(31)?)?;
    Ok(())
}

#[test]
fn capture_rejects_copied_image_reader_despite_identical_incarnation() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("original");
    let copy_path = directory.path().join("copy");
    let original = FileBackedMemoryBlockRegion::create_for_test(&path, 32)?;
    original.flush(0, original.view().bytes_len())?;
    original.fence()?;
    std::fs::copy(&path, &copy_path)?;
    let copied = FileBackedMemoryBlockRegion::open_for_test(&copy_path)?;
    assert_eq!(
        original.storage_incarnation()?,
        copied.storage_incarnation()?
    );
    let reader = GcPageReader::from_region_view(&original.view())?;
    let copied_reader = GcPageReader::from_region_view(&copied.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let barrier = CaptureBarrier::acquire(&runtime, &permit, &reader)?;
    assert!(barrier.validate_reader(&copied_reader).is_err());
    Ok(())
}

#[test]
fn capture_foreign_runtime_permit_failure_does_not_leave_exclusion() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut region =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("region"), 32)?;
    let reader = GcPageReader::from_region_view(&region.view())?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let other = TransactionRegionRuntime::new_for_test();
    let permit = other.begin_persistent_gc_for_test()?;
    assert!(CaptureBarrier::acquire(&runtime, &permit, &reader).is_err());
    let cursor = region.stream_cursor(0x4000_0007);
    region.append_data_record(cursor, &record(43)?)?;
    Ok(())
}
