#![cfg(all(feature = "transaction", unix))]

#[path = "transaction_test_support/storage_snapshot.rs"]
mod storage_snapshot;
use storage_snapshot::inspect_quiescent_log_snapshot;

use wasmtime::_internal::transaction_persistence::{
    create_checked_module_storage_for_test, module_fingerprint_bytes_for_test,
    open_checked_module_storage_for_test,
};
use wasmtime::{Config, Engine, Instance, Module, Store, TransactionModuleNamespace};

const GRAPH: &str = r#"
(module
  (type $Other (tstruct (field (mut f32))))
  (type $Node (tstruct
    (field $value (mut i32))
    (field $next (mut (tref null $Node)))
    (field $alias (mut (tref null $Node)))))
  (type $References (tarray (mut (tref null $Node))))
  (pglobal $root (mut (tref null $Node)) (tref.null $Node))
  (pglobal $references (mut (tref null $References)) (tref.null $References))
  (tfunc $initialize
    (local $root (tref null write $Node))
    (local $child (tref null write $Node))
    (if (tref.is_null (tglobal.get $root))
      (then
        (local.set $root (tstruct.new $Node
          (i32.const 10) (tref.null $Node) (tref.null $Node)))
        (local.set $child (tstruct.new $Node
          (i32.const 20) (local.get $root) (local.get $root)))
        (tstruct.set $Node $next (local.get $root) (local.get $child))
        (tstruct.set $Node $alias (local.get $root) (local.get $child))
        (tglobal.set $root (local.get $root))
        (tglobal.set $references (tarray.new_fixed $References 3
          (local.get $root) (local.get $child) (local.get $child))))))
  (func $start (tblock ((tcall $initialize)) (else (drop) unreachable)))
  (start $start)
  (tfunc (export "read") (result i32 i32)
    (local $root (tref null read $Node))
    (local $child (tref null read $Node))
    (local $references (tref null read $References))
    (local.set $root (tref.cast_read (tglobal.get $root)))
    (local.set $child (tref.cast_read (tstruct.get $Node $next (local.get $root))))
    (local.set $references (tref.cast_read (tglobal.get $references)))
    (tstruct.get $Node $value (local.get $root))
    (i32.and
      (i32.and
        (tref.eq (local.get $child) (tstruct.get $Node $alias (local.get $root)))
        (tref.eq (local.get $root) (tstruct.get $Node $next (local.get $child))))
      (i32.and
        (tref.eq (local.get $root) (tarray.get $References (local.get $references) (i32.const 0)))
        (tref.eq
          (tarray.get $References (local.get $references) (i32.const 1))
          (tarray.get $References (local.get $references) (i32.const 2))))))
  (tfunc (export "write") (param $value i32)
    (tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (local.get $value)))
  (func (export "abort") (result i32)
    (tblock (result i32)
      ((tstruct.set $Node $value (tref.cast_write (tglobal.get $root)) (i32.const 999))
       (tglobal.set $root (tref.null $Node))
       (tfail (i32.const 7)))
      (else)))
  (tfunc (export "clear")
    (tglobal.set $root (tref.null $Node))
    (tglobal.set $references (tref.null $References)))
  (tfunc (export "is_null") (result i32)
    (i32.and (tref.is_null (tglobal.get $root))
      (tref.is_null (tglobal.get $references)))))
"#;

fn engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    Engine::new(&config)
}

fn instantiate(store: &mut Store<()>, module: &Module, bytes: &[u8]) -> wasmtime::Result<Instance> {
    Instance::new_with_transaction_module_namespace(
        store,
        module,
        &[],
        TransactionModuleNamespace::new(module_fingerprint_bytes_for_test(bytes)),
    )
}

#[test]
fn checked_module_reopen_preserves_live_graph_and_subsequent_commits() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let bytes = wat::parse_str(GRAPH)?;
    let first_engine = engine()?;
    let module = Module::new(&first_engine, &bytes)?;
    let mut store = Store::new(&first_engine, ());
    create_checked_module_storage_for_test(
        &mut store,
        &module,
        memory_path.clone(),
        log_path.clone(),
        64,
    )?;
    let instance = instantiate(&mut store, &module, &bytes)?;
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32)>(&mut store, "read")?
            .call(&mut store, ())?,
        (10, 1)
    );
    instance
        .get_typed_func::<i32, ()>(&mut store, "write")?
        .call(&mut store, 42)?;
    let before = inspect_quiescent_log_snapshot(&log_path)?.root_object_ids;
    drop(store);
    drop(module);
    drop(first_engine);

    for value in [42, 77] {
        let next_engine = engine()?;
        let unrelated = Module::new(&next_engine, "(module (type (struct (field i64))))")?;
        let module = Module::new(&next_engine, &bytes)?;
        let mut store = Store::new(&next_engine, ());
        open_checked_module_storage_for_test(
            &mut store,
            &module,
            memory_path.clone(),
            log_path.clone(),
        )?;
        let instance = instantiate(&mut store, &module, &bytes)?;
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32)>(&mut store, "read")?
                .call(&mut store, ())?,
            (value, 1)
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "abort")?
                .call(&mut store, ())?,
            7
        );
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32)>(&mut store, "read")?
                .call(&mut store, ())?,
            (value, 1)
        );
        instance
            .get_typed_func::<i32, ()>(&mut store, "write")?
            .call(&mut store, 77)?;
        drop(store);
        drop(unrelated);
        assert_eq!(
            inspect_quiescent_log_snapshot(&log_path)?.root_object_ids,
            before
        );
    }
    Ok(())
}

