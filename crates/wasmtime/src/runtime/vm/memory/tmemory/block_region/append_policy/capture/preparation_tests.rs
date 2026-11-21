use super::*;

fn fixture() -> Result<(
    tempfile::TempDir,
    FileBackedMemoryBlockRegion,
    TransactionRegionRuntime,
)> {
    let dir = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let native = FileBackedMemoryBlockRegion::create_for_execution_owner(
        &dir.path().join("primary"),
        32,
        runtime.storage_execution_owner()?,
    )?;
    Ok((dir, native, runtime))
}
fn prepare(
    runtime: &TransactionRegionRuntime,
    permit: &PersistentGcRegionPermit,
    native: &mut FileBackedMemoryBlockRegion,
) -> Result<PreparationExclusion> {
    runtime.set_durable_gc_pending(true)?;
    let session = runtime.begin_capture_session(permit)?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let exclusion = PreparationExclusion::acquire(session, permit, &reader)?;
    exclusion.bind_primary_file(native)?;
    Ok(exclusion)
}
fn no_native_io(action: impl FnOnce()) {
    let _run = io_measurement::begin();
    action();
    let measured = io_measurement::snapshot();
    assert_eq!(measured.write_attempted_calls, 0);
    assert_eq!(measured.flush_attempted_calls, 0);
    assert_eq!(measured.fence_data_attempted_calls, 0);
    assert_eq!(measured.fence_all_attempted_calls, 0);
}

#[test]
fn preparation_same_owner_alias_and_mapping_clone_cannot_mutate_primary_can() -> Result<()> {
    let (dir, mut primary, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
        &dir.path().join("primary"),
        Some(runtime.storage_execution_owner()?),
    )?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    let prep = prepare(&runtime, &permit, &mut primary)?;
    let mut clone = primary.mapping.clone();
    no_native_io(|| {
        assert!(alias.alloc_log_block(7, 0).is_err());
        assert!(alias.refresh_from_image().is_err());
        assert!(alias.mapping.write(0, &[]).is_err());
        assert!(clone.write(0, &[]).is_err());
    });
    let block = primary.alloc_log_block(7, 0)?;
    primary.flush_log_block(block)?;
    primary.fence()?;
    primary.refresh_from_image()?;
    prep.validate()?;
    drop(prep);
    alias.refresh_from_image()?;
    Ok(())
}

