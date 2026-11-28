use super::*;
use crate::{AsContext, Config, Engine, Instance, Module, RootScope, TransactionAnyRef, Val};
use std::time::Duration;

// These crash cuts require a deliberately unfinished incremental checkpoint.
#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel"
))]
mod crash;
#[cfg(feature = "transaction-gc-reference")]
mod reference_crash;

const GRAPH: &str = r#"(module
  (type $N (tstruct (field $v (mut i32)) (field $next (mut (tref null $N)))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (tglobal.set $root
    (tstruct.new $N (i32.const 10) (tstruct.new $N (i32.const 42) (tref.null $N)))))
  (tfunc (export "write") (param i32)
    (tstruct.set $N $v (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tstruct.set $N $next (tref.cast_write (tglobal.get $root))
      (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "replace_root") (param i32)
    (tglobal.set $root
      (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "value") (result i32)
    (tstruct.get $N $v (tref.cast_read (tglobal.get $root))))
  (tfunc (export "increment")
    (tstruct.set $N $v (tref.cast_write (tglobal.get $root))
      (i32.add (tstruct.get $N $v (tref.cast_read (tglobal.get $root))) (i32.const 1)))
    (tstruct.set $N $next (tref.cast_write (tglobal.get $root))
      (tstruct.new $N (i32.const 123) (tref.null $N))))
  (tfunc (export "take") (result (tref null $N)) (local $old (tref null $N))
    (local.set $old (tstruct.get $N $next (tref.cast_read (tglobal.get $root))))
    (tstruct.set $N $next (tref.cast_write (tglobal.get $root)) (tref.null $N))
    (local.get $old))
  (tfunc (export "read") (param (tref null $N)) (result i32)
    (tstruct.get $N $v (tref.cast_read (local.get 0)))))"#;

fn engine_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    Ok((engine, module))
}
fn configured() -> TransactionPersistentGcSchedule {
    TransactionPersistentGcSchedule {
        interval_calls: 8,
        ..Default::default()
    }
}
fn slice_budget(slices: u64) -> Option<u64> {
    crate::TransactionPersistentCollector::default()
        .supports_incremental_collection()
        .then_some(slices)
}
// Asynchronous markers finish independently of the host slice limit. Each
// observer keeps its semantic assertions and returns Some only at its own cut.
/// Productive automatic maintenance calls one wait may observe: the bound on
/// progress, which machine load does not change. The longest wait measured
/// alone on Genoa (default build) is the crash-recovery drain, 324.
const AUTOMATIC_GC_PRODUCTIVE_LIMIT: u64 = 4096;

/// Longest wait without a productive maintenance call: a hang guard only.
/// Load slows each call, not their number, so a bound on total elapsed time
/// failed correct, progressing drains under the full parallel suite (one
/// crash-recovery drain took 332 s over 323 polls).
const AUTOMATIC_GC_STALL_TIMEOUT: Duration = Duration::from_secs(300);

fn wait_for_automatic_gc<R>(
    label: &str,
    mut observe: impl FnMut() -> Result<(TransactionPersistentGcStatus, Option<R>)>,
) -> Result<R> {
    let started = Instant::now();
    let mut last_progress = started;
    let mut polls = 0u64;
    let mut productive = 0u64;
    let mut maintenance = None;
    loop {
        let (status, result) = observe()?;
        polls += 1;
        if let Some(result) = result {
            return Ok(result);
        }
        // A new maintenance call that did collector work, or finished a
        // cycle, is progress.
        if maintenance != Some(status.maintenance_calls)
            && status
                .last_report
                .as_ref()
                .is_some_and(|report| report.complete || report.slices > 0)
        {
            productive += 1;
            last_progress = Instant::now();
        }
        ensure!(
            productive <= AUTOMATIC_GC_PRODUCTIVE_LIMIT,
            "{label} exceeded its productive maintenance limit after {:?}, polls={polls}, \
             productive={productive}, last_status={status:?}",
            started.elapsed()
        );
        ensure!(
            last_progress.elapsed() < AUTOMATIC_GC_STALL_TIMEOUT,
            "{label} made no progress for {:?} (after {:?}), polls={polls}, \
             productive={productive}, last_status={status:?}",
            last_progress.elapsed(),
            started.elapsed()
        );
        if maintenance != Some(status.maintenance_calls)
            && status
                .last_report
                .as_ref()
                .is_some_and(|report| !report.complete && report.slices == 0)
        {
            std::thread::yield_now();
        }
        maintenance = Some(status.maintenance_calls);
    }
}

fn retry<R>(store: &mut Store<()>, mut call: impl FnMut(&mut Store<()>) -> Result<R>) -> Result<R> {
    wait_for_automatic_gc("automatic guest admission", || {
        let result = match call(store) {
            Err(error) if error.is::<TransactionPersistentGcBackpressure>() => None,
            other => Some(other?),
        };
        Ok((store.transaction_persistent_gc_status(), result))
    })
}
fn seed(
    engine: &Engine,
    module: &Module,
    directory: &std::path::Path,
) -> Result<(Store<()>, Instance)> {
    let mut store = Store::new(engine, ());
    store.create_transaction_storage(
        module,
        directory.join("memory"),
        directory.join("log"),
        256,
    )?;
    let instance = Instance::new(&mut store, module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    Ok((store, instance))
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn automatic_gc_sustained_calls_complete_cycles_reuse_storage_and_reopen() -> Result<()> {
    for interval in [8, 32] {
        exercise_sustained_calls(interval)?;
    }
    Ok(())
}

fn exercise_sustained_calls(interval: u64) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = engine_module()?;
    let (mut store, instance) = seed(&engine, &module, directory.path())?;
    let increment = instance.get_typed_func::<(), ()>(&mut store, "increment")?;
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    let mut config = configured();
    config.interval_calls = interval;
    store.set_transaction_persistent_gc_schedule(Some(config))?;
    let mut writes_during_mark = 0;
    for _ in 0..96 {
        let status = store.transaction_persistent_gc_status();
        if status.phase == "mark" && status.transactions_allowed {
            writes_during_mark += 1;
        }
        retry(&mut store, |s| increment.call(s, ()))?;
    }
    assert_eq!(retry(&mut store, |s| value.call(s, ()))?, 106);
    // Compare policies at the same completed-cycle boundary, rather than
    // rewarding one for leaving its final collection pending after the workload.
    let status = wait_for_automatic_gc("sustained-call idle drain", || {
        let mut status = store.transaction_persistent_gc_status();
        if status.phase != "idle" {
            status = store.poll_transaction_persistent_gc()?;
        }
        ensure!(status.last_error.is_none(), "{status:?}");
        let done = (status.phase == "idle").then(|| status.clone());
        Ok((status, done))
    })?;
    assert_eq!(status.phase, "idle");
    if crate::TransactionPersistentCollector::default().supports_interleaved_marking() {
        assert!(
            writes_during_mark > 0,
            "no mutator progress during marking: {status:?}"
        );
        assert!(
            status.deferred_calls > 0,
            "incremental maintenance never exercised admission: {status:?}"
        );
    } else {
        assert_eq!(
            writes_during_mark, 0,
            "synchronous collection exposed unfinished marking"
        );
        assert_eq!(
            status.deferred_calls, 0,
            "synchronous cycles invented admission deferrals"
        );
        assert!(
            status
                .last_report
                .as_ref()
                .is_some_and(|report| report.complete)
        );
    }
    println!(
        "automatic_gc_observation interval={} calls={} cycles={} deferrals={} writes_during_mark={} retired_bytes={} metadata_bytes={} copied_bytes={}",
        interval,
        status.application_calls,
        status.completed_cycles,
        status.deferred_calls,
        writes_during_mark,
        status.retired_bytes,
        status.metadata_bytes,
        status.copied_bytes
    );
    assert!(
        status.completed_cycles >= 2 && status.retired_bytes > 0,
        "{status:?}"
    );
    let reader = store.transaction_state().durable_gc_page_reader()?;
    assert!(
        reader.with_region_view(0, |view| {
            for block in 0..view.num_blocks() {
                if view.block_meta(block as u32)?.generation > 1 {
                    return Ok(true);
                }
            }
            Ok(false)
        })?,
        "no native block generation reuse observed"
    );
    drop(store);
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
    )?;
    // The runtime may reopen with exclusive pending work. Enable scheduling
    // before instantiation/calling so the next call resumes durable authority.
    store.set_transaction_persistent_gc_schedule(Some(configured()))?;
    let instance = retry(&mut store, |s| Instance::new(s, &module, &[]))?;
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    assert_eq!(retry(&mut store, |s| value.call(s, ()))?, 106);
    Ok(())
}

#[test]
fn automatic_gc_returns_typed_and_untyped_references_before_collecting() -> Result<()> {
    for typed in [true, false] {
        let directory = tempfile::tempdir()?;
        let (engine, module) = engine_module()?;
        let (mut store, instance) = seed(&engine, &module, directory.path())?;
        let mut config = configured();
        config.interval_calls = 1;
        config.gc.max_slices = slice_budget(100_000);
        store.set_transaction_persistent_gc_schedule(Some(config))?;
        let mut scope = RootScope::new(&mut store);
        let reference = if typed {
            instance
                .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, "take")?
                .call(&mut scope, ())?
                .context("missing child")?
        } else {
            let take = instance.get_func(&mut scope, "take").unwrap();
            let mut results = [Val::I32(0)];
            take.call(&mut scope, &[], &mut results)?;
            TransactionAnyRef::from_val(results[0].clone()).context("missing untyped child")?
        };
        let read = instance.get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "read")?;
        wait_for_automatic_gc("returned reference survives completed cycles", || {
            let completed_before = scope
                .as_context()
                .0
                .transaction_gc_status()
                .completed_cycles;
            let returned = match read.call(&mut scope, Some(reference)) {
                Ok(value) => {
                    assert_eq!(value, 42);
                    true
                }
                Err(error) => {
                    ensure!(
                        error.is::<TransactionPersistentGcBackpressure>(),
                        "{error:#}"
                    );
                    false
                }
            };
            let status = scope.as_context().0.transaction_gc_status();
            ensure!(status.last_error.is_none(), "{status:?}");
            let done = (returned && completed_before >= 2).then_some(());
            Ok((status, done))
        })?;
        drop(scope);
        assert!(store.transaction_persistent_gc_status().completed_cycles >= 2);
    }
    Ok(())
}

