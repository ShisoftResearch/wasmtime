use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::transaction::persist::{
    TxDurableLog, control_initialization::ControlInitializationCursor,
};

fn fixture() -> Result<(
    tempfile::TempDir,
    FileBackedMemoryBlockRegion,
    TransactionRegionRuntime,
)> {
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let native = FileBackedMemoryBlockRegion::create_for_execution_owner(
        &directory.path().join("primary"),
        32,
        runtime.storage_execution_owner()?,
    )?;
    Ok((directory, native, runtime))
}

fn acquire(
    native: &FileBackedMemoryBlockRegion,
    runtime: &TransactionRegionRuntime,
    permit: &PersistentGcRegionPermit,
) -> Result<(GcPageReader, ControlInitializationExclusion)> {
    runtime.set_durable_gc_pending(true)?;
    let session = runtime.begin_capture_session(permit)?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let guard = ControlInitializationExclusion::acquire(session, permit, &reader)?;
    Ok((reader, guard))
}

fn no_native_effects(action: impl FnOnce()) {
    let _measurement = io_measurement::begin();
    action();
    let measured = io_measurement::snapshot();
    assert_eq!(measured.write_attempted_calls, 0);
    assert_eq!(measured.flush_attempted_calls, 0);
    assert_eq!(measured.fence_data_attempted_calls, 0);
    assert_eq!(measured.fence_all_attempted_calls, 0);
}

#[test]
fn initialization_blocks_primary_alias_and_cloned_mapping_until_drop() -> Result<()> {
    let (directory, mut primary, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(
        &directory.path().join("primary"),
        Some(runtime.storage_execution_owner()?),
    )?;
    let mut cloned_mapping = primary.mapping.clone();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let (reader, guard) = acquire(&primary, &runtime, &permit)?;
    let observation = guard.observation(&reader)?;
    for _ in 0..3 {
        guard.validate(&permit, &reader)?;
        observation.validate(&guard, &reader)?;
        no_native_effects(|| {
            assert!(primary.alloc_log_block(7, 0).is_err());
            assert!(alias.refresh_from_image().is_err());
            assert!(cloned_mapping.write(0, &[]).is_err());
            assert!(guard.preparation.bind_primary_file(&mut primary).is_err());
        });
    }
    drop(guard);
    drop(observation);
    alias.refresh_from_image()?;
    cloned_mapping.write(0, &[])?;
    Ok(())
}

#[test]
fn initialization_requires_claim_before_capture_and_failed_acquire_leaks_no_session() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let mut native =
        FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("raw"), 32)?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let _store = runtime.attach_store_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    runtime.set_durable_gc_pending(true)?;
    let reader = GcPageReader::from_region_view(&native.view())?;
    let session = runtime.begin_capture_session(&permit)?;
    assert!(ControlInitializationExclusion::acquire(session, &permit, &reader).is_err());
    // No exclusion was installed by the failed owner preflight.
    native.mapping.write(0, &[])?;
    let owner = runtime.storage_execution_owner()?;
    owner.claim(vec![native.mapping.backing_lifetime_pin()?])?;
    native.bind_execution_owner(Some(owner))?;
    let session = runtime.begin_capture_session(&permit)?;
    let guard = ControlInitializationExclusion::acquire(session, &permit, &reader)?;
    guard.validate(&permit, &reader)?;
    Ok(())
}

#[test]
fn initialization_observation_cannot_authenticate_another_live_capture() -> Result<()> {
    let (_first_directory, mut first, first_runtime) = fixture()?;
    let (_second_directory, mut second, second_runtime) = fixture()?;
    let _first_store = first_runtime.attach_store_for_test();
    let _second_store = second_runtime.attach_store_for_test();
    let first_permit = first_runtime.begin_persistent_gc_for_test()?;
    let second_permit = second_runtime.begin_persistent_gc_for_test()?;
    let (first_reader, first_guard) = acquire(&first, &first_runtime, &first_permit)?;
    let (second_reader, second_guard) = acquire(&second, &second_runtime, &second_permit)?;
    let observation = first_guard.observation(&first_reader)?;
    observation.validate(&first_guard, &first_reader)?;
    assert!(observation.validate(&second_guard, &second_reader).is_err());
    assert!(first_guard.validate(&second_permit, &first_reader).is_err());
    drop(first_guard);
    drop(observation);
    first.mapping.write(0, &[])?;
    no_native_effects(|| assert!(second.mapping.write(0, &[]).is_err()));
    second_guard.validate(&second_permit, &second_reader)?;
    Ok(())
}

