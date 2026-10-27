//! Actual-file linear-memory ownership, independently of transaction-log paths.
//! Direct cases use one Wasm page, two real attached Stores/runtimes and two
//! distinct transaction logs. No native Wasmtime/WasmGC collector is changed.
#![cfg(unix)]

use super::super::*;
use super::*;
use crate::runtime::transaction::{TransactionConfig, TransactionRegionRuntime};
use crate::runtime::vm::TMemory;
use crate::runtime::vm::block_region::{StorageBackingPin, io_measurement};
use crate::{AsContextMut, Engine, Instance, Module, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct LinearFiles {
    _directory: tempfile::TempDir,
    linear: PathBuf,
    alias: PathBuf,
    logs: [PathBuf; 2],
}
impl LinearFiles {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let linear = directory.path().join("shared-linear");
        let alias = directory.path().join("same-linear-inode");
        let logs = [
            directory.path().join("first-log"),
            directory.path().join("second-log"),
        ];
        for path in &logs {
            drop(TxDurableLog::create_file_backed(path, 32)?);
        }
        assert_ne!(
            StorageBackingPin::open_existing(&logs[0])?.key(),
            StorageBackingPin::open_existing(&logs[1])?.key()
        );
        Ok(Self {
            _directory: directory,
            linear,
            alias,
            logs,
        })
    }
    fn create_config(&self) -> Result<TransactionConfig> {
        TransactionConfig::with_file_backed_tmemory_path(self.linear.clone())
    }
    fn existing_config(&self) -> Result<TransactionConfig> {
        TransactionConfig::with_file_backed_tmemory_existing_path(self.linear.clone())
    }
}
fn store_with_config(
    engine: &Engine,
    runtime: TransactionRegionRuntime,
    config: TransactionConfig,
) -> Result<Store<()>> {
    let mut store = Store::new(engine, ());
    store.transaction_attach_region_runtime_for_test(runtime, config)?;
    Ok(store)
}
fn no_linear_io<T>(action: impl FnOnce() -> T) -> T {
    let _measure = io_measurement::begin();
    let result = action();
    let io = io_measurement::snapshot();
    assert_eq!(io.write_attempted_calls, 0);
    assert_eq!(io.flush_attempted_calls, 0);
    assert_eq!(io.fence_data_attempted_calls, 0);
    assert_eq!(io.fence_all_attempted_calls, 0);
    result
}
fn owner_conflict<T>(result: Result<T>) -> Result<()> {
    let error = match result {
        Ok(_) => bail!("foreign runtime exposed owned linear backing"),
        Err(e) => e,
    };
    ensure!(
        format!("{error:#}").contains("storage belongs to another execution runtime"),
        "unexpected constructor failure: {error:#}"
    );
    Ok(())
}

