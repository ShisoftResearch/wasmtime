//! Public Reference-collector qualification. No bounded/yielding Reference calls.
use super::*;
use crate::{
    TransactionComponentConfig, TransactionPersistentCollector as Collector,
    TransactionPersistentGcSchedule, TransactionStorageConfig, TransactionStorageMode,
};
use std::path::Path;

fn app() -> Result<(Engine, Module)> {
    let (engine, _) = engine_and_module()?;
    let base = GRAPH
        .trim_end()
        .strip_suffix(')')
        .context("graph module delimiter")?;
    let module = Module::new(
        &engine,
        format!(
            r#"{base}
      (pglobal $dead (mut (tref null $Node)) (tref.null $Node))
      (tglobal $bridge (mut (tref null $Node)) (tref.null $Node))
      (tfunc (export "make_dead")
        (tglobal.set $dead (tstruct.new $Node (i32.const 999) (tref.null $Node))))
      (tfunc (export "drop_dead") (tglobal.set $dead (tref.null $Node)))
      (tfunc (export "make_bridge")
        (tglobal.set $bridge (tstruct.new $Node (i32.const 77) (tglobal.get $root))))
      (tfunc (export "drop_bridge") (tglobal.set $bridge (tref.null $Node)))
      (tfunc (export "get_bridge_child") (result (tref null $Node))
        (tstruct.get $Node $next (tref.cast_read (tglobal.get $bridge))))
      (tfunc (export "bridge_value") (result i32)
        (tstruct.get $Node $value (tref.cast_read (tglobal.get $bridge))))
      (tfunc (export "bridge_child") (result i32)
        (tstruct.get $Node $value (tref.cast_read
          (tstruct.get $Node $next (tref.cast_read (tglobal.get $bridge)))))))"#
        ),
    )?;
    Ok((engine, module))
}

fn profile(
    path: &Path,
    mode: TransactionStorageMode,
    collector: Collector,
) -> TransactionComponentConfig {
    let mut config = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: path.join("memory"),
        log_path: path.join("log"),
        mode,
    });
    config.persistent_collector = collector;
    config
}

fn store(
    engine: &Engine,
    module: &Module,
    path: &Path,
    mode: TransactionStorageMode,
    collector: Collector,
) -> Result<Store<()>> {
    let mut store = Store::new(engine, ());
    store.configure_transaction_components(module, &profile(path, mode, collector))?;
    Ok(store)
}

fn call(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<()> {
    instance
        .get_typed_func::<(), ()>(&mut *store, name)?
        .call(store, ())
}
fn value(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, name)?
        .call(store, ())
}
fn seed(store: &mut Store<()>, instance: &Instance, n: i32) -> Result<()> {
    instance
        .get_typed_func::<i32, ()>(&mut *store, "seed")?
        .call(store, n)
}
fn write(store: &mut Store<()>, instance: &Instance, n: i32) -> Result<()> {
    instance
        .get_typed_func::<i32, ()>(&mut *store, "set")?
        .call(store, n)
}
fn collect(store: &mut Store<()>) -> Result<crate::TransactionPersistentGcReport> {
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    ensure!(
        report.complete && report.transactions_allowed,
        "Reference returned an artificial partial step: {report:?}"
    );
    Ok(report)
}

#[test]
fn reference_gc_cycles_aliases_dead_nodes_post_gc_write_and_immediate_reopen() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = app()?;
    {
        let mut store = store(
            &engine,
            &module,
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 256 },
            Collector::Reference,
        )?;
        let instance = Instance::new(&mut store, &module, &[])?;
        seed(&mut store, &instance, 42)?;
        let live = store.transaction_object_table().persistent_object_ids()?;
        call(&mut store, &instance, "make_dead")?;
        let dead = store
            .transaction_object_table()
            .persistent_object_ids()?
            .difference(&live)
            .copied()
            .collect::<Vec<_>>();
        assert!(!dead.is_empty());
        call(&mut store, &instance, "drop_dead")?;
        let report = collect(&mut store)?;
        assert_eq!(
            report.marked_objects, 3,
            "two cyclic nodes and their alias array"
        );
        let retained = store.transaction_object_table().persistent_object_ids()?;
        assert!(dead.iter().all(|id| !retained.contains(id)));
        assert_eq!(value(&mut store, &instance, "value")?, 42);
        assert_eq!(value(&mut store, &instance, "alias")?, 1);
        write(&mut store, &instance, 43)?;
        assert_eq!(value(&mut store, &instance, "value")?, 43);
    }
    let mut reopened = store(
        &engine,
        &module,
        directory.path(),
        TransactionStorageMode::Open,
        Collector::Reference,
    )?;
    // A completed synchronous cycle must not require a synthetic retry before
    // instantiation, and its following transaction is already durable.
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(value(&mut reopened, &instance, "value")?, 43);
    assert_eq!(value(&mut reopened, &instance, "alias")?, 1);
    collect(&mut reopened)?;
    write(&mut reopened, &instance, 44)?;
    assert_eq!(value(&mut reopened, &instance, "value")?, 44);
    Ok(())
}