#[test]
fn automatic_gc_pressure_refuses_before_guest_and_configuration_can_relieve_it() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = engine_module()?;
    let (mut store, instance) = seed(&engine, &module, directory.path())?;
    let mut config = configured();
    config.interval_calls = 0;
    config.gc.max_slices = slice_budget(100_000);
    config.free_block_watermark = Some(u64::MAX);
    store.set_transaction_persistent_gc_schedule(Some(config))?;
    let write = instance.get_typed_func::<i32, ()>(&mut store, "write")?;
    let error = write.call(&mut store, 999).unwrap_err();
    assert!(
        error.is::<TransactionPersistentGcBackpressure>(),
        "{error:#}"
    );
    let status = store.transaction_persistent_gc_status();
    assert!(status.pressure && status.application_calls == 0);
    assert!(status.sampled_blocks >= 256 && !status.space.is_empty());
    let status = wait_for_automatic_gc("pressure cycle reaches hold before guest entry", || {
        let status = store.poll_transaction_persistent_gc()?;
        ensure!(status.last_error.is_none(), "{status:?}");
        assert!(status.pressure);
        assert_eq!(status.application_calls, 0);
        assert!(status.completed_cycles <= 1, "{status:?}");
        let done = (status.completed_cycles == 1 && status.pressure_hold).then(|| status.clone());
        Ok((status, done))
    })?;
    assert!(status.pressure_hold);
    let calls = status.maintenance_calls;
    for _ in 0..config.pressure_check_calls + 1 {
        let status = store.poll_transaction_persistent_gc()?;
        assert!(status.pressure_hold && !status.transactions_allowed);
        assert_eq!(
            status.maintenance_calls, calls,
            "unchanged pressure repeatedly collected"
        );
    }
    config.free_block_watermark = Some(0);
    store.set_transaction_persistent_gc_schedule(Some(config))?;
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    assert_eq!(value.call(&mut store, ())?, 10);
    assert!(
        store
            .transaction_persistent_gc_status()
            .transactions_allowed
    );
    Ok(())
}

