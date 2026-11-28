//! An image chunk a crash leaves live, over offset homes (design 2026-11-20,
//! Phase 5 notes, and the 2026-11-22 change): a Redo image whose retirement
//! a crash cut after the commit point, or an image of a commit cut before it
//! (an uncommitted Undo image also blocks log retirement). Reopen notes it
//! (`note_leftover_image_chunks`, `block_image_log_retirement_at_reopen`)
//! and commit-time image-log retirement waits
//! (`retire_committed_image_logs`): each commit's image-log block stays. The
//! next completed GC cycle captures the leftover's stream, its control
//! retirement retires the chunk (and the image-log blocks the commits kept),
//! and its end clears both reopen flags (`reopen_leftovers_discharged`): the
//! seal discharges the leftover. Commit-time retirement then resumes in the
//! same process. Before that cycle the commits continue one held image
//! stream, so the stalled retirement costs no block per commit, except under
//! Redo with MVCC, whose deferred installs end a stream per commit: there the
//! known limit is a block per commit until that cycle.

use crate::prelude::*;
use crate::runtime::transaction::TransactionPersistentCollector;
use crate::runtime::transaction::in_place_gc_tests::{profile, runtime};
use crate::runtime::transaction::version_store::DEFERRED_INSTALLS;
use crate::{
    Config, Engine, Instance, Module, Store, TransactionPersistentGcConfig, TransactionStorageMode,
};
use std::path::{Path, PathBuf};
use std::process::Command;

const PROGRAM: &str = r#"(module
  (rec (type $N (tstruct (field (mut i32)))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (param i32)
    (tglobal.set $root (tstruct.new $N (local.get 0))))
  (tfunc (export "set") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "get") (result i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root)))))"#;

const CHILD: &str =
    "runtime::transaction::in_place_offset_tests::leftover::leftover_image_chunk_child";
const DIRECTORY: &str = "WASMTIME_LEFTOVER_IMAGE_TEST_DIRECTORY";
/// The crash cuts (`vm/libcalls.rs`), each at the child's sixth commit.
const CUTS: [&str; 2] = [
    "WASMTIME_TX_CRASH_AFTER_COMMIT_LP",
    "WASMTIME_TX_CRASH_BEFORE_COMMIT_LP",
];
const COMMITS: i32 = 30;
/// Redo under MVCC installs a commit's images only after its own snapshot
/// ends, so each commit defers its install and ends its image stream: a
/// stalled retirement then keeps a block per commit.
const ENDS_STREAM_PER_COMMIT: bool = DEFERRED_INSTALLS
    && crate::runtime::transaction::version_store::SNAPSHOT_PINS_VERSION_STORE;

fn open(directory: &Path, create: bool) -> Result<(Store<()>, Instance)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, PROGRAM)?;
    let mode = if create {
        TransactionStorageMode::Create { log_blocks: 512 }
    } else {
        TransactionStorageMode::Open
    };
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(
            directory,
            mode,
            TransactionPersistentCollector::RetainedGraph,
        ),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    Ok((store, instance))
}

fn call(store: &mut Store<()>, instance: &Instance, name: &str, value: i32) -> Result<()> {
    instance
        .get_typed_func::<i32, ()>(&mut *store, name)?
        .call(&mut *store, value)
}

fn get(store: &mut Store<()>, instance: &Instance) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, "get")?
        .call(&mut *store, ())
}

/// Whether commit-time image-log retirement waits (a leftover chunk, or a
/// possible uncommitted undo image).
fn stalled(store: &Store<()>) -> Result<bool> {
    let runtime = runtime(store);
    Ok(runtime.image_chunks_outstanding()? || runtime.image_log_retirement_blocked())
}

fn live_chunks(store: &Store<()>) -> bool {
    store
        .transaction_state()
        .durable_log
        .has_live_image_chunks()
}

fn blocks(store: &Store<()>) -> usize {
    store.transaction_state().live_log_blocks_for_test()
}