#[test]
fn reference_gc_volatile_bridge_and_owned_host_root_keep_cycles_alive() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = app()?;
    let mut store = store(
        &engine,
        &module,
        directory.path(),
        TransactionStorageMode::Create { log_blocks: 256 },
        Collector::Reference,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    seed(&mut store, &instance, 91)?;
    call(&mut store, &instance, "make_bridge")?;
    call(&mut store, &instance, "clear")?;
    assert_eq!(collect(&mut store)?.marked_objects, 2);
    assert_eq!(value(&mut store, &instance, "bridge_value")?, 77);
    assert_eq!(value(&mut store, &instance, "bridge_child")?, 91);
    // Obtain the persistent child through the volatile bridge after collection.
    // Its cycle is still the one protected by the bridge; no graph is reseeded.
    let reference = {
        let mut scope = RootScope::new(&mut store);
        instance
            .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, "get_bridge_child")?
            .call(&mut scope, ())?
            .context("bridge child missing")?
            .to_owned_rooted(&mut scope)?
    };
    call(&mut store, &instance, "drop_bridge")?;
    assert_eq!(collect(&mut store)?.marked_objects, 2);
    {
        let mut scope = RootScope::new(&mut store);
        let root = reference.to_rooted(&mut scope)?;
        assert_eq!(
            instance
                .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "read")?
                .call(&mut scope, Some(root))?,
            91
        );
    }
    drop(reference);
    collect(&mut store)?;
    assert!(
        store
            .transaction_object_table()
            .persistent_object_ids()?
            .is_empty()
    );
    Ok(())
}

