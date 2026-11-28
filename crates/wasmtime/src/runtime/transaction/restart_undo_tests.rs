//! Undo recovery across process restarts.
//!
//! tmemory granule versions live in memory. If they restart from zero after a
//! reopen, an undo record written by a later process can carry a version at or
//! below a committed version floor left in the log by an earlier process.
//! Recovery would then judge the later rollback obsolete and keep the
//! abandoned bytes in the home. These tests write that history with real files:
//! a child process commits, a second child crashes after its in-place write but
//! before the commit marker, and the parent reopens and reads.

use crate::prelude::*;
use crate::{Config, Engine, Instance, Module, Store};
use std::path::{Path, PathBuf};
use std::process::Command;

const CHILD_TEST: &str = "runtime::transaction::restart_undo_tests::restart_undo_child";
const DIRECTORY: &str = "WASMTIME_RESTART_UNDO_DIRECTORY";
const MODE: &str = "WASMTIME_RESTART_UNDO_MODE";
const COMMITS: &str = "WASMTIME_RESTART_UNDO_COMMITS";
const CRASH: &str = "WASMTIME_TX_CRASH_BEFORE_COMMIT_LP";
const CRASH_EXIT: i32 = 77;
const COMMITTED: i32 = 0x1111_1111;
const ABANDONED: i32 = 0x2222_2222;
const MODULE: &str = r#"
    (module
      (tmemory $m 1 1)
      (tfunc (export "write") (param i32)
        (i32.tstore $m (i32.const 64) (local.get 0)))
      (tfunc (export "read") (result i32)
        (i32.tload $m (i32.const 64))))
"#;

fn engine() -> Result<Engine> {
    let mut config = Config::new();
    config
        .wasm_bulk_memory(true)
        .wasm_gc(true)
        .wasm_reference_types(true)
        .wasm_function_references(true)
        .wasm_tail_call(true);
    Engine::new(&config)
}

fn paths(directory: &Path) -> (PathBuf, PathBuf) {
    (
        directory.join("restart-undo.tmemory"),
        directory.join("restart-undo.txlog"),
    )
}

fn open(directory: &Path, create: bool) -> Result<(Store<()>, Instance)> {
    let engine = engine()?;
    let module = Module::new(&engine, MODULE)?;
    let (tmemory, log) = paths(directory);
    let mut store = Store::new(&engine, ());
    if create {
        store.transaction_create_file_backed_storage_for_test(tmemory, log, 64)?;
    } else {
        store.transaction_open_file_backed_storage_for_test(tmemory, log)?;
    }
    let instance = Instance::new(&mut store, &module, &[])?;
    Ok((store, instance))
}

fn write(store: &mut Store<()>, instance: &Instance, value: i32) -> Result<()> {
    instance
        .get_typed_func::<i32, ()>(&mut *store, "write")?
        .call(&mut *store, value)
}

fn read(store: &mut Store<()>, instance: &Instance) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, "read")?
        .call(&mut *store, ())
}

fn home_value(directory: &Path) -> Result<i32> {
    let bytes = std::fs::read(paths(directory).0)?;
    Ok(i32::from_le_bytes(bytes[64..68].try_into()?))
}

fn run_child(
    directory: &Path,
    mode: &str,
    commits: u32,
    crash_at_marker: Option<u32>,
) -> Result<std::process::Output> {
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
        .env(COMMITS, commits.to_string())
        .env_remove(CRASH);
    if let Some(marker) = crash_at_marker {
        command.env(CRASH, marker.to_string());
    }
    Ok(command.output()?)
}

