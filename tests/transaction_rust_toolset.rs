#![cfg(all(feature = "transaction", unix))]

use std::path::{Path, PathBuf};
use std::process::Command;

use wasmtime::_internal::transaction_persistence::{
    adopt_shared_runtime_for_test, create_file_backed_storage_for_test,
    create_shared_file_backed_runtime_for_test, open_file_backed_storage_for_test,
    recover_file_backed_tmemory_for_test,
};
use wasmtime::anyhow::{Context, Result, bail, ensure};
use wasmtime::{
    Config, Engine, Func, Instance, Module, Store, TransactionBuildComponents,
    TransactionConcurrencyPolicy,
};

fn rust_target_available() -> bool {
    Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .is_some_and(|stdout| stdout.lines().any(|line| line == "wasm32-unknown-unknown"))
}

fn build_guest(manifest: &str, output: &Path) -> Result<()> {
    build_guest_profile(manifest, output, false)
}

/// Builds an optimized guest, as applications and benchmarks run them.
fn build_release_guest(manifest: &str, output: &Path) -> Result<()> {
    build_guest_profile(manifest, output, true)
}

fn build_guest_profile(manifest: &str, output: &Path, release: bool) -> Result<()> {
    build_guest_with_env(manifest, output, release, &[])
}

fn build_guest_with_env(
    manifest: &str,
    output: &Path,
    release: bool,
    env: &[(&str, &str)],
) -> Result<()> {
    if !rust_target_available() {
        bail!("wasm32-unknown-unknown target is not installed");
    }

    let mut command = Command::new(env!("CARGO"));
    command
        .args([
            "run",
            "-p",
            "wasmtime-transaction-tools",
            "--bin",
            "twasm-rust",
            "--",
            "build",
            "--manifest-path",
            manifest,
            "--output",
        ])
        .arg(output);
    if release {
        command.arg("--release");
    }
    command.envs(env.iter().copied());
    let status = command.status().context("failed to run twasm-rust build")?;

    if !status.success() {
        bail!("twasm-rust build failed with {status}");
    }

    Ok(())
}

fn guest_config() -> Config {
    let mut config = Config::new();
    config
        .wasm_bulk_memory(true)
        .wasm_gc(true)
        .wasm_reference_types(true)
        .wasm_function_references(true)
        .wasm_tail_call(true);
    config
}

fn instantiate(
    path: &Path,
    tmemory_path: &Path,
    tx_log_path: &Path,
    create: bool,
) -> Result<(Store<()>, Instance)> {
    let engine = Engine::new(&guest_config())?;
    let module = Module::from_file(&engine, path)?;
    let mut store = Store::new(&engine, ());

    if create {
        create_file_backed_storage_for_test(
            &mut store,
            tmemory_path.to_path_buf(),
            tx_log_path.to_path_buf(),
            64,
        )?;
    } else {
        open_file_backed_storage_for_test(
            &mut store,
            tmemory_path.to_path_buf(),
            tx_log_path.to_path_buf(),
        )?;
    }

    let instance = Instance::new(&mut store, &module, &[])?;
    Ok((store, instance))
}

fn get_func(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<Func> {
    instance
        .get_func(&mut *store, name)
        .with_context(|| format!("missing export {name}"))
}

fn file_backed_tmemory_pages(path: &Path) -> Result<u64> {
    const FILE_BACKED_TMEMORY_PAGE_BYTES: u64 = 512 * 1024;
    let len = std::fs::metadata(path)
        .with_context(|| format!("failed to stat {}", path.display()))?
        .len();
    ensure!(
        len % FILE_BACKED_TMEMORY_PAGE_BYTES == 0,
        "file-backed tmemory length {len} is not page aligned"
    );
    Ok(len / FILE_BACKED_TMEMORY_PAGE_BYTES)
}

#[test]
fn rust_bank_guest_survives_file_backed_recovery() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let wasm_path: PathBuf = temp.path().join("bank.twasm.wasm");
    let tmemory_path = temp.path().join("bank.tmemory");
    let tx_log_path = temp.path().join("bank.txlog");

    build_guest("examples/transaction-rust/bank/Cargo.toml", &wasm_path)?;

    {
        let (mut store, instance) = instantiate(&wasm_path, &tmemory_path, &tx_log_path, true)?;
        get_func(&mut store, &instance, "init_bank")?
            .typed::<(i64, i64), ()>(&store)?
            .call(&mut store, (100, 50))?;
        get_func(&mut store, &instance, "transfer")?
            .typed::<(u32, u32, i64), ()>(&store)?
            .call(&mut store, (0, 1, 7))?;
    }

    let tmemory_pages = file_backed_tmemory_pages(&tmemory_path)?;
    recover_file_backed_tmemory_for_test(
        &tx_log_path,
        &tmemory_path,
        tmemory_pages,
        Some(tmemory_pages),
    )?;

    {
        let (mut store, instance) = instantiate(&wasm_path, &tmemory_path, &tx_log_path, false)?;
        let balance = get_func(&mut store, &instance, "balance")?.typed::<u32, i64>(&store)?;
        assert_eq!(balance.call(&mut store, 0)?, 93);
        assert_eq!(balance.call(&mut store, 1)?, 57);
    }

    Ok(())
}

