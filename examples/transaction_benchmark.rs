use serde_json::{Value, json};
use std::hint::black_box;
use std::io::{Write, stdout};
use std::time::{Duration, Instant};
use wasmtime::error::Context;
use wasmtime::{
    Collector, Config, Engine, Instance, Module, OptLevel, Result, Store, Strategy, ensure,
};

const ORDINARY_BANK: &str = r#"(module
  (type $Account (struct (field $balance (mut i64))))
  (type $Bank (struct
    (field $alice (ref $Account))
    (field $mirror (ref $Account))))
  (global $bank (mut (ref null $Bank)) (ref.null $Bank))
  (func $publish (export "publish") (param $balance i64) (result i64)
    (local $alice (ref $Account))
    (local.set $alice (struct.new $Account (local.get $balance)))
    (global.set $bank (struct.new $Bank (local.get $alice) (local.get $alice)))
    (local.get $balance))
  (func $start (drop (call $publish (i64.const 1000))))
  (start $start)
  (func $balance (export "balance") (result i64)
    (struct.get $Account $balance
      (struct.get $Bank $alice (global.get $bank))))
  (func (export "aliases") (result i32)
    (ref.eq
      (struct.get $Bank $alice (global.get $bank))
      (struct.get $Bank $mirror (global.get $bank))))
  (func (export "withdraw") (param $amount i64) (result i64)
    (local $alice (ref $Account))
    (local.set $alice (struct.get $Bank $alice (global.get $bank)))
    (struct.set $Account $balance (local.get $alice)
      (i64.sub (struct.get $Account $balance (local.get $alice)) (local.get $amount)))
    (call $balance))
  (func (export "noop") (param i64) (result i64) (local.get 0)))
"#;

const NATIVE_CONTROLS: &str = r#"
  (func (export "noop") (param i64) (result i64) (local.get 0))
  (tfunc (export "empty") (param i64) (result i64) (local.get 0))
  (tfunc (export "publish") (param $balance i64) (result i64)
    (local $alice (tref $Account))
    (local.set $alice (tstruct.new $Account (local.get $balance)))
    (tglobal.set $bank (tstruct.new $Bank (local.get $alice) (local.get $alice)))
    (local.get $balance)))
"#;

#[derive(Clone, Copy)]
struct Request {
    iterations: u64,
    repetitions: u64,
    warmup: u64,
}

impl Request {
    fn parse(arguments: impl IntoIterator<Item = String>) -> Result<Self> {
        let arguments = arguments.into_iter().collect::<Vec<_>>();
        ensure!(
            arguments.len() <= 3,
            "usage: transaction_benchmark [iterations=1000] [repetitions=3] [warmup=100]"
        );
        let mut request = Self {
            iterations: 1000,
            repetitions: 3,
            warmup: 100,
        };
        for (argument, target) in arguments.iter().zip([
            &mut request.iterations,
            &mut request.repetitions,
            &mut request.warmup,
        ]) {
            *target = argument
                .parse::<u64>()
                .context("benchmark counts must be integers")?;
        }
        request.validate()?;
        Ok(request)
    }

    fn validate(self) -> Result<()> {
        ensure!(
            (1..=10_000).contains(&self.iterations),
            "iterations must be between 1 and 10000"
        );
        ensure!(
            (1..=10).contains(&self.repetitions),
            "repetitions must be between 1 and 10"
        );
        ensure!(self.warmup <= 1000, "warmup must be at most 1000");
        Ok(())
    }
}

fn engine() -> Result<Engine> {
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .collector(Collector::Copying)
        .strategy(Strategy::Cranelift)
        .retain_wasm_bytecode(true)
        .cranelift_opt_level(OptLevel::Speed);
    Engine::new(&config)
}

fn native_bank() -> Result<String> {
    let bank = include_str!("transaction_storage.wat")
        .trim_end()
        .strip_suffix(')')
        .context("bank fixture must end with a module delimiter")?;
    Ok(format!("{bank}{NATIVE_CONTROLS}"))
}

fn timed_calls(
    request: Request,
    mut operation: impl FnMut() -> Result<i64>,
) -> Result<(Duration, i64)> {
    for _ in 0..request.warmup {
        black_box(operation()?);
    }
    let started = Instant::now();
    let mut last = 0;
    for _ in 0..request.iterations {
        last = black_box(operation()?);
    }
    Ok((started.elapsed(), last))
}