#[test]
fn reference_gc_rejects_incremental_contracts_before_storage_and_preserves_values() -> Result<()> {
    use crate::runtime::vm::block_region::io_measurement;
    assert!(Collector::Reference.is_available());
    assert!(!Collector::Reference.supports_incremental_collection());
    assert!(!Collector::Reference.supports_interleaved_marking());
    assert_eq!(
        Collector::Reference.supports_moving_objects(),
        !matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        )
    );
    assert_eq!(
        Collector::Reference.recovery_format(),
        if matches!(
            crate::TransactionBuildComponents::compiled().addressing,
            crate::TransactionAddressingMode::PersistentOffset
        ) {
            7
        } else {
            6
        }
    );
    let default = TransactionPersistentGcSchedule::default();
    let incremental = Collector::default().supports_incremental_collection();
    assert_eq!(default.gc.max_slices, incremental.then_some(8));
    assert_eq!(default.gc.interleave_transactions, incremental);
    let directory = tempfile::tempdir()?;
    let (engine, module) = app()?;
    let mut bad = profile(
        directory.path(),
        TransactionStorageMode::Create { log_blocks: 256 },
        Collector::Reference,
    );
    bad.automatic_gc = Some(TransactionPersistentGcSchedule {
        gc: TransactionPersistentGcConfig {
            max_slices: Some(1),
            ..Default::default()
        },
        ..Default::default()
    });
    let mut fresh = Store::new(&engine, ());
    assert!(
        fresh
            .configure_transaction_components(&module, &bad)
            .is_err()
    );
    assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);
    bad.automatic_gc = None;
    fresh.configure_transaction_components(&module, &bad)?;
    let instance = Instance::new(&mut fresh, &module, &[])?;
    seed(&mut fresh, &instance, 42)?;
    for invalid in [
        TransactionPersistentGcConfig {
            max_slices: Some(0),
            ..Default::default()
        },
        TransactionPersistentGcConfig {
            max_slices: Some(8),
            ..Default::default()
        },
        TransactionPersistentGcConfig {
            interleave_transactions: true,
            ..Default::default()
        },
    ] {
        let before = std::fs::read(directory.path().join("log"))?;
        {
            let _measurement = io_measurement::begin();
            let error = fresh.transaction_persistent_gc(invalid).unwrap_err();
            if invalid.interleave_transactions {
                assert!(
                    error
                        .to_string()
                        .contains("does not support interleaved marking")
                );
            } else if invalid.max_slices == Some(8) {
                assert!(
                    error
                        .to_string()
                        .contains("synchronous and requires max_slices = None")
                );
            }
            let io = io_measurement::snapshot();
            assert_eq!(io.read_attempted_calls, 0);
            assert_eq!(io.write_attempted_calls, 0);
            assert_eq!(io.flush_attempted_calls, 0);
            assert_eq!(io.fence_data_attempted_calls, 0);
            assert_eq!(io.fence_all_attempted_calls, 0);
        }
        assert_eq!(std::fs::read(directory.path().join("log"))?, before);
        assert_eq!(value(&mut fresh, &instance, "value")?, 42);
        assert_eq!(value(&mut fresh, &instance, "alias")?, 1);
    }
    // A supported full call on the same real graph must still complete and
    // preserve its values/aliases after all refused partial/interleaved calls.
    let completed = collect(&mut fresh)?;
    assert!(completed.complete && completed.transactions_allowed);
    assert_eq!(value(&mut fresh, &instance, "value")?, 42);
    assert_eq!(value(&mut fresh, &instance, "alias")?, 1);
    Ok(())
}

#[test]
fn reference_gc_automatic_calls_complete_without_artificial_deferral() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = app()?;
    let mut config = profile(
        directory.path(),
        TransactionStorageMode::Create { log_blocks: 256 },
        Collector::Reference,
    );
    config.automatic_gc = Some(TransactionPersistentGcSchedule {
        gc: TransactionPersistentGcConfig::default(),
        interval_calls: 1,
        ..Default::default()
    });
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(&module, &config)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    seed(&mut store, &instance, 61)?;
    let status = store.transaction_persistent_gc_status();
    assert_eq!(
        (
            status.application_calls,
            status.completed_cycles,
            status.deferred_calls
        ),
        (1, 1, 0)
    );
    assert!(status.last_error.is_none() && status.transactions_allowed);
    assert!(status.last_report.as_ref().is_some_and(|r| r.complete));
    store.set_transaction_persistent_gc_schedule(Some(TransactionPersistentGcSchedule {
        gc: TransactionPersistentGcConfig::default(),
        interval_calls: 0,
        ..Default::default()
    }))?;
    store.request_transaction_persistent_gc()?;
    assert_eq!(value(&mut store, &instance, "value")?, 61);
    let status = store.transaction_persistent_gc_status();
    assert_eq!(
        (
            status.application_calls,
            status.completed_cycles,
            status.deferred_calls
        ),
        (1, 1, 0)
    );
    assert!(status.transactions_allowed && status.last_error.is_none());
    Ok(())
}

