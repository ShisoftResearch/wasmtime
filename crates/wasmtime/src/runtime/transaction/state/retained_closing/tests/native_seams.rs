use super::*;
use crate::{
    Config, Engine, Instance, Module, Store, TransactionComponentConfig, TransactionStorageConfig,
    TransactionStorageMode,
};
use crate::runtime::transaction::gc_test_support::GcTestPollBudget;
use crate::runtime::transaction::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT;

/// Productive one-slice calls each fixture cycle below may take: the bound on
/// progress, which load does not change. Measured alone on Genoa (default
/// build): 680 to the partial storage gather, 2871 for the late volatile root
/// cycle. Time bounds only a stall (see `GcTestPollBudget`).
const NATIVE_SEAM_PRODUCTIVE_LIMIT: u64 = 16384;

fn fixture(
    algorithm: TransactionPersistentCollector,
    directory: &std::path::Path,
) -> Result<(Engine, Module, TransactionComponentConfig)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(
        &engine,
        r#"(module
      (type $N (tstruct (field $v (mut i32)) (field $next (mut (tref null $N)))))
      (pglobal $root (mut (tref null $N)) (tref.null $N))
      (pglobal $alias (mut (tref null $N)) (tref.null $N))
      (tglobal $volatile (mut (tref null $N)) (tref.null $N))
      (tfunc (export "seed") (local $a (tref null $N)) (local $b (tref null $N))
        (local.set $a (tstruct.new $N (i32.const 10) (tref.null $N)))
        (local.set $b (tstruct.new $N (i32.const 20) (local.get $a)))
        (tstruct.set $N $next (tref.cast_write (local.get $a)) (local.get $b))
        (tglobal.set $root (local.get $a)) (tglobal.set $alias (local.get $a)))
      (tfunc (export "replace_root")
        (tglobal.set $root (tstruct.new $N (i32.const 88) (tglobal.get $alias))))
      (tfunc (export "make_volatile")
        (tglobal.set $volatile (tstruct.new $N (i32.const 777) (tglobal.get $root))))
      (tfunc (export "value") (result i32)
        (tstruct.get $N $v (tref.cast_read (tglobal.get $root))))
      (tfunc (export "alias_value") (result i32)
        (tstruct.get $N $v (tref.cast_read (tglobal.get $alias))))
      (tfunc (export "root_next_is_alias") (result i32)
        (tref.eq (tstruct.get $N $next (tref.cast_read (tglobal.get $root))) (tglobal.get $alias)))
      (tfunc (export "volatile_value") (result i32)
        (tstruct.get $N $v (tref.cast_read (tglobal.get $volatile))))
      (tfunc (export "volatile_next_is_root") (result i32)
        (tref.eq (tstruct.get $N $next (tref.cast_read (tglobal.get $volatile))) (tglobal.get $root))))"#,
    )?;
    let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode: TransactionStorageMode::Create { log_blocks: 128 },
    });
    profile.persistent_collector = algorithm;
    Ok((engine, module, profile))
}

fn increment() -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(1),
        slice_bytes: 64,
        slice_work: 1,
        ..Default::default()
    }
}

fn read(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, name)?
        .call(store, ())
}