#[test]
fn automatic_gc_postcall_error_preserves_result_and_is_observable_retryable() -> Result<()> {
    use crate::runtime::vm::block_region::{
        MappingIoFaultKind, MappingIoFaultTiming, StorageBackingPin, inject_mapping_io_fault,
    };
    let directory = tempfile::tempdir()?;
    let (engine, module) = engine_module()?;
    let (mut store, instance) = seed(&engine, &module, directory.path())?;
    #[cfg(feature = "transaction-gc-offset-moving")]
    {
        // Establish moving control authority before injecting a retryable
        // tracing write fault. Bootstrap failures can require cold recovery.
        assert!(
            store
                .transaction_persistent_gc(Default::default())?
                .complete
        );
    }
    let mut config = configured();
    config.interval_calls = 1;
    config.gc.max_slices = slice_budget(100_000);
    store.set_transaction_persistent_gc_schedule(Some(config))?;
    // Arming a fault before a read-only application call reaches its post-call
    // GC is safe: reads append no application records themselves.
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    let pin = StorageBackingPin::open_existing(&directory.path().join("log"))?;
    let fault = inject_mapping_io_fault(
        pin.key().clone(),
        MappingIoFaultKind::Write,
        1,
        MappingIoFaultTiming::After,
    );
    wait_for_automatic_gc("post-call maintenance fault", || {
        let returned_success = match value.call(&mut store, ()) {
            Ok(v) => {
                assert_eq!(v, 10);
                true
            }
            Err(error) => {
                assert!(
                    error.is::<TransactionPersistentGcBackpressure>(),
                    "{error:#}"
                );
                false
            }
        };
        let status = store.transaction_persistent_gc_status();
        let observed = status.last_error.is_some();
        if observed {
            assert!(
                returned_success,
                "fixture must fail maintenance AFTER the successful application call"
            );
        }
        Ok((status, observed.then_some(())))
    })?;
    drop(fault);
    assert_eq!(retry(&mut store, |s| value.call(s, ()))?, 10);
    assert!(
        store
            .transaction_persistent_gc_status()
            .last_error
            .is_none()
    );
    Ok(())
}