#[test]
fn linear_execution_owner_distinct_runtime_logs_cannot_share_linear_file_before_exposure()
-> Result<()> {
    let files = LinearFiles::new()?;
    let engine = Engine::default();
    let first = TransactionRegionRuntime::default();
    let second = TransactionRegionRuntime::default();
    let _first_store = store_with_config(&engine, first.clone(), files.create_config()?)?;
    let _second_store = store_with_config(&engine, second.clone(), files.existing_config()?)?;
    let _first_log = TxDurableLog::open_file_backed_for_execution(
        &files.logs[0],
        first.storage_execution_owner()?,
    )?;
    let _second_log = TxDurableLog::open_file_backed_for_execution(
        &files.logs[1],
        second.storage_execution_owner()?,
    )?;
    let mut memory = TMemory::new_with_execution_owner(
        files.create_config()?,
        1,
        Some(1),
        first.storage_execution_owner()?,
    )?;
    memory.commit_range(64, &[41, 42, 43, 44])?;
    std::fs::hard_link(&files.linear, &files.alias)?;
    let before = std::fs::read(&files.linear)?;
    let exposures = AtomicUsize::new(0);
    for config in [
        files.existing_config()?,
        TransactionConfig::with_file_backed_tmemory_existing_path(files.alias.clone())?,
        files.create_config()?,
    ] {
        // The create variant requests a different length: both writes AND
        // truncate/set_len effects must be absent, not merely reverted later.
        let result = no_linear_io(|| {
            TMemory::new_with_execution_owner(config, 2, Some(2), second.storage_execution_owner()?)
                .map(|memory| {
                    exposures.fetch_add(1, Ordering::SeqCst);
                    memory
                })
        });
        owner_conflict(result)?;
        assert_eq!(exposures.load(Ordering::SeqCst), 0);
        assert_eq!(std::fs::read(&files.linear)?, before);
        assert_eq!(memory.read_committed(64..68)?, [41, 42, 43, 44]);
    }
    let pin = StorageBackingPin::open_existing(&files.linear)?;
    first.storage_execution_owner()?.validate(pin.key())?;
    assert!(
        second
            .storage_execution_owner()?
            .validate(pin.key())
            .is_err()
    );
    // Their independent txlogs remain valid ownership claims; the conflict is
    // specifically the common linear backing, not a shared log or UUID.
    second
        .storage_execution_owner()?
        .validate(StorageBackingPin::open_existing(&files.logs[1])?.key())?;
    Ok(())
}

#[test]
fn linear_execution_owner_same_runtime_explicit_owner_alias_shares_committed_bytes() -> Result<()> {
    let files = LinearFiles::new()?;
    let engine = Engine::default();
    let runtime = TransactionRegionRuntime::default();
    let first_store = store_with_config(&engine, runtime.clone(), files.create_config()?)?;
    let second_store = store_with_config(&engine, runtime.clone(), files.existing_config()?)?;
    assert!(first_store.transaction_region_runtime_is_same_for_test(&second_store));
    let _log = TxDurableLog::open_file_backed_for_execution(
        &files.logs[0],
        runtime.storage_execution_owner()?,
    )?;
    let mut first = TMemory::new_with_execution_owner(
        files.create_config()?,
        1,
        Some(1),
        runtime.storage_execution_owner()?,
    )?;
    first.commit_range(64, &[7, 8, 9, 10])?;
    std::fs::hard_link(&files.linear, &files.alias)?;
    let mut alias = TMemory::new_with_execution_owner(
        TransactionConfig::with_file_backed_tmemory_existing_path(files.alias.clone())?,
        1,
        Some(1),
        runtime.clone().storage_execution_owner()?,
    )?;
    assert_eq!(alias.read_committed(64..68)?, [7, 8, 9, 10]);
    alias.commit_range(64, &[17, 18, 19, 20])?;
    assert_eq!(first.read_committed(64..68)?, [17, 18, 19, 20]);
    drop(first);
    assert_eq!(alias.read_committed(64..68)?, [17, 18, 19, 20]);
    Ok(())
}

#[test]
fn linear_execution_owner_plain_constructor_uses_fresh_identity_before_any_exposure() -> Result<()>
{
    let files = LinearFiles::new()?;
    let engine = Engine::default();
    let runtime = TransactionRegionRuntime::default();
    let _store = store_with_config(&engine, runtime.clone(), files.create_config()?)?;
    let _log = TxDurableLog::open_file_backed_for_execution(
        &files.logs[0],
        runtime.storage_execution_owner()?,
    )?;
    let mut first = TMemory::new_with_execution_owner(
        files.create_config()?,
        1,
        Some(1),
        runtime.storage_execution_owner()?,
    )?;
    first.commit_range(0, &[91, 92, 93, 94])?;
    let before = std::fs::read(&files.linear)?;
    // Merely having a runtime in scope cannot implicitly adopt its owner.
    owner_conflict(no_linear_io(|| {
        TMemory::new(files.existing_config()?, 1, Some(1))
    }))?;
    assert_eq!(std::fs::read(&files.linear)?, before);
    assert_eq!(first.read_committed(0..4)?, [91, 92, 93, 94]);
    Ok(())
}