#[test]
fn closing_restart_preserves_partial_storage_gather_ids_and_live_cursor() -> Result<()> {
    for algorithm in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if !algorithm.is_available() {
            continue;
        }
        let directory = tempfile::tempdir()?;
        let (engine, module, mut profile) = fixture(algorithm, directory.path())?;
        let mut store = Store::new(&engine, ());
        store.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        let mut polls = GcTestPollBudget::new(
            format!("partial storage gather {algorithm:?}"),
            NATIVE_SEAM_PRODUCTIVE_LIMIT,
            TRANSACTION_TEST_GATE_TIMEOUT,
        );
        // Force the existing storage-gather path for Parallel too. Completed
        // workers are gone before F starts; no runtime/parser hook is added.
        loop {
            let report = store.transaction_persistent_gc(increment())?;
            polls.observe(report.clone())?;
            assert!(!report.complete);
            polls.pending().context("E completion stalled")?;
            if let Some(cycle) = store.transaction_state_mut().paged_gc.as_mut() {
                if cycle.collector.complete() && cycle.closing.is_none() {
                    #[cfg(feature = "transaction-gc-parallel")]
                    {
                        cycle.parallel_trace.take();
                    }
                    break;
                }
            } else {
                // Bounded source preparation precedes cycle publication.
                assert!(store.transaction_state().gc_capture.is_some());
                assert!(report.slices <= 1);
            }
            std::thread::yield_now();
        }
        let (partial, mut expected_live) = loop {
            let report = store.transaction_persistent_gc(increment())?;
            polls.observe(report.clone())?;
            assert!(report.slices <= 1 && !report.complete);
            if let Some(RetainedClosing::Ready(ready)) = store
                .transaction_state()
                .paged_gc
                .as_ref()
                .and_then(|cycle| cycle.closing.as_ref())
                && matches!(ready.phase, Phase::Gather)
                && !ready.marked_e.is_empty()
            {
                assert!(report.transactions_allowed);
                break (ready.marked_e.clone(), ready.live);
            }
            polls
                .pending()
                .context("partial storage gather was not reached")?;
            std::thread::yield_now();
        };
        instance
            .get_typed_func::<(), ()>(&mut store, "replace_root")?
            .call(&mut store, ())?;
        let retried = store.transaction_persistent_gc(increment())?;
        assert_eq!(retried.closing_retries, 1);
        assert!(retried.slices <= 1 && !retried.complete);
        let state = store.transaction_state();
        let cycle = state.paged_gc.as_ref().unwrap();
        let Some(RetainedClosing::Capturing(preparing)) = cycle.closing.as_ref() else {
            bail!("late root commit did not restart private F capture");
        };
        assert_eq!(preparing.marks.ids, partial);
        assert!(!preparing.marks.complete);
        let mut actual_live = preparing.marks.live;
        let mut reader = state.durable_log.gc_page_reader()?;
        let mut remaining = cycle.collector.completed_mark_reads(&mut reader)?;
        let expected_next = remaining.next_live(&mut expected_live)?;
        assert!(
            expected_next.is_some(),
            "the seam must leave another E mark to gather"
        );
        assert_eq!(remaining.next_live(&mut actual_live)?, expected_next);
        assert!(decode_final_view_ref(cycle.collector.context())?.is_none());
        drop(remaining);
        assert!(
            store
                .transaction_persistent_gc(TransactionPersistentGcConfig {
                    max_slices: None,
                    ..increment()
                })?
                .complete
        );
        assert_eq!(read(&mut store, &instance, "value")?, 88);
        assert_eq!(read(&mut store, &instance, "alias_value")?, 10);
        assert_eq!(read(&mut store, &instance, "root_next_is_alias")?, 1);
        drop(store);
        profile.storage = TransactionStorageConfig::FileBacked {
            memory_path: directory.path().join("memory"),
            log_path: directory.path().join("log"),
            mode: TransactionStorageMode::Open,
        };
        let mut store = Store::new(&engine, ());
        store.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        assert_eq!(read(&mut store, &instance, "value")?, 88);
        assert_eq!(read(&mut store, &instance, "alias_value")?, 10);
        assert_eq!(read(&mut store, &instance, "root_next_is_alias")?, 1);
    }
    Ok(())
}

#[test]
fn closing_handoff_observes_new_volatile_root_and_its_persistent_alias() -> Result<()> {
    for algorithm in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if !algorithm.is_available() {
            continue;
        }
        let directory = tempfile::tempdir()?;
        let (engine, module, profile) = fixture(algorithm, directory.path())?;
        let mut store = Store::new(&engine, ());
        store.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        let mut polls = GcTestPollBudget::new(
            format!("late volatile root closing {algorithm:?}"),
            NATIVE_SEAM_PRODUCTIVE_LIMIT,
            TRANSACTION_TEST_GATE_TIMEOUT,
        );
        loop {
            let report = store.transaction_persistent_gc(increment())?;
            polls.observe(report.clone())?;
            assert!(report.slices <= 1 && !report.complete);
            if let Some(RetainedClosing::Ready(ready)) = store
                .transaction_state()
                .paged_gc
                .as_ref()
                .and_then(|cycle| cycle.closing.as_ref())
                && matches!(ready.phase, Phase::Prepare)
            {
                assert!(report.transactions_allowed);
                break;
            }
            polls
                .pending()
                .context("private Prepare phase was not reached")?;
            std::thread::yield_now();
        }
        instance
            .get_typed_func::<(), ()>(&mut store, "make_volatile")?
            .call(&mut store, ())?;
        // Either a source retry or unchanged durable publication observation is
        // valid. In both cases the eventual Handoff must request fresh handles.
        let mut handoff = false;
        loop {
            if let Some(closing @ RetainedClosing::Ready(ready)) = store
                .transaction_state()
                .paged_gc
                .as_ref()
                .and_then(|cycle| cycle.closing.as_ref())
                && matches!(ready.phase, Phase::Handoff)
            {
                assert!(closing.needs_root_handles(increment()));
                handoff = true;
            }
            let report = store.transaction_persistent_gc(increment())?;
            polls.observe(report.clone())?;
            assert!(report.slices <= 1);
            if report.complete {
                break;
            }
            polls
                .pending()
                .context("late volatile root closing stalled")?;
            std::thread::yield_now();
        }
        assert!(handoff);
        assert_eq!(read(&mut store, &instance, "volatile_value")?, 777);
        assert_eq!(read(&mut store, &instance, "volatile_next_is_root")?, 1);
        assert_eq!(read(&mut store, &instance, "value")?, 10);
    }
    Ok(())
}