#[test]
fn automatic_gc_runs_only_after_outer_reentrant_call_returns() -> Result<()> {
    use crate::{Caller, Func};
    use core::sync::atomic::{AtomicU64, Ordering};
    let directory = tempfile::tempdir()?;
    let (engine, _) = engine_module()?;
    let mut wat = GRAPH.replacen("(module", "(module (import \"\" \"host\" (func $host))", 1);
    wat.truncate(wat.trim_end().len() - 1);
    wat.push_str("(func (export \"outer\") call $host))");
    let module = Module::new(&engine, &wat)?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        256,
    )?;
    let observed = std::sync::Arc::new(AtomicU64::new(u64::MAX));
    let seen = observed.clone();
    let host = Func::wrap(
        &mut store,
        move |mut caller: Caller<'_, ()>| -> Result<()> {
            let value = caller
                .get_export("value")
                .unwrap()
                .into_func()
                .unwrap()
                .typed::<(), i32>(&caller)?;
            assert_eq!(value.call(&mut caller, ())?, 10);
            let status = caller.as_context().0.transaction_gc_status();
            assert_eq!(status.application_calls, 0, "nested call counted as outer");
            seen.store(status.maintenance_calls, Ordering::Relaxed);
            Ok(())
        },
    );
    let instance = Instance::new(&mut store, &module, &[host.into()])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    let mut config = configured();
    config.interval_calls = 1;
    config.gc.max_slices = slice_budget(100_000);
    store.set_transaction_persistent_gc_schedule(Some(config))?;
    instance
        .get_typed_func::<(), ()>(&mut store, "outer")?
        .call(&mut store, ())?;
    assert_eq!(observed.load(Ordering::Relaxed), 0);
    let status = store.transaction_persistent_gc_status();
    assert_eq!(status.application_calls, 1);
    assert!(
        status.maintenance_calls > 0,
        "outer return did not schedule GC"
    );
    wait_for_automatic_gc("outer return completes its scheduled cycle", || {
        let status = store.poll_transaction_persistent_gc()?;
        ensure!(status.last_error.is_none(), "{status:?}");
        assert_eq!(status.application_calls, 1);
        assert!(status.completed_cycles <= 1, "{status:?}");
        let done = (status.completed_cycles == 1).then_some(());
        Ok((status, done))
    })?;
    Ok(())
}

