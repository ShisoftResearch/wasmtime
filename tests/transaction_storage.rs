#![cfg(all(feature = "transaction", unix))]

use wasmtime::{Config, Engine, Instance, Linker, Module, Store};

const BANK: &str = include_str!("../examples/transaction_storage.wat");

fn engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    Engine::new(&config)
}

#[test]
fn public_storage_requires_retained_bytes_before_io() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let manifest = directory.path().join("log.module");
    let mut config = Config::new();
    config.wasm_gc(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, BANK)?;
    assert!(module.wasm_bytecode().is_none());
    let mut store = Store::new(&engine, ());
    let error = store
        .create_transaction_storage(&module, &memory, &log, 64)
        .unwrap_err();
    assert!(error.to_string().contains("retain_wasm_bytecode"));
    assert!(!memory.exists() && !log.exists() && !manifest.exists());
    let artifact = self::engine()?.precompile_module(&wat::parse_str(BANK)?)?;
    let retained = unsafe { Module::deserialize(&engine, &artifact)? };
    store.create_transaction_storage(&retained, &memory, &log, 64)?;
    Instance::new(&mut store, &retained, &[])?;
    drop(store);
    let original_log = std::fs::read(&log)?;
    let original_manifest = std::fs::read(&manifest)?;
    let mut store = Store::new(&engine, ());
    let error = store
        .open_transaction_storage(&module, &memory, &log)
        .unwrap_err();
    assert!(error.to_string().contains("retain_wasm_bytecode"));
    assert_eq!(std::fs::read(&log)?, original_log);
    assert_eq!(std::fs::read(&manifest)?, original_manifest);
    store.open_transaction_storage(&retained, &memory, &log)?;
    assert_eq!(
        Instance::new(&mut store, &retained, &[])?
            .get_typed_func::<(), i64>(&mut store, "balance")?
            .call(&mut store, ())?,
        1000
    );
    Ok(())
}

#[test]
#[cfg(feature = "debug")]
fn public_storage_reopens_guest_debug_created_manifest_without_debugging() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let manifest = directory.path().join("log.module");
    let mut config = Config::new();
    config.wasm_gc(true).guest_debug(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, BANK)?;
    let mut store = Store::new(&engine, ());
    // Persistent-offset addressing cannot inventory guest-debug frame slots at
    // commit, so that build rejects the Engine up front, before any file I/O.
    // The build reports its addressing mode (the root package's feature of the
    // same name can be off while `wasmtime/` has it on). The object-table build
    // must accept it and satisfy the full reopen contract below.
    if wasmtime::TransactionBuildComponents::compiled().addressing
        == wasmtime::TransactionAddressingMode::PersistentOffset
    {
        let error = store
            .create_transaction_storage(&module, &memory, &log, 64)
            .expect_err("offset builds must reject guest-debug engines");
        assert!(
            format!("{error:#}").contains(
                "transaction-address-offset storage cannot be used with Config::guest_debug"
            ),
            "{error:#}"
        );
        assert!(!memory.exists() && !log.exists() && !manifest.exists());
        return Ok(());
    }
    store.create_transaction_storage(&module, &memory, &log, 64)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<i64, i64>(&mut store, "withdraw")?
            .call(&mut store, 25)?,
        975
    );
    let original_manifest = std::fs::read(&manifest)?;
    drop(store);
    let engine = self::engine()?;
    let compiled = Module::new(&engine, BANK)?;
    let artifact = compiled.serialize()?;
    let module = unsafe { Module::deserialize(&engine, &artifact)? };
    let mut store = Store::new(&engine, ());
    store.open_transaction_storage(&module, &memory, &log)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i64>(&mut store, "balance")?
            .call(&mut store, ())?,
        975
    );
    assert_eq!(
        instance
            .get_typed_func::<i64, i32>(&mut store, "abort")?
            .call(&mut store, 100)?,
        7
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i64>(&mut store, "balance")?
            .call(&mut store, ())?,
        975
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "aliases")?
            .call(&mut store, ())?,
        1
    );
    assert_eq!(std::fs::read(&manifest)?, original_manifest);
    Ok(())
}