#[test]
fn raw_descriptor_must_match_actual_scope_backing_slot_and_operation() -> Result<()> {
    let (_directory, native, runtime) = fixture()?;
    let (_foreign_directory, foreign, _foreign_runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let (reader, guard) = acquire(&native, &runtime, &permit)?;
    let incarnation = native.storage_incarnation()?;
    let scope = crate::runtime::transaction::persist::gc_control::ControlScope {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
    };
    let backing = native.storage_coordination_key()?;
    let foreign_backing = foreign.storage_coordination_key()?;
    let slot = native.control_initialization_slot()?;
    let foreign_slot = foreign.control_initialization_slot()?;
    let operation = slot.native.operation_lock()?;
    let wrong_operation = Arc::new(Mutex::new(()));
    guard.validate_descriptor(scope, &backing, &slot, &operation)?;
    no_native_effects(|| {
        assert!(
            guard
                .validate_descriptor(scope, &backing, &foreign_slot, &operation)
                .is_err()
        );
        assert!(
            guard
                .validate_descriptor(scope, &backing, &slot, &wrong_operation)
                .is_err()
        );
        assert!(
            guard
                .validate_descriptor(scope, &foreign_backing, &slot, &operation)
                .is_err()
        );
        let mut wrong_scope = scope;
        wrong_scope.incarnation_high ^= 1;
        assert!(
            guard
                .validate_descriptor(wrong_scope, &backing, &slot, &operation)
                .is_err()
        );
        wrong_scope = scope;
        wrong_scope.region = 1;
        assert!(
            guard
                .validate_descriptor(wrong_scope, &backing, &slot, &operation)
                .is_err()
        );
    });
    // Refusal did not consume the actual guard or silently normalize a tuple.
    guard.validate_descriptor(scope, &backing, &slot, &operation)?;
    guard.validate(&permit, &reader)?;
    Ok(())
}

#[test]
fn ordinary_issuer_attachment_still_refuses_initialization_capture() -> Result<()> {
    let (_directory, native, runtime) = fixture()?;
    let _store = runtime.attach_store_for_test();
    let permit = runtime.begin_persistent_gc_for_test()?;
    let (reader, guard) = acquire(&native, &runtime, &permit)?;
    let incarnation = native.storage_incarnation()?;
    let scope = crate::runtime::transaction::persist::gc_control::ControlScope {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
    };
    let slot = native.control_initialization_slot()?;
    let operation = slot.native.operation_lock()?;
    let floor = runtime.durable_stream_allocator_floor()?;
    {
        let _held = operation.lock().unwrap();
        assert!(AppendPolicySlot::share_stream_issuer(&[(slot.clone(), scope)], floor).is_err());
    }
    guard.validate(&permit, &reader)?;
    assert_eq!(runtime.durable_stream_allocator_floor()?, floor);
    drop(guard);
    let _held = operation.lock().unwrap();
    AppendPolicySlot::share_stream_issuer(&[(slot, scope)], floor)?;
    Ok(())
}

#[test]
fn raw_initialization_slot_does_not_waive_ordinary_unsealed_refusal() -> Result<()> {
    let (_directory, mut native, _runtime) = fixture()?;
    native.alloc_log_block(GC_CONTROL_STREAM, 0)?;
    assert!(native.append_policy_slot().is_err());
    let raw = native.control_initialization_slot()?;
    assert!(raw.policy()?.is_none());
    assert!(native.append_policy_slot().is_err());
    assert!(raw.lock()?.authority_required);
    Ok(())
}

#[test]
fn initialization_constructor_reads_fixed_headers_independent_of_block_count() -> Result<()> {
    let mut observed = Vec::new();
    for blocks in [32, 512] {
        let directory = tempfile::tempdir()?;
        let runtime = TransactionRegionRuntime::new_for_test();
        let _store = runtime.attach_store_for_test();
        let native = FileBackedMemoryBlockRegion::create_for_execution_owner(
            &directory.path().join("sparse"),
            blocks,
            runtime.storage_execution_owner()?,
        )?;
        let permit = runtime.begin_persistent_gc_for_test()?;
        runtime.set_durable_gc_pending(true)?;
        let session = runtime.begin_capture_session(&permit)?;
        let reader = GcPageReader::from_region_view(&native.view())?;
        let _measurement = io_measurement::begin();
        let guard = ControlInitializationExclusion::acquire(session, &permit, &reader)?;
        let measured = io_measurement::snapshot();
        assert_eq!(measured.write_attempted_calls, 0);
        assert_eq!(measured.flush_attempted_calls, 0);
        observed.push((
            measured.read_successful_calls,
            measured.read_successful_bytes,
        ));
        drop(guard);
    }
    assert!(observed[0].0 > 0);
    assert_eq!(
        observed[0], observed[1],
        "constructor performed a capacity-sized discovery"
    );
    Ok(())
}

fn complete_cursor(
    mut cursor: ControlInitializationCursor,
    permit: &PersistentGcRegionPermit,
) -> Result<ControlInitializationCursor> {
    for _ in 0..100_000 {
        let p = cursor.step(
            permit,
            ReadBudget {
                bytes: 128,
                work: 1,
            },
        )?;
        assert!(p.bytes <= 128 && p.work <= 1);
        if p.done {
            return Ok(cursor);
        }
    }
    bail!("small initialization fixture did not complete within its deterministic bound")
}

#[test]
fn first_capture_without_issuer_completes_then_transfers_same_exclusion() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let _store = runtime.attach_store_for_test();
    let path = directory.path().join("log");
    let owner = runtime.storage_execution_owner()?;
    let mut log = TxDurableLog::create_file_backed_for_execution(&path, 32, None, owner.clone())?;
    let mut alias = FileBackedMemoryBlockRegion::open_with_execution_owner(&path, Some(owner))?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    runtime.set_durable_gc_pending(true)?;
    let cursor = ControlInitializationCursor::begin(&mut log, &runtime, &permit)?;
    no_native_effects(|| assert!(alias.mapping.write(0, &[]).is_err()));
    let cursor = complete_cursor(cursor, &permit)?;
    let _measurement = io_measurement::begin();
    let initialized = cursor.finish(&mut log, &permit)?;
    initialized.preparation.validate()?;
    assert!(alias.mapping.write(0, &[]).is_err());
    let measured = io_measurement::snapshot();
    assert_eq!(measured.write_attempted_calls, 0);
    assert_eq!(measured.flush_attempted_calls, 0);
    assert_eq!(measured.fence_data_attempted_calls, 0);
    assert_eq!(measured.fence_all_attempted_calls, 0);
    drop(initialized);
    alias.refresh_from_image()?;
    Ok(())
}