#[test]
fn rust_pressure_guest_survives_file_backed_recovery() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let wasm_path: PathBuf = temp.path().join("pressure.twasm.wasm");
    let tmemory_path = temp.path().join("pressure.tmemory");
    let tx_log_path = temp.path().join("pressure.txlog");

    build_guest("examples/transaction-rust/pressure/Cargo.toml", &wasm_path)?;

    {
        let (mut store, instance) = instantiate(&wasm_path, &tmemory_path, &tx_log_path, true)?;
        let pressure_round =
            get_func(&mut store, &instance, "pressure_round")?.typed::<(u32, u32), i64>(&store)?;
        assert_eq!(pressure_round.call(&mut store, (4, 3))?, 26);
    }

    let tmemory_pages = file_backed_tmemory_pages(&tmemory_path)?;
    recover_file_backed_tmemory_for_test(
        &tx_log_path,
        &tmemory_path,
        tmemory_pages,
        Some(tmemory_pages),
    )?;

    {
        let (mut store, instance) = instantiate(&wasm_path, &tmemory_path, &tx_log_path, false)?;
        let pressure_round =
            get_func(&mut store, &instance, "pressure_round")?.typed::<(u32, u32), i64>(&store)?;
        assert_eq!(pressure_round.call(&mut store, (0, 3))?, 20);
        assert_eq!(pressure_round.call(&mut store, (4, 3))?, 64);
    }

    Ok(())
}

#[test]
fn rust_heap_guest_survives_file_backed_recovery() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let wasm_path: PathBuf = temp.path().join("heap.twasm.wasm");
    let tmemory_path = temp.path().join("heap.tmemory");
    let tx_log_path = temp.path().join("heap.txlog");

    build_guest("examples/transaction-rust/heap/Cargo.toml", &wasm_path)?;

    {
        let (mut store, instance) = instantiate(&wasm_path, &tmemory_path, &tx_log_path, true)?;
        get_func(&mut store, &instance, "init_profile")?
            .typed::<(), ()>(&store)?
            .call(&mut store, ())?;
        let name_len = get_func(&mut store, &instance, "name_len")?.typed::<(), u32>(&store)?;
        let score_len = get_func(&mut store, &instance, "score_len")?.typed::<(), u32>(&store)?;
        let bonus = get_func(&mut store, &instance, "bonus")?.typed::<(), i64>(&store)?;
        let set_bonus = get_func(&mut store, &instance, "set_bonus")?.typed::<i64, ()>(&store)?;
        assert_eq!(name_len.call(&mut store, ())?, 10);
        assert_eq!(score_len.call(&mut store, ())?, 2);
        assert_eq!(bonus.call(&mut store, ())?, 7);

        get_func(&mut store, &instance, "append_profile")?
            .typed::<i64, ()>(&store)?
            .call(&mut store, 30)?;
        set_bonus.call(&mut store, 99)?;

        let score = get_func(&mut store, &instance, "score")?.typed::<u32, i64>(&store)?;
        assert_eq!(name_len.call(&mut store, ())?, 13);
        assert_eq!(score_len.call(&mut store, ())?, 3);
        assert_eq!(score.call(&mut store, 2)?, 30);
        assert_eq!(bonus.call(&mut store, ())?, 99);
    }

    let tmemory_pages = file_backed_tmemory_pages(&tmemory_path)?;
    recover_file_backed_tmemory_for_test(
        &tx_log_path,
        &tmemory_path,
        tmemory_pages,
        Some(tmemory_pages),
    )?;

    {
        let (mut store, instance) = instantiate(&wasm_path, &tmemory_path, &tx_log_path, false)?;
        let name_len = get_func(&mut store, &instance, "name_len")?.typed::<(), u32>(&store)?;
        let name_byte = get_func(&mut store, &instance, "name_byte")?.typed::<u32, u32>(&store)?;
        let score_len = get_func(&mut store, &instance, "score_len")?.typed::<(), u32>(&store)?;
        let score = get_func(&mut store, &instance, "score")?.typed::<u32, i64>(&store)?;
        let bonus = get_func(&mut store, &instance, "bonus")?.typed::<(), i64>(&store)?;

        let len = name_len.call(&mut store, ())?;
        let mut name = Vec::new();
        for index in 0..len {
            name.push(u8::try_from(name_byte.call(&mut store, index)?).unwrap());
        }

        assert_eq!(name, b"alice-init-tx");
        assert_eq!(score_len.call(&mut store, ())?, 3);
        assert_eq!(score.call(&mut store, 0)?, 10);
        assert_eq!(score.call(&mut store, 1)?, 20);
        assert_eq!(score.call(&mut store, 2)?, 30);
        assert_eq!(bonus.call(&mut store, ())?, 99);
    }

    Ok(())
}