#[test]
fn public_storage_reopens_with_standard_instance_linker_and_preinstantiation()
-> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    for phase in 0..3 {
        let engine = engine()?;
        let _unrelated = Module::new(&engine, "(module (type (struct (field f64))))")?;
        let module = Module::new(&engine, BANK)?;
        let mut store = Store::new(&engine, ());
        if phase == 0 {
            store.create_transaction_storage(&module, &memory_path, &log_path, 64)?;
        } else {
            store.open_transaction_storage(&module, &memory_path, &log_path)?;
        }
        let linker = Linker::new(&engine);
        let instance = match phase {
            0 => Instance::new(&mut store, &module, &[])?,
            1 => linker.instantiate(&mut store, &module)?,
            _ => linker.instantiate_pre(&module)?.instantiate(&mut store)?,
        };
        let balance = instance.get_typed_func::<(), i64>(&mut store, "balance")?;
        let before = 1000 - phase * 25;
        assert_eq!(balance.call(&mut store, ())?, before);
        assert_eq!(
            instance
                .get_typed_func::<i64, i64>(&mut store, "withdraw")?
                .call(&mut store, 25)?,
            before - 25
        );
        assert_eq!(
            instance
                .get_typed_func::<i64, i32>(&mut store, "abort")?
                .call(&mut store, 100)?,
            7
        );
        store.gc(None)?;
        assert_eq!(balance.call(&mut store, ())?, before - 25);
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "aliases")?
                .call(&mut store, ())?,
            1
        );
        assert!(Instance::new(&mut store, &module, &[]).is_err());
    }
    Ok(())
}

#[test]
fn public_storage_preflight_is_retryable_and_preserves_existing_files() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("memory");
    let log_path = directory.path().join("log");
    let manifest_path = directory.path().join("log.module");
    let engine = engine()?;
    let module = Module::new(&engine, BANK)?;
    let mut store = Store::new(&engine, ());
    for (memory, log, blocks) in [
        (std::path::Path::new(""), log_path.as_path(), 64),
        (memory_path.as_path(), std::path::Path::new(""), 64),
        (log_path.as_path(), log_path.as_path(), 64),
        (manifest_path.as_path(), log_path.as_path(), 64),
        (memory_path.as_path(), log_path.as_path(), 0),
    ] {
        assert!(
            store
                .create_transaction_storage(&module, memory, log, blocks)
                .is_err()
        );
        assert!(!memory_path.exists() && !log_path.exists() && !manifest_path.exists());
    }
    let other_engine = self::engine()?;
    let other_module = Module::new(&other_engine, BANK)?;
    assert!(
        store
            .create_transaction_storage(&other_module, &memory_path, &log_path, 64)
            .is_err()
    );
    store.create_transaction_storage(&module, &memory_path, &log_path, 64)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i64, i64>(&mut store, "withdraw")?
        .call(&mut store, 25)?;
    drop(store);
    let log = std::fs::read(&log_path)?;
    let manifest = std::fs::read(&manifest_path)?;
    let mut store = Store::new(&engine, ());
    assert!(
        store
            .create_transaction_storage(&module, &memory_path, &log_path, 64)
            .is_err()
    );
    let changed = Module::new(&engine, BANK.replace("(i64.const 1000)", "(i64.const 999)"))?;
    assert!(
        store
            .open_transaction_storage(&changed, &memory_path, &log_path)
            .is_err()
    );
    assert_eq!(std::fs::read(&log_path)?, log);
    assert_eq!(std::fs::read(&manifest_path)?, manifest);
    store.open_transaction_storage(&module, &memory_path, &log_path)?;
    assert_eq!(
        Instance::new(&mut store, &module, &[])?
            .get_typed_func::<(), i64>(&mut store, "balance")?
            .call(&mut store, ())?,
        975
    );
    Ok(())
}

#[test]
fn public_storage_rejects_equivalent_path_spellings() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    std::fs::create_dir(directory.path().join("child"))?;
    let memory = directory.path().join("child/../log");
    let log = directory.path().join("log");
    let engine = engine()?;
    let module = Module::new(&engine, BANK)?;
    let mut store = Store::new(&engine, ());
    let error = store
        .create_transaction_storage(&module, memory, &log, 64)
        .unwrap_err();
    assert!(error.to_string().contains("paths must be distinct"));
    assert!(!log.exists() && !directory.path().join("log.module").exists());
    store.create_transaction_storage(&module, directory.path().join("memory"), log, 64)?;
    Instance::new(&mut store, &module, &[])?;
    Ok(())
}