#[test]
fn checked_module_mismatch_is_rejected_before_recovery() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let engine = engine()?;
    let bytes = wat::parse_str(GRAPH)?;
    let module = Module::new(&engine, &bytes)?;
    let mut store = Store::new(&engine, ());
    create_checked_module_storage_for_test(
        &mut store,
        &module,
        memory_path.clone(),
        log_path.clone(),
        64,
    )?;
    instantiate(&mut store, &module, &bytes)?;
    drop(store);
    let original_log = std::fs::read(&log_path)?;
    let changed = wat::parse_str(GRAPH.replace("(i32.const 10)", "(i32.const 11)"))?;
    let changed_module = Module::new(&engine, &changed)?;
    let mut store = Store::new(&engine, ());
    let error = open_checked_module_storage_for_test(
        &mut store,
        &changed_module,
        memory_path.clone(),
        log_path.clone(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("fingerprint mismatch"));
    assert_eq!(std::fs::read(&log_path)?, original_log);
    open_checked_module_storage_for_test(&mut store, &module, memory_path, log_path)?;
    assert_eq!(
        instantiate(&mut store, &module, &bytes)?
            .get_typed_func::<(), (i32, i32)>(&mut store, "read")?
            .call(&mut store, ())?,
        (10, 1)
    );
    Ok(())
}

#[test]
fn checked_module_creation_and_instantiation_fail_closed() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let engine = engine()?;
    let bytes = wat::parse_str(GRAPH)?;
    let module = Module::new(&engine, &bytes)?;
    let mut store = Store::new(&engine, ());
    create_checked_module_storage_for_test(
        &mut store,
        &module,
        memory_path.clone(),
        log_path.clone(),
        64,
    )?;
    assert!(
        Instance::new_with_transaction_module_namespace(
            &mut store,
            &module,
            &[],
            TransactionModuleNamespace::new(1),
        )
        .unwrap_err()
        .to_string()
        .contains("namespace mismatch")
    );
    Instance::new(&mut store, &module, &[])?;
    assert!(
        Instance::new(&mut store, &module, &[])
            .unwrap_err()
            .to_string()
            .contains("one module instance")
    );
    drop(store);
    let original_log = std::fs::read(&log_path)?;
    let mut other_store = Store::new(&engine, ());
    assert!(
        create_checked_module_storage_for_test(
            &mut other_store,
            &module,
            memory_path,
            log_path.clone(),
            64,
        )
        .is_err()
    );
    assert_eq!(std::fs::read(log_path)?, original_log);
    Ok(())
}

#[test]
fn checked_module_rejects_unsupported_roots_and_unretained_bytecode() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let configured_engine = engine()?;
    for (source, message) in [
        (
            "(module (ttable 1 tanyref))",
            "does not support transactional tables",
        ),
        (
            "(module (import \"host\" \"table\" (ttable 1 tanyref)))",
            "does not support transactional tables",
        ),
        ("(module (pglobal (mut i32) (i32.const 0)))", "object roots"),
        (
            r#"(module
              (type $Node (tstruct (field i32)))
              (import "env" "root" (pglobal (mut (tref null $Node)))))"#,
            "imported transactional roots",
        ),
    ] {
        let module = Module::new(&configured_engine, source)?;
        let mut store = Store::new(&configured_engine, ());
        let error = create_checked_module_storage_for_test(
            &mut store,
            &module,
            memory_path.clone(),
            log_path.clone(),
            64,
        )
        .unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
        assert!(!memory_path.exists() && !log_path.exists());
        assert!(!directory.path().join("log.module").exists());
    }
    let mut config = Config::new();
    config.wasm_gc(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    let mut store = Store::new(&engine, ());
    let error = create_checked_module_storage_for_test(
        &mut store,
        &module,
        memory_path.clone(),
        log_path.clone(),
        64,
    )
    .unwrap_err();
    assert!(error.to_string().contains("retain_wasm_bytecode"));
    assert!(!memory_path.exists() && !log_path.exists());
    assert!(!directory.path().join("log.module").exists());
    Ok(())
}

