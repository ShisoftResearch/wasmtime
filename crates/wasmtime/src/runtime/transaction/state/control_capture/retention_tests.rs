//! Public Store/State completion must perform resident cleanup after both
//! optional-forget outcomes. Keep one Store and Instance across every round.
use super::*;
use crate::runtime::transaction::gc_test_support::GcTestPollBudget;
use crate::{Config, Engine, Instance, Module, Store};

const GRAPH: &str = r#"
(module
  (rec (type $N (tstruct (field $v (mut i32)) (field $self (mut (tref null $N))))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $anchor (mut (tref null $N)) (tref.null $N))
  (pglobal $alias (mut (tref null $N)) (tref.null $N))
  (tfunc $node (param $v i32) (result (tref $N)) (local $n (tref null $N))
    (local.set $n (tstruct.new $N (local.get $v) (tref.null $N)))
    (tstruct.set $N $self (tref.cast_write (local.get $n)) (local.get $n))
    (tref.as_non_null (local.get $n)))
  (tfunc (export "seed")
    (tglobal.set $anchor (tcall $node (i32.const 7)))
    (tglobal.set $alias (tglobal.get $anchor))
    (tglobal.set $root (tcall $node (i32.const 11))))
  (tfunc (export "replace") (param $v i32)
    (tglobal.set $root (tcall $node (local.get $v))))
  (tfunc (export "check") (result i32 i32 i32 i32 i32)
    (tstruct.get $N $v (tref.cast_read (tglobal.get $root)))
    (tref.eq (tglobal.get $root) (tstruct.get $N $self (tref.cast_read (tglobal.get $root))))
    (tstruct.get $N $v (tref.cast_read (tglobal.get $anchor)))
    (tref.eq (tglobal.get $anchor) (tstruct.get $N $self (tref.cast_read (tglobal.get $anchor))))
    (tref.eq (tglobal.get $anchor) (tglobal.get $alias))))
"#;

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn public_same_store_gc_completes_resident_sweep_after_forget_and_defer() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(&module, &memory, &log, 256)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    let mut with_forget = 0;
    let mut without_forget = 0;
    let mut steady_cells = None;
    let gc_config = TransactionPersistentGcConfig {
        max_slices: crate::TransactionPersistentCollector::default()
            .supports_incremental_collection()
            .then_some(16),
        ..Default::default()
    };
    for round in 0..20 {
        if round != 0 {
            instance
                .get_typed_func::<i32, ()>(&mut store, "replace")?
                .call(&mut store, 11 + round)?;
        }
        let mut forgotten = 0;
        let mut complete = false;
        // The poll count bounds progress; the time limit is only a hang guard
        // (one round took 11 s under the full parallel suite).
        let mut polls = GcTestPollBudget::new(
            format!("resident sweep round {round}"),
            1000,
            std::time::Duration::from_secs(120),
        );
        while !complete {
            let report = store.transaction_persistent_gc(gc_config)?;
            forgotten += report.control_forget_batches;
            let finished = report.complete;
            if !finished {
                // Admission stays closed on every incomplete poll, including
                // zero-slice waits and the last productive call before failure.
                assert!(
                    store
                        .transaction_state()
                        .shared_region_runtime_for_publication()
                        .unwrap()
                        .begin_user_transaction_region()
                        .is_err()
                );
            }
            polls.observe(report).with_context(|| {
                format!(
                    "resident sweep round {round}, phase={}",
                    store.transaction_state().durable_gc_phase()
                )
            })?;
            complete = finished;
            if !complete {
                polls.pending().with_context(|| {
                    format!(
                        "resident sweep round {round}, phase={}, committed_progress={:?}",
                        store.transaction_state().durable_gc_phase(),
                        store.transaction_state().committed_gc_progress_for_test()
                    )
                })?;
            }
        }
        assert!(
            complete,
            "round={round}, forgotten={forgotten}, polls={polls:?}, \
             phase={}, parallel_waiting={:?}, committed_progress={:?}, \
             paged_status(postmark,finalized,cleanup_done,resident_done,control_finalizing)={:?}",
            store.transaction_state().durable_gc_phase(),
            {
                #[cfg(feature = "transaction-gc-parallel")]
                {
                    Some(
                        store
                            .transaction_state()
                            .parallel_trace_waiting_report(gc_config)
                            .is_some(),
                    )
                }
                #[cfg(not(feature = "transaction-gc-parallel"))]
                {
                    None::<bool>
                }
            },
            store.transaction_state().committed_gc_progress_for_test(),
            store.transaction_state().paged_gc.as_ref().map(|cycle| (
                cycle.postmark,
                cycle.finalized,
                cycle.cleanup_done,
                cycle.resident_done,
                cycle
                    .control
                    .as_ref()
                    .map(|control| control.is_finalizing()),
            )),
        );
        if forgotten == 0 {
            without_forget += 1;
        } else {
            with_forget += 1;
        }
        let objects = store.transaction_object_table();
        let usage = objects.heap.usage();
        assert_eq!(objects.live_count(), 2);
        assert_eq!(objects.metadata_entry_count_for_test(), 2);
        assert_eq!(
            usage.occupied_cells, 2,
            "GC reported complete before its resident sweep, round {round}"
        );
        assert_eq!(usage.mapped_records, 2);
        assert_eq!(usage.volatile_records, 0);
        if round > 0 {
            // Warm the first ordinary-update path once, then require reuse
            // across every remaining collection, rather than inventing a cap.
            let baseline = *steady_cells.get_or_insert(usage.record_cells);
            assert_eq!(usage.record_cells, baseline);
        }
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32, i32, i32, i32)>(&mut store, "check")?
                .call(&mut store, ())?,
            (11 + round, 1, 7, 1, 1)
        );
    }
    assert!(
        without_forget > 0,
        "fixture did not exercise deferred forget completion"
    );
    assert!(
        with_forget > 0,
        "fixture did not exercise installed forget completion"
    );
    drop(store);
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32, i32, i32, i32)>(&mut reopened, "check")?
            .call(&mut reopened, ())?,
        (30, 1, 7, 1, 1)
    );
    Ok(())
}
