use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;

#[cfg(all(feature = "cranelift", feature = "gc", feature = "wat", unix))]
mod native_seams;

#[test]
fn closing_delta_checks_e_before_collecting_current_changes_and_counts_union() {
    let e = BTreeMap::from([(1, 1), (2, 2), (3, 1)]);
    let f = BTreeMap::from([(1, 1), (2, 3), (3, 1), (4, 1)]);
    let marks = BTreeSet::from([2, 9]);
    for work in [1, 3, u64::MAX] {
        let mut cursor = DeltaCursor::default();
        loop {
            let p = cursor
                .step(&e, &f, &marks, ReadBudget { bytes: 0, work })
                .unwrap();
            assert!(p.work <= work);
            assert_eq!(p.bytes, 0);
            if p.done {
                break;
            }
            assert!(p.work > 0);
        }
        assert_eq!(cursor.union_count(&marks), 3);
        let (delta, extra) = cursor.finish().unwrap();
        assert_eq!(delta, BTreeSet::from([2, 4]));
        assert_eq!(extra, 1);
    }
    for f in [BTreeMap::new(), BTreeMap::from([(1, 0)])] {
        let mut cursor = DeltaCursor::default();
        assert!(
            cursor
                .step(
                    &BTreeMap::from([(1, 1)]),
                    &f,
                    &BTreeSet::new(),
                    ReadBudget { bytes: 0, work: 1 }
                )
                .is_err()
        );
        assert!(cursor.finish().is_err());
    }
}

#[test]
fn closing_frontier_encoding_matches_exact_legacy_bytes_at_small_and_drain_budgets() {
    let named = BTreeMap::from([(7, 3), (19, 5)]);
    let expected = frontier::encode(&named, 50, 19).unwrap();
    for budget in [
        ReadBudget { bytes: 1, work: 1 },
        ReadBudget {
            bytes: 1,
            work: 128,
        },
        ReadBudget { bytes: 56, work: 3 },
        ReadBudget {
            bytes: u64::MAX,
            work: u64::MAX,
        },
    ] {
        let mut cursor = FrontierEncoder::new(named.clone(), 50, 19).unwrap();
        loop {
            let p = cursor.step(budget).unwrap();
            assert!(p.bytes <= budget.bytes && p.work <= budget.work);
            if p.done {
                break;
            }
            assert!(p.work > 0);
        }
        assert_eq!(cursor.finish().unwrap(), expected);
    }
    for (named, anonymous) in [
        (BTreeMap::from([(7, 1)]), u64::MAX),
        (BTreeMap::from([(0x1fff_fffe, 1)]), 0),
    ] {
        assert!(frontier::encode(&named, 50, anonymous).is_err());
        let mut cursor = FrontierEncoder::new(named, 50, anonymous).unwrap();
        assert!(
            cursor
                .step(ReadBudget {
                    bytes: u64::MAX,
                    work: u64::MAX
                })
                .is_err()
        );
        assert!(cursor.finish().is_err());
    }
}

/// Productive one-slice calls the closing-sources fixture may take before
/// its second retry: the bound on progress, which load does not change.
/// Measured alone on Genoa (default and MVCC builds): 38.
#[cfg(all(feature = "cranelift", feature = "gc", feature = "wat", unix))]
const CLOSING_SOURCES_PRODUCTIVE_LIMIT: u64 = 1024;