/// Requires `result` to be an uncaught transaction failure with `code`.
fn expect_abort<R>(result: wasmtime::Result<R>, code: u32) -> Result<()> {
    match result {
        Ok(_) => bail!("expected a transaction abort with code {code}"),
        Err(error) => {
            let text = format!("{error:#}");
            ensure!(
                text.contains(&format!("uncaught transaction failure with code {code}")),
                "expected abort code {code}, got: {text}"
            );
            Ok(())
        }
    }
}

fn recover_accounts(tmemory_path: &Path, tx_log_path: &Path) -> Result<()> {
    let tmemory_pages = file_backed_tmemory_pages(tmemory_path)?;
    recover_file_backed_tmemory_for_test(
        tx_log_path,
        tmemory_path,
        tmemory_pages,
        Some(tmemory_pages),
    )?;
    Ok(())
}

#[test]
fn rust_accounts_guest_aborts_roll_back_and_recover() -> Result<()> {
    const INSUFFICIENT_FUNDS: u32 = 1;
    const NO_SUCH_ACCOUNT: u32 = 2;
    const REQUESTED: u32 = 3;

    let temp = tempfile::tempdir()?;
    let wasm_path: PathBuf = temp.path().join("accounts.twasm.wasm");
    let tmemory_path = temp.path().join("accounts.tmemory");
    let tx_log_path = temp.path().join("accounts.txlog");

    build_release_guest("examples/transaction-rust/accounts/Cargo.toml", &wasm_path)?;

    for phase in 0..3 {
        let (mut store, instance) =
            instantiate(&wasm_path, &tmemory_path, &tx_log_path, phase == 0)?;
        let open = get_func(&mut store, &instance, "open_account")?.typed::<i64, u32>(&store)?;
        let open_then_abort =
            get_func(&mut store, &instance, "open_account_then_abort")?.typed::<i64, ()>(&store)?;
        let count = get_func(&mut store, &instance, "count")?.typed::<(), u32>(&store)?;
        let balance = get_func(&mut store, &instance, "balance")?.typed::<u32, i64>(&store)?;
        let total = get_func(&mut store, &instance, "total")?.typed::<(), i64>(&store)?;
        let deposit =
            get_func(&mut store, &instance, "deposit")?.typed::<(u32, i64), i64>(&store)?;
        let withdraw =
            get_func(&mut store, &instance, "withdraw")?.typed::<(u32, i64), i64>(&store)?;
        let transfer =
            get_func(&mut store, &instance, "transfer")?.typed::<(u32, u32, i64), ()>(&store)?;
        let balances = |store: &mut Store<()>| -> wasmtime::Result<Vec<i64>> {
            (0..count.call(&mut *store, ())?)
                .map(|id| balance.call(&mut *store, id))
                .collect()
        };

        match phase {
            0 => {
                get_func(&mut store, &instance, "init")?
                    .typed::<(), ()>(&store)?
                    .call(&mut store, ())?;
                ensure!(open.call(&mut store, 100)? == 0);
                ensure!(open.call(&mut store, 50)? == 1);
                ensure!(open.call(&mut store, 0)? == 2);
                ensure!(deposit.call(&mut store, (2, 5))? == 5);

                expect_abort(withdraw.call(&mut store, (1, 51)), INSUFFICIENT_FUNDS)?;
                expect_abort(balance.call(&mut store, 9), NO_SUCH_ACCOUNT)?;
                transfer.call(&mut store, (0, 2, 70))?;
                // Credits account 2 before failing the debit of account 1.
                expect_abort(transfer.call(&mut store, (1, 2, 80)), INSUFFICIENT_FUNDS)?;
                // Allocates (the Vec grows) before aborting.
                expect_abort(open_then_abort.call(&mut store, 999), REQUESTED)?;

                ensure!(balances(&mut store)? == [30, 50, 75]);
                ensure!(total.call(&mut store, ())? == 155);
            }
            1 => {
                ensure!(balances(&mut store)? == [30, 50, 75]);
                // Grow the Vec well past its pre-crash capacity.
                for initial in 0..20 {
                    ensure!(open.call(&mut store, initial)? == 3 + initial as u32);
                }
                expect_abort(withdraw.call(&mut store, (0, 31)), INSUFFICIENT_FUNDS)?;
                ensure!(count.call(&mut store, ())? == 23);
                ensure!(total.call(&mut store, ())? == 155 + 190);
            }
            _ => {
                let all = balances(&mut store)?;
                ensure!(all.len() == 23);
                ensure!(all[..3] == [30, 50, 75]);
                ensure!(all[3..].iter().copied().eq(0..20));
                ensure!(total.call(&mut store, ())? == 155 + 190);
            }
        }
        drop(store);
        recover_accounts(&tmemory_path, &tx_log_path)?;
    }

    Ok(())
}