#[test]
fn reference_gc_rejects_other_collector_tags_and_swapped_sidecars() -> Result<()> {
    use crate::runtime::vm::block_region::io_measurement;
    let directory = tempfile::tempdir()?;
    let (engine, module) = app()?;
    {
        let mut store = store(
            &engine,
            &module,
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 256 },
            Collector::Reference,
        )?;
        let instance = Instance::new(&mut store, &module, &[])?;
        seed(&mut store, &instance, 52)?;
        collect(&mut store)?;
        // A completed cycle may forget its PGC proof after C supersedes it.
        // Keep a real partial import here so the checkpoint must independently
        // bind the collector, rather than testing only the editable sidecar.
        let (state, objects) = store.transaction_state_and_object_table_mut();
        state.reference_partial_checkpoint_for_test(objects)?;
    }
    let path = directory.path().join("log.module");
    let original = std::fs::read(&path)?;
    let tag = crate::runtime::transaction::reopen::MANIFEST_FORMAT_OFFSET;
    let logging = crate::runtime::transaction::TransactionLoggingScheme::compiled();
    assert_eq!(
        original[tag],
        Collector::Reference.recovery_format() | logging.manifest_bits()
    );
    for other in [Collector::RetainedGraph, Collector::ParallelSnapshot]
        .into_iter()
        .filter(|c| c.is_available())
        .filter(|c| {
            crate::runtime::transaction::compatibility::validate(
                crate::runtime::transaction::TransactionBuildComponents::compiled(),
                Some(*c),
            )
            .is_ok()
        })
    {
        // The reverse selection must fail as well, before reading storage.
        let other_directory = tempfile::tempdir()?;
        {
            let mut other_store = store(
                &engine,
                &module,
                other_directory.path(),
                TransactionStorageMode::Create { log_blocks: 256 },
                other,
            )?;
            let instance = Instance::new(&mut other_store, &module, &[])?;
            seed(&mut other_store, &instance, 17)?;
        }
        let reverse = profile(
            other_directory.path(),
            TransactionStorageMode::Open,
            Collector::Reference,
        );
        let error = Store::new(&engine, ())
            .configure_transaction_components(&module, &reverse)
            .unwrap_err();
        assert!(format!("{error:#}").contains("persistent GC recovery format mismatch"));
        let open = profile(directory.path(), TransactionStorageMode::Open, other);
        {
            let _measure = io_measurement::begin();
            let error = Store::new(&engine, ())
                .configure_transaction_components(&module, &open)
                .unwrap_err();
            assert!(format!("{error:#}").contains("persistent GC recovery format mismatch"));
            let io = io_measurement::snapshot();
            assert_eq!((io.read_attempted_calls, io.write_attempted_calls), (0, 0));
        }
        let mut swapped = original.clone();
        swapped[tag] = other.recovery_format() | logging.manifest_bits();
        std::fs::write(&path, swapped)?;
        let result = Store::new(&engine, ()).configure_transaction_components(&module, &open);
        std::fs::write(&path, &original)?;
        let error = result.expect_err(&format!(
            "swapping the Reference sidecar and selecting {other:?} must not authorize its durable marks"
        ));
        assert!(
            format!("{error:#}").contains("durable GC mark format differs"),
            "unexpected {other:?} recovery failure: {error:#}"
        );
    }
    let mut reopened = store(
        &engine,
        &module,
        directory.path(),
        TransactionStorageMode::Open,
        Collector::Reference,
    )?;
    collect(&mut reopened)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(value(&mut reopened, &instance, "value")?, 52);
    assert_eq!(value(&mut reopened, &instance, "alias")?, 1);
    Ok(())
}

#[cfg(feature = "transaction-address-offset")]
#[test]
fn reference_gc_offset_keeps_current_addresses_even_with_moving_compiled() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (engine, module) = app()?;
    let mut store = store(
        &engine,
        &module,
        directory.path(),
        TransactionStorageMode::Create { log_blocks: 256 },
        Collector::Reference,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    seed(&mut store, &instance, 31)?;
    let runtime = store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .unwrap()
        .clone();
    let locations = store
        .transaction_object_table()
        .persistent_object_ids()?
        .into_iter()
        .map(|id| {
            let source = runtime
                .persistent_object_directory_entry(id)?
                .context("missing current directory entry")?
                .record_source
                .context("missing source")?;
            Ok((id, source.location))
        })
        .collect::<Result<Vec<_>>>()?;
    collect(&mut store)?;
    for (id, location) in locations {
        assert_eq!(
            runtime
                .persistent_object_directory_entry(id)?
                .context("lost current entry")?
                .record_source
                .context("lost source")?
                .location,
            location
        );
    }
    assert_eq!(value(&mut store, &instance, "alias")?, 1);
    Ok(())
}