#[test]
fn public_storage_rejects_dangling_file_symlinks_before_creation() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let engine = engine()?;
    let module = Module::new(&engine, BANK)?;
    let mut store = Store::new(&engine, ());
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let manifest = directory.path().join("log.module");
    for path in [&memory, &log, &manifest] {
        std::os::unix::fs::symlink(directory.path().join("missing"), path)?;
        let error = store
            .create_transaction_storage(&module, &memory, &log, 64)
            .unwrap_err();
        assert!(error.to_string().contains("symbolic links"));
        assert!(std::fs::symlink_metadata(path)?.file_type().is_symlink());
        assert!(!directory.path().join("missing").exists());
        std::fs::remove_file(path)?;
        assert!(!log.exists() && !manifest.exists());
    }
    store.create_transaction_storage(&module, memory, log, 64)?;
    Instance::new(&mut store, &module, &[])?;
    Ok(())
}

#[test]
fn public_storage_must_precede_instances() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let engine = engine()?;
    let module = Module::new(&engine, BANK)?;
    let mut store = Store::new(&engine, ());
    Instance::new(&mut store, &Module::new(&engine, "(module)")?, &[])?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    for error in [
        store
            .create_transaction_storage(&module, &memory, &log, 64)
            .unwrap_err(),
        store
            .open_transaction_storage(&module, &memory, &log)
            .unwrap_err(),
    ] {
        assert!(error.to_string().contains("before creating instances"));
    }
    assert!(!log.exists() && !directory.path().join("log.module").exists());
    Ok(())
}

#[test]
fn public_storage_failed_backend_setup_blocks_instantiation() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let engine = engine()?;
    let module = Module::new(&engine, BANK)?;
    let mut store = Store::new(&engine, ());
    store.create_transaction_storage(&module, &memory, &log, 64)?;
    Instance::new(&mut store, &module, &[])?;
    drop(store);
    let original_log = std::fs::read(&log)?;
    std::fs::write(&log, b"broken")?;
    let mut failed = Store::new(&engine, ());
    assert!(
        failed
            .open_transaction_storage(&module, &memory, &log)
            .is_err()
    );
    let error = Instance::new(&mut failed, &module, &[]).unwrap_err();
    assert!(error.to_string().contains("setup did not complete"));
    assert_eq!(std::fs::read(&log)?, b"broken");
    std::fs::write(&log, original_log)?;
    assert!(
        failed
            .open_transaction_storage(&module, &memory, &log)
            .is_err()
    );
    drop(failed);
    let mut reopened = Store::new(&engine, ());
    reopened.open_transaction_storage(&module, &memory, &log)?;
    Instance::new(&mut reopened, &module, &[])?;
    let partial_directory = tempfile::tempdir()?;
    let mut failed = Store::new(&engine, ());
    assert!(
        failed
            .create_transaction_storage(
                &module,
                partial_directory.path().join("memory"),
                partial_directory.path().join("log"),
                1
            )
            .is_err()
    );
    assert!(partial_directory.path().join("log.module").exists());
    assert!(
        Instance::new(&mut failed, &module, &[])
            .unwrap_err()
            .to_string()
            .contains("setup did not complete")
    );
    Ok(())
}

#[test]
fn public_storage_missing_open_does_not_create_storage() -> wasmtime::Result<()> {
    let directory = tempfile::tempdir()?;
    let engine = engine()?;
    let module = Module::new(&engine, BANK)?;
    let mut store = Store::new(&engine, ());
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    assert!(
        store
            .open_transaction_storage(&module, &memory, &log)
            .is_err()
    );
    assert!(!memory.exists() && !log.exists() && !directory.path().join("log.module").exists());
    store.create_transaction_storage(&module, memory, log, 64)?;
    Instance::new(&mut store, &module, &[])?;
    Ok(())
}