/// `BTreeMap` passes node handles by reference through the shadow stack, so
/// persistent node pointers are reloaded untracked. Its functions run as
/// tfunc clones that dispatch on the pointer tag.
#[test]
fn rust_btreemap_guest_splits_merges_aborts_and_recovers() -> Result<()> {
    const NOT_FOUND: u32 = 2;
    const REQUESTED: u32 = 3;

    let temp = tempfile::tempdir()?;
    let wasm_path: PathBuf = temp.path().join("kv.twasm.wasm");
    let tmemory_path = temp.path().join("kv.tmemory");
    let tx_log_path = temp.path().join("kv.txlog");

    build_release_guest("examples/transaction-rust/kv/Cargo.toml", &wasm_path)?;

    let mut model = std::collections::BTreeMap::<u64, i64>::new();
    for phase in 0..3u64 {
        let (mut store, instance) =
            instantiate(&wasm_path, &tmemory_path, &tx_log_path, phase == 0)?;
        let put = get_func(&mut store, &instance, "put")?.typed::<(u64, i64), i64>(&store)?;
        let put_then_abort =
            get_func(&mut store, &instance, "put_then_abort")?.typed::<(u64, i64), ()>(&store)?;
        let get = get_func(&mut store, &instance, "get")?.typed::<u64, i64>(&store)?;
        let remove = get_func(&mut store, &instance, "remove")?.typed::<u64, i64>(&store)?;
        let len = get_func(&mut store, &instance, "len")?.typed::<(), u32>(&store)?;
        let range_sum =
            get_func(&mut store, &instance, "range_sum")?.typed::<(u64, u64), i64>(&store)?;

        if phase == 0 {
            get_func(&mut store, &instance, "init")?
                .typed::<(), ()>(&store)?
                .call(&mut store, ())?;
        }
        // Everything committed before the last recovery is still there.
        ensure!(len.call(&mut store, ())? as usize == model.len());
        for (key, value) in &model {
            ensure!(
                get.call(&mut store, *key)? == *value,
                "key {key} after recovery"
            );
        }

        if phase < 2 {
            // Scrambled inserts split nodes; removals merge them.
            let base = phase * 300;
            for i in 0..300 {
                let key = base + (i * 37) % 300;
                let value = (key * 10) as i64;
                let previous = put.call(&mut store, (key, value))?;
                ensure!(previous == model.insert(key, value).unwrap_or(i64::MIN));
            }
            for key in (base..base + 300).step_by(2 + phase as usize) {
                ensure!(remove.call(&mut store, key)? == model.remove(&key).unwrap());
            }
            expect_abort(remove.call(&mut store, base), NOT_FOUND)?;
            expect_abort(put_then_abort.call(&mut store, (base + 1, -1)), REQUESTED)?;
            expect_abort(put_then_abort.call(&mut store, (10_000, -1)), REQUESTED)?;
            expect_abort(get.call(&mut store, 10_000), NOT_FOUND)?;
        }

        ensure!(len.call(&mut store, ())? as usize == model.len());
        let expected: i64 = model.range(50..450).map(|(_, value)| value).sum();
        ensure!(range_sum.call(&mut store, (50, 450))? == expected);
        drop(store);
        recover_accounts(&tmemory_path, &tx_log_path)?;
    }

    Ok(())
}