#[test]
fn runtime_attachment_refusal_preserves_original_cohort_and_enables_no_writer() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let _store = runtime.attach_store_for_test();
    let owner = runtime.storage_execution_owner()?;
    let first = TxDurableLog::create_file_backed_for_execution(
        &directory.path().join("first"),
        32,
        None,
        owner.clone(),
    )?;
    first.bootstrap_publication_allocator(&runtime)?;
    let second_path = directory.path().join("second");
    let mut second =
        TxDurableLog::create_file_backed_for_execution(&second_path, 32, None, owner.clone())?;
    let mut alias =
        FileBackedMemoryBlockRegion::open_with_execution_owner(&second_path, Some(owner))?;
    let permit = runtime.begin_persistent_gc_for_test()?;
    runtime.set_durable_gc_pending(true)?;
    let cursor = complete_cursor(
        ControlInitializationCursor::begin(&mut second, &runtime, &permit)?,
        &permit,
    )?;
    let _measurement = io_measurement::begin();
    let error = cursor.finish(&mut second, &permit).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot change its durable storage cohort")
    );
    let measured = io_measurement::snapshot();
    assert_eq!(measured.write_attempted_calls, 0);
    assert_eq!(measured.flush_attempted_calls, 0);
    assert_eq!(measured.fence_data_attempted_calls, 0);
    assert_eq!(measured.fence_all_attempted_calls, 0);
    // Original runtime authority remains usable; the incompatible new cohort
    // still cannot silently replace it after the failed initialization drops.
    first.bootstrap_publication_allocator(&runtime)?;
    assert!(second.bootstrap_publication_allocator(&runtime).is_err());
    alias.refresh_from_image()?;
    Ok(())
}
