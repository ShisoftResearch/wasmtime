use super::*;
use crate::runtime::transaction::gc_test_support::GC_TEST_STALL_TIMEOUT;

/// Productive one-slice calls the cycle may take: the bound on progress,
/// which load does not change. Measured alone on Selene: 242 (offset-moving),
/// 364 (offset), 540 (parallel + MVCC). Time bounds only a stall (see
/// `GcTestPollBudget`).
const INTERLEAVED_PRODUCTIVE_LIMIT: u64 = 4096;

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn interleaved_gc_reuses_frozen_root_inventories() -> Result<()> {
    let (engine, module) = engine()?;
    let directory = tempfile::tempdir()?;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &file_profile(
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 128 },
        ),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 64)?;
    let config = TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(1),
        slice_work: 8,
        ..Default::default()
    };
    // Load slows each call, not their number: bound the productive calls and
    // guard only a stall. A 60 s bound on the whole loop failed this test on
    // a loaded host.
    let mut polls = GcTestPollBudget::new(
        "frozen root inventory reuse".into(),
        INTERLEAVED_PRODUCTIVE_LIMIT,
        GC_TEST_STALL_TIMEOUT,
    );
    let mut reused_capture = false;
    let mut reused_trace = false;
    let mut reused_close = false;
    let mut reused_private_preparation = false;
    loop {
        let state = store.transaction_state();
        let phase = state.durable_gc_phase();
        let needs_roots = state.durable_gc_needs_root_handles(config);
        let report = store.transaction_persistent_gc(config)?;
        polls.observe(report.clone())?;
        assert_eq!(report.root_inventories, u64::from(needs_roots));
        if !needs_roots {
            assert_eq!(report.root_handles, 0);
            assert_eq!(report.root_enumeration_nanos, 0);
            reused_capture |= phase == "capture";
            reused_trace |= phase == "mark";
            reused_close |= phase == "seal";
            reused_private_preparation |= phase == "seal" && report.transactions_allowed;
        }
        if report.complete {
            break;
        }
        polls.pending()?;
    }
    assert!(reused_capture && reused_trace && reused_close && reused_private_preparation);
    assert_eq!(result(&mut store, &instance, "value")?, 10);
    drop(store);
    let mut reopened = Store::new(&engine, ());
    reopened.configure_transaction_components(
        &module,
        &file_profile(directory.path(), TransactionStorageMode::Open),
    )?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(result(&mut reopened, &instance, "value")?, 10);
    Ok(())
}