fn exercise(
    request: Request,
    workload: &str,
    instance: &Instance,
    store: &mut Store<()>,
) -> Result<(Duration, i64)> {
    match workload {
        "noop" | "empty" => {
            let function = instance.get_typed_func::<i64, i64>(&mut *store, workload)?;
            timed_calls(request, || function.call(&mut *store, black_box(1)))
        }
        "read" => {
            let function = instance.get_typed_func::<(), i64>(&mut *store, "balance")?;
            timed_calls(request, || function.call(&mut *store, ()))
        }
        "write" | "publish" => {
            let name = if workload == "write" {
                "withdraw"
            } else {
                "publish"
            };
            let argument = if workload == "write" { 1 } else { 1000 };
            let function = instance.get_typed_func::<i64, i64>(&mut *store, name)?;
            timed_calls(request, || function.call(&mut *store, black_box(argument)))
        }
        "abort" => {
            let function = instance.get_typed_func::<i64, i32>(&mut *store, "abort")?;
            timed_calls(request, || {
                function.call(&mut *store, black_box(1)).map(i64::from)
            })
        }
        _ => wasmtime::bail!("unknown benchmark workload"),
    }
}

fn verify(instance: &Instance, store: &mut Store<()>, expected: i64) -> Result<()> {
    ensure!(
        instance
            .get_typed_func::<(), i64>(&mut *store, "balance")?
            .call(&mut *store, ())?
            == expected,
        "benchmark balance invariant failed"
    );
    ensure!(
        instance
            .get_typed_func::<(), i32>(&mut *store, "aliases")?
            .call(&mut *store, ())?
            == 1,
        "benchmark alias invariant failed"
    );
    Ok(())
}

fn write_record(output: &mut impl Write, record: Value) -> Result<()> {
    serde_json::to_writer(&mut *output, &record)?;
    writeln!(output)?;
    Ok(())
}

fn run_case(
    output: &mut impl Write,
    request: Request,
    repetition: u64,
    engine: &Engine,
    module: &Module,
    backend: &str,
    workload: &str,
) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("bank.memory");
    let log = directory.path().join("bank.log");
    let mut store = Store::new(engine, ());
    if backend == "file-backed" {
        store.create_transaction_storage(module, &memory, &log, 128)?;
    }
    let instance = Instance::new(&mut store, module, &[])?;
    verify(&instance, &mut store, 1000)?;
    let (elapsed, last) = exercise(request, workload, &instance, &mut store)?;
    let expected = if workload == "write" {
        1000 - i64::try_from(request.iterations + request.warmup)?
    } else {
        1000
    };
    let expected_last = match workload {
        "noop" | "empty" => 1,
        "abort" => 7,
        _ => expected,
    };
    ensure!(last == expected_last, "benchmark result invariant failed");
    store.gc(None)?;
    verify(&instance, &mut store, expected)?;
    drop(store);

    let mut recovery = Vec::new();
    if backend == "file-backed" {
        let engine = self::engine()?;
        let _unrelated = Module::new(&engine, "(module (type (struct (field f64))))")?;
        let module = Module::from_binary(
            &engine,
            module
                .wasm_bytecode()
                .context("benchmark module bytes missing")?,
        )?;
        let mut store = Store::new(&engine, ());
        let started = Instant::now();
        store.open_transaction_storage(&module, &memory, &log)?;
        recovery.push(("open-storage", started.elapsed()));
        let started = Instant::now();
        let instance = Instance::new(&mut store, &module, &[])?;
        recovery.push(("instantiate-recovered", started.elapsed()));
        store.gc(None)?;
        verify(&instance, &mut store, expected)?;
        ensure!(
            instance
                .get_typed_func::<i64, i64>(&mut store, "withdraw")?
                .call(&mut store, 1)?
                == expected - 1,
            "recovered write failed"
        );
        ensure!(
            instance
                .get_typed_func::<i64, i32>(&mut store, "abort")?
                .call(&mut store, 1)?
                == 7,
            "recovered abort failed"
        );
        verify(&instance, &mut store, expected - 1)?;
    }

    write_record(
        output,
        json!({
            "record_type": "sample", "backend": backend, "workload": workload,
            "repetition": repetition, "iterations": request.iterations, "warmup": request.warmup,
            "elapsed_ns": elapsed.as_nanos(),
            "ns_per_call": elapsed.as_secs_f64() * 1e9 / request.iterations as f64,
        "verified_balance": expected, "correctness_verified": true,
        "allocated_objects_per_call": if workload == "publish" { 2 } else { 0 },
        }),
    )?;
    for (phase, elapsed) in recovery {
        write_record(
            output,
            json!({
                "record_type": "recovery", "backend": backend, "workload": workload,
                "repetition": repetition, "phase": phase, "elapsed_ns": elapsed.as_nanos(),
            "workload_operations": request.iterations + request.warmup,
                "correctness_verified": true,
            }),
        )?;
    }
    Ok(())
}

