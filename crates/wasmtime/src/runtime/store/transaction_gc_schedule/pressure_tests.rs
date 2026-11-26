use super::*;
use crate::{Config, Engine, Instance, Module};
use pressure::SAMPLE_WORK;

const GRAPH: &str = r#"(module
  (type $N (tstruct (field $v (mut i32)) (field $next (mut (tref null $N)))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed")
    (tglobal.set $root (tstruct.new $N (i32.const 10) (tref.null $N))))
  (tfunc (export "write") (param i32)
    (tstruct.set $N $v (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tstruct.set $N $next (tref.cast_write (tglobal.get $root))
      (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "value") (result i32)
    (tstruct.get $N $v (tref.cast_read (tglobal.get $root)))))"#;

fn fixture(blocks: usize) -> Result<(tempfile::TempDir, Store<()>, Instance)> {
    fixture_for_collector(blocks, crate::TransactionPersistentCollector::default())
}
fn fixture_for_collector(
    blocks: usize,
    collector: crate::TransactionPersistentCollector,
) -> Result<(tempfile::TempDir, Store<()>, Instance)> {
    let directory = tempfile::tempdir()?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage_with_collector(
        &module,
        &directory.path().join("memory"),
        &directory.path().join("log"),
        u32::try_from(blocks)?,
        collector,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    Ok((directory, store, instance))
}

fn schedule(watermark: u64) -> TransactionPersistentGcSchedule {
    TransactionPersistentGcSchedule {
        interval_calls: 0,
        pressure_check_calls: 1,
        free_block_watermark: Some(watermark),
        ..Default::default()
    }
}

fn finish_initial(store: &mut Store<()>) -> Result<TransactionPersistentGcStatus> {
    for _ in 0..32 {
        let status = store.poll_transaction_persistent_gc()?;
        ensure!(status.last_error.is_none(), "{status:?}");
        if !status.space.is_empty() {
            return Ok(status);
        }
    }
    bail!("initial pressure observation did not finish")
}

fn exact_geometry(store: &Store<()>) -> Result<Vec<TransactionPersistentGcSpace>> {
    let reader = store.transaction_state().durable_gc_page_reader()?;
    (0..reader.region_count()?)
        .map(|region| {
            reader.with_region_view(region, |view| {
                let mut space = TransactionPersistentGcSpace {
                    region,
                    total_blocks: view.num_blocks() as u64,
                    ..Default::default()
                };
                let mut run = 0;
                for block in 0..view.num_blocks() {
                    let meta = view.block_meta(block as u32)?;
                    if meta.state()? as u8 == 0 && meta.kind()? as u8 != 4 {
                        space.free_blocks += 1;
                        run += 1;
                        space.largest_free_run = space.largest_free_run.max(run);
                    } else {
                        run = 0;
                    }
                }
                Ok(space)
            })
        })
        .collect()
}

#[test]
fn automatic_gc_pressure_initial_batches_defer_without_inventing_capacity() -> Result<()> {
    let (_directory, mut store, instance) = fixture(SAMPLE_WORK * 3 + 17)?;
    store.set_transaction_persistent_gc_schedule(Some(schedule(SAMPLE_WORK as u64)))?;
    assert!(
        !store
            .transaction_persistent_gc_status()
            .transactions_allowed
    );
    let write = instance.get_typed_func::<i32, ()>(&mut store, "write")?;
    let error = write.call(&mut store, 999).unwrap_err();
    assert!(
        error.is::<TransactionPersistentGcBackpressure>(),
        "{error:#}"
    );
    let status = store.transaction_persistent_gc_status();
    assert_eq!(status.sampled_blocks, SAMPLE_WORK as u64);
    assert_eq!(status.application_calls, 0);
    assert!(status.space.is_empty() && !status.transactions_allowed);
    assert_eq!(status.maintenance_calls, 0);
    let status = finish_initial(&mut store)?;
    assert!(status.transactions_allowed && !status.pressure);
    // Long free runs cross batch boundaries; the quiescent result is exact.
    assert_eq!(status.space, exact_geometry(&store)?);
    assert!(
        status
            .space
            .iter()
            .any(|s| s.largest_free_run > SAMPLE_WORK as u64)
    );
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    assert_eq!(value.call(&mut store, ())?, 10);
    Ok(())
}

#[test]
fn automatic_gc_pressure_rolling_batches_finish_during_guest_mutation() -> Result<()> {
    let (_directory, mut store, instance) = fixture(SAMPLE_WORK * 3 + 17)?;
    store.set_transaction_persistent_gc_schedule(Some(schedule(0)))?;
    finish_initial(&mut store)?;
    let write = instance.get_typed_func::<i32, ()>(&mut store, "write")?;
    let mut completions = 0;
    let mut calls_with_partial_sample = 0;
    for value in 0..24 {
        let before = store.transaction_persistent_gc_status();
        write.call(&mut store, value)?;
        let status = store.transaction_persistent_gc_status();
        assert_eq!(status.application_calls, before.application_calls + 1);
        assert!(
            status.transactions_allowed && !status.pressure,
            "{status:?}"
        );
        assert!(status.sampled_blocks - before.sampled_blocks <= SAMPLE_WORK as u64);
        if store
            .inner
            .transaction_gc_schedule
            .pressure_sampler
            .scan
            .is_some()
        {
            calls_with_partial_sample += 1;
        } else {
            completions += 1;
        }
    }
    assert!(calls_with_partial_sample >= 12);
    assert!(completions >= 4, "guest churn restarted the rolling scan");
    assert_eq!(
        store.transaction_persistent_gc_status().maintenance_calls,
        0
    );
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    assert_eq!(value.call(&mut store, ())?, 23);
    Ok(())
}

#[test]
fn automatic_gc_pressure_hold_waits_for_complete_unchanged_observation() -> Result<()> {
    let (_directory, mut store, _instance) = fixture(SAMPLE_WORK * 3 + 17)?;
    store.set_transaction_persistent_gc_schedule(Some(schedule(u64::MAX)))?;
    // This tests the sampler's post-collection state directly, avoiding the
    // asynchronous duration of tracing. The existing tests exercise real GC.
    store.inner.transaction_gc_schedule.status.pressure = true;
    store
        .inner
        .transaction_gc_schedule
        .pressure_sampler
        .after_collection = true;
    let status = finish_initial(&mut store)?;
    assert!(status.pressure && status.pressure_hold && !status.transactions_allowed);
    let geometry = status.space.clone();
    let calls = status.maintenance_calls;
    for _ in 0..12 {
        let status = store.poll_transaction_persistent_gc()?;
        assert!(status.pressure_hold && !status.transactions_allowed);
        assert_eq!(status.space, geometry);
        assert_eq!(status.maintenance_calls, calls);
    }
    // An explicit request overrides the hold, including a pending refresh.
    store
        .inner
        .transaction_gc_schedule
        .pressure_sampler
        .after_collection = true;
    store.request_transaction_persistent_gc()?;
    assert!(
        !store
            .inner
            .transaction_gc_schedule
            .pressure_sampler
            .after_collection
    );
    assert!(!store.transaction_persistent_gc_status().pressure_hold);
    Ok(())
}

#[test]
fn automatic_gc_pressure_failed_batch_discards_partial_observation() -> Result<()> {
    let (_directory, mut store, _instance) = fixture(SAMPLE_WORK * 3 + 17)?;
    store.set_transaction_persistent_gc_schedule(Some(schedule(0)))?;
    let initial = finish_initial(&mut store)?;
    store.poll_transaction_persistent_gc()?;
    assert!(
        store
            .inner
            .transaction_gc_schedule
            .pressure_sampler
            .scan
            .is_some()
    );
    let runtime = store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .unwrap()
        .clone();
    let attachment = runtime.attach_store_for_test();
    let failed = store.poll_transaction_persistent_gc()?;
    assert!(failed.last_error.is_some() && !failed.transactions_allowed);
    assert_eq!(failed.space, initial.space);
    assert!(
        store
            .inner
            .transaction_gc_schedule
            .pressure_sampler
            .scan
            .is_none()
    );
    drop(attachment);
    let mut completed = false;
    for _ in 0..16 {
        let status = store.poll_transaction_persistent_gc()?;
        if status.last_error.is_none() {
            completed = true;
            assert!(status.transactions_allowed);
            break;
        }
        assert!(!status.transactions_allowed);
    }
    assert!(
        completed,
        "fresh observation did not recover sampling failure"
    );
    store.set_transaction_persistent_gc_schedule(Some(schedule(8)))?;
    let attachment = runtime.attach_store_for_test();
    assert!(store.poll_transaction_persistent_gc()?.last_error.is_some());
    drop(attachment);
    let status = store.poll_transaction_persistent_gc()?;
    assert!(status.space.is_empty() && status.last_error.is_some());
    assert!(
        !status.transactions_allowed,
        "initial witness bypassed failure retry"
    );
    assert!(
        !store
            .inner
            .transaction_gc_schedule
            .pressure_sampler
            .initialized
    );
    let mut recovered = false;
    for _ in 0..16 {
        let status = store.poll_transaction_persistent_gc()?;
        if status.last_error.is_none() {
            assert!(status.transactions_allowed && !status.space.is_empty());
            recovered = true;
            break;
        }
        assert!(!status.transactions_allowed);
    }
    assert!(recovered);
    Ok(())
}

#[test]
fn automatic_gc_default_matches_compiled_collector_capabilities() {
    let collector = crate::TransactionPersistentCollector::default();
    let schedule = TransactionPersistentGcSchedule::default();
    assert_eq!(
        schedule.gc.interleave_transactions,
        collector.supports_interleaved_marking()
    );
    assert_eq!(
        schedule.gc.max_slices.is_some(),
        collector.supports_incremental_collection()
    );
}

#[test]
fn automatic_gc_pressure_large_postcollection_refresh_prevents_repeated_collection() -> Result<()> {
    let (_directory, mut store, instance) = fixture(SAMPLE_WORK * 3 + 17)?;
    let mut config = schedule(u64::MAX);
    config.gc.max_slices = crate::TransactionPersistentCollector::default()
        .supports_incremental_collection()
        .then_some(100_000);
    store.set_transaction_persistent_gc_schedule(Some(config))?;
    // Load slows each poll, not their number: bound the maintenance calls and
    // guard only against a poll loop that stops making progress. A bound on
    // total elapsed time failed this test on a loaded host although the
    // scheduler was progressing (the pressured cycle is one long poll).
    let mut last_progress = Instant::now();
    let mut pending_maintenance = None;
    let mut saw_refresh = false;
    loop {
        let before = store.transaction_persistent_gc_status();
        let status = store.poll_transaction_persistent_gc()?;
        if (status.maintenance_calls, status.sampled_blocks)
            != (before.maintenance_calls, before.sampled_blocks)
        {
            last_progress = Instant::now();
        }
        ensure!(status.last_error.is_none(), "{status:?}");
        assert_eq!(status.application_calls, 0);
        assert!(status.completed_cycles <= 1, "{status:?}");
        if let Some(calls) = pending_maintenance {
            assert_eq!(status.maintenance_calls, calls, "collected during refresh");
        }
        if store
            .inner
            .transaction_gc_schedule
            .pressure_sampler
            .after_collection
        {
            saw_refresh = true;
            pending_maintenance = Some(status.maintenance_calls);
            assert!(!status.transactions_allowed && !status.pressure_hold);
        }
        // The invocation that completes GC can also start a refresh batch.
        assert!(status.sampled_blocks - before.sampled_blocks <= 2 * SAMPLE_WORK as u64);
        if status.pressure_hold {
            assert_eq!(status.completed_cycles, 1);
            assert!(saw_refresh);
            assert_eq!(status.space, exact_geometry(&store)?);
            break;
        }
        ensure!(
            status.maintenance_calls <= 4096,
            "refresh did not converge: {status:?}"
        );
        ensure!(
            last_progress.elapsed().as_secs() < 300,
            "refresh stalled: {status:?}"
        );
        std::thread::yield_now();
    }
    let write = instance.get_typed_func::<i32, ()>(&mut store, "write")?;
    let error = write.call(&mut store, 999).unwrap_err();
    assert!(
        error.is::<TransactionPersistentGcBackpressure>(),
        "{error:#}"
    );
    assert_eq!(
        store.transaction_persistent_gc_status().application_calls,
        0
    );
    Ok(())
}

#[test]
fn automatic_gc_pressure_initial_headroom_witness_admits_without_partial_geometry() -> Result<()> {
    let (_directory, mut store, instance) = fixture(SAMPLE_WORK * 3 + 17)?;
    store.set_transaction_persistent_gc_schedule(Some(schedule(8)))?;
    let write = instance.get_typed_func::<i32, ()>(&mut store, "write")?;
    write.call(&mut store, 77)?;
    let status = store.transaction_persistent_gc_status();
    assert_eq!(status.sampled_blocks, SAMPLE_WORK as u64);
    assert_eq!(status.application_calls, 1);
    assert_eq!(status.deferred_calls, 0);
    assert!(status.transactions_allowed && !status.pressure);
    assert!(status.space.is_empty(), "published incomplete geometry");
    assert!(
        store
            .inner
            .transaction_gc_schedule
            .pressure_sampler
            .scan
            .is_some()
    );
    let status = finish_initial(&mut store)?;
    assert!(!status.space.is_empty() && status.transactions_allowed);
    // A high watermark has no positive witness, including u64::MAX without
    // overflowing floor+1. The next guest write must not execute.
    store.set_transaction_persistent_gc_schedule(Some(schedule(u64::MAX)))?;
    let error = write.call(&mut store, 999).unwrap_err();
    assert!(
        error.is::<TransactionPersistentGcBackpressure>(),
        "{error:#}"
    );
    assert_eq!(
        store.transaction_persistent_gc_status().application_calls,
        0
    );
    store.set_transaction_persistent_gc_schedule(Some(schedule(8)))?;
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    assert_eq!(value.call(&mut store, ())?, 77);
    Ok(())
}

// This test specifically requires a GC invocation that returns unfinished.
#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel"
))]
#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn automatic_gc_pressure_rolling_sample_progresses_across_gc_ticks() -> Result<()> {
    let blocks = SAMPLE_WORK * 3 + 17;
    let (_directory, mut store, instance) = fixture(blocks)?;
    let mut config = schedule(8);
    config.interval_calls = 1;
    config.gc.max_slices = Some(1);
    store.set_transaction_persistent_gc_schedule(Some(config))?;
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    assert_eq!(value.call(&mut store, ())?, 10);
    assert!(store.transaction_persistent_gc_status().space.is_empty());
    let mut published = false;
    for _ in 0..blocks.div_ceil(SAMPLE_WORK) {
        let status = store.poll_transaction_persistent_gc()?;
        ensure!(status.last_error.is_none(), "{status:?}");
        if !status.space.is_empty() {
            assert!(!status.pressure);
            assert!(status.maintenance_calls > 0);
            assert_ne!(status.phase, "idle");
            published = true;
            break;
        }
    }
    assert!(
        published,
        "maintenance ticks restarted a clear rolling probe"
    );
    Ok(())
}