/// `COMMITS` in-place updates from `first`; returns the live log blocks
/// before them.
fn commits(store: &mut Store<()>, instance: &Instance, first: i32) -> Result<usize> {
    let before = blocks(store);
    let written = runtime(store).home_store_counters().unwrap();
    for value in first..first + COMMITS {
        call(store, instance, "set", value)?;
    }
    if !DEFERRED_INSTALLS {
        // Every commit overwrote the home in place.
        let after = runtime(store).home_store_counters().unwrap();
        assert_eq!(
            after.homes_written_in_place,
            written.homes_written_in_place + u64::try_from(COMMITS)?
        );
    }
    Ok(before)
}

fn collect(store: &mut Store<()>) -> Result<()> {
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    ensure!(report.complete, "an unbounded GC call did not complete");
    Ok(())
}

/// Subprocess entry: five commits, then a sixth that the cut ends.
#[test]
#[ignore = "subprocess entry of the leftover image chunk test"]
fn leftover_image_chunk_child() -> Result<()> {
    let directory = PathBuf::from(std::env::var_os(DIRECTORY).context("missing directory")?);
    let (mut store, instance) = open(&directory, true)?;
    call(&mut store, &instance, "seed", 1)?;
    for value in 2..6 {
        call(&mut store, &instance, "set", value)?;
    }
    call(&mut store, &instance, "set", 100)?;
    bail!("the commit did not reach the crash cut")
}

#[test]
fn a_leftover_image_chunk_is_discharged_by_the_next_completed_cycle() -> Result<()> {
    let mut leftovers = 0;
    for cut in CUTS {
        let directory = tempfile::tempdir()?;
        let path = directory.path();
        let output = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                CHILD,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(DIRECTORY, path)
            .env(cut, "6")
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(77),
            "{cut}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let committed = if cut.contains("AFTER") { 100 } else { 5 };
        {
            let (mut store, instance) = open(path, false)?;
            assert_eq!(get(&mut store, &instance)?, committed, "{cut}");
            let leftover = live_chunks(&store);
            assert_eq!(
                stalled(&store)?,
                leftover,
                "{cut}: a leftover stalls retirement"
            );
            leftovers += usize::from(leftover);
            let base = commits(&mut store, &instance, 200)?;
            if leftover && ENDS_STREAM_PER_COMMIT {
                // Commit-time retirement waits: every commit keeps its block.
                assert!(blocks(&store) >= base + 30, "{cut}: {}", blocks(&store));
            } else {
                // Without a leftover retirement keeps up; with one, the
                // commits continue one held image stream, so they add no
                // block per commit either.
                assert!(blocks(&store) <= base + 2, "{cut}: {}", blocks(&store));
            }
            collect(&mut store)?;
            assert!(
                !live_chunks(&store),
                "{cut}: the cycle kept the leftover chunk"
            );
            assert!(blocks(&store) <= base + 2, "{cut}: {}", blocks(&store));
            // The cycle's seal discharged the leftover: retirement resumes
            // in this process, and the block count stays flat.
            assert!(
                !stalled(&store)?,
                "{cut}: the cycle left retirement waiting"
            );
            let after_cycle = commits(&mut store, &instance, 300)?;
            assert!(
                blocks(&store) <= after_cycle + 2,
                "{cut}: retirement did not resume after the cycle: {} from {after_cycle}",
                blocks(&store)
            );
            collect(&mut store)?;
            assert!(blocks(&store) <= base + 4, "{cut}: {}", blocks(&store));
            assert_eq!(get(&mut store, &instance)?, 300 + COMMITS - 1, "{cut}");
        }
        let (mut store, instance) = open(path, false)?;
        assert!(
            !stalled(&store)? && !live_chunks(&store),
            "{cut}: the next reopen waits"
        );
        let base = commits(&mut store, &instance, 400)?;
        assert!(
            blocks(&store) <= base + 2,
            "{cut}: retirement did not resume"
        );
        assert_eq!(get(&mut store, &instance)?, 400 + COMMITS - 1, "{cut}");
    }
    assert!(leftovers > 0, "no cut left an image chunk live");
    Ok(())
}
