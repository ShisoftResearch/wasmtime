use super::*;
use crate::runtime::transaction::persist_region_set::MultiRegionDurableLogBackend;
use crate::runtime::vm::block_region::{FileBackedMemoryBlockRegion, io_measurement};

#[test]
fn partial_primary_binding_failure_releases_the_entire_captured_cohort() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let runtime = TransactionRegionRuntime::new_for_test();
    let _store = runtime.attach_store_for_test();
    let owner = runtime.storage_execution_owner()?;
    let paths = [
        directory.path().join("first"),
        directory.path().join("second"),
    ];
    let mut backends = Vec::new();
    let mut aliases = Vec::new();
    for path in &paths {
        let region =
            FileBackedMemoryBlockRegion::create_for_execution_owner(path, 32, owner.clone())?;
        aliases.push(FileBackedMemoryBlockRegion::open_with_execution_owner(
            path,
            Some(owner.clone()),
        )?);
        backends.push(bind_region_allocator_lock(region, None)?);
    }
    let mut log =
        TxDurableLog::with_backend(MultiRegionDurableLogBackend::from_bound_regions(backends)?);
    let permit = runtime.begin_persistent_gc_for_test()?;
    runtime.set_durable_gc_pending(true)?;
    let images = paths
        .iter()
        .map(std::fs::read)
        .collect::<std::io::Result<Vec<_>>>()?;
    let measurement = io_measurement::begin();
    let mut initializing = ControlInitializationCursor::begin(&mut log, &runtime, &permit)?;
    let mut complete = false;
    for _ in 0..1_000_000 {
        let p = initializing.step(&permit, ReadBudget { bytes: 56, work: 3 })?;
        let (unbounded, _) = initializing.take_unbounded_selection_progress();
        assert!(p.bytes <= 56 && p.work <= 3);
        assert!(p.done || p.bytes > 0 || p.work > 0 || unbounded > 0);
        if p.done {
            complete = true;
            break;
        }
    }
    ensure!(
        complete,
        "finite two-region initialization did not complete"
    );
    let error = initializing
        .finish_with_binder(&mut log, &permit, |log, preparation| {
            let ControlRegionWriter::File(native) = log.storage.control_writer(0)? else {
                bail!("test requires a real file-backed primary");
            };
            preparation.bind_primary_file(native)?;
            // This is the actual native error after the first backing acquired its
            // primary binding. The second captured backing is still unbound.
            preparation.bind_primary_file(native)
        })
        .unwrap_err();
    assert!(format!("{error:#}").contains("already has a primary writer binding"));
    let seen = io_measurement::snapshot();
    drop(measurement);
    assert_eq!(seen.write_attempted_calls, 0);
    assert_eq!(seen.flush_attempted_calls, 0);
    assert_eq!(
        seen.fence_data_attempted_calls + seen.fence_all_attempted_calls,
        0
    );
    for (path, before) in paths.iter().zip(images) {
        assert_eq!(std::fs::read(path)?, before);
    }
    // Probe both actual native aliases AFTER the zero-I/O assertions. Neither
    // the partially bound primary nor the untouched cohort member stays held.
    for (i, alias) in aliases.iter_mut().enumerate() {
        alias.alloc_log_block(80 + i as u32, 0)?;
    }
    runtime.set_durable_gc_pending(false)?;
    drop(permit);
    drop(runtime.begin_user_transaction_region()?);
    Ok(())
}