#[test]
fn preparation_session_survives_real_permit_gap_and_transfer_revokes_primary() -> Result<()> {
    let (_dir, mut primary, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut prep = prepare(&runtime, &permit, &mut primary)?;
    drop(permit);
    no_native_io(|| {
        assert!(prep.validate().is_err());
        assert!(primary.alloc_log_block(7, 0).is_err());
    });
    assert!(runtime.begin_user_transaction_region_for_test().is_err());
    let resumed = runtime.begin_durable_gc_for_test()?;
    prep.validate()?;
    let barrier = prep.into_capture(&resumed)?;
    no_native_io(|| assert!(primary.alloc_log_block(7, 0).is_err()));
    drop(prep);
    assert!(primary.refresh_from_image().is_err());
    drop(barrier);
    primary.refresh_from_image()?;
    Ok(())
}

#[test]
fn preparation_live_raw_reservation_prevents_transfer_without_releasing_exclusion() -> Result<()> {
    let (dir, mut primary, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
        &dir.path().join("primary"),
        Some(runtime.storage_execution_owner()?),
    )?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    let mut prep = prepare(&runtime, &permit, &mut primary)?;
    let copy = primary.gc_reserve_copy_extent(56)?;
    assert!(prep.into_capture(&permit).is_err());
    prep.validate()?;
    assert!(alias.refresh_from_image().is_err());
    drop(copy);
    let barrier = prep.into_capture(&permit)?;
    assert!(alias.refresh_from_image().is_err());
    drop(barrier);
    primary.refresh_from_image()?;
    Ok(())
}

#[test]
fn preparation_drop_keeps_exclusion_until_abandoned_copy_token_drops() -> Result<()> {
    let (dir, mut primary, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
        &dir.path().join("primary"),
        Some(runtime.storage_execution_owner()?),
    )?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    let prep = prepare(&runtime, &permit, &mut primary)?;
    let copy = primary.gc_reserve_copy_extent(56)?;
    drop(prep);
    no_native_io(|| {
        assert!(alias.refresh_from_image().is_err());
        assert!(primary.alloc_log_block(7, 0).is_err());
    });
    drop(copy);
    primary.refresh_from_image()?;
    alias.refresh_from_image()?;
    Ok(())
}

#[test]
fn preparation_duplicate_primary_binding_same_backing_rejected_without_effects() -> Result<()> {
    let (dir, mut primary, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
        &dir.path().join("primary"),
        Some(runtime.storage_execution_owner()?),
    )?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    let prep = prepare(&runtime, &permit, &mut primary)?;
    let before = alias.read(0, alias.view().bytes_len())?;
    no_native_io(|| {
        assert!(prep.bind_primary_file(&mut alias).is_err());
        assert!(prep.bind_primary_file(&mut primary).is_err());
        assert!(alias.alloc_log_block(7, 0).is_err());
    });
    assert_eq!(alias.read(0, alias.view().bytes_len())?, before);
    // A rejected duplicate must preserve the original grant.
    let block = primary.alloc_log_block(7, 0)?;
    primary.flush_log_block(block)?;
    primary.fence()?;
    drop(prep);
    alias.refresh_from_image()?;
    Ok(())
}

#[cfg(feature = "transaction-gc-offset-moving")]
mod moving_gc {
    use super::*;

    #[test]
    fn preparation_direct_batch_replaces_own_active_guard_with_continuous_pin() -> Result<()> {
        use crate::runtime::transaction::{
            ObjectKind, ObjectPayload, encode_object_record_for_recovery,
        };
        let (dir, mut primary, runtime) = fixture()?;
        let _store = runtime.attach_store_for_test();
        let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
            &dir.path().join("primary"),
            Some(runtime.storage_execution_owner()?),
        )?;
        let permit = runtime.begin_persistent_gc_for_test()?;
        let mut prep = prepare(&runtime, &permit, &mut primary)?;
        let payload = encode_object_record_for_recovery(
            1,
            1,
            ObjectKind::Struct as u16,
            1,
            &ObjectPayload::Struct(vec![]),
        )?;
        let record = crate::runtime::vm::TMemory::encode_publication_data_record(
            (6u64 << 60) | 1,
            1,
            6,
            1,
            &payload,
        )?;
        let cursor =
            primary.stream_cursor(0x4000_0000 | crate::runtime::transaction::GC_COPY_STREAM);
        let mut batch = primary.prepare_direct_records(cursor, &[record.len()])?;
        // General validation still refuses a live mutation, even its own writer.
        assert!(prep.validate().is_err());
        batch.retain_gc_preparation(&prep)?;
        prep.validate()?;
        no_native_io(|| {
            assert!(prep.into_capture(&permit).is_err());
            assert!(alias.refresh_from_image().is_err());
            assert!(alias.alloc_log_block(7, 0).is_err());
        });
        let planned = batch.locations().to_vec();
        let actual = primary.write_direct_records(batch, &[record.clone()])?;
        assert_eq!(actual, planned);
        assert_eq!(
            primary.read(
                actual[0].data_block as usize * BLOCK_SIZE + actual[0].data_offset as usize,
                record.len()
            )?,
            record
        );
        prep.validate()?;
        let barrier = prep.into_capture(&permit)?;
        assert!(alias.refresh_from_image().is_err());
        drop(barrier);
        alias.refresh_from_image()?;
        Ok(())
    }

    #[test]
    fn preparation_batch_release_rejects_foreign_and_overlapping_mutations() -> Result<()> {
        let (_dir, mut primary, runtime) = fixture()?;
        let _store = runtime.attach_store_for_test();
        let permit = runtime.begin_persistent_gc_for_test()?;
        let prep = prepare(&runtime, &permit, &mut primary)?;
        let (_other_dir, mut other, other_runtime) = fixture()?;
        let _other_store = other_runtime.attach_store_for_test();
        let other_permit = other_runtime.begin_persistent_gc_for_test()?;
        let other_prep = prepare(&other_runtime, &other_permit, &mut other)?;
        let mut foreign = Some(other.native_mutation_guard()?);
        no_native_io(|| assert!(prep.release_batch_mutation(&mut foreign).is_err()));
        assert!(foreign.is_some());
        assert!(other_prep.validate().is_err());
        drop(foreign);
        other_prep.validate()?;
        let mut own = Some(primary.native_mutation_guard()?);
        let overlapping = primary.native_mutation_guard()?;
        no_native_io(|| assert!(prep.release_batch_mutation(&mut own).is_err()));
        assert!(own.is_some());
        assert!(prep.validate().is_err());
        drop(overlapping);
        let pin = prep.release_batch_mutation(&mut own)?;
        assert!(own.is_none());
        prep.validate()?;
        drop(pin);
        Ok(())
    }
}