#[test]
fn automatic_gc_validates_collector_budget_and_requires_checked_storage() -> Result<()> {
    let (engine, module) = engine_module()?;
    let mut store = Store::new(&engine, ());
    assert!(
        store
            .set_transaction_persistent_gc_schedule(Some(configured()))
            .is_err()
    );
    let directory = tempfile::tempdir()?;
    store.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        256,
    )?;
    let before = std::fs::read(directory.path().join("log"))?;
    let incremental =
        crate::TransactionPersistentCollector::default().supports_incremental_collection();
    let budgets: &[Option<u64>] = if incremental {
        &[None, Some(0)]
    } else {
        &[Some(0), Some(8)]
    };
    for &budget in budgets {
        let mut config = configured();
        config.gc.max_slices = budget;
        let error = store
            .set_transaction_persistent_gc_schedule(Some(config))
            .unwrap_err();
        if !incremental {
            assert!(format!("{error:#}").contains("requires max_slices = None"));
        }
        assert!(!store.transaction_persistent_gc_status().enabled);
        assert_eq!(std::fs::read(directory.path().join("log"))?, before);
    }
    if !incremental {
        let mut config = configured();
        config.gc.interleave_transactions = true;
        let error = store
            .set_transaction_persistent_gc_schedule(Some(config))
            .unwrap_err();
        assert!(format!("{error:#}").contains("does not support interleaved marking"));
        assert_eq!(std::fs::read(directory.path().join("log"))?, before);
        assert!(!store.transaction_persistent_gc_status().enabled);
        // None is the valid synchronous budget, not an unbounded incremental call.
        store.set_transaction_persistent_gc_schedule(Some(configured()))?;
        assert!(store.transaction_persistent_gc_status().enabled);
        store.set_transaction_persistent_gc_schedule(None)?;
    }
    assert!(!store.transaction_persistent_gc_status().enabled);
    assert!(store.request_transaction_persistent_gc().is_err());
    Ok(())
}