#[cfg(has_virtual_memory)]
#[test]
fn linear_execution_owner_actual_instance_receives_store_runtime_owner() -> Result<()> {
    let files = LinearFiles::new()?;
    let engine = Engine::default();
    // `transaction_test_module` is private to its sibling test module; this is
    // the identical compile path, with no native WasmGC types or collectors.
    let module = Module::new(
        &engine,
        wat::parse_str(r#"(module (tmemory (export "m") 1 1))"#)?,
    )?;
    let first = TransactionRegionRuntime::default();
    let second = TransactionRegionRuntime::default();
    let _first_log = TxDurableLog::open_file_backed_for_execution(
        &files.logs[0],
        first.storage_execution_owner()?,
    )?;
    let _second_log = TxDurableLog::open_file_backed_for_execution(
        &files.logs[1],
        second.storage_execution_owner()?,
    )?;
    let mut first_store = store_with_config(&engine, first.clone(), files.create_config()?)?;
    let first_instance = Instance::new(&mut first_store, &module, &[])?;
    let memory_index = wasmtime_environ::TMemoryIndex::from_u32(0);
    first_store
        .as_context_mut()
        .0
        .instance_mut(first_instance.id())
        .get_tmemory_mut(memory_index)
        .context("instance omitted tmemory")?
        .commit_range(64, &[51, 52, 53, 54])?;
    first
        .storage_execution_owner()?
        .validate(StorageBackingPin::open_existing(&files.linear)?.key())?;
    let mut adopted_store = store_with_config(&engine, first.clone(), files.existing_config()?)?;
    let adopted_instance = Instance::new(&mut adopted_store, &module, &[])?;
    assert_eq!(
        adopted_store
            .as_context_mut()
            .0
            .instance_mut(adopted_instance.id())
            .get_tmemory_mut(memory_index)
            .context("adopted instance omitted tmemory")?
            .read_committed(64..68)?,
        [51, 52, 53, 54]
    );
    let foreign_config = files.existing_config()?;
    let mut foreign_store = store_with_config(&engine, second.clone(), foreign_config.clone())?;
    let before = std::fs::read(&files.linear)?;
    // Match the module's exact one-page min/max and the foreign Store's
    // backing. This direct constructor must preserve the precise owner error.
    owner_conflict(no_linear_io(|| {
        TMemory::new_with_execution_owner(
            foreign_config,
            1,
            Some(1),
            second.storage_execution_owner()?,
        )
    }))?;
    assert_eq!(std::fs::read(&files.linear)?, before);
    let exposed = AtomicUsize::new(0);
    let result = no_linear_io(|| {
        Instance::new(&mut foreign_store, &module, &[]).map(|instance| {
            exposed.fetch_add(1, Ordering::SeqCst);
            instance
        })
    });
    // The existing vm::Instance allocation facade converts every sidecar
    // construction error into OutOfMemory::new(usize::MAX). It therefore cannot
    // preserve the direct constructor's owner diagnostic. Require rejection
    // here without weakening owner_conflict for the typed TMemory path above.
    assert!(
        result.is_err(),
        "foreign Instance exposed owned linear memory"
    );
    assert_eq!(exposed.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(&files.linear)?, before);
    let linear_pin = StorageBackingPin::open_existing(&files.linear)?;
    first
        .storage_execution_owner()?
        .validate(linear_pin.key())?;
    assert!(
        second
            .storage_execution_owner()?
            .validate(linear_pin.key())
            .is_err()
    );
    assert_eq!(
        first_store
            .as_context_mut()
            .0
            .instance_mut(first_instance.id())
            .get_tmemory_mut(memory_index)
            .context("original instance lost tmemory")?
            .read_committed(64..68)?,
        [51, 52, 53, 54]
    );
    Ok(())
}