// The injection interrupts real log I/O during a synchronous GC call. Exiting
// afterward skips Store/mapping teardown; this is not a device power-loss test
// or a claim that the collector deliberately returns bounded progress.
const CRASH_CHILD: &str = "runtime::transaction::durable_gc_integration_tests::reference::reference_gc_io_fault_exit_child";
const CRASH_DIR: &str = "WASMTIME_REFERENCE_GC_CRASH_DIR";
const CRASH_CUT: &str = "WASMTIME_REFERENCE_GC_CRASH_CUT";

#[test]
#[ignore = "subprocess helper; requires a test-scoped directory and I/O cut"]
fn reference_gc_io_fault_exit_child() -> Result<()> {
    use crate::runtime::vm::block_region::{
        MappingIoFaultKind as Kind, MappingIoFaultTiming as Timing, StorageBackingPin,
        inject_mapping_io_fault,
    };
    use std::io::Write;
    let directory =
        std::path::PathBuf::from(std::env::var_os(CRASH_DIR).context("reference child directory")?);
    let cut: usize = std::env::var(CRASH_CUT)?.parse()?;
    ensure!(cut < 3, "invalid reference fault cut");
    let (engine, module) = app()?;
    let mut store = store(
        &engine,
        &module,
        &directory,
        TransactionStorageMode::Open,
        Collector::Reference,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let expected = 501 + cut as i32;
    write(&mut store, &instance, expected)?;
    call(&mut store, &instance, "make_dead")?;
    call(&mut store, &instance, "drop_dead")?;
    assert_eq!(value(&mut store, &instance, "value")?, expected);
    assert_eq!(value(&mut store, &instance, "alias")?, 1);
    let (kind, nth, timing) = [
        (Kind::Write, 1, Timing::Before),
        (Kind::Write, 8, Timing::After),
        // The shared file-backed log routes fence() through fence_data(),
        // not fence_all(); fail after that actual sync_data acknowledgement.
        (Kind::FenceData, 1, Timing::After),
    ][cut];
    let pin = StorageBackingPin::open_existing(&directory.join("log"))?;
    let _fault = inject_mapping_io_fault(pin.key().clone(), kind, nth, timing);
    let error = store
        .transaction_persistent_gc(TransactionPersistentGcConfig::default())
        .expect_err("real GC I/O fault must fire before completion");
    ensure!(
        format!("{error:#}").contains("injected actual mapping"),
        "unexpected failure: {error:#}"
    );
    println!(
        "reference_gc_io_fault_exit cut={cut} value={expected} kind={kind:?} nth={nth} timing={timing:?} phase={} error={error:#}",
        store.transaction_state().durable_gc_phase()
    );
    std::io::stdout().flush()?;
    std::process::exit(73);
}

#[test]
fn reference_gc_real_io_fault_process_exit_and_cold_recovery() -> Result<()> {
    let (engine, module) = app()?;
    for cut in 0..3 {
        let directory = tempfile::tempdir()?;
        {
            let mut store = store(
                &engine,
                &module,
                directory.path(),
                TransactionStorageMode::Create { log_blocks: 256 },
                Collector::Reference,
            )?;
            let instance = Instance::new(&mut store, &module, &[])?;
            seed(&mut store, &instance, 41)?;
            collect(&mut store)?;
        }
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                CRASH_CHILD,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CRASH_DIR, directory.path())
            .env(CRASH_CUT, cut.to_string())
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(73),
            "cut {cut}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8(output.stdout)?.contains(&format!(
            "reference_gc_io_fault_exit cut={cut} value={}",
            501 + cut
        )));
        let mut reopened = store(
            &engine,
            &module,
            directory.path(),
            TransactionStorageMode::Open,
            Collector::Reference,
        )?;
        collect(&mut reopened)?;
        let instance = Instance::new(&mut reopened, &module, &[])?;
        assert_eq!(value(&mut reopened, &instance, "value")?, 501 + cut as i32);
        assert_eq!(value(&mut reopened, &instance, "alias")?, 1);
        write(&mut reopened, &instance, 601 + cut as i32)?;
        assert_eq!(value(&mut reopened, &instance, "value")?, 601 + cut as i32);
    }
    Ok(())
}