#[cfg(feature = "transaction-gc-reference")]
#[test]
fn automatic_gc_pressure_rolling_sample_progresses_across_synchronous_cycles() -> Result<()> {
    let blocks = SAMPLE_WORK * 3 + 17;
    let (_directory, mut store, instance) =
        fixture_for_collector(blocks, crate::TransactionPersistentCollector::Reference)?;
    let mut config = schedule(8);
    config.gc = TransactionPersistentGcConfig::default();
    config.interval_calls = 1;
    store.set_transaction_persistent_gc_schedule(Some(config))?;
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    assert_eq!(value.call(&mut store, ())?, 10);
    let initial = store.transaction_persistent_gc_status();
    assert_eq!(
        (
            initial.application_calls,
            initial.completed_cycles,
            initial.deferred_calls
        ),
        (1, 1, 0)
    );
    assert!(
        initial.last_error.is_none() && initial.last_report.as_ref().is_some_and(|r| r.complete)
    );
    assert_eq!(initial.phase, "idle");
    assert!(
        initial.space.is_empty(),
        "initial pressure probe was not incremental"
    );
    let mut published = false;
    for _ in 0..blocks.div_ceil(SAMPLE_WORK) {
        let before = store.transaction_persistent_gc_status();
        let status = store.poll_transaction_persistent_gc()?;
        ensure!(status.last_error.is_none(), "{status:?}");
        assert_eq!(
            status.maintenance_calls, initial.maintenance_calls,
            "idle polls repeated synchronous collection"
        );
        assert!(status.sampled_blocks - before.sampled_blocks <= SAMPLE_WORK as u64);
        assert_eq!(status.phase, "idle");
        if !status.space.is_empty() {
            assert!(status.transactions_allowed && !status.pressure);
            assert_eq!(status.completed_cycles, 1);
            published = true;
            break;
        }
    }
    assert!(
        published,
        "synchronous completion restarted the rolling pressure probe"
    );
    let write = instance.get_typed_func::<i32, ()>(&mut store, "write")?;
    write.call(&mut store, 77)?;
    assert_eq!(value.call(&mut store, ())?, 77);
    let status = store.transaction_persistent_gc_status();
    assert!(status.completed_cycles >= 3 && status.last_error.is_none());
    assert_eq!(status.deferred_calls, 0);
    Ok(())
}