fn run(output: &mut impl Write, request: Request) -> Result<()> {
    request.validate()?;
    let engine = engine()?;
    let native = Module::new(&engine, native_bank()?)?;
    let ordinary = Module::new(&engine, ORDINARY_BANK)?;
    let features = [
        ("transaction-mvcc", cfg!(feature = "transaction-mvcc")),
        (
            "transaction-cc-lockbased",
            cfg!(feature = "transaction-cc-lockbased"),
        ),
        (
            "transaction-cc-nowait-abort",
            cfg!(feature = "transaction-cc-nowait-abort"),
        ),
        (
            "transaction-cc-optimistic-validation",
            cfg!(feature = "transaction-cc-optimistic-validation"),
        ),
        (
            "transaction-cc-strict-2pl",
            cfg!(feature = "transaction-cc-strict-2pl"),
        ),
        (
            "transaction-cc-timestamp-ordering",
            cfg!(feature = "transaction-cc-timestamp-ordering"),
        ),
        (
            "transaction-cc-wait-die",
            cfg!(feature = "transaction-cc-wait-die"),
        ),
        (
            "transaction-cc-wound-wait",
            cfg!(feature = "transaction-cc-wound-wait"),
        ),
    ]
    .into_iter()
    .filter_map(|(name, enabled)| enabled.then_some(name))
    .collect::<Vec<_>>();
    write_record(
        output,
        json!({
            "record_type": "driver", "schema": "native-object-bench-v1",
            "profile": if cfg!(debug_assertions) { "debug-probe" } else { "release" },
            "visibility": if cfg!(feature = "transaction-mvcc") { "mvcc" } else { "single-version" },
            "transaction_features": features, "guest_debug": false, "compiler": "cranelift-speed",
            "collector": "copying", "architecture": std::env::consts::ARCH, "os": std::env::consts::OS,
            "iterations": request.iterations, "warmup": request.warmup, "repetitions": request.repetitions,
        "available_parallelism": std::thread::available_parallelism()?.get(), "workers": 1,
        "storage_directory": std::env::temp_dir(), "transaction_log_blocks": 128,
        "timing": "host-typed-call-batch",
        }),
    )?;
    for repetition in 0..request.repetitions {
        for workload in ["noop", "read", "write", "publish"] {
            run_case(
                output,
                request,
                repetition,
                &engine,
                &ordinary,
                "ordinary-gc",
                workload,
            )?;
        }
        for backend in ["vmemory", "file-backed"] {
            for workload in ["empty", "read", "write", "abort", "publish"] {
                run_case(
                    output, request, repetition, &engine, &native, backend, workload,
                )?;
            }
        }
    }
    write_record(
        output,
        json!({"record_type": "complete", "samples": 14 * request.repetitions, "recovery_samples": 10 * request.repetitions}),
    )?;
    output.flush()?;
    Ok(())
}

fn main() -> Result<()> {
    let request = Request::parse(std::env::args().skip(1))?;
    run(&mut stdout().lock(), request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benchmark_smoke_covers_public_reopen_and_matching_controls() -> Result<()> {
        let mut output = Vec::new();
        run(
            &mut output,
            Request {
                iterations: 2,
                repetitions: 1,
                warmup: 1,
            },
        )?;
        let records = String::from_utf8(output)?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert_eq!(records.len(), 26);
        assert_eq!(records[0]["guest_debug"], false);
        assert_eq!(records.last().unwrap()["record_type"], "complete");
        for record in &records[1..25] {
            assert_eq!(record["correctness_verified"], true);
        }
        for backend in ["ordinary-gc", "vmemory", "file-backed"] {
            for workload in ["read", "write", "publish"] {
                let record = records
                    .iter()
                    .find(|record| {
                        record["record_type"] == "sample"
                            && record["backend"] == backend
                            && record["workload"] == workload
                    })
                    .unwrap();
                assert_eq!(
                    record["verified_balance"],
                    if workload == "write" { 997 } else { 1000 }
                );
            }
        }
        Ok(())
    }

    #[test]
    fn argument_validation_rejects_invalid_and_excessive_counts() {
        for arguments in [
            vec!["0"],
            vec!["10001"],
            vec!["1", "0"],
            vec!["1", "11"],
            vec!["1", "1", "1001"],
            vec!["oops"],
            vec!["1", "1", "0", "extra"],
        ] {
            assert!(Request::parse(arguments.into_iter().map(String::from)).is_err());
        }
        assert!(Request::parse(["1", "1", "0"].map(String::from)).is_ok());
    }

    #[test]
    fn timed_calls_execute_exact_warmup_and_sample_counts() -> Result<()> {
        let mut calls = 0;
        let (_, last) = timed_calls(
            Request {
                iterations: 7,
                repetitions: 1,
                warmup: 5,
            },
            || {
                calls += 1;
                Ok(calls)
            },
        )?;
        assert_eq!(calls, 12);
        assert_eq!(last, 12);
        Ok(())
    }
}