#[test]
fn automatic_gc_idle_poll_drains_explicit_request_without_guest_calls() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = engine_module()?;
    let (mut store, _) = seed(&engine, &module, directory.path())?;
    let mut config = configured();
    config.interval_calls = 0;
    store.set_transaction_persistent_gc_schedule(Some(config))?;
    store.request_transaction_persistent_gc()?;
    wait_for_automatic_gc("idle explicit-request completion", || {
        let status = store.poll_transaction_persistent_gc()?;
        assert_eq!(status.application_calls, 0);
        assert!(status.last_error.is_none(), "{status:?}");
        if status.completed_cycles == 1 {
            assert!(status.transactions_allowed);
            assert_eq!(status.phase, "idle");
        }
        let done = (status.completed_cycles == 1).then_some(());
        Ok((status, done))
    })
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn automatic_gc_pinned_source_defers_reclamation_then_completes() -> Result<()> {
    use crate::runtime::transaction::SourceKey;
    // The subject is a source chunk that only the lease keeps: each commit
    // takes its own chunk, so the replaced root's chunk holds nothing live.
    // With direct batches packed into the current chunk (F1) the replacement
    // would share it.
    let _fresh_chunks =
        crate::runtime::vm::block_region::direct_append::fresh_direct_chunks_on_this_thread_for_test();
    let directory = tempfile::tempdir()?;
    let (engine, module) = engine_module()?;
    let (mut store, instance) = seed(&engine, &module, directory.path())?;
    let runtime = store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .unwrap()
        .clone();
    let (_, root) = runtime
        .next_persistent_root(None)?
        .context("root missing")?;
    let entry = runtime
        .persistent_object_directory_entry(root)?
        .context("source missing")?;
    let address = store
        .transaction_state()
        .durable_gc_log_for_test()
        .describe_gc_resident_object_extent(&entry)?
        .address();
    let reader = store.transaction_state().durable_gc_page_reader()?;
    let blocks = reader.with_region_view(address.region, |view| {
        Ok(view.block_meta(address.chunk)?.chunk_blocks)
    })?;
    let key = SourceKey {
        incarnation_high: address.incarnation_high,
        incarnation_low: address.incarnation_low,
        region: address.region,
        chunk: address.chunk,
        span_blocks: blocks,
        generation: address.generation,
    };
    let user = runtime.begin_user_transaction_region()?;
    let lease = runtime.acquire_source_lease(key, &user)?;
    drop(user);
    // The moving epoch is the physical maintenance under test with moving
    // offsets; elsewhere it is the cycle's own reclamation.
    let moving = <crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_MOVING_EPOCH;
    let expected = if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        let current = if moving {
            // Updating the same identity leaves its old offset as a forwarding
            // anchor, which the cycle's reclamation keeps. Only the moving
            // epoch retires it, after rewriting every alias, so the lease is
            // what holds the epoch's retirement.
            instance
                .get_typed_func::<i32, ()>(&mut store, "write")?
                .call(&mut store, 57)?;
            root
        } else {
            // Without movement the anchor is never retired. Detach the graph
            // entirely so the lease, rather than a live reference, is what
            // prevents retirement of the old physical source.
            instance
                .get_typed_func::<i32, ()>(&mut store, "replace_root")?
                .call(&mut store, 57)?;
            let (_, replacement_root) = runtime
                .next_persistent_root(None)?
                .context("replacement root missing")?;
            assert_ne!(replacement_root, root);
            replacement_root
        };
        let current = runtime
            .persistent_object_directory_entry(current)?
            .context("replacement source missing")?;
        let current = store
            .transaction_state()
            .durable_gc_log_for_test()
            .describe_gc_resident_object_extent(&current)?
            .address();
        assert_ne!(
            (current.chunk, current.generation),
            (key.chunk, key.generation)
        );
        57
    } else {
        10
    };
    let mut config = configured();
    config.interval_calls = 0;
    config.gc.max_slices = slice_budget(64);
    store.set_transaction_persistent_gc_schedule(Some(config))?;
    store.request_transaction_persistent_gc()?;
    let mut held_in_reclaim = 0;
    wait_for_automatic_gc("pinned source reaches physical maintenance", || {
        let status = store.poll_transaction_persistent_gc()?;
        ensure!(status.last_error.is_none(), "{status:?}");
        assert_eq!(
            status.completed_cycles, 0,
            "pinned source prematurely reclaimed"
        );
        let pinned_reclaim = status.phase == "reclaim";
        #[cfg(feature = "transaction-gc-offset-moving")]
        let pinned_reclaim = pinned_reclaim
            && store
                .transaction_state()
                .pending_direct_move_completion()
                .is_some();
        if pinned_reclaim {
            assert!(
                !status.transactions_allowed,
                "known pin backpressure reopened application admission"
            );
            held_in_reclaim += 1;
        }
        let done = (held_in_reclaim == 3).then_some(());
        Ok((status, done))
    })?;
    assert_eq!(
        held_in_reclaim, 3,
        "did not reach pinned physical maintenance"
    );
    reader.with_region_view(key.region, |view| {
        let meta = view.block_meta(key.chunk)?;
        assert_eq!(meta.generation, key.generation);
        assert!(meta.is_active_or_sealed()?);
        Ok(())
    })?;
    drop(lease);
    wait_for_automatic_gc("released source completes reclamation", || {
        let status = store.poll_transaction_persistent_gc()?;
        ensure!(status.last_error.is_none(), "{status:?}");
        assert!(status.completed_cycles <= 1, "{status:?}");
        let done = (status.completed_cycles == 1).then_some(());
        Ok((status, done))
    })?;
    let value = instance.get_typed_func::<(), i32>(&mut store, "value")?;
    assert_eq!(value.call(&mut store, ())?, expected);
    if matches!(
        crate::TransactionBuildComponents::compiled().addressing,
        crate::TransactionAddressingMode::PersistentOffset
    ) {
        reader.with_region_view(key.region, |view| {
            let meta = view.block_meta(key.chunk)?;
            assert!(
                !meta.is_active_or_sealed()? || meta.generation != key.generation,
                "released source was never reclaimed"
            );
            Ok(())
        })?;
    }
    Ok(())
}
