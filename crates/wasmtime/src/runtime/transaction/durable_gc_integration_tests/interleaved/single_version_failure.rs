use super::*;

const FAILURE: &str = r#"(module
  (tmemory 1 2)
  (global (export "effect") (mut i32) (i32.const 0))
  (func (export "plain") (global.set 0 (i32.const 1)))
  (type $N (tstruct (field (mut i32))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $alias (mut (tref null $N)) (tref.null $N))
  (tglobal $volatile (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed")
    (tglobal.set $root (tstruct.new $N (i32.const 10)))
    (tglobal.set $alias (tglobal.get $root))
    (tglobal.set $volatile (tstruct.new $N (i32.const 30))))
  (tfunc (export "change") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $volatile)) (i32.const 999))
    (if (local.get 0)
      (then (tglobal.set $root (tstruct.new $N (i32.const 777))))
      (else (tglobal.set $root (tref.null $N)))))
  (tfunc (export "value") (result i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root))))
  (tfunc (export "volatile") (result i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $volatile))))
  (tfunc (export "alias") (result i32) (tref.eq (tglobal.get $root) (tglobal.get $alias)))
  (tfunc (export "write") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "memory_write") (param i32)
    (i32.tstore (i32.const 0) (local.get 0))
    (tglobal.set $root (tref.null $N)))
  (tfunc (export "memory_read") (result i32) (i32.tload (i32.const 0)))
  (tfunc (export "grow")
    (drop (tmemory.grow (i32.const 1)))
    (tglobal.set $root (tref.null $N))))"#;

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn single_version_pre_lp_failure_restores_roots_and_volatile_payloads_during_gc() -> Result<()> {
    for replace in [0, 1] {
        let directory = tempfile::tempdir()?;
        let mut config = Config::new();
        config.wasm_gc(true).retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, FAILURE)?;
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(
            &module,
            directory.path().join("memory"),
            directory.path().join("log"),
            256,
        )?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        let e = drive_open(&mut store)?;
        let before = all_versions(&store)?;
        store
            .transaction_state_mut()
            .fail_next_commit_before_lp_for_test();
        let error = instance
            .get_typed_func::<i32, ()>(&mut store, "change")?
            .call(&mut store, replace)
            .unwrap_err();
        ensure!(
            format!("{error:#}").contains("failure before commit LP"),
            "{error:#}"
        );
        assert_eq!(all_versions(&store)?, before);
        assert_eq!(result(&mut store, &instance, "value")?, 10);
        assert_eq!(result(&mut store, &instance, "alias")?, 1);
        assert_eq!(result(&mut store, &instance, "volatile")?, 30);
        instance
            .get_typed_func::<i32, ()>(&mut store, "write")?
            .call(&mut store, 57)?;
        let report = store.transaction_persistent_gc(TransactionPersistentGcConfig {
            interleave_transactions: true,
            ..Default::default()
        })?;
        check_completion_epoch(&report, e.epoch);
        assert_eq!(result(&mut store, &instance, "value")?, 57);
        assert_eq!(result(&mut store, &instance, "alias")?, 1);
        drop(store);
        let mut store = Store::new(&engine, ());
        store.open_transaction_storage(
            &module,
            directory.path().join("memory"),
            directory.path().join("log"),
        )?;
        let instance = Instance::new(&mut store, &module, &[])?;
        assert_eq!(result(&mut store, &instance, "value")?, 57);
        assert_eq!(result(&mut store, &instance, "alias")?, 1);
    }
    Ok(())
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn single_version_failed_memory_commit_restores_bytes_and_roots_before_more_gc() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, FAILURE)?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        256,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    drive_open(&mut store)?;
    store
        .transaction_state_mut()
        .fail_next_commit_before_lp_for_test();
    assert!(
        instance
            .get_typed_func::<i32, ()>(&mut store, "memory_write")?
            .call(&mut store, 73)
            .is_err()
    );
    assert!(!store.transaction_state().publication_requires_recovery());
    assert_eq!(result(&mut store, &instance, "memory_read")?, 0);
    assert_eq!(result(&mut store, &instance, "value")?, 10);
    instance
        .get_typed_func::<i32, ()>(&mut store, "write")?
        .call(&mut store, 57)?;
    assert!(
        store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())?
            .complete
    );
    assert_eq!(result(&mut store, &instance, "value")?, 57);
    Ok(())
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn single_version_failed_growth_closes_admission_until_cold_recovery() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, FAILURE)?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        256,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    drive_open(&mut store)?;
    store
        .transaction_state_mut()
        .fail_next_commit_before_lp_for_test();
    let error = instance
        .get_typed_func::<(), ()>(&mut store, "grow")?
        .call(&mut store, ())
        .unwrap_err();
    ensure!(
        format!("{error:#}").contains("requires recovery"),
        "{error:#}"
    );
    assert!(store.transaction_state().publication_requires_recovery());
    assert_eq!(
        crate::runtime::transaction::current_thread_transaction_for_test(),
        None
    );
    assert!(
        instance
            .get_typed_func::<(), ()>(&mut store, "plain")?
            .call(&mut store, ())
            .is_err()
    );
    assert_eq!(
        instance
            .get_global(&mut store, "effect")
            .unwrap()
            .get(&mut store)
            .i32(),
        Some(0)
    );
    assert!(
        instance
            .get_typed_func::<i32, ()>(&mut store, "write")?
            .call(&mut store, 57)
            .is_err()
    );
    assert!(
        store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())
            .is_err()
    );
    drop(store);
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
    )?;
    assert!(
        store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())?
            .complete
    );
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(result(&mut store, &instance, "value")?, 10);
    assert_eq!(result(&mut store, &instance, "alias")?, 1);
    Ok(())
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn single_version_post_lp_install_and_cleanup_failures_preserve_commit_and_block_entry()
-> Result<()> {
    for after_cleanup in [false, true] {
        let directory = tempfile::tempdir()?;
        let mut config = Config::new();
        config.wasm_gc(true).retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, FAILURE)?;
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(
            &module,
            directory.path().join("memory"),
            directory.path().join("log"),
            256,
        )?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<(), ()>(&mut store, "seed")?
            .call(&mut store, ())?;
        drive_open(&mut store)?;
        let live_before = store.transaction_object_table().live_count();
        store
            .transaction_state_mut()
            .fail_single_version_post_lp_for_test(after_cleanup);
        let error = instance
            .get_typed_func::<i32, ()>(&mut store, "change")?
            .call(&mut store, 1)
            .unwrap_err();
        ensure!(format!("{error:#}").contains("post-LP"), "{error:#}");
        assert!(store.transaction_state().publication_requires_recovery());
        assert!(
            store.transaction_object_table().live_count() > live_before,
            "accepted new allocation must not be freed by trap cleanup"
        );
        assert!(
            instance
                .get_typed_func::<(), ()>(&mut store, "plain")?
                .call(&mut store, ())
                .is_err()
        );
        assert_eq!(
            instance
                .get_global(&mut store, "effect")
                .unwrap()
                .get(&mut store)
                .i32(),
            Some(0)
        );
        assert!(
            store
                .transaction_persistent_gc(TransactionPersistentGcConfig::default())
                .is_err()
        );
        drop(store);
        let mut store = Store::new(&engine, ());
        store.open_transaction_storage(
            &module,
            directory.path().join("memory"),
            directory.path().join("log"),
        )?;
        assert!(
            store
                .transaction_persistent_gc(TransactionPersistentGcConfig::default())?
                .complete
        );
        let instance = Instance::new(&mut store, &module, &[])?;
        assert_eq!(result(&mut store, &instance, "value")?, 777);
        assert_eq!(result(&mut store, &instance, "alias")?, 0);
    }
    Ok(())
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
#[cfg(feature = "gc-drc")]
fn single_version_undo_owns_managed_extern_predecessor_across_write_barrier() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .retain_wasm_bytecode(true)
        .collector(crate::Collector::DeferredReferenceCounting);
    let engine = Engine::new(&config)?;
    let module = Module::new(
        &engine,
        r#"(module
      (type $N (tstruct (field i32)))
      (pglobal $root (mut (tref null $N)) (tref.null $N))
      (tglobal $external (mut externref) (ref.null extern))
      (tfunc (export "seed") (param externref)
        (tglobal.set $external (local.get 0))
        (tglobal.set $root (tstruct.new $N (i32.const 10))))
      (tfunc (export "clear")
        (tglobal.set $external (ref.null extern))
        (tglobal.set $root (tstruct.new $N (i32.const 20))))
      (tfunc (export "external") (result externref) (tglobal.get $external)))"#,
    )?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
        256,
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    {
        let mut scope = RootScope::new(&mut store);
        let identity = crate::runtime::transaction::DurableExternIdentity {
            namespace: 7,
            handle: 123,
            type_layout_id: crate::runtime::transaction::type_layout::TypeLayoutId::BUILTIN_EXTERN,
        };
        let reference = crate::ExternRef::new(
            &mut scope,
            crate::runtime::transaction::DurableExternRefHostData::new(identity),
        )?;
        instance
            .get_typed_func::<Option<crate::Rooted<crate::ExternRef>>, ()>(&mut scope, "seed")?
            .call(&mut scope, Some(reference))?;
    }
    drive_open(&mut store)?;
    store
        .transaction_state_mut()
        .fail_next_commit_before_lp_for_test();
    assert!(
        instance
            .get_typed_func::<(), ()>(&mut store, "clear")?
            .call(&mut store, ())
            .is_err()
    );
    let mut scope = RootScope::new(&mut store);
    let reference = instance
        .get_typed_func::<(), Option<crate::Rooted<crate::ExternRef>>>(&mut scope, "external")?
        .call(&mut scope, ())?
        .context("extern predecessor was lost")?;
    assert_eq!(
        reference
            .data(&scope)?
            .unwrap()
            .downcast_ref::<crate::runtime::transaction::DurableExternRefHostData>()
            .context("extern predecessor data changed")?
            .identity()
            .handle,
        123
    );
    Ok(())
}