/// The bug behind the `BTreeMap` gap, in miniature: a persistent pointer
/// saved to ordinary memory and reloaded is no longer tracked. Ordinary
/// memory holds a sentinel 7 at the same offset. Inside a transaction the
/// pointer tag picks transactional memory at run time, so the reload reads
/// the persistent 42. Ordinary code reaching the same pointer must trap, not
/// return 7.
#[test]
fn rust_untracked_persistent_pointer_dispatches_or_traps() -> Result<()> {
    let wat = r#"(module
      (import "twasm_intrinsics" "__twasm_mark_transaction_func" (func $mark))
      (import "twasm_intrinsics" "__twasm_persistent_addr_mut"
        (func $addr (param i64) (result i32)))
      (memory 1)
      (data (i32.const 1024) "\07\00\00\00")
      (func (export "write") (param i32)
        call $mark
        (i32.store (call $addr (i64.const 1024)) (local.get 0)))
      (func (export "read") (result i32)
        call $mark
        (i32.load (call $addr (i64.const 1024))))
      (func (export "read_spilled") (result i32)
        (local $base i32)
        call $mark
        (i32.store (i32.const 16) (call $addr (i64.const 1024)))
        (i32.load (i32.load offset=16 (local.get $base))))
      (func (export "read_spilled_outside_transaction") (result i32)
        (i32.load (i32.load (i32.const 16)))))"#;
    let (rewritten, report) = wasmtime_transaction_tools::rewrite_module(&wat::parse_str(wat)?)?;
    ensure!(
        report.dispatched_loads > 0,
        "nothing dispatched: {report:?}"
    );
    let temp = tempfile::tempdir()?;
    let wasm_path = temp.path().join("spill.twasm.wasm");
    std::fs::write(&wasm_path, rewritten)?;
    let (mut store, instance) = instantiate(
        &wasm_path,
        &temp.path().join("spill.tmemory"),
        &temp.path().join("spill.txlog"),
        true,
    )?;
    get_func(&mut store, &instance, "write")?
        .typed::<i32, ()>(&store)?
        .call(&mut store, 42)?;
    let read = get_func(&mut store, &instance, "read")?.typed::<(), i32>(&store)?;
    ensure!(read.call(&mut store, ())? == 42);
    let spilled = get_func(&mut store, &instance, "read_spilled")?
        .typed::<(), i32>(&store)?
        .call(&mut store, ())?;
    ensure!(spilled == 42, "reloaded persistent pointer read {spilled}");
    let outside = get_func(&mut store, &instance, "read_spilled_outside_transaction")?
        .typed::<(), i32>(&store)?
        .call(&mut store, ());
    match outside {
        Ok(value) => {
            bail!("ordinary code read ordinary memory through a persistent pointer: {value}")
        }
        Err(error) => {
            let text = format!("{error:#}");
            ensure!(text.contains("out of bounds"), "unexpected failure: {text}");
        }
    }
    Ok(())
}

const CONFLICT_MARKERS: &[&str] = &[
    "transaction read conflict",
    "transaction write conflict",
    "transaction conflict would wait",
    "transaction was conflict-aborted",
    "transaction MVCC certification conflict",
];

