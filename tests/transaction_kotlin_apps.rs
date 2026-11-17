//! Kotlin applications, each the counterpart of a Rust guest under
//! `examples/transaction-rust`, run through the same scenarios.
//!
//! The Kotlin guests are built with Gradle. When Gradle is missing, as on the
//! benchmark host, the tests use artifacts already built under the example's
//! `build` directory, and skip when there are none.
#![cfg(all(feature = "transaction", unix))]

use std::path::{Path, PathBuf};
use std::process::Command;

use wasmtime::_internal::transaction_persistence::reopen_and_recover_file_backed_region;
use wasmtime::anyhow::{Context, Result, bail, ensure};
use wasmtime::{Config, Engine, Instance, Linker, Module, Store, TypedFunc};
use wasmtime_transaction_tools::kotlin_metadata::parse_kotlin_sidecar;
use wasmtime_transaction_tools::kotlin_rewrite::rewrite_kotlin_module;
use wasmtime_wasi::p1::WasiP1Ctx;

const EXAMPLES: &str = "examples/transaction-kotlin";
/// Returned by a Kotlin export whose transaction aborted; `lastAbortCode`
/// reports why.
const ABORTED: i64 = i64::MIN;

fn gradle_available() -> bool {
    Command::new("gradle")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// The production or development build of an example, rewritten for
/// transactions. Production is the Kotlin compiler's optimized output before
/// Binaryen: Binaryen strips the GC type names the rewriter maps by.
fn rewritten_example(project: &str, production: bool) -> Result<Option<Vec<u8>>> {
    let dir = Path::new(EXAMPLES).join(project);
    let wasm = dir.join(if production {
        format!("build/compileSync/wasmWasi/main/productionExecutable/kotlin/transaction-kotlin-{project}.wasm")
    } else {
        format!("build/compileSync/wasmWasi/main/developmentExecutable/kotlin/transaction-kotlin-{project}.wasm")
    });
    if gradle_available() {
        let task = if production {
            format!(":{project}:compileProductionExecutableKotlinWasmWasi")
        } else {
            format!(":{project}:compileDevelopmentExecutableKotlinWasmWasi")
        };
        let status = Command::new("gradle")
            .arg(&task)
            .current_dir(EXAMPLES)
            .status()
            .context("failed to run gradle")?;
        ensure!(status.success(), "gradle {task} failed with {status}");
    } else if !wasm.is_file() {
        println!(
            "skipping: gradle is unavailable and {} is not built",
            wasm.display()
        );
        return Ok(None);
    }
    let sidecar = parse_kotlin_sidecar(
        std::fs::read(dir.join("build/txnGlobals/twasm.kotlin.json"))?.as_slice(),
    )?;
    let input =
        std::fs::read(&wasm).with_context(|| format!("failed to read {}", wasm.display()))?;
    let (rewritten, _) = rewrite_kotlin_module(&input, &sidecar)?;
    Ok(Some(rewritten))
}

fn engine() -> Result<Engine> {
    let mut config = Config::new();
    config
        .wasm_bulk_memory(true)
        .wasm_gc(true)
        .wasm_reference_types(true)
        .wasm_function_references(true)
        .wasm_tail_call(true)
        .wasm_exceptions(true)
        .retain_wasm_bytecode(true);
    Ok(Engine::new(&config)?)
}

/// Instantiates a rewritten Kotlin guest on file-backed storage, creating the
/// storage or reopening what an earlier phase left.
fn instantiate(
    engine: &Engine,
    module: &Module,
    memory: &Path,
    log: &Path,
    create: bool,
) -> Result<(Store<WasiP1Ctx>, Instance)> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |ctx| ctx)?;
    let mut store = Store::new(engine, wasmtime_wasi::WasiCtxBuilder::new().build_p1());
    if create {
        store.create_transaction_storage(module, memory, log, 64)?;
    } else {
        store.open_transaction_storage(module, memory, log)?;
    }
    let instance = linker.instantiate(&mut store, module)?;
    instance
        .get_typed_func::<(), ()>(&mut store, "_start")?
        .call(&mut store, ())?;
    instance
        .get_typed_func::<(), ()>(&mut store, "__txn_global_initialize_0")?
        .call(&mut store, ())?;
    Ok((store, instance))
}

struct Accounts {
    open: TypedFunc<i64, i64>,
    open_then_abort: TypedFunc<i64, i64>,
    count: TypedFunc<(), i64>,
    balance: TypedFunc<i32, i64>,
    total: TypedFunc<(), i64>,
    deposit: TypedFunc<(i32, i64), i64>,
    withdraw: TypedFunc<(i32, i64), i64>,
    transfer: TypedFunc<(i32, i32, i64), i64>,
    last_abort_code: TypedFunc<(), i32>,
}

impl Accounts {
    fn new(store: &mut Store<WasiP1Ctx>, instance: &Instance) -> Result<Self> {
        Ok(Self {
            open: instance.get_typed_func(&mut *store, "openAccount")?,
            open_then_abort: instance.get_typed_func(&mut *store, "openAccountThenAbort")?,
            count: instance.get_typed_func(&mut *store, "count")?,
            balance: instance.get_typed_func(&mut *store, "balance")?,
            total: instance.get_typed_func(&mut *store, "total")?,
            deposit: instance.get_typed_func(&mut *store, "deposit")?,
            withdraw: instance.get_typed_func(&mut *store, "withdraw")?,
            transfer: instance.get_typed_func(&mut *store, "transfer")?,
            last_abort_code: instance.get_typed_func(&mut *store, "lastAbortCode")?,
        })
    }