#[cfg(all(
    target_os = "linux",
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel"
))]
#[test]
#[ignore = "manual three-collector latency/thread comparison; run alone with --test-threads=1"]
fn reference_gc_three_collector_latency_comparison() -> Result<()> {
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    fn threads() -> Result<usize> {
        Ok(std::fs::read_dir("/proc/self/task")?.count())
    }
    // Process-wide thread observations include engine/test-harness threads and
    // this one sampling thread; they are not an exact GC worker count. The
    // sampling thread is reported explicitly and no runtime hooks are installed.
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let (engine, _) = engine_and_module()?;
    let graph = GRAPH
        .replace("(i32.const 128)", "(i32.const 4096)")
        .replace("(i32.const 127)", "(i32.const 4095)");
    let module = Module::new(&engine, graph)?;
    for collector in [
        Collector::Reference,
        Collector::RetainedGraph,
        Collector::ParallelSnapshot,
    ] {
        for trial in 1..=3 {
            let directory = tempfile::tempdir()?;
            let mut store = store(
                &engine,
                &module,
                directory.path(),
                TransactionStorageMode::Create { log_blocks: 256 },
                collector,
            )?;
            let instance = Instance::new(&mut store, &module, &[])?;
            // Identical durable inputs: a two-node cycle, 4,096 aliases in an
            // array, then obsolete versions. No mutator runs during collection.
            for n in 0..8 {
                seed(&mut store, &instance, n)?;
            }
            write(&mut store, &instance, 84)?;
            let config = TransactionPersistentGcConfig {
                max_slices: collector.supports_incremental_collection().then_some(1),
                interleave_transactions: false,
                ..Default::default()
            };
            let before_threads = threads()?;
            let stop = AtomicBool::new(false);
            let (first_ns, whole_ns, maintenance_ns, calls, peak_threads) =
                std::thread::scope(|scope| -> Result<_> {
                    let observer = scope.spawn(|| -> Result<usize> {
                        let mut peak = threads()?;
                        while !stop.load(Ordering::Acquire) {
                            peak = peak.max(threads()?);
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        Ok(peak)
                    });
                    let stop_on_drop = Stop(&stop);
                    let started = Instant::now();
                    let mut first_ns = 0;
                    let mut maintenance_ns = 0;
                    let mut calls = 0u64;
                    let outcome = loop {
                        let call_start = Instant::now();
                        let result = store.transaction_persistent_gc(config);
                        let elapsed = call_start.elapsed().as_nanos();
                        calls += 1;
                        if calls == 1 {
                            first_ns = elapsed;
                        }
                        maintenance_ns += elapsed;
                        match result {
                            Err(error) => break Err(error),
                            Ok(report) if report.complete => break Ok(()),
                            Ok(_) => {
                                if calls >= 100_000 || started.elapsed() > Duration::from_secs(120)
                                {
                                    break Err(crate::format_err!("collector comparison stalled"));
                                }
                                std::thread::yield_now();
                            }
                        }
                    };
                    let whole_ns = started.elapsed().as_nanos();
                    drop(stop_on_drop);
                    let peak = observer
                        .join()
                        .map_err(|_| crate::format_err!("thread observer panicked"))??;
                    outcome?;
                    Ok((first_ns, whole_ns, maintenance_ns, calls, peak))
                })?;
            let oracle = [
                value(&mut store, &instance, "value")? as u64,
                value(&mut store, &instance, "alias")? as u64,
                store
                    .transaction_object_table()
                    .persistent_object_ids()?
                    .len() as u64,
            ];
            assert_eq!(oracle, [84, 1, 3], "{collector:?} fixture differs");
            if collector == Collector::Reference {
                assert_eq!(calls, 1);
            }
            println!(
                "reference_gc_comparison {}",
                serde_json::json!({
                    "collector": format!("{collector:?}"), "trial": trial,
                    "workload": "4096-slot alias array, cyclic pair, eight graph versions",
                    "first_call_ns": first_ns, "whole_cycle_wall_ns": whole_ns,
                    "maintenance_call_ns": maintenance_ns, "maintenance_calls": calls,
                    "process_threads_before": before_threads,
                    "process_threads_sampled_peak": peak_threads, "observer_threads": 1,
                    "thread_sampling_period_ms": 1, "oracle": oracle,
                })
            );
        }
    }
    Ok(())
}
