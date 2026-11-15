use super::*;
use std::time::Duration;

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

fn increment() -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(1),
        slice_work: 8,
        ..Default::default()
    }
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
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
            let started = Instant::now();
            let mut retries = 0;
            let mut writes = 0;
            let mut exclusive_fallback = false;
            loop {
                let report = store.transaction_persistent_gc(increment())?;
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
                if report.slices == 0 {
                    std::thread::yield_now();
                }
                ensure!(started.elapsed() < Duration::from_secs(60));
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

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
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
            let started = Instant::now();
            loop {
                let report = store.transaction_persistent_gc(increment())?;
                if report.transactions_allowed
                    && store.transaction_state().durable_gc_phase() == "seal"
                {
                    break;
                }
                assert!(!report.complete);
                if report.slices == 0 {
                    std::thread::yield_now();
                }
                ensure!(started.elapsed() < Duration::from_secs(60));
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

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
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
        let started = Instant::now();
        let mut reads = 0;
        let mut retries = 0;
        loop {
            let report = store.transaction_persistent_gc(increment())?;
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
            if report.slices == 0 {
                std::thread::yield_now();
            }
            ensure!(started.elapsed() < Duration::from_secs(60));
        }
        assert!(reads > 1);
        assert_eq!(retries, 0);
    }
    Ok(())
}