/// Runs inside a child process only.
#[test]
#[ignore = "child process for restart undo tests"]
fn restart_undo_child() -> Result<()> {
    let directory = PathBuf::from(std::env::var_os(DIRECTORY).context("missing directory")?);
    let mode = std::env::var(MODE)?;
    let commits: u32 = std::env::var(COMMITS)?.parse()?;
    match mode.as_str() {
        "commit" => {
            let (mut store, instance) = open(&directory, true)?;
            for i in 1..=commits {
                let value = if i == commits {
                    COMMITTED
                } else {
                    0x0101_0101 * i32::try_from(i)?
                };
                write(&mut store, &instance, value)?;
            }
        }
        "crash" => {
            let (mut store, instance) = open(&directory, false)?;
            ensure!(
                read(&mut store, &instance)? == COMMITTED,
                "committed value lost"
            );
            // Exits with CRASH_EXIT just before the commit marker.
            write(&mut store, &instance, ABANDONED)?;
            bail!("crash point was not reached");
        }
        "catch-up-then-crash" => {
            // Mechanism check: after the restart, commit again until the
            // restarted version counter passes the floor left by process 1.
            let (mut store, instance) = open(&directory, false)?;
            for _ in 0..commits {
                write(&mut store, &instance, COMMITTED)?;
            }
            write(&mut store, &instance, ABANDONED)?;
            bail!("crash point was not reached");
        }
        "commit-then-crash" => {
            // Control: the same history without a restart between the commit
            // and the crash, so in-memory granule versions keep counting.
            let (mut store, instance) = open(&directory, true)?;
            for i in 1..=commits {
                let value = if i == commits {
                    COMMITTED
                } else {
                    0x0101_0101 * i32::try_from(i)?
                };
                write(&mut store, &instance, value)?;
            }
            write(&mut store, &instance, ABANDONED)?;
            bail!("crash point was not reached");
        }
        "crash-after-commit-point" => {
            let (mut store, instance) = open(&directory, false)?;
            ensure!(
                read(&mut store, &instance)? == COMMITTED,
                "committed value lost"
            );
            // Exits with CRASH_EXIT right after the commit marker is durable.
            write(&mut store, &instance, ABANDONED)?;
            bail!("crash point was not reached");
        }
        other => bail!("unknown child mode {other}"),
    }
    Ok(())
}

