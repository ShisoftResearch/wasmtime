use super::*;
use crate::runtime::transaction::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT;

fn fixture() -> Result<(Engine, Module)> {
    let (engine, _) = engine()?;
    let mut wat = INTERLEAVED.trim_end().strip_suffix(')').unwrap().to_owned();
    wat.push_str(
        r#"(tfunc (export "extra_value") (result i32)
          (tstruct.get $N $v (tref.cast_read (tglobal.get $extra)))))"#,
    );
    let module = Module::new(&engine, wat)?;
    Ok((engine, module))
}

/// Productive one-slice calls a cycle of this fixture may take: the bound on
/// progress, which load does not change. Measured alone on Genoa (default and
/// MVCC builds): 33 to reach the late commit, 540 with readers, 624 and 740
/// for the two retry rounds. Time bounds only a stall (see `GcTestPollBudget`).
const CLOSING_PREPARATION_PRODUCTIVE_LIMIT: u64 = 8192;

fn increment() -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(1),
        slice_work: 8,
        ..Default::default()
    }
}

#[test]
fn interleaved_gc_closing_preparation_retries_late_writes_then_finishes() -> Result<()> {
    for collector in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if !collector.is_available() {
            continue;
        }
        let directory = tempfile::tempdir()?;
        let (engine, module) = fixture()?;
        let mut profile = file_profile(
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 128 },
        );
        profile.persistent_collector = collector;
        let mut store = Store::new(&engine, ());
        store.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 64)?;
        let set = instance.get_typed_func::<i32, ()>(&mut store, "set")?;
        let extra = instance.get_typed_func::<(), ()>(&mut store, "extra")?;
        let abort = instance.get_typed_func::<(), ()>(&mut store, "abort")?;
        for round in 0..2 {
            let mut polls = GcTestPollBudget::new(
                format!("closing preparation {collector:?} round {round}"),
                CLOSING_PREPARATION_PRODUCTIVE_LIMIT,
                TRANSACTION_TEST_GATE_TIMEOUT,
            );
            let mut retries = 0;
            let mut writes = 0;
            let mut exclusive_fallback = false;
            loop {
                let report = store.transaction_persistent_gc(increment())?;
                polls.observe(report.clone())?;
                retries += report.closing_retries;
                assert!(retries <= 2);
                if report.complete {
                    break;
                }
                let closing = store.transaction_state().durable_gc_phase() == "seal";
                if closing && report.transactions_allowed && writes == retries && writes < 2 {
                    writes += 1;
                    set.call(&mut store, 200 + round * 10 + writes as i32)?;
                    extra.call(&mut store, ())?;
                    assert!(abort.call(&mut store, ()).is_err());
                }
                if closing && retries == 2 {
                    assert!(!report.transactions_allowed);
                    exclusive_fallback = true;
                }
                polls.pending()?;
            }
            assert_eq!((writes, retries), (2, 2));
            assert!(exclusive_fallback);
            assert_eq!(result(&mut store, &instance, "value")?, 202 + round * 10);
            assert_eq!(result(&mut store, &instance, "alias")?, 1);
            assert_eq!(result(&mut store, &instance, "extra_value")?, 123);
        }
        drop(store);
        profile.storage = file_profile(directory.path(), TransactionStorageMode::Open).storage;
        let mut reopened = Store::new(&engine, ());
        reopened.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut reopened, &module, &[])?;
        assert_eq!(result(&mut reopened, &instance, "value")?, 212);
        assert_eq!(result(&mut reopened, &instance, "alias")?, 1);
        assert_eq!(result(&mut reopened, &instance, "extra_value")?, 123);
    }
    Ok(())
}

#[test]
fn interleaved_gc_closing_preparation_reopens_after_late_commit() -> Result<()> {
    for collector in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if !collector.is_available() {
            continue;
        }
        let directory = tempfile::tempdir()?;
        let (engine, module) = fixture()?;
        let mut profile = file_profile(
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 128 },
        );
        profile.persistent_collector = collector;
        {
            let mut store = Store::new(&engine, ());
            store.configure_transaction_components(&module, &profile)?;
            let instance = Instance::new(&mut store, &module, &[])?;
            instance
                .get_typed_func::<i32, ()>(&mut store, "seed")?
                .call(&mut store, 64)?;
            let mut polls = GcTestPollBudget::new(
                format!("closing preparation {collector:?} before the late commit"),
                CLOSING_PREPARATION_PRODUCTIVE_LIMIT,
                TRANSACTION_TEST_GATE_TIMEOUT,
            );
            loop {
                let report = store.transaction_persistent_gc(increment())?;
                polls.observe(report.clone())?;
                if report.transactions_allowed
                    && store.transaction_state().durable_gc_phase() == "seal"
                {
                    break;
                }
                assert!(!report.complete);
                polls.pending()?;
            }
            instance
                .get_typed_func::<i32, ()>(&mut store, "set")?
                .call(&mut store, 251)?;
            instance
                .get_typed_func::<(), ()>(&mut store, "extra")?
                .call(&mut store, ())?;
        }
        profile.storage = file_profile(directory.path(), TransactionStorageMode::Open).storage;
        let mut store = Store::new(&engine, ());
        store.configure_transaction_components(&module, &profile)?;
        assert!(
            store
                .transaction_persistent_gc(TransactionPersistentGcConfig {
                    max_slices: None,
                    ..increment()
                })?
                .complete
        );
        let instance = Instance::new(&mut store, &module, &[])?;
        assert_eq!(result(&mut store, &instance, "value")?, 251);
        assert_eq!(result(&mut store, &instance, "extra_value")?, 123);
        assert_eq!(result(&mut store, &instance, "alias")?, 1);
    }
    Ok(())
}

#[test]
fn interleaved_gc_closing_preparation_readers_preserve_publication_stamp() -> Result<()> {
    for collector in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if !collector.is_available() {
            continue;
        }
        let directory = tempfile::tempdir()?;
        let (engine, module) = fixture()?;
        let mut profile = file_profile(
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 128 },
        );
        profile.persistent_collector = collector;
        let mut store = Store::new(&engine, ());
        store.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 64)?;
        let mut polls = GcTestPollBudget::new(
            format!("closing preparation {collector:?} readers"),
            CLOSING_PREPARATION_PRODUCTIVE_LIMIT,
            TRANSACTION_TEST_GATE_TIMEOUT,
        );
        let mut reads = 0;
        let mut retries = 0;
        loop {
            let report = store.transaction_persistent_gc(increment())?;
            polls.observe(report.clone())?;
            retries += report.closing_retries;
            if report.complete {
                break;
            }
            if report.transactions_allowed && store.transaction_state().durable_gc_phase() == "seal"
            {
                let before = store
                    .transaction_state()
                    .durable_log
                    .publication_observation();
                assert_eq!(result(&mut store, &instance, "value")?, 10);
                assert_eq!(result(&mut store, &instance, "alias")?, 1);
                assert_eq!(
                    store
                        .transaction_state()
                        .durable_log
                        .publication_observation(),
                    before
                );
                reads += 1;
            }
            polls.pending()?;
        }
        assert!(reads > 1);
        assert_eq!(retries, 0);
    }
    Ok(())
}
