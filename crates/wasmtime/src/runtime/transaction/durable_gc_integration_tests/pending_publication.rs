//! Actual public Store recovery after every original Store/native owner closes.
use super::*;
use crate::runtime::transaction::gc_test_support::GcTestPollBudget;
use crate::runtime::vm::block_region::{
    MappingIoFaultKind, MappingIoFaultTiming, StorageBackingPin, inject_mapping_io_fault,
    io_measurement,
};

// The fault is armed after a reserved publication has yielded to its caller.
// Reference cannot expose that partial state; its real-I/O fault/cold-recovery
// counterpart lives in reference::reference_gc_real_io_fault_process_exit_and_cold_recovery.
#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel"
))]
#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn durable_gc_public_dropped_publication_reopens_and_retries_with_original_owner() -> Result<()> {
    for kind in [
        MappingIoFaultKind::Write,
        MappingIoFaultKind::Flush,
        MappingIoFaultKind::FenceData,
    ] {
        for timing in [MappingIoFaultTiming::Before, MappingIoFaultTiming::After] {
            let directory = tempfile::tempdir()?;
            let memory = directory.path().join("memory");
            let log = directory.path().join("log");
            let (engine, module) = engine_and_module()?;
            let mut store = Store::new(&engine, ());
            store.create_transaction_storage(&module, &memory, &log, 96)?;
            let instance = Instance::new(&mut store, &module, &[])?;
            instance
                .get_typed_func::<i32, ()>(&mut store, "seed")?
                .call(&mut store, 64)?;
            let mut reserved = false;
            let mut polls = GcTestPollBudget::new(
                format!("reserved publication kind={kind:?}, timing={timing:?}"),
                10000,
                crate::runtime::transaction::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT,
            );
            while !reserved {
                let report = store.transaction_persistent_gc(small_slices(Some(1)))?;
                let observed_reservation = report.control_capture_encoded_records > 0;
                let complete = report.complete;
                if !complete {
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
                        "reserved publication phase={}",
                        store.transaction_state().durable_gc_phase()
                    )
                })?;
                if observed_reservation {
                    reserved = true;
                    break;
                }
                ensure!(
                    !complete,
                    "GC completed before a control reservation was observed: \
                     kind={kind:?}, timing={timing:?}, polls={polls:?}"
                );
                polls.pending().with_context(|| {
                    format!(
                        "reserved publication phase={}, committed_progress={:?}",
                        store.transaction_state().durable_gc_phase(),
                        store.transaction_state().committed_gc_progress_for_test()
                    )
                })?;
            }
            ensure!(
                reserved,
                "GC never reached reserved publication: kind={kind:?}, timing={timing:?}, \
                 polls={polls:?}, phase={}, parallel_waiting={:?}, committed_progress={:?}",
                store.transaction_state().durable_gc_phase(),
                {
                    #[cfg(feature = "transaction-gc-parallel")]
                    {
                        Some(
                            store
                                .transaction_state()
                                .parallel_trace_waiting_report(small_slices(Some(1)))
                                .is_some(),
                        )
                    }
                    #[cfg(not(feature = "transaction-gc-parallel"))]
                    {
                        None::<bool>
                    }
                },
                store.transaction_state().committed_gc_progress_for_test(),
            );
            let pin = StorageBackingPin::open_existing(&log)?;
            let fault = inject_mapping_io_fault(pin.key().clone(), kind, 1, timing);
            // Encoding and reservation are read-only finalization units. Keep
            // the actual-I/O fault armed until the first reserved write runs.
            let mut failure = None;
            for _ in 0..8 {
                match store.transaction_persistent_gc(small_slices(Some(1))) {
                    Ok(report) => ensure!(
                        !report.complete,
                        "faulted publication unexpectedly completed"
                    ),
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            let error = failure.context("reserved publication performed no matching I/O")?;
            ensure!(
                format!("{error:#}").contains("injected actual mapping"),
                "unexpected publication error: {error:#}"
            );
            drop(fault);
            drop(store);

            let (engine, module, _noise) = if matches!(timing, MappingIoFaultTiming::After) {
                drop(module);
                drop(engine);
                let mut config = Config::new();
                config.wasm_gc(true).retain_wasm_bytecode(true);
                let engine = Engine::new(&config)?;
                let noise = Module::new(&engine, "(module (type (struct (field i64))))")?;
                let module = Module::new(&engine, GRAPH)?;
                (engine, module, Some(noise))
            } else {
                (engine, module, None)
            };

            // Reject a different linear file before resuming persistent writes.
            if memory.exists() {
                let wrong = directory.path().join("wrong-memory");
                std::fs::copy(&memory, &wrong)?;
                let before = std::fs::read(&log)?;
                {
                    let _io = io_measurement::begin();
                    let mut rejected = Store::new(&engine, ());
                    let error = rejected
                        .open_transaction_storage(&module, &wrong, &log)
                        .unwrap_err();
                    ensure!(
                        format!("{error:#}").contains("pending linear storage backing changed"),
                        "wrong rejection: {error:#}"
                    );
                    let seen = io_measurement::snapshot();
                    assert_eq!(seen.write_attempted_calls, 0);
                    assert_eq!(seen.flush_attempted_calls, 0);
                    assert_eq!(seen.fence_data_attempted_calls, 0);
                    assert_eq!(seen.fence_all_attempted_calls, 0);
                }
                assert_eq!(std::fs::read(&log)?, before);
            }

            // The first fresh Store also loses its retry acknowledgement.
            let fault = inject_mapping_io_fault(
                pin.key().clone(),
                MappingIoFaultKind::FenceData,
                1,
                MappingIoFaultTiming::After,
            );
            let mut interrupted = Store::new(&engine, ());
            let error = interrupted
                .open_transaction_storage(&module, &memory, &log)
                .unwrap_err();
            ensure!(
                format!("{error:#}").contains("injected actual mapping"),
                "unexpected adoption error: {error:#}"
            );
            drop(fault);
            drop(interrupted);

            let mut reopened = Store::new(&engine, ());
            reopened.open_transaction_storage(&module, &memory, &log)?;
            let instance = Instance::new(&mut reopened, &module, &[])?;
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut reopened, "value")?
                    .call(&mut reopened, ())?,
                64
            );
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut reopened, "alias")?
                    .call(&mut reopened, ())?,
                1
            );
            assert!(
                reopened
                    .transaction_persistent_gc(small_slices(None))?
                    .complete
            );
            // Exercise ordinary direct reservation/write on the same adopted
            // backend after moving GC, not merely read its recovered state.
            instance
                .get_typed_func::<i32, ()>(&mut reopened, "set")?
                .call(&mut reopened, 65)?;
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut reopened, "value")?
                    .call(&mut reopened, ())?,
                65
            );
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut reopened, "alias")?
                    .call(&mut reopened, ())?,
                1
            );
            drop(reopened);
            // No quarantined owner/session remains to block an ordinary restart.
            let mut fresh = Store::new(&engine, ());
            fresh.open_transaction_storage(&module, &memory, &log)?;
            let instance = Instance::new(&mut fresh, &module, &[])?;
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut fresh, "value")?
                    .call(&mut fresh, ())?,
                65
            );
            assert_eq!(
                instance
                    .get_typed_func::<(), i32>(&mut fresh, "alias")?
                    .call(&mut fresh, ())?,
                1
            );
        }
    }
    Ok(())
}