    /// The export's value, or an error carrying the abort code.
    fn committed(&self, store: &mut Store<WasiP1Ctx>, value: i64) -> Result<i64> {
        if value == ABORTED {
            bail!(
                "transaction aborted with code {}",
                self.last_abort_code.call(store, ())?
            );
        }
        ensure!(
            self.last_abort_code.call(store, ())? == 0,
            "a committed export left an abort code"
        );
        Ok(value)
    }

    fn expect_abort(&self, store: &mut Store<WasiP1Ctx>, value: i64, code: i32) -> Result<()> {
        ensure!(
            value == ABORTED,
            "expected an abort with code {code}, got {value}"
        );
        let actual = self.last_abort_code.call(store, ())?;
        ensure!(actual == code, "expected abort code {code}, got {actual}");
        Ok(())
    }

    fn balances(&self, store: &mut Store<WasiP1Ctx>) -> Result<Vec<i64>> {
        let count = self.count.call(&mut *store, ())?;
        (0..count as i32)
            .map(|id| {
                let value = self.balance.call(&mut *store, id)?;
                self.committed(store, value)
            })
            .collect()
    }
}

/// The scenario of `rust_accounts_guest_aborts_roll_back_and_recover`.
fn run_accounts(production: bool) -> Result<()> {
    const INSUFFICIENT_FUNDS: i32 = 1;
    const NO_SUCH_ACCOUNT: i32 = 2;
    const REQUESTED: i32 = 3;

    let Some(wasm) = rewritten_example("accounts", production)? else {
        return Ok(());
    };
    let temp = tempfile::tempdir()?;
    let memory: PathBuf = temp.path().join("accounts.memory");
    let log = temp.path().join("accounts.log");
    let mut root_ids = None;

    for phase in 0..3 {
        let engine = engine()?;
        let module = Module::new(&engine, &wasm)?;
        let (mut store, instance) = instantiate(&engine, &module, &memory, &log, phase == 0)?;
        let bank = Accounts::new(&mut store, &instance)?;
        let s = &mut store;
        match phase {
            0 => {
                for (expected, initial) in [(0, 100), (1, 50), (2, 0)] {
                    let id = bank.open.call(&mut *s, initial)?;
                    ensure!(bank.committed(s, id)? == expected);
                }
                let value = bank.deposit.call(&mut *s, (2, 5))?;
                ensure!(bank.committed(s, value)? == 5);

                let value = bank.withdraw.call(&mut *s, (1, 51))?;
                bank.expect_abort(s, value, INSUFFICIENT_FUNDS)?;
                let value = bank.balance.call(&mut *s, 9)?;
                bank.expect_abort(s, value, NO_SUCH_ACCOUNT)?;
                let value = bank.transfer.call(&mut *s, (0, 2, 70))?;
                bank.committed(s, value)?;
                // Credits account 2 before failing the debit of account 1.
                let value = bank.transfer.call(&mut *s, (1, 2, 80))?;
                bank.expect_abort(s, value, INSUFFICIENT_FUNDS)?;
                // Allocates (the list grows) before aborting.
                let value = bank.open_then_abort.call(&mut *s, 999)?;
                bank.expect_abort(s, value, REQUESTED)?;

                ensure!(bank.balances(s)? == [30, 50, 75]);
                ensure!(bank.total.call(&mut *s, ())? == 155);
            }
            1 => {
                ensure!(bank.balances(s)? == [30, 50, 75]);
                // Grow the list well past its pre-crash capacity.
                for initial in 0..20 {
                    let id = bank.open.call(&mut *s, initial)?;
                    ensure!(bank.committed(s, id)? == 3 + initial);
                }
                let value = bank.withdraw.call(&mut *s, (0, 31))?;
                bank.expect_abort(s, value, INSUFFICIENT_FUNDS)?;
                ensure!(bank.count.call(&mut *s, ())? == 23);
                ensure!(bank.total.call(&mut *s, ())? == 155 + 190);
            }
            _ => {
                let all = bank.balances(s)?;
                ensure!(all.len() == 23);
                ensure!(all[..3] == [30, 50, 75]);
                ensure!(all[3..].iter().copied().eq(0..20));
                ensure!(bank.total.call(&mut *s, ())? == 155 + 190);
            }
        }
        drop(store);
        let recovered = reopen_and_recover_file_backed_region(&log)?;
        match &root_ids {
            Some(expected) => ensure!(
                &recovered.root_object_ids == expected,
                "phase {phase} changed the durable bank root"
            ),
            None => root_ids = Some(recovered.root_object_ids),
        }
    }
    Ok(())
}

#[test]
fn kotlin_accounts_aborts_roll_back_and_recover() -> Result<()> {
    run_accounts(false)
}

/// The production build calls the lazy `<init properties>` initializer both
/// inside transactions and at every export's entry. The Kotlin rewriter makes
/// it a transaction function and so emits a `tcall` outside a transaction.
/// Like the Rust rewriter, it needs transactional clones of shared helpers.
#[test]
#[ignore = "Kotlin rewriter lacks clones for helpers shared inside and outside transactions"]
fn kotlin_production_accounts_aborts_roll_back_and_recover() -> Result<()> {
    run_accounts(true)
}