/// An aborted transaction skips the SDK's depth guard destructor. The depth
/// must still not leak out of the transaction: an allocation outside any
/// transaction afterwards is volatile (no persistent-pointer tag).
#[test]
fn rust_allocation_after_an_abort_stays_volatile() -> Result<()> {
    const TAG: u32 = 1 << 31;
    let temp = tempfile::tempdir()?;
    let wasm_path: PathBuf = temp.path().join("lanes.twasm.wasm");
    let tmemory_path = temp.path().join("lanes.tmemory");
    let tx_log_path = temp.path().join("lanes.txlog");
    build_guest("examples/transaction-rust/lanes/Cargo.toml", &wasm_path)?;
    let (mut store, instance) = instantiate(&wasm_path, &tmemory_path, &tx_log_path, true)?;
    get_func(&mut store, &instance, "init")?
        .typed::<(), ()>(&store)?
        .call(&mut store, ())?;
    let probe = get_func(&mut store, &instance, "volatile_probe")?.typed::<(), u32>(&store)?;
    let abort_inside =
        get_func(&mut store, &instance, "abort_inside")?.typed::<(), u32>(&store)?;
    let before = probe.call(&mut store, ())?;
    ensure!(before & TAG == 0, "volatile allocation is tagged: {before:#x}");
    for round in 0..3 {
        expect_abort(abort_inside.call(&mut store, ()), 7)?;
        let after = probe.call(&mut store, ())?;
        ensure!(
            after & TAG == 0,
            "round {round}: allocation after an aborted transaction is persistent: {after:#x}"
        );
    }
    // Committed transactions still allocate persistently.
    let push = get_func(&mut store, &instance, "push")?.typed::<(u32, i64), u32>(&store)?;
    ensure!(push.call(&mut store, (0, 1))? == 1, "push after aborts");
    Ok(())
}

fn is_conflict(error: &wasmtime::Error) -> bool {
    let text = format!("{error:#}");
    CONFLICT_MARKERS.iter().any(|marker| text.contains(marker))
}

/// The compiled concurrency control's reads exclude a committer's write
/// ownership (the lock-based policies). Optimistic validation and timestamp
/// ordering read without excluding it and validate read versions at commit,
/// so in a shared runtime every granule's version, a tmemory granule's
/// included, comes from the shared counter (`READS_EXCLUDE_COMMITTER`,
/// `VALIDATES_READ_VERSIONS`; M01 1.4).
fn compiled_cc_reads_exclude_committer() -> bool {
    !matches!(
        TransactionBuildComponents::compiled().concurrency_control,
        TransactionConcurrencyPolicy::OptimisticValidation
            | TransactionConcurrencyPolicy::TimestampOrdering
    )
}

