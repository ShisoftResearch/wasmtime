//! Real current-copy source pin outlives GC; optional forgetting must defer.
//! Optional deferral uses actual source registry state, not an injected flag.
use super::*;
use crate::runtime::transaction::SourceKey;
use crate::runtime::transaction::persist::{AutomaticForgetControl, ForgetDeferred, ForgetStart};
use crate::runtime::vm::block_region::{ValidatedControlBundle, io_measurement};

#[test]
fn automatic_forget_defers_live_current_copy_pin_without_failing_gc_completion() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("pinned-current-copy");
    let runtime = TransactionRegionRuntime::default();
    let _attachment = runtime.attach_store();
    let mut log = TxDurableLog::create_file_backed_for_execution(
        &path,
        128,
        None,
        runtime.storage_execution_owner()?,
    )?;
    seed(&mut log)?;
    let mut objects = install(&mut log, &runtime)?;
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    let certificate = prior_copy(&mut log, &runtime, &mut objects, &permit)?;
    drop(permit);
    runtime.set_durable_gc_pending(false)?;
    let address = certificate.replacement;
    let key = log
        .gc_page_reader()?
        .with_region_view(address.region, |view| {
            let meta = view.block_meta(address.chunk)?;
            assert!(meta.is_active_or_sealed()?);
            assert_eq!(meta.generation, address.generation);
            Ok(SourceKey {
                incarnation_high: address.incarnation_high,
                incarnation_low: address.incarnation_low,
                region: address.region,
                chunk: address.chunk,
                span_blocks: meta.chunk_blocks,
                generation: address.generation,
            })
        })?;
    let user = runtime.begin_user_transaction_region()?;
    let pin = runtime.acquire_source_lease(key, &user)?;
    drop(user);
    runtime.set_durable_gc_pending(true)?;
    let permit = runtime.begin_durable_gc_for_test()?;
    let mut preparation = PreparedControlCapture::begin(&mut log, &runtime, &permit, 2)?;
    let mut ready = false;
    for _ in 0..1000 {
        if preparation
            .step(&mut log, &runtime, &mut objects, 64)?
            .ready
        {
            ready = true;
            break;
        }
    }
    assert!(ready);
    let mut finalizing =
        FinalControlCapture::from_prepared(&mut preparation, &permit, &log.gc_page_reader()?)?;
    ready = false;
    for _ in 0..1000 {
        if finalizing
            .step(
                &mut log,
                &runtime,
                &permit,
                &TransactionConfig::default(),
                runtime.persistent_object_allocation_frontier()?,
                3,
            )?
            .install_ready
        {
            ready = true;
            break;
        }
    }
    assert!(ready);
    let selected = finalizing.verified.as_ref().unwrap().selected();
    let selected_id = selected.id();
    assert!(
        selected.copies().any(|w| *w.certificate() == certificate),
        "pin must protect a still-current certified copy, not a dead source"
    );
    log.install_control_publication(&runtime, &mut finalizing.verified, || {})?;
    let mut retirement = log.prepare_control_retirement(&runtime, &permit)?;
    let mut done = false;
    for _ in 0..1000 {
        let progress = log.retire_control_history_step(&mut retirement, &runtime, &permit, 1)?;
        assert!(
            !progress.blocked,
            "current live copy is protected, not a retirement candidate"
        );
        if progress.done {
            done = true;
            break;
        }
    }
    assert!(done);
    let mut barrier = Some(retirement.into_capture(&permit)?);
    drop(retirement);
    let before = std::fs::read(&path)?;
    {
        let _measurement = io_measurement::begin();
        assert!(matches!(
            AutomaticForgetControl::try_reserve(&log, &mut barrier)?,
            ForgetStart::Deferred(ForgetDeferred::ActiveSourceGuards)
        ));
        let measured = io_measurement::snapshot();
        assert_eq!(measured.write_attempted_calls, 0);
        assert_eq!(measured.flush_attempted_calls, 0);
        assert_eq!(measured.fence_data_attempted_calls, 0);
        assert_eq!(measured.fence_all_attempted_calls, 0);
    }
    assert!(
        barrier.is_some(),
        "optional deferral preserves owned exclusion"
    );
    assert_eq!(std::fs::read(&path)?, before);
    assert_eq!(
        ValidatedControlBundle::read_selected(&log.gc_page_reader()?, 0)?
            .unwrap()
            .id(),
        selected_id
    );
    assert_eq!(runtime.source_lease_usage()?.unwrap().live_leases, 1);
    drop(barrier);
    runtime.set_durable_gc_pending(false)?;
    drop(permit);
    let user = runtime.begin_user_transaction_region()?;
    assert_eq!(
        objects.payload(ObjectId { object_index: 2 })?,
        ObjectPayload::Struct(vec![ObjectValue::I32(72)])
    );
    assert_eq!(runtime.source_lease_usage()?.unwrap().live_leases, 1);
    drop(user);
    drop(pin);
    assert_eq!(runtime.source_lease_usage()?.unwrap().live_leases, 0);
    Ok(())
}