#[test]
#[cfg(all(feature = "cranelift", feature = "gc", feature = "wat", unix))]
fn closing_sources_retry_before_f_then_closed_fallback_drains_same_helpers_and_reopens()
-> Result<()> {
    use crate::{
        Config, Engine, Instance, Module, Store, TransactionComponentConfig,
        TransactionStorageConfig, TransactionStorageMode,
    };
    for algorithm in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if !algorithm.is_available() {
            continue;
        }
        let directory = tempfile::tempdir()?;
        let mut engine_config = Config::new();
        engine_config.wasm_gc(true).retain_wasm_bytecode(true);
        let engine = Engine::new(&engine_config)?;
        let module = Module::new(
            &engine,
            r#"(module
          (type $N (tstruct (field $v (mut i32)) (field $next (mut (tref null $N)))))
          (pglobal $root (mut (tref null $N)) (tref.null $N))
          (pglobal $alias (mut (tref null $N)) (tref.null $N))
          (tfunc (export "seed") (local $a (tref null $N)) (local $b (tref null $N))
            (local.set $a (tstruct.new $N (i32.const 10) (tref.null $N)))
            (local.set $b (tstruct.new $N (i32.const 20) (local.get $a)))
            (tstruct.set $N $next (tref.cast_write (local.get $a)) (local.get $b))
            (tglobal.set $root (local.get $a)) (tglobal.set $alias (local.get $a)))
          (tfunc (export "set") (param i32)
            (tstruct.set $N $v (tref.cast_write (tglobal.get $root)) (local.get 0)))
          (tfunc (export "value") (result i32)
            (tstruct.get $N $v (tref.cast_read (tglobal.get $root))))
          (tfunc (export "alias") (result i32)
            (tref.eq (tglobal.get $root) (tglobal.get $alias))))"#,
        )?;
        let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
            memory_path: directory.path().join("memory"),
            log_path: directory.path().join("log"),
            mode: TransactionStorageMode::Create { log_blocks: 128 },
        });
        profile.persistent_collector = algorithm;
        let mut store = Store::new(&engine, ());
        store.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        let set = instance.get_typed_func::<i32, ()>(&mut store, "set")?;
        let config = TransactionPersistentGcConfig {
            interleave_transactions: true,
            max_slices: Some(1),
            slice_bytes: 64,
            slice_work: 1,
            ..Default::default()
        };
        // Productive calls bound progress; time bounds only a stall.
        let mut polls = crate::runtime::transaction::gc_test_support::GcTestPollBudget::new(
            format!("F source preparation {algorithm:?}"),
            CLOSING_SOURCES_PRODUCTIVE_LIMIT,
            crate::runtime::transaction::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT,
        );
        let mut writes = 0;
        let mut retries = 0;
        loop {
            let report = store.transaction_persistent_gc(config)?;
            polls.observe(report.clone())?;
            assert!(report.slices <= 1);
            retries += report.closing_retries;
            let state = store.transaction_state();
            if let Some(cycle) = state.paged_gc.as_ref()
                && matches!(cycle.closing.as_ref(), Some(RetainedClosing::Capturing(_)))
            {
                assert_eq!(report.durable_batches, 0);
                assert!(decode_final_view_ref(cycle.collector.context())?.is_none());
                if report.transactions_allowed && writes == retries && writes < 2 {
                    writes += 1;
                    set.call(&mut store, 100 + writes as i32)?;
                }
            }
            assert!(!report.complete);
            if retries == 2 {
                assert!(!report.transactions_allowed);
                break;
            }
            polls.pending().context("F source preparation stalled")?;
            std::thread::yield_now();
        }
        assert_eq!(writes, 2);
        // Closed fallback retains the configured budget; it does not turn a
        // bounded call into a synchronous source scan after invalidation.
        for _ in 0..3 {
            let report = store.transaction_persistent_gc(config)?;
            assert!(report.slices <= 1);
            assert!(!report.transactions_allowed);
            assert!(!report.complete);
            let cycle = store.transaction_state().paged_gc.as_ref().unwrap();
            assert!(matches!(
                cycle.closing.as_ref(),
                Some(RetainedClosing::Capturing(_))
            ));
            assert!(decode_final_view_ref(cycle.collector.context())?.is_none());
        }
        assert!(
            store
                .transaction_persistent_gc(TransactionPersistentGcConfig {
                    max_slices: None,
                    ..config
                })?
                .complete
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "value")?
                .call(&mut store, ())?,
            102
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "alias")?
                .call(&mut store, ())?,
            1
        );
        drop(store);
        profile.storage = TransactionStorageConfig::FileBacked {
            memory_path: directory.path().join("memory"),
            log_path: directory.path().join("log"),
            mode: TransactionStorageMode::Open,
        };
        let mut store = Store::new(&engine, ());
        store.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "value")?
                .call(&mut store, ())?,
            102
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "alias")?
                .call(&mut store, ())?,
            1
        );
    }
    Ok(())
}