#[test]
fn checked_module_rejects_transactional_tables_before_recovery() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let manifest_path = directory.path().join("log.module");
    let engine = engine()?;
    let bytes = wat::parse_str(GRAPH)?;
    let module = Module::new(&engine, &bytes)?;
    let mut store = Store::new(&engine, ());
    create_checked_module_storage_for_test(
        &mut store,
        &module,
        memory_path.clone(),
        log_path.clone(),
        64,
    )?;
    let instance = instantiate(&mut store, &module, &bytes)?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "write")?
        .call(&mut store, 42)?;
    drop(store);
    assert!(!memory_path.exists());
    let original_files = [std::fs::read(&log_path)?, std::fs::read(&manifest_path)?];
    for source in [
        "(module (ttable 1 tanyref))",
        "(module (import \"host\" \"table\" (ttable 1 tanyref)))",
    ] {
        let unsupported = Module::new(&engine, source)?;
        let mut store = Store::new(&engine, ());
        let error = open_checked_module_storage_for_test(
            &mut store,
            &unsupported,
            memory_path.clone(),
            log_path.clone(),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not support transactional tables"),
            "{error:#}"
        );
        assert!(!memory_path.exists());
        for (path, original) in [&log_path, &manifest_path].into_iter().zip(&original_files) {
            assert_eq!(&std::fs::read(path)?, original);
        }
    }
    let mut store = Store::new(&engine, ());
    open_checked_module_storage_for_test(&mut store, &module, memory_path, log_path)?;
    let instance = instantiate(&mut store, &module, &bytes)?;
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32)>(&mut store, "read")?
            .call(&mut store, ())?,
        (42, 1)
    );
    Ok(())
}

#[test]
fn checked_module_reopen_does_not_resurrect_cleared_roots() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let engine = engine()?;
    let bytes = wat::parse_str(
        r#"
        (module
          (type $Node (tstruct (field (mut i32))))
          (pglobal $root (mut (tref null $Node)) (tstruct.new $Node (i32.const 10)))
          (tfunc (export "persist")
            (tglobal.set $root (tglobal.get $root)))
          (tfunc (export "clear") (tglobal.set $root (tref.null $Node)))
          (tfunc (export "is_null") (result i32)
            (tref.is_null (tglobal.get $root))))
    "#,
    )?;
    let module = Module::new(&engine, &bytes)?;
    let mut store = Store::new(&engine, ());
    create_checked_module_storage_for_test(
        &mut store,
        &module,
        memory_path.clone(),
        log_path.clone(),
        64,
    )?;
    let instance = instantiate(&mut store, &module, &bytes)?;
    instance
        .get_typed_func::<(), ()>(&mut store, "persist")?
        .call(&mut store, ())?;
    instance
        .get_typed_func::<(), ()>(&mut store, "clear")?
        .call(&mut store, ())?;
    drop(store);
    let mut store = Store::new(&engine, ());
    open_checked_module_storage_for_test(&mut store, &module, memory_path, log_path)?;
    let instance = instantiate(&mut store, &module, &bytes)?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "is_null")?
            .call(&mut store, ())?,
        1
    );
    Ok(())
}

#[test]
fn checked_module_publishes_nested_constant_objects_with_the_root() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let bytes = wat::parse_str(
        r#"
        (module
          (type $Other (tstruct (field f32)))
          (type $Metadata (tstruct (field i32)))
          (type $Root (tstruct
            (field (tref $Metadata)) (field (mut i32))))
          (pglobal $root (mut (tref null $Root))
            (tstruct.new $Root (tstruct.new $Metadata (i32.const 7)) (i32.const 10)))
          (tfunc (export "persist") (tglobal.set $root (tglobal.get $root)))
          (tfunc (export "read") (result i32 i32)
            (local $root (tref null read $Root))
            (local.set $root (tref.cast_read (tglobal.get $root)))
            (tstruct.get $Metadata 0
              (tref.cast_read (tstruct.get $Root 0 (local.get $root))))
            (tstruct.get $Root 1 (local.get $root)))
          (tfunc (export "write") (param i32)
            (tstruct.set $Root 1 (tref.cast_write (tglobal.get $root)) (local.get 0))))
    "#,
    )?;
    let mut root_ids = None;
    for reopened in [false, true] {
        let engine = engine()?;
        let module = Module::new(&engine, &bytes)?;
        let mut store = Store::new(&engine, ());
        if reopened {
            open_checked_module_storage_for_test(
                &mut store,
                &module,
                memory_path.clone(),
                log_path.clone(),
            )?;
        } else {
            create_checked_module_storage_for_test(
                &mut store,
                &module,
                memory_path.clone(),
                log_path.clone(),
                64,
            )?;
        }
        let instance = instantiate(&mut store, &module, &bytes)?;
        instance
            .get_typed_func::<(), ()>(&mut store, "persist")?
            .call(&mut store, ())?;
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32)>(&mut store, "read")?
                .call(&mut store, ())?,
            (7, if reopened { 42 } else { 10 })
        );
        instance
            .get_typed_func::<i32, ()>(&mut store, "write")?
            .call(&mut store, 42)?;
        drop(store);
        let recovered = inspect_quiescent_log_snapshot(&log_path)?;
        if let Some(expected) = &root_ids {
            assert_eq!(&recovered.root_object_ids, expected);
        } else {
            root_ids = Some(recovered.root_object_ids);
        }
    }
    Ok(())
}

