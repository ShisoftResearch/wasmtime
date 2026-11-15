use super::*;
use crate::{AsContextMut, Val};

#[cfg(feature = "transaction-address-offset")]
#[test]
fn interleaved_gc_mapped_root_error_precedes_capture_and_allows_retry() -> Result<()> {
    use crate::runtime::transaction::direct_address::PersistentDirectRef;
    for collector in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if !collector.is_available() {
            continue;
        }
        let (engine, module) = engine()?;
        let directory = tempfile::tempdir()?;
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
        let before = all_versions(&store)?;
        // A typed root cell whose physical source is invalid. Keep it registered
        // through the real Store API, including moving-build bootstrap.
        let (_, invalid_root) = store
            .as_context_mut()
            .0
            .gc_roots_mut()
            .push_owned_transaction_root(PersistentDirectRef::new(4, 0)?.as_raw());
        let error = store.transaction_persistent_gc(increments()).unwrap_err();
        assert!(format!("{error:#}").contains("cannot authenticate persistent GC root"));
        assert_eq!(all_versions(&store)?, before);
        store
            .transaction_state()
            .durable_log
            .with_recovered_region_snapshot(&mut |recovered, _| {
                assert!(
                    recovered.gc_manifest.is_none(),
                    "root failure must precede liveness publication"
                );
                Ok(())
            })?;
        // Nothing has started or reclaimed, so an initial validation error
        // need not block unrelated application work.
        assert_eq!(result(&mut store, &instance, "value")?, 10);
        drop(invalid_root);
        let start = Instant::now();
        loop {
            let report = store.transaction_persistent_gc(increments())?;
            assert!(!report.complete);
            if store.transaction_state().durable_gc_phase() == "seal"
                && store.transaction_state().retained_gc_closing_for_test() == (false, false)
            {
                assert!(!report.transactions_allowed);
                break;
            }
            ensure!(start.elapsed() < std::time::Duration::from_secs(60));
        }
        let mut manifest = None;
        store
            .transaction_state()
            .durable_log
            .with_recovered_region_snapshot(&mut |recovered, _| {
                manifest = Some(recovered.gc_manifest);
                Ok(())
            })?;
        let (_, invalid_root) = store
            .as_context_mut()
            .0
            .gc_roots_mut()
            .push_owned_transaction_root(PersistentDirectRef::new(4, 0)?.as_raw());
        assert!(store.transaction_persistent_gc(increments()).is_err());
        store
            .transaction_state()
            .durable_log
            .with_recovered_region_snapshot(&mut |recovered, _| {
                assert_eq!(
                    Some(recovered.gc_manifest),
                    manifest,
                    "failed F admission must not advance the durable proof"
                );
                Ok(())
            })?;
        assert!(
            result(&mut store, &instance, "value").is_err(),
            "an existing pending cycle must remain closed"
        );
        drop(invalid_root);
        assert!(
            store
                .transaction_persistent_gc(TransactionPersistentGcConfig {
                    interleave_transactions: true,
                    ..Default::default()
                })?
                .complete
        );
        assert_eq!(result(&mut store, &instance, "value")?, 10);
        assert_eq!(result(&mut store, &instance, "alias")?, 1);
    }
    Ok(())
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn interleaved_gc_host_only_persistent_root_survives_closed_handoff() -> Result<()> {
    let (engine, _) = engine()?;
    let mut wat = INTERLEAVED.trim_end().strip_suffix(')').unwrap().to_owned();
    wat.push_str(
        r#"
      (tfunc (export "host_left") (result tanyref) (tglobal.get $left))
      (tfunc (export "clear_roots")
        (tglobal.set $left (tref.null $N))
        (tglobal.set $right (tref.null $N))
        (tglobal.set $array (tref.null $A)))
      (tfunc (export "host_value") (param (tref null $N)) (result i32)
        (tstruct.get $N $v (tref.cast_read (local.get 0))))
      (tfunc (export "host_child") (param (tref null $N)) (result i32)
        (tstruct.get $N $v (tref.cast_read
          (tstruct.get $N $next (tref.cast_read (local.get 0)))))))
    "#,
    );
    let module = Module::new(&engine, wat)?;
    for collector in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if !collector.is_available() {
            continue;
        }
        let directory = tempfile::tempdir()?;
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
        let root = {
            let mut scope = RootScope::new(&mut store);
            instance
                .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, "host_left")?
                .call(&mut scope, ())?
                .context("left root missing")?
                .to_owned_rooted(&mut scope)?
        };
        instance
            .get_typed_func::<(), ()>(&mut store, "clear_roots")?
            .call(&mut store, ())?;
        let start = Instant::now();
        let mut closed = false;
        loop {
            let report = store.transaction_persistent_gc(increments())?;
            closed |= !report.complete
                && !report.transactions_allowed
                && store.transaction_state().durable_gc_phase() == "seal";
            if report.complete {
                break;
            }
            ensure!(start.elapsed() < std::time::Duration::from_secs(60));
        }
        assert!(closed);
        for (name, expected) in [("host_value", 10), ("host_child", 7)] {
            let value = root.to_val(&mut store)?;
            let mut output = [Val::I32(0)];
            instance
                .get_func(&mut store, name)
                .context("reader missing")?
                .call(&mut store, &[value], &mut output)?;
            assert_eq!(output[0].i32(), Some(expected));
        }
        assert_eq!(
            all_versions(&store)?.len(),
            2,
            "host root must retain its child too"
        );
    }
    Ok(())
}