fn check(earlier_commits: u32, restart: bool) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let crash_mode = if restart {
        let output = run_child(directory.path(), "commit", earlier_commits, None)?;
        ensure!(
            output.status.success(),
            "commit child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        "crash"
    } else {
        "commit-then-crash"
    };
    // The crash child of the restart case commits nothing before the abandoned
    // write; the control child first repeats the earlier commits.
    let crash_marker = if restart { 1 } else { earlier_commits + 1 };
    let output = run_child(
        directory.path(),
        crash_mode,
        earlier_commits,
        Some(crash_marker),
    )?;
    ensure!(
        output.status.code() == Some(CRASH_EXIT),
        "crash child did not stop at the crash point ({:?}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let home_after_crash = home_value(directory.path())?;
    let recovered = crate::runtime::vm::block_region::reopen_and_recover_file_backed_region(
        &paths(directory.path()).1,
    )?;
    let rollbacks = recovered
        .tmemory_undo_rollbacks
        .iter()
        .map(|rollback| (rollback.logical_id, rollback.version))
        .collect::<Vec<_>>();
    eprintln!(
        "restart-undo: restart={restart} earlier_commits={earlier_commits} home_after_crash={home_after_crash:#x} \
         rollbacks={rollbacks:?}"
    );
    let homes_before_commit = !crate::runtime::transaction::TransactionLoggingScheme::compiled()
        .homes_after_commit();
    if !matches!(
        crate::TransactionBuildComponents::compiled().visibility,
        crate::TransactionVisibilityMode::Mvcc
    ) && homes_before_commit
    {
        ensure!(
            home_after_crash == ABANDONED,
            "the crash image does not hold the in-place write, so this test proves nothing"
        );
    }

    let (mut store, instance) = open(directory.path(), false)?;
    let value = read(&mut store, &instance)?;
    ensure!(
        value == COMMITTED,
        "abandoned pre-marker write survived restart after {earlier_commits} earlier \
         commit(s): read {value:#x}; recovery planned rollbacks {rollbacks:?}"
    );
    Ok(())
}

#[test]
fn tmemory_undo_rolls_back_after_restart_following_one_commit() -> Result<()> {
    check(1, true)
}

#[test]
fn tmemory_undo_rolls_back_after_restart_following_three_commits() -> Result<()> {
    check(3, true)
}

#[test]
fn tmemory_undo_rolls_back_without_restart_following_one_commit() -> Result<()> {
    check(1, false)
}

#[test]
fn tmemory_undo_rolls_back_without_restart_following_three_commits() -> Result<()> {
    check(3, false)
}

/// With as many commits after the restart as before it, the restarted version
/// counter exceeds the earlier floor again and recovery rolls back. Together
/// with the failing restart tests this isolates the version reset as the cause.
#[test]
fn tmemory_undo_rolls_back_once_restarted_versions_pass_the_floor() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let earlier_commits = 2;
    let output = run_child(directory.path(), "commit", earlier_commits, None)?;
    ensure!(output.status.success(), "commit child failed");
    let output = run_child(
        directory.path(),
        "catch-up-then-crash",
        earlier_commits,
        Some(earlier_commits + 1),
    )?;
    ensure!(
        output.status.code() == Some(CRASH_EXIT),
        "crash child did not stop at the crash point: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    if !crate::runtime::transaction::TransactionLoggingScheme::compiled()
        .homes_after_commit()
    {
        ensure!(home_value(directory.path())? == ABANDONED);
    }
    let (mut store, instance) = open(directory.path(), false)?;
    let value = read(&mut store, &instance)?;
    ensure!(value == COMMITTED, "read {value:#x}");
    Ok(())
}

// Exhaustive cut enumeration with the in-process persistence simulator
// (`persistence_sim`, as used by `cxl_failure_tests`). A cut drops every write
// not yet flushed, so this models power loss rather than only process exit.
//
// A single-granule write that survives a pre-marker crash is indistinguishable
// from a commit whose marker happened to persist. The oracle is therefore
// atomicity: a transaction writes two granules, and after recovery both must
// come from the same transaction.
mod cuts {
    use super::*;
    use crate::runtime::vm::block_region::persistence_sim::{Controller, Failure};

    const TWO_GRANULES: &str = r#"
        (module
          (tmemory $m 1 1)
          (tfunc (export "write2") (param i32 i32)
            (i32.tstore $m (i32.const 64) (local.get 0))
            (i32.tstore $m (i32.const 128) (local.get 1)))
          (tfunc (export "read2") (result i32 i32)
            (i32.tload $m (i32.const 64))
            (i32.tload $m (i32.const 128))))
    "#;
    const OLD: (i32, i32) = (0x1111_1111, 0x1212_1212);
    const NEW: (i32, i32) = (0x2222_2222, 0x2323_2323);

    #[derive(Clone, Copy, Debug)]
    pub(super) enum Target {
        Log,
        Memory,
    }

    fn module() -> Result<(Engine, Module)> {
        let mut config = Config::new();
        config.wasm_gc(true).retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, TWO_GRANULES)?;
        Ok((engine, module))
    }

    fn store(
        engine: &Engine,
        module: &Module,
        directory: &Path,
        create: bool,
    ) -> Result<(Store<()>, Instance)> {
        let (memory, log) = (directory.join("memory"), directory.join("log"));
        let mut store = Store::new(engine, ());
        if create {
            store.create_transaction_storage(module, &memory, &log, 256)?;
        } else {
            store.open_transaction_storage(module, &memory, &log)?;
        }
        let instance = Instance::new(&mut store, module, &[])?;
        Ok((store, instance))
    }

    fn write2(store: &mut Store<()>, instance: &Instance, value: (i32, i32)) -> Result<()> {
        instance
            .get_typed_func::<(i32, i32), ()>(&mut *store, "write2")?
            .call(&mut *store, value)
    }

    fn read2(store: &mut Store<()>, instance: &Instance) -> Result<(i32, i32)> {
        instance
            .get_typed_func::<(), (i32, i32)>(&mut *store, "read2")?
            .call(&mut *store, ())
    }

    /// Returns the event count of the cut file, whether the commit returned
    /// success, and the recovered pair.
    pub(super) fn run(
        restart: bool,
        target: Target,
        cut: Option<(usize, Failure)>,
    ) -> Result<(usize, bool, (i32, i32))> {
        run_with(restart, false, target, cut).map(|(events, acknowledged, value, _)| {
            (events, acknowledged, value)
        })
    }

    /// `warm`: one more commit in the same store before the cut one, so the
    /// cut commit retires its predecessor's log block (Undo/Redo logging).
    /// Also returns the live log blocks before and after an uncut commit.
    pub(super) fn run_with(
        restart: bool,
        warm: bool,
        target: Target,
        cut: Option<(usize, Failure)>,
    ) -> Result<(usize, bool, (i32, i32), (usize, usize))> {
        run_with_capacity(restart, warm, target, cut, None)
            .map(|(events, acknowledged, value, live, _)| (events, acknowledged, value, live))
    }

    /// `run_with` with held image streams ending as if a log block held
    /// `capacity` entries (`image_stream_capacity_for_test`); also returns
    /// the cut commit's commit-point entry index.
    pub(super) fn run_with_capacity(
        restart: bool,
        warm: bool,
        target: Target,
        cut: Option<(usize, Failure)>,
        capacity: Option<usize>,
    ) -> Result<(usize, bool, (i32, i32), (usize, usize), Option<u32>)> {
        let _capacity = capacity.map(crate::runtime::transaction::state::image_stream_capacity_for_test);
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (memory, log) = (
            directory.path().join("memory"),
            directory.path().join("log"),
        );

        let (mut first, first_instance) = store(&engine, &module, directory.path(), true)?;
        if warm {
            write2(&mut first, &first_instance, (0x1010_1010, 0x1313_1313))?;
        }
        write2(&mut first, &first_instance, OLD)?;
        let mut held = Some((first, first_instance));
        if restart {
            held = None;
        }
        // SAFETY: this test owns the files and runs every Store on this thread.
        let shadow_memory = unsafe { Controller::attach(&memory)? };
        let shadow_log = unsafe { Controller::attach(&log)? };
        let (shadow, other) = match target {
            Target::Log => (&shadow_log, &shadow_memory),
            Target::Memory => (&shadow_memory, &shadow_log),
        };
        let events;
        let acknowledged;
        let live;
        let entry;
        {
            // A cut leaves this thread's current transaction set (MVCC); a real
            // crash would not carry it into the recovering process.
            let _clear =
                crate::runtime::transaction::clear_current_thread_transaction_on_drop_for_test();
            let (mut store, instance) = match held.take() {
                Some(held) => held,
                None => store(&engine, &module, directory.path(), false)?,
            };
            match cut {
                Some((event, failure)) => shadow.arm(event, failure),
                None => shadow.arm(usize::MAX, Failure::Before),
            }
            other.arm(usize::MAX, Failure::Before);
            let live_before = store.transaction_state().live_log_blocks_for_test();
            let result = write2(&mut store, &instance, NEW);
            entry = crate::runtime::transaction::state::last_commit_point_entry_for_test();
            live = (
                live_before,
                store.transaction_state().live_log_blocks_for_test(),
            );
            events = shadow.events();
            // A cut after the commit marker (e.g. in best-effort undo
            // retirement) can still return success. That commit is
            // acknowledged and must survive.
            acknowledged = result.is_ok();
            match cut {
                Some(_) if !acknowledged => {
                    for controller in [&shadow_log, &shadow_memory] {
                        if controller.pending_words() > 0 {
                            controller.drain_word(0)?;
                        }
                    }
                }
                Some(_) => {}
                None => result?,
            }
        }
        shadow_memory.restore()?;
        shadow_log.restore()?;
        drop((shadow_memory, shadow_log));
        let (mut store, instance) = store(&engine, &module, directory.path(), false)?;
        Ok((events, acknowledged, read2(&mut store, &instance)?, live, entry))
    }
}

