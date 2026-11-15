//! Object recovery on the native Optane reopen path.
//!
//! The native PMEM open recovers the region on its own path, separate from
//! the file-backed one, so it needs its own check that in-place object homes
//! are repaired before any body is read. A child process crashes right before
//! or right after the commit point of an update; the parent reopens and reads.
//! Under Undo the home already holds the uncommitted bytes before the commit
//! point; under Redo it still holds the old bytes after it. Either way only
//! the repair yields the right value. Zero is checked the same way.
//!
//! Needs a `dax=always` directory in `WASMTIME_TX_PMEM_TEST_DIR`.

use super::in_place_home_tests::{call, get, module};
use crate::prelude::*;
use crate::{
    Instance, Store, TransactionComponentConfig, TransactionStorageConfig, TransactionStorageMode,
};
use std::path::{Path, PathBuf};
use std::process::Command;

const CHILD_TEST: &str =
    "runtime::transaction::optane_home_recovery_tests::optane_home_recovery_child";
const PMEM_DIRECTORY: &str = "WASMTIME_TX_PMEM_TEST_DIR";
const DIRECTORY: &str = "WASMTIME_OPTANE_HOME_DIRECTORY";
const MODE: &str = "WASMTIME_OPTANE_HOME_MODE";
const CRASH_BEFORE: &str = "WASMTIME_TX_CRASH_BEFORE_COMMIT_LP";
const CRASH_AFTER: &str = "WASMTIME_TX_CRASH_AFTER_COMMIT_LP";
const CRASH_EXIT: i32 = 77;

fn open(directory: &Path, create: bool) -> Result<(Store<()>, Instance)> {
    let (engine, module) = module()?;
    let mode = if create {
        TransactionStorageMode::Create { log_blocks: 64 }
    } else {
        TransactionStorageMode::Open
    };
    let config = TransactionComponentConfig::new(TransactionStorageConfig::OptanePmem {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode,
    });
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(&module, &config)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    Ok((store, instance))
}

/// Runs inside a child process only.
#[test]
#[ignore = "child process for Optane home recovery tests"]
fn optane_home_recovery_child() -> Result<()> {
    let directory = PathBuf::from(std::env::var_os(DIRECTORY).context("missing directory")?);
    let _clear = super::clear_current_thread_transaction_on_drop_for_test();
    match std::env::var(MODE)?.as_str() {
        "seed" => {
            let (mut store, instance) = open(&directory, true)?;
            call(&mut store, &instance, "seed", 41)?;
        }
        "update" => {
            let (mut store, instance) = open(&directory, false)?;
            call(&mut store, &instance, "set", 42)?;
        }
        mode => bail!("unknown mode {mode}"),
    }
    Ok(())
}

fn run_child(directory: &Path, mode: &str, crash: Option<&str>) -> Result<std::process::Output> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args([
            "--exact",
            CHILD_TEST,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DIRECTORY, directory)
        .env(MODE, mode)
        .env_remove(CRASH_BEFORE)
        .env_remove(CRASH_AFTER);
    if let Some(crash) = crash {
        command.env(crash, "1");
    }
    Ok(command.output()?)
}

fn crash_and_reopen(crash: &str) -> Result<(i32, i32)> {
    let root = PathBuf::from(
        std::env::var_os(PMEM_DIRECTORY).context("set WASMTIME_TX_PMEM_TEST_DIR to an fsdax directory")?,
    );
    let directory = tempfile::tempdir_in(root)?;
    let output = run_child(directory.path(), "seed", None)?;
    ensure!(
        output.status.success(),
        "seed child failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = run_child(directory.path(), "update", Some(crash))?;
    ensure!(
        output.status.code() == Some(CRASH_EXIT),
        "update child did not stop at {crash}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _clear = super::clear_current_thread_transaction_on_drop_for_test();
    let (mut store, instance) = open(directory.path(), false)?;
    get(&mut store, &instance)
}

#[test]
#[ignore = "needs an fsdax directory in WASMTIME_TX_PMEM_TEST_DIR"]
fn optane_object_update_rolls_back_when_crashed_before_commit_point() -> Result<()> {
    let value = crash_and_reopen(CRASH_BEFORE)?;
    ensure!(
        value == (41, 41),
        "an update that crashed before its commit point survived: {value:?}"
    );
    Ok(())
}

#[test]
#[ignore = "needs an fsdax directory in WASMTIME_TX_PMEM_TEST_DIR"]
fn optane_object_update_survives_crash_after_commit_point() -> Result<()> {
    let value = crash_and_reopen(CRASH_AFTER)?;
    ensure!(
        value == (42, 42),
        "an update whose commit point was durable was lost: {value:?}"
    );
    Ok(())
}
