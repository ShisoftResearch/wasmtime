//! The public trace-cycle identity remains distinct from moving authority.
use super::*;
use crate::runtime::vm::block_region::ValidatedControlBundle;

fn selected_moving_epoch(store: &Store<()>) -> Result<u64> {
    // Return only the epoch: no mapped source or selected inventory stays pinned
    // while the next collection reclaims the previous physical graph.
    let reader = store.transaction_state().durable_log.gc_page_reader()?;
    let selected = ValidatedControlBundle::read_selected(&reader, 0)?
        .context("completed moving collection has no selected control seal")?;
    selected
        .moves()
        .map(|w| w.record().epoch)
        .max()
        .context("completed moving collection published no moving authority")
}

#[test]
fn moving_completion_preserves_trace_report_epoch_and_advances_authority_floor() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let (engine, module) = engine_and_module()?;
    // A collector that runs the epoch (in-place homes default to the
    // reference collector, which does not).
    let collector = match crate::TransactionPersistentCollector::default() {
        c if c.runs_moving_epoch() => c,
        _ => crate::TransactionPersistentCollector::RetainedGraph,
    };
    let profile = |mode| {
        let mut profile =
            crate::TransactionComponentConfig::new(crate::TransactionStorageConfig::FileBacked {
                memory_path: memory.clone(),
                log_path: log.clone(),
                mode,
            });
        profile.persistent_collector = collector;
        profile
    };
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(crate::TransactionStorageMode::Create { log_blocks: 256 }),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 42)?;
    let mut previous_authority = None;
    for _ in 0..2 {
        let trace = store.transaction_persistent_gc(small_slices(Some(32)))?;
        assert!(!trace.complete);
        assert!(trace.epoch > 0);
        if let Some(authority) = previous_authority {
            assert!(
                trace.epoch > authority,
                "a new trace reused the previous moving authority epoch"
            );
        }
        let completed = store.transaction_persistent_gc(small_slices(None))?;
        assert!(completed.complete && completed.transactions_allowed);
        assert_eq!(
            completed.epoch, trace.epoch,
            "public completion must retain the durable trace-cycle identity"
        );
        assert!(completed.copied_objects > 0 && completed.copied_bytes > 0);
        let authority = selected_moving_epoch(&store)?;
        assert!(
            authority > trace.epoch,
            "physical movement must use its separate later authority epoch"
        );
        previous_authority = Some(authority);
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "value")?
                .call(&mut store, ())?,
            42
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "alias")?
                .call(&mut store, ())?,
            1
        );
    }
    drop(store);
    let mut reopened = Store::new(&engine, ());
    reopened.configure_transaction_components(
        &module,
        &profile(crate::TransactionStorageMode::Open),
    )?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "value")?
            .call(&mut reopened, ())?,
        42
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut reopened, "alias")?
            .call(&mut reopened, ())?,
        1
    );
    Ok(())
}