fn enumerate_cuts(restart: bool) -> Result<()> {
    use crate::runtime::vm::block_region::persistence_sim::Failure;
    let mut torn = Vec::new();
    let mut cases = 0;
    for target in [cuts::Target::Log, cuts::Target::Memory] {
        let new = (0x2222_2222, 0x2323_2323);
        let (events, _, value) = cuts::run(restart, target, None)?;
        ensure!(value == new, "uncut commit lost: {value:x?}");
        for event in 1..=events {
            for failure in [Failure::Before, Failure::After] {
                let (_, acknowledged, value) =
                    cuts::run(restart, target, Some((event, failure)))
                        .with_context(|| format!("{target:?} cut {event}/{events} {failure:?}"))?;
                cases += 1;
                // Acknowledged: must be new. Unacknowledged: old or new, never
                // a mix of the two transactions.
                let allowed = if acknowledged {
                    value == new
                } else {
                    [(0x1111_1111, 0x1212_1212), new].contains(&value)
                };
                if !allowed {
                    torn.push(format!(
                        "{target:?} {event}/{events} {failure:?} acknowledged={acknowledged} \
                         -> {value:x?}"
                    ));
                }
            }
        }
    }
    eprintln!(
        "restart-undo-cuts restart={restart}: {cases} cuts, {} violations",
        torn.len()
    );
    for case in &torn {
        eprintln!("  violation: {case}");
    }
    ensure!(
        torn.is_empty(),
        "restart={restart}: {} of {cases} cuts violated the oracle (torn, or acknowledged \
         commit lost)",
        torn.len()
    );
    Ok(())
}