/// Workers that share no application data should not conflict through the
/// allocator either: each one bumps its own chunk, and only a push that claims
/// a fresh chunk touches the shared cursor.
#[test]
fn rust_lane_workers_allocate_from_separate_chunks() -> Result<()> {
    use std::sync::{Arc, Barrier, Mutex};

    const WORKERS: u32 = 4;
    const PUSHES: u32 = 200;
    // Small chunks so every worker claims several times: each 16-byte node
    // takes one sixtieth of a chunk.
    const CHUNK_BYTES: &str = "1024";

    #[derive(Debug, Default)]
    struct Lane {
        claims: u32,
        claim_conflicts: u32,
        other_conflicts: u32,
        chunk: u32,
        /// The last conflict on a push that did not claim, if any.
        other_conflict: Option<String>,
        /// The last conflict on a push that claimed, if any.
        claim_conflict: Option<String>,
    }

    let temp = tempfile::tempdir()?;
    let wasm_path: PathBuf = temp.path().join("lanes.twasm.wasm");
    let tmemory_path = temp.path().join("lanes.tmemory");
    let tx_log_path = temp.path().join("lanes.txlog");
    build_guest_with_env(
        "examples/transaction-rust/lanes/Cargo.toml",
        &wasm_path,
        true,
        &[("TWASM_ALLOC_CHUNK_BYTES", CHUNK_BYTES)],
    )?;

    let engine = Engine::new(&guest_config())?;
    let module = Module::from_file(&engine, &wasm_path)?;
    let runtime =
        create_shared_file_backed_runtime_for_test(tmemory_path.clone(), tx_log_path.clone(), 512)?;
    let worker_instance = |engine: &Engine| -> Result<(Store<()>, Instance)> {
        let mut store = Store::new(engine, ());
        adopt_shared_runtime_for_test(&mut store, &runtime)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        Ok((store, instance))
    };
    {
        let (mut store, instance) = worker_instance(&engine)?;
        get_func(&mut store, &instance, "init")?
            .typed::<(), ()>(&store)?
            .call(&mut store, ())?;
    }

    let barrier = Arc::new(Barrier::new(WORKERS as usize));
    let setup = Arc::new(Mutex::new(()));
    let lanes = std::thread::scope(|scope| {
        let handles = (0..WORKERS)
            .map(|lane| {
                let barrier = barrier.clone();
                let setup = setup.clone();
                let engine = engine.clone();
                let worker_instance = &worker_instance;
                scope.spawn(move || -> Result<Lane> {
                    let (mut store, instance) = {
                        let _setup = setup.lock().unwrap();
                        worker_instance(&engine)?
                    };
                    let push = get_func(&mut store, &instance, "push")?
                        .typed::<(u32, i64), u32>(&store)?;
                    let current_chunk = get_func(&mut store, &instance, "current_chunk")?
                        .typed::<(), u32>(&store)?;
                    barrier.wait();
                    let mut stats = Lane::default();
                    // Randomized backoff: workers reach their claims at the
                    // same pace, and a fixed schedule retries them in lockstep
                    // on the cursor. (Before the chunk hint rolled back with
                    // its transaction, a claim's loser simply bumped the
                    // winner's chunk instead of claiming again.)
                    let mut jitter = 0x9e37_79b9_7f4a_7c15_u64 ^ u64::from(lane + 1);
                    for i in 0..PUSHES {
                        let value = i64::from(lane * 1_000_000 + i);
                        let mut conflicts = 0u32;
                        let mut last_conflict = None;
                        let started = std::time::Instant::now();
                        loop {
                            match push.call(&mut store, (lane, value)) {
                                Ok(len) => {
                                    ensure!(
                                        len == i + 1,
                                        "lane {lane}: length {len} after push {i}"
                                    );
                                    break;
                                }
                                Err(error) if is_conflict(&error) => {
                                    conflicts += 1;
                                    last_conflict = Some(format!("{error:#}"));
                                    // Bounded by time, not count: under lock-based
                                    // concurrency control a claim can lose the cursor
                                    // to the other workers' claims hundreds of times
                                    // (it did with the earlier hint as well).
                                    ensure!(
                                        started.elapsed() < std::time::Duration::from_secs(60),
                                        "lane {lane}: push {i} still conflicting after {conflicts} retries: {last_conflict:?}"
                                    );
                                    jitter ^= jitter << 13;
                                    jitter ^= jitter >> 7;
                                    jitter ^= jitter << 17;
                                    let window = 20u64 << conflicts.min(6);
                                    std::thread::sleep(std::time::Duration::from_micros(
                                        window / 2 + jitter % window,
                                    ));
                                }
                                Err(error) => return Err(error.into()),
                            }
                        }
                        let chunk = current_chunk.call(&mut store, ())?;
                        if chunk != stats.chunk {
                            stats.claims += 1;
                            stats.claim_conflicts += conflicts;
                            if conflicts > 0 {
                                stats.claim_conflict = last_conflict;
                            }
                            stats.chunk = chunk;
                        } else {
                            stats.other_conflicts += conflicts;
                            if conflicts > 0 {
                                stats.other_conflict = last_conflict;
                            }
                        }
                    }
                    Ok(stats)
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("worker thread panicked"))
            .collect::<Result<Vec<_>>>()
    })?;

    println!("lane workers: {WORKERS} x {PUSHES} pushes, {CHUNK_BYTES}-byte chunks: {lanes:x?}");
    for (lane, stats) in lanes.iter().enumerate() {
        ensure!(
            stats.claims >= 3,
            "lane {lane} claimed only {} chunks",
            stats.claims
        );
        // A push that doesn't claim writes only its own chunk header, node and
        // lane, and the chunk hint rolls back with an aborted claim, so no two
        // workers share a chunk (NoSharedChunk in RustAllocChunks.tla).
        // Lock-based concurrency control serializes claims on the cursor, so
        // such a push never conflicts. Under MVCC a claimer can read a stale
        // cursor from its snapshot and, before it fails certification, take
        // write ownership of the header of a chunk another worker has already
        // claimed. The owner's next push then sees that granule owned and
        // retries once. That is interference from a doomed claim, not sharing:
        // it is rare and never repeats on its own.
        //
        // Optimistic validation and timestamp ordering read the cursor without
        // excluding a committer, so a claimer can read it just before another
        // worker's claim commits and then write the header and first node of
        // the chunk that claim took. It fails validation on the cursor, and its
        // abort bumps the versions of every granule it wrote
        // (`TransactionState::abort`); the shared counter is the version of
        // those tmemory granules under these policies. The owner's next push,
        // which read its own header at the old version, then fails validation
        // once ("read version changed") and retries. The same doomed-claim
        // interference, seen as a version change instead of an owned granule.
        // When the owner's push is among the first in the chunk, its node
        // shares the first payload granule with the claimer's node, and the
        // owner writes that granule twice (`next`, then `value`). An abort
        // landing between the two refuses the second write, staged when the
        // next tmemory access flushes it, as "write version changed"; that
        // retries once too.
        if cfg!(feature = "transaction-mvcc") {
            if let Some(conflict) = &stats.other_conflict {
                ensure!(
                    conflict.contains("granule is owned by another transaction"),
                    "lane {lane}: unexpected conflict while bumping its own chunk: {conflict}"
                );
            }
        } else if !compiled_cc_reads_exclude_committer() {
            if let Some(conflict) = &stats.other_conflict {
                ensure!(
                    conflict.contains("read version changed")
                        || conflict.contains("write version changed"),
                    "lane {lane}: unexpected conflict while bumping its own chunk: {conflict}"
                );
            }
        } else {
            ensure!(
                stats.other_conflicts == 0,
                "lane {lane} conflicted {} times while bumping its own chunk",
                stats.other_conflicts
            );
        }
    }
    let other: u32 = lanes.iter().map(|stats| stats.other_conflicts).sum();
    ensure!(
        other * 20 < WORKERS * PUSHES,
        "{other} conflicts on {} pushes into a worker's own chunk: {lanes:x?}",
        WORKERS * PUSHES
    );
    let mut chunks: Vec<u32> = lanes.iter().map(|stats| stats.chunk).collect();
    chunks.sort_unstable();
    chunks.dedup();
    ensure!(
        chunks.len() == WORKERS as usize,
        "workers ended on shared chunks: {lanes:x?}"
    );

    let expected_sum =
        |lane: u32| -> i64 { (0..PUSHES).map(|i| i64::from(lane * 1_000_000 + i)).sum() };
    let check = |store: &mut Store<()>, instance: &Instance| -> Result<()> {
        let len = get_func(store, instance, "len")?.typed::<u32, u32>(&*store)?;
        let walk = get_func(store, instance, "walk")?.typed::<u32, i64>(&*store)?;
        for lane in 0..WORKERS {
            ensure!(len.call(&mut *store, lane)? == PUSHES, "lane {lane} length");
            ensure!(
                walk.call(&mut *store, lane)? == expected_sum(lane),
                "lane {lane} sum"
            );
        }
        ensure!(
            len.call(&mut *store, WORKERS)? == 0,
            "untouched lane is not empty"
        );
        Ok(())
    };
    {
        let (mut store, instance) = worker_instance(&engine)?;
        check(&mut store, &instance)?;
    }
    drop(worker_instance);
    drop(runtime);

    recover_accounts(&tmemory_path, &tx_log_path)?;
    let (mut store, instance) = instantiate(&wasm_path, &tmemory_path, &tx_log_path, false)?;
    check(&mut store, &instance)?;
    // After a restart the hint is gone: the next push claims a fresh chunk.
    let push = get_func(&mut store, &instance, "push")?.typed::<(u32, i64), u32>(&store)?;
    ensure!(
        push.call(&mut store, (WORKERS, 7))? == 1,
        "push after recovery"
    );
    let current_chunk =
        get_func(&mut store, &instance, "current_chunk")?.typed::<(), u32>(&store)?;
    let fresh = current_chunk.call(&mut store, ())?;
    ensure!(
        fresh > *chunks.last().unwrap(),
        "post-restart chunk {fresh:x} is not past the pre-restart chunks {chunks:x?}"
    );
    Ok(())
}