#[test]
fn checked_module_manifest_errors_leave_storage_untouched() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let manifest_path = directory.path().join("log.module");
    let engine = engine()?;
    let bytes = wat::parse_str(GRAPH)?;
    let module = Module::new(&engine, &bytes)?;
    let mut store = Store::new(&engine, ());
    create_checked_module_storage_for_test(
        &mut store,
        &module,
        memory_path.clone(),
        log_path.clone(),
        64,
    )?;
    instantiate(&mut store, &module, &bytes)?;
    drop(store);
    let manifest = std::fs::read(&manifest_path)?;
    let log = std::fs::read(&log_path)?;
    for corruption in [
        Vec::new(),
        manifest[..manifest.len() - 1].to_vec(),
        vec![0; manifest.len()],
    ] {
        std::fs::write(&manifest_path, corruption)?;
        let mut store = Store::new(&engine, ());
        assert!(
            open_checked_module_storage_for_test(
                &mut store,
                &module,
                memory_path.clone(),
                log_path.clone(),
            )
            .is_err()
        );
        assert_eq!(std::fs::read(&log_path)?, log);
    }
    std::fs::remove_file(&manifest_path)?;
    let mut store = Store::new(&engine, ());
    assert!(
        open_checked_module_storage_for_test(
            &mut store,
            &module,
            memory_path.clone(),
            log_path.clone(),
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&log_path)?, log);
    std::fs::write(manifest_path, manifest)?;
    open_checked_module_storage_for_test(&mut store, &module, memory_path, log_path)?;
    assert_eq!(
        instantiate(&mut store, &module, &bytes)?
            .get_typed_func::<(), (i32, i32)>(&mut store, "read")?
            .call(&mut store, ())?,
        (10, 1)
    );
    Ok(())
}

#[test]
fn checked_module_process_exit_recovers_committed_graph() -> wasmtime::Result<()> {
    if let Some(path) = std::env::var_os("WASMTIME_REOPEN_CHILD_DIRECTORY") {
        let directory = std::path::PathBuf::from(path);
        let engine = engine()?;
        let bytes = wat::parse_str(GRAPH)?;
        let module = Module::new(&engine, &bytes)?;
        let mut store = Store::new(&engine, ());
        create_checked_module_storage_for_test(
            &mut store,
            &module,
            directory.join("memory"),
            directory.join("log"),
            64,
        )?;
        let instance = instantiate(&mut store, &module, &bytes)?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "write")?
            .call(&mut store, 42)?;
        std::process::exit(0);
    }
    let directory = tempfile::tempdir()?;
    let status = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "checked_module_process_exit_recovers_committed_graph",
            "--nocapture",
        ])
        .env("WASMTIME_REOPEN_CHILD_DIRECTORY", directory.path())
        .status()?;
    assert!(status.success(), "persistent graph writer process failed");
    let engine = engine()?;
    let bytes = wat::parse_str(GRAPH)?;
    let module = Module::new(&engine, &bytes)?;
    let mut store = Store::new(&engine, ());
    open_checked_module_storage_for_test(
        &mut store,
        &module,
        directory.path().join("memory"),
        directory.path().join("log"),
    )?;
    let instance = instantiate(&mut store, &module, &bytes)?;
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32)>(&mut store, "read")?
            .call(&mut store, ())?,
        (42, 1)
    );
    instance
        .get_typed_func::<i32, ()>(&mut store, "write")?
        .call(&mut store, 77)?;
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i32)>(&mut store, "read")?
            .call(&mut store, ())?,
        (77, 1)
    );
    Ok(())
}