#[test]
fn tmemory_two_granule_commit_is_atomic_under_every_cut_without_restart() -> Result<()> {
    enumerate_cuts(false)
}

#[test]
fn tmemory_two_granule_commit_is_atomic_under_every_cut_after_restart() -> Result<()> {
    enumerate_cuts(true)
}

/// A crash after the commit point but before any post-commit work must keep
/// the commit. Under Redo the home still holds the old bytes, so recovery must
/// replay the after-image; under Undo (and Zero) the home is already written.
#[test]
fn tmemory_commit_survives_crash_right_after_commit_point() -> Result<()> {
    const CRASH_AFTER: &str = "WASMTIME_TX_CRASH_AFTER_COMMIT_LP";
    let directory = tempfile::tempdir()?;
    let output = run_child(directory.path(), "commit", 1, None)?;
    ensure!(output.status.success(), "commit child failed");
    let output = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            CHILD_TEST,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DIRECTORY, directory.path())
        .env(MODE, "crash-after-commit-point")
        .env(COMMITS, "1")
        .env_remove(CRASH)
        .env(CRASH_AFTER, "1")
        .output()?;
    ensure!(
        output.status.code() == Some(CRASH_EXIT),
        "crash child did not stop after the commit point: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let home = home_value(directory.path())?;
    if crate::runtime::transaction::TransactionLoggingScheme::compiled().homes_after_commit()
    {
        ensure!(
            home == COMMITTED,
            "redo wrote the home before the commit point"
        );
    } else if !matches!(
        crate::TransactionBuildComponents::compiled().visibility,
        crate::TransactionVisibilityMode::Mvcc
    ) {
        ensure!(
            home == ABANDONED,
            "undo did not write the home before the commit point"
        );
    }
    let (mut store, instance) = open(directory.path(), false)?;
    let value = read(&mut store, &instance)?;
    ensure!(
        value == ABANDONED,
        "a transaction whose commit point was durable was lost: read {value:#x}"
    );
    Ok(())
}

/// A committed transaction's log block is retired when the next one in the
/// same store commits (every logging scheme). Cut every event of such a commit,
/// including the retirement itself: the oracle is unchanged.
#[test]
fn tmemory_commit_is_atomic_under_every_cut_while_retiring_logs() -> Result<()> {
    use crate::runtime::vm::block_region::persistence_sim::Failure;
    let new = (0x2222_2222, 0x2323_2323);
    let old = (0x1111_1111, 0x1212_1212);
    let (events, _, value, (before, after)) = cuts::run_with(false, true, cuts::Target::Log, None)?;
    ensure!(value == new, "uncut commit lost: {value:x?}");
    ensure!(
        after <= before,
        "the cut commit did not retire its predecessor's log ({before} -> {after} blocks)"
    );
    let mut violations = Vec::new();
    for event in 1..=events {
        for failure in [Failure::Before, Failure::After] {
            let (_, acknowledged, value, _) =
                cuts::run_with(false, true, cuts::Target::Log, Some((event, failure)))
                    .with_context(|| format!("log cut {event}/{events} {failure:?}"))?;
            let allowed = if acknowledged {
                value == new
            } else {
                value == old || value == new
            };
            if !allowed {
                violations.push(format!(
                    "{event}/{events} {failure:?} acknowledged={acknowledged} -> {value:x?}"
                ));
            }
        }
    }
    eprintln!(
        "retiring-log-cuts: {} cuts, live log blocks {before} -> {after}, {} violations",
        events * 2,
        violations.len()
    );
    ensure!(violations.is_empty(), "violations: {violations:?}");
    Ok(())
}

/// Every cut of a linear-memory commit on a held image stream, in two
/// shapes. `ending`: the warm and the first commit hold their images in the
/// stream and the cut commit ends it (its block has no room), retiring every
/// image chunk of the stream. Otherwise every stream ends at its first commit
/// (the design before held streams): the cut commit retires its
/// predecessor's log block.
fn enumerate_held_stream_cuts(ending: bool) -> Result<()> {
    use crate::runtime::vm::block_region::persistence_sim::Failure;
    let new = (0x2222_2222, 0x2323_2323);
    let old = (0x1111_1111, 0x1212_1212);
    let capacity = if ending {
        let (_, _, _, _, entry) = cuts::run_with_capacity(false, true, cuts::Target::Log, None, None)?;
        let entry = entry.context("the commit published no commit point")? as usize;
        2 * (entry + 1) - 1
    } else {
        1
    };
    let mut violations = Vec::new();
    let mut cases = 0;
    for target in [cuts::Target::Log, cuts::Target::Memory] {
        let (events, _, value, (before, after), _) =
            cuts::run_with_capacity(false, true, target, None, Some(capacity))?;
        ensure!(value == new, "uncut commit lost: {value:x?}");
        if !ending {
            ensure!(
                after <= before,
                "the cut commit did not retire its predecessor's log ({before} -> {after} blocks)"
            );
        }
        for event in 1..=events {
            for failure in [Failure::Before, Failure::After] {
                let (_, acknowledged, value, _, _) =
                    cuts::run_with_capacity(false, true, target, Some((event, failure)), Some(capacity))
                        .with_context(|| format!("{target:?} cut {event}/{events} {failure:?}"))?;
                cases += 1;
                let allowed = if acknowledged {
                    value == new
                } else {
                    value == old || value == new
                };
                if !allowed {
                    violations.push(format!(
                        "{target:?} {event}/{events} {failure:?} acknowledged={acknowledged} -> {value:x?}"
                    ));
                }
            }
        }
    }
    eprintln!(
        "held-stream-cuts ending={ending} capacity={capacity}: {cases} cuts, {} violations",
        violations.len()
    );
    ensure!(violations.is_empty(), "violations: {violations:?}");
    Ok(())
}

#[test]
fn tmemory_commit_is_atomic_under_every_cut_while_ending_a_held_stream() -> Result<()> {
    enumerate_held_stream_cuts(true)
}

#[test]
fn tmemory_commit_is_atomic_under_every_cut_with_one_commit_per_stream() -> Result<()> {
    enumerate_held_stream_cuts(false)
}
