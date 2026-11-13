use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use wasmtime::{
    Config, Engine, Instance, Module, OptLevel, OwnedTransactionAnyRef, ProfilingStrategy,
    RootScope, Store, TransactionAddressingMode, TransactionAnyRef, TransactionBuildComponents,
    TransactionComponentConfig, TransactionPersistentCollector, TransactionStorageConfig,
    TransactionStorageMode,
};

#[cfg(all(feature = "offset", feature = "table"))]
compile_error!("select offset OR table; use --no-default-features for table");
#[cfg(not(any(feature = "offset", feature = "table")))]
compile_error!("select offset or table");

const SCHEMA: &str = "offset-read-cost-v1";
const SOURCE: &str = include_str!("../fixtures/read.wat");
const CASES: &[&str] = &[
    "scalar_precast",
    "scalar_cast",
    "alias",
    "host_alias",
    "round_robin",
    "array_scalar",
    "array_large",
    "own_write",
    "volatile",
    "empty",
    "cold_transactions",
];

#[derive(Serialize)]
struct Args {
    data_dir: Option<PathBuf>,
    case: String,
    kernel: Option<String>,
    iterations: u64,
    calls: Option<u64>,
    duration_ms: Option<u64>,
    batch_calls: u64,
    parents: i32,
    history: u32,
    large_elements: i32,
    allocator_block_bytes: u64,
    phase: String,
    temperature: String,
    warmup_calls: u64,
    host_old_alias: bool,
    log_blocks: u32,
    jit_perf: bool,
    ready_file: Option<PathBuf>,
    go_file: Option<PathBuf>,
    perf_control: Option<PathBuf>,
    perf_ack: Option<PathBuf>,
    gate_timeout_ms: u64,
    label: String,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut input = std::env::args().skip(1);
        let mut values = BTreeMap::new();
        while let Some(key) = input.next() {
            ensure!(
                [
                    "data-dir",
                    "case",
                    "kernel",
                    "iterations",
                    "calls",
                    "duration-ms",
                    "batch-calls",
                    "parents",
                    "history",
                    "large-elements",
                    "allocator-block-bytes",
                    "phase",
                    "temperature",
                    "warmup-calls",
                    "host-old-alias",
                    "log-blocks",
                    "jit-perf",
                    "ready-file",
                    "go-file",
                    "perf-control",
                    "perf-ack",
                    "gate-timeout-ms",
                    "label",
                ]
                .iter()
                .any(|name| key == format!("--{name}")),
                "unknown option {key}; see README.md"
            );
            let value = input
                .next()
                .with_context(|| format!("missing value for {key}"))?;
            ensure!(
                values.insert(key.clone(), value).is_none(),
                "duplicate {key}"
            );
        }
        let get = |key: &str, default: &str| values.get(key).cloned().unwrap_or(default.into());
        let optional = |key: &str| values.get(key).cloned();
        let duration_ms = optional("--duration-ms").map(|s| s.parse()).transpose()?;
        let calls = if duration_ms.is_some() {
            optional("--calls").map(|s| s.parse()).transpose()?
        } else {
            Some(get("--calls", "1").parse()?)
        };
        let a = Self {
            data_dir: optional("--data-dir").map(PathBuf::from),
            case: get("--case", "scalar_precast"),
            kernel: optional("--kernel"),
            iterations: get("--iterations", "100000").parse()?,
            calls,
            duration_ms,
            batch_calls: get("--batch-calls", "64").parse()?,
            parents: get("--parents", "16").parse()?,
            history: get("--history", "0").parse()?,
            large_elements: get("--large-elements", "262144").parse()?,
            allocator_block_bytes: get("--allocator-block-bytes", "524288").parse()?,
            phase: get("--phase", "fresh"),
            temperature: get("--temperature", "first"),
            warmup_calls: get("--warmup-calls", "1").parse()?,
            host_old_alias: get("--host-old-alias", "false").parse()?,
            log_blocks: get("--log-blocks", "512").parse()?,
            jit_perf: get("--jit-perf", "false").parse()?,
            ready_file: optional("--ready-file").map(PathBuf::from),
            go_file: optional("--go-file").map(PathBuf::from),
            perf_control: optional("--perf-control").map(PathBuf::from),
            perf_ack: optional("--perf-ack").map(PathBuf::from),
            gate_timeout_ms: get("--gate-timeout-ms", "60000").parse()?,
            label: get("--label", "unlabelled"),
        };
        ensure!(
            a.calls.is_some() != a.duration_ms.is_some(),
            "choose calls OR duration-ms"
        );
        ensure!(
            a.calls != Some(0) && a.duration_ms != Some(0),
            "measurement must be nonempty"
        );
        ensure!(
            a.batch_calls > 0 && a.gate_timeout_ms > 0,
            "batch/timeout must be positive"
        );
        ensure!(a.iterations > 0, "iterations must be positive");
        ensure!(
            a.ready_file.is_some() == a.go_file.is_some(),
            "ready-file/go-file must be paired"
        );
        ensure!(
            a.perf_control.is_some() == a.perf_ack.is_some(),
            "perf-control/perf-ack must be paired"
        );
        if let Some(kernel) = &a.kernel {
            ensure!(
                [
                    "raw_i64",
                    "abi_decode",
                    "decoded_projection",
                    "direct_decode",
                    "table_decode"
                ]
                .contains(&kernel.as_str()),
                "unknown kernel"
            );
            ensure!(!a.host_old_alias, "host-old-alias requires Wasm");
            ensure!(
                !cfg!(feature = "observe"),
                "kernel binary must exclude observe; use --features kernels"
            );
        } else {
            ensure!(a.data_dir.is_some(), "required: --data-dir");
            ensure!(CASES.contains(&a.case.as_str()), "unknown case");
            ensure!(
                a.iterations <= 10_000_000,
                "Wasm iterations must be <=10000000"
            );
            ensure!(
                (1..=16384).contains(&a.parents),
                "parents must be 1..=16384"
            );
            ensure!(
                [0, 1, 8, 64].contains(&a.history),
                "history must be 0, 1, 8, or 64"
            );
            ensure!(
                ["fresh", "recover"].contains(&a.phase.as_str()),
                "invalid phase"
            );
            ensure!(
                ["first", "warm"].contains(&a.temperature.as_str()),
                "invalid temperature"
            );
            ensure!(
                a.temperature != "warm" || a.warmup_calls > 0,
                "warm requires warmup-calls >0"
            );
            ensure!(
                !a.host_old_alias || a.phase == "fresh",
                "old host aliases cannot survive Store recovery"
            );
            ensure!(
                a.case != "host_alias" || a.host_old_alias,
                "host_alias requires --host-old-alias true"
            );
            ensure!(
                a.case != "round_robin" || a.parents > 8,
                "round_robin requires parents >8"
            );
            ensure!(
                a.case != "cold_transactions" || (a.iterations == 1 && a.temperature == "first"),
                "cold_transactions requires iterations=1 and temperature=first"
            );
            ensure!(a.log_blocks > 0, "log-blocks must be positive");
            ensure!(
                (1..=1_000_000).contains(&a.large_elements),
                "large-elements must be 1..=1000000"
            );
            ensure!(
                a.allocator_block_bytes > 0,
                "allocator-block-bytes must be positive"
            );
        }
        Ok(a)
    }

    fn value(&self) -> i64 {
        7 + i64::from(self.history)
    }

    fn expected(&self) -> i64 {
        native_checksum(&self.case, self.iterations, self.value(), self.parents)
    }
}

// The rotate/add recurrence keeps the empty control's loop observable without
// inserting memory operations or a host call per iteration. Native work is setup.
fn native_checksum(case: &str, iterations: u64, value: i64, parents: i32) -> i64 {
    let mut sum = 0i64;
    for i in 0..iterations {
        let v = match case {
            "round_robin" => value + 993 + (i % parents as u64) as i64,
            "array_scalar" => value + (i % parents as u64) as i64,
            _ => value,
        };
        sum = sum.rotate_left(7).wrapping_add(v.wrapping_add(i as i64));
    }
    sum
}

fn ns(start: Instant) -> u64 {
    start.elapsed().as_nanos().try_into().expect("ns overflow")
}
fn fnv64(bytes: &[u8]) -> String {
    format!(
        "{:016x}",
        bytes
            .iter()
            .fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(*b))
                .wrapping_mul(0x100000001b3))
    )
}

struct Session {
    store: Store<()>,
    instance: Instance,
}
fn open(engine: &Engine, module: &Module, a: &Args, create: bool) -> Result<(Session, Value)> {
    let all = Instant::now();
    let mut store = Store::new(engine, ());
    let dir = a.data_dir.as_ref().unwrap();
    let mut c = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: dir.join("memory"),
        log_path: dir.join("log"),
        mode: if create {
            TransactionStorageMode::Create {
                log_blocks: a.log_blocks,
            }
        } else {
            TransactionStorageMode::Open
        },
    });
    c.persistent_collector = TransactionPersistentCollector::RetainedGraph;
    c.automatic_gc = None;
    let start = Instant::now();
    store.configure_transaction_components(module, &c)?;
    store.set_transaction_persistent_gc_schedule(None)?;
    let configure_ns = ns(start);
    let start = Instant::now();
    let instance = Instance::new(&mut store, module, &[])?;
    Ok((
        Session { store, instance },
        json!({"configure_ns": configure_ns, "instantiate_ns": ns(start), "total_ns": ns(all)}),
    ))
}

fn capture(s: &mut Session) -> Result<OwnedTransactionAnyRef> {
    let mut scope = RootScope::new(&mut s.store);
    Ok(s.instance
        .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, "capture_parent")?
        .call(&mut scope, ())?
        .context("null parent")?
        .to_owned_rooted(&mut scope)?)
}

fn verify(s: &mut Session, a: &Args) -> Result<Value> {
    let f = s
        .instance
        .get_typed_func::<(i32, i64), (i64, i64)>(&mut s.store, "verify")?;
    let got = f.call(&mut s.store, (a.parents, a.value()))?;
    let n = i64::from(a.parents);
    let expected = (
        n * a.value() + n * (n - 1) / 2,
        n * (a.value() + 993) + n * (n - 1) / 2,
    );
    ensure!(
        got == expected,
        "full graph checksum {got:?} != {expected:?}"
    );
    let status = s.store.transaction_persistent_gc_status();
    ensure!(
        !status.enabled
            && status.maintenance_calls == 0
            && status.completed_cycles == 0
            && status.last_error.is_none(),
        "unexpected automatic GC: {status:?}"
    );
    Ok(
        json!({"ok": true, "array_scalar_checksum": got.0, "parent_scalar_checksum": got.1,
        "expected_array_scalar_checksum": expected.0, "expected_parent_scalar_checksum": expected.1,
        "all_fields_and_aliases_checked": true, "automatic_gc_enabled": status.enabled,
        "gc_maintenance_calls": status.maintenance_calls, "gc_completed_cycles": status.completed_cycles}),
    )
}

// Linux FIFO descriptors are nonblocking, including ACK reads, so a vanished
// perf process cannot leave the harness blocked indefinitely.
struct PerfControl {
    control: File,
    ack: File,
    timeout: Duration,
}
impl PerfControl {
    #[cfg(target_os = "linux")]
    fn open(a: &Args) -> Result<Option<Self>> {
        use std::os::unix::{fs::FileTypeExt, fs::OpenOptionsExt};
        let Some(control) = &a.perf_control else {
            return Ok(None);
        };
        let ack = a.perf_ack.as_ref().unwrap();
        ensure!(control != ack, "control and ack must differ");
        let open = |p: &PathBuf| -> Result<File> {
            ensure!(
                fs::metadata(p)?.file_type().is_fifo(),
                "{} must be a FIFO",
                p.display()
            );
            Ok(OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(0x800)
                .open(p)?) // Linux O_NONBLOCK
        };
        Ok(Some(Self {
            control: open(control)?,
            ack: open(ack)?,
            timeout: Duration::from_millis(a.gate_timeout_ms),
        }))
    }
    #[cfg(not(target_os = "linux"))]
    fn open(a: &Args) -> Result<Option<Self>> {
        ensure!(a.perf_control.is_none(), "perf FIFO control requires Linux");
        Ok(None)
    }
    fn command(&mut self, command: &[u8]) -> Result<()> {
        self.control.write_all(command)?;
        let start = Instant::now();
        let mut response = Vec::new();
        loop {
            let mut byte = [0];
            match self.ack.read(&mut byte) {
                Ok(1) => {
                    // perf 7.0.14 includes a NUL after its ACK line. It can be
                    // left for the next command; accept only this separator.
                    if byte[0] == 0 && response.is_empty() {
                        continue;
                    }
                    response.push(byte[0]);
                    ensure!(response.len() <= 256, "oversized perf ack");
                    if byte[0] == b'\n' {
                        ensure!(response == b"ack\n", "unexpected perf ack: {response:?}");
                        return Ok(());
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
            ensure!(start.elapsed() < self.timeout, "perf ack timeout");
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn gates(a: &Args, ready: Value) -> Result<u64> {
    let start = Instant::now();
    if let Some(path) = &a.ready_file {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .with_context(|| format!("create ready-file {} (must not exist)", path.display()))?;
        serde_json::to_writer(&mut file, &ready)?;
        file.write_all(b"\n")?;
        file.flush()?;
        let go = a.go_file.as_ref().unwrap();
        while !go.try_exists()? {
            ensure!(
                start.elapsed() < Duration::from_millis(a.gate_timeout_ms),
                "go-file timeout"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(ns(start))
}

// No per-read clock. Fixed-call mode has only one start and end timestamp.
// Duration mode checks the deadline once per batch, overshooting by at most a batch.
fn measured_loop<F: FnMut() -> Result<i64>>(
    a: &Args,
    perf: &mut Option<PerfControl>,
    expected: Option<i64>,
    mut call: F,
) -> Result<Value> {
    if let Some(p) = perf.as_mut() {
        p.command(b"enable\n")?;
    }
    #[cfg(feature = "observe")]
    wasmtime::transaction_read_cost::start();
    let start = Instant::now();
    let mut calls = 0u64;
    let mut checksum = 0i64;
    let mut mismatches = 0u64;
    let outcome: Result<()> = (|| {
        loop {
            let batch = a
                .calls
                .map_or(a.batch_calls, |limit| a.batch_calls.min(limit - calls));
            for _ in 0..batch {
                let result = call()?;
                checksum = checksum.wrapping_add(std::hint::black_box(result));
                mismatches += u64::from(expected.is_some_and(|e| result != e));
            }
            calls = calls.checked_add(batch).context("call count overflow")?;
            if let Some(limit) = a.calls {
                if calls >= limit {
                    break;
                }
            } else if start.elapsed().as_millis() >= u128::from(a.duration_ms.unwrap()) {
                break;
            }
        }
        Ok(())
    })();
    let read_elapsed_ns = ns(start);
    #[cfg(feature = "observe")]
    let mechanism_counts = Some(wasmtime::transaction_read_cost::finish());
    #[cfg(not(feature = "observe"))]
    let mechanism_counts: Option<Vec<(&'static str, u64)>> = None;
    let disable = if let Some(p) = perf.as_mut() {
        p.command(b"disable\n")
    } else {
        Ok(())
    };
    outcome?;
    disable?;
    ensure!(
        mismatches == 0,
        "{mismatches} focused calls failed checksum oracle"
    );
    let expected_aggregate = expected.map(|e| e.wrapping_mul(calls as i64));
    ensure!(
        expected_aggregate.is_none_or(|e| e == checksum),
        "aggregate checksum mismatch"
    );
    Ok(
        json!({"transaction_calls": calls, "iterations_per_transaction": a.iterations,
        "total_iterations": a.iterations.checked_mul(calls).context("iteration count overflow")?,
        "expected_checksum_per_call": expected, "aggregate_checksum_wrapping_i64": checksum,
        "expected_aggregate_checksum_wrapping_i64": expected_aggregate, "checksum_mismatches": mismatches,
        "read_elapsed_ns": read_elapsed_ns, "mechanism_counts": mechanism_counts,
        "clock_scope": "host loop, typed calls including transaction exit, checksum guard; no per-read timers",
        "perf_scope": "enable ACK before loop, disable request after loop and optional TLS finish; ACK waits excluded from elapsed"}),
    )
}

fn counts(a: &Args, calls: u64) -> Value {
    let n = a.iterations;
    let (
        scalar_struct,
        reference_struct,
        scalar_array,
        reference_array,
        read_cast,
        write_cast,
        tglobal_get,
        ordinary_global,
        stores,
    ) = match a.case.as_str() {
        "scalar_precast" => (n, 0, 0, 0, 1, 0, 1, 0, 0),
        "scalar_cast" | "cold_transactions" => (n, 0, 0, 0, n, 0, n, 0, 0),
        "alias" => (n, n, 0, n, 3 * n, 0, n, 0, 0),
        "host_alias" => (n, n, 0, 0, 2 * n, 0, 0, 0, 0),
        "round_robin" => (n, 0, 0, n, 2 * n, 0, n, 0, 0),
        "array_scalar" => (0, 0, n, 0, n, 0, n, 0, 0),
        "array_large" => (0, 0, n, 0, 1, 0, 1, 0, 0),
        "own_write" => (n, 0, 0, 0, n, 1, n + 1, 0, 1),
        "volatile" => (n, 0, 0, 0, n, 0, 0, n, 0),
        "empty" => (0, 0, 0, 0, 0, 0, 0, 0, 0),
        _ => unreachable!(),
    };
    let per = json!({"tstruct_get_scalar": scalar_struct, "tstruct_get_reference": reference_struct,
        "tarray_get_scalar": scalar_array, "tarray_get_reference": reference_array,
        "tref_cast_read": read_cast, "tref_cast_write": write_cast,
        "tglobal_get": tglobal_get, "global_get": ordinary_global, "tstruct_set": stores,
        "tarray_len": 0,
        "StructGet": scalar_struct + reference_struct, "ArrayGet": scalar_array + reference_array, "ArrayLen": 0,
        "all_gets": scalar_struct + reference_struct + scalar_array + reference_array});
    let total = per
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| {
            let count = v
                .as_u64()
                .unwrap()
                .checked_mul(calls)
                .context("operation count overflow")?;
            Ok((k.clone(), json!(count)))
        })
        .collect::<Result<serde_json::Map<String, Value>>>();
    match total {
        Ok(total) => {
            json!({"semantics": "executed Wasm operations by fixture loop contract, not optimized machine load counts", "per_transaction": per, "total": total})
        }
        Err(_) => json!({"per_transaction": per, "error": "total count overflow"}),
    }
}

#[cfg(feature = "kernels")]
fn run_kernel(a: &Args) -> Result<Value> {
    let name = a.kernel.as_ref().unwrap();
    // Initialize any kernel-side state before external sampling begins.
    let _ = wasmtime::transaction_read_cost::component_kernel(name, 1)?;
    let mut perf = PerfControl::open(a)?;
    let gate_wait_ns = gates(
        a,
        json!({"schema": SCHEMA, "pid": std::process::id(), "kernel": name, "ready": true}),
    )?;
    let mut kernel_elapsed_ns = 0u64;
    let mut kernel_checksum = 0u64;
    let mut read = measured_loop(a, &mut perf, None, || {
        let (elapsed, sum) = wasmtime::transaction_read_cost::component_kernel(name, a.iterations)?;
        kernel_elapsed_ns = kernel_elapsed_ns
            .checked_add(elapsed)
            .context("kernel time overflow")?;
        kernel_checksum = kernel_checksum.wrapping_add(sum);
        Ok(sum as i64)
    })?;
    read["kernel_calls"] = read["transaction_calls"].take();
    read["iterations_per_kernel_call"] = read["iterations_per_transaction"].take();
    read.as_object_mut().unwrap().remove("transaction_calls");
    read.as_object_mut()
        .unwrap()
        .remove("iterations_per_transaction");
    Ok(
        json!({"schema": SCHEMA, "ok": true, "args": a, "kind": "component_kernel",
        "kernel": name, "kernel_elapsed_ns_sum": kernel_elapsed_ns,
        "kernel_checksum_wrapping_u64": kernel_checksum, "oracle": "component_kernel internal native oracle",
        "gate_wait_ns": gate_wait_ns, "read": read, "storage_or_wasm_setup": false}),
    )
}
#[cfg(not(feature = "kernels"))]
fn run_kernel(_: &Args) -> Result<Value> {
    bail!("--kernel requires --features kernels")
}

fn run() -> Result<Value> {
    let a = Args::parse()?;
    if let Some(go) = &a.go_file {
        ensure!(!go.try_exists()?, "go-file must not exist at startup");
    }
    if a.kernel.is_some() {
        return run_kernel(&a);
    }
    let all = Instant::now();
    let build = TransactionBuildComponents::compiled();
    let addressing = if cfg!(feature = "offset") {
        TransactionAddressingMode::PersistentOffset
    } else {
        TransactionAddressingMode::ObjectTable
    };
    ensure!(build.addressing == addressing, "linked addressing mismatch");
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .retain_wasm_bytecode(true)
        .collector(wasmtime::Collector::Copying)
        .cranelift_opt_level(OptLevel::Speed);
    if a.jit_perf {
        config.profiler(ProfilingStrategy::PerfMap);
    }
    let start = Instant::now();
    let engine = Engine::new(&config)?;
    let engine_ns = ns(start);
    let start = Instant::now();
    let module = Module::new(&engine, SOURCE)?;
    let module_compile_ns = ns(start);
    let hash = fnv64(SOURCE.as_bytes());
    let manifest = json!({"schema": SCHEMA, "wat_fnv1a64": hash, "history": a.history, "parents": a.parents,
        "addressing": format!("{addressing:?}"), "mvcc": cfg!(feature = "mvcc"),
        "large_elements": if a.case == "array_large" { Some(a.large_elements) } else { None }});
    let dir = a.data_dir.as_ref().unwrap();
    let create = a.phase == "fresh";
    if create {
        fs::create_dir_all(dir)?;
        ensure!(
            fs::read_dir(dir)?.next().is_none(),
            "fresh requires empty data-dir"
        );
    } else {
        let recorded: Value = serde_json::from_slice(&fs::read(dir.join("fixture.json"))?)?;
        ensure!(
            recorded == manifest,
            "recover fixture configuration/hash mismatch"
        );
        ensure!(
            fs::read_to_string(dir.join("fixture.wat"))? == SOURCE,
            "recover fixture source mismatch"
        );
    }
    let (mut s, store_open) = open(&engine, &module, &a, create)?;
    let mut setup = json!({"engine_ns": engine_ns, "module_compile_ns": module_compile_ns,
        "store_open": store_open, "seed_ns": null, "host_alias_capture_ns": null,
        "history_update_ns": null, "volatile_seed_ns": null, "warmup_ns": null});
    if create {
        let seed = s.instance.get_typed_func::<i32, ()>(&mut s.store, "seed")?;
        let start = Instant::now();
        seed.call(&mut s.store, a.parents)?;
        setup["seed_ns"] = json!(ns(start));
    }
    let old_host = if a.host_old_alias {
        let start = Instant::now();
        let h = capture(&mut s)?;
        setup["host_alias_capture_ns"] = json!(ns(start));
        Some(h)
    } else {
        None
    };
    if create {
        let update = s
            .instance
            .get_typed_func::<i32, i64>(&mut s.store, "update")?;
        let start = Instant::now();
        for i in 0..a.history {
            ensure!(
                update.call(&mut s.store, a.parents)? == 8 + i64::from(i),
                "update oracle"
            );
        }
        setup["history_update_ns"] = json!(ns(start));
        if a.case == "array_large" {
            let seed_large = s
                .instance
                .get_typed_func::<(i32, i64), ()>(&mut s.store, "seed_large")?;
            let start = Instant::now();
            seed_large.call(&mut s.store, (a.large_elements, a.value()))?;
            setup["large_seed_ns"] = json!(ns(start));
        }
        fs::write(dir.join("fixture.wat"), SOURCE)?;
        fs::write(
            dir.join("fixture.json"),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
    }
    let seed_volatile = s
        .instance
        .get_typed_func::<i64, ()>(&mut s.store, "seed_volatile")?;
    let start = Instant::now();
    seed_volatile.call(&mut s.store, a.value())?;
    setup["volatile_seed_ns"] = json!(ns(start));
    let read = s
        .instance
        .get_typed_func::<(i32, i64, i32, Option<TransactionAnyRef>), i64>(&mut s.store, &a.case)?;
    let mut perf = PerfControl::open(&a)?;
    let mut scope = RootScope::new(&mut s.store);
    let host = old_host
        .as_ref()
        .map(|h| h.to_rooted(&mut scope))
        .transpose()?;
    let params = (a.iterations as i32, a.value(), a.parents, host);
    let oracle_start = Instant::now();
    let expected = a.expected();
    setup["native_oracle_ns"] = json!(ns(oracle_start));
    if a.temperature == "warm" {
        let start = Instant::now();
        for _ in 0..a.warmup_calls {
            ensure!(read.call(&mut scope, params)? == expected, "warmup oracle");
        }
        setup["warmup_ns"] = json!(ns(start));
    }
    setup["total_before_gate_ns"] = json!(ns(all));
    let gate_wait_ns = gates(
        &a,
        json!({"schema": SCHEMA, "pid": std::process::id(), "case": a.case,
        "wat_fnv1a64": hash, "ready": true, "setup": setup, "observe": cfg!(feature = "observe")}),
    )?;
    let read_result = measured_loop(&a, &mut perf, Some(expected), || {
        Ok(read.call(&mut scope, params)?)
    })?;
    drop(scope);
    let calls = read_result["transaction_calls"].as_u64().unwrap();
    let validation_start = Instant::now();
    let graph = verify(&mut s, &a)?;
    let large_validation = if a.case == "array_large" {
        let f = s
            .instance
            .get_typed_func::<(i32, i64), (i32, i64)>(&mut s.store, "verify_large")?;
        let actual = f.call(&mut s.store, (a.large_elements, a.value()))?;
        ensure!(
            actual == (a.large_elements, a.value()),
            "large-array native oracle"
        );
        json!({"ok": true, "length": actual.0, "first_and_last_values_checked": true, "last_value": actual.1})
    } else {
        Value::Null
    };
    // Retained host alias must agree with the native expected checksum after history.
    let host_alias_validation = if let Some(old) = &old_host {
        let mut scope = RootScope::new(&mut s.store);
        let host = old.to_rooted(&mut scope)?;
        let f = s
            .instance
            .get_typed_func::<(i32, i64, i32, Option<TransactionAnyRef>), i64>(
                &mut scope,
                "host_alias",
            )?;
        ensure!(
            f.call(
                &mut scope,
                (a.iterations as i32, a.value(), a.parents, Some(host))
            )? == native_checksum("host_alias", a.iterations, a.value(), a.parents),
            "old host alias oracle"
        );
        true
    } else {
        false
    };
    let validation_post_ns = ns(validation_start);
    let get_counts = counts(&a, calls);
    Ok(
        json!({"schema": SCHEMA, "ok": true, "kind": "wasm", "args": a,
        "build": {"compiled_components": format!("{build:?}"), "addressing": format!("{addressing:?}"),
            "mvcc": cfg!(feature = "mvcc"), "observe": cfg!(feature = "observe"),
            "debug_assertions": cfg!(debug_assertions), "rustflags": option_env!("RUSTFLAGS"),
            "jit_perf_requested": a.jit_perf, "jit_perf_map": if a.jit_perf { Some(format!("/tmp/perf-{}.map", std::process::id())) } else { None },
            "persistent_collector": "RetainedGraph", "automatic_gc": false},
        "fixture": {"wat_fnv1a64": hash, "wat_bytes": SOURCE.len(), "persisted_source": dir.join("fixture.wat"),
            "initial_value": 7, "expected_current_value": a.value(), "persistent_objects": a.parents + 3 + i32::from(a.case == "array_large"),
            "persistent_root_slots": 4, "nonnull_persistent_roots": 3 + i32::from(a.case == "array_large"), "committed_setup_updates": a.history,
            "history_semantics": "committed updates, not measured physical version-chain length",
            "old_snapshot": null, "old_snapshot_omission_reason": "one Store cannot hold independent overlapping exported tfunc transactions; harness measures current snapshots and optional pre-update host alias"},
        "setup": setup, "gate_wait_ns": gate_wait_ns, "read": read_result, "operation_counts": get_counts,
        "own_write_commits_in_measurement": if a.case == "own_write" { calls } else { 0 },
        "own_write_commits_in_warmup": if a.case == "own_write" && a.temperature == "warm" { a.warmup_calls } else { 0 },
        "large_array": if a.case == "array_large" { json!({
            "elements": a.large_elements, "scalar_i64_bytes": u64::try_from(a.large_elements)? * 8,
            "encoded_value_slot_bytes": 20, "encoded_payload_bytes": u64::try_from(a.large_elements)? * 20,
            "encoded_payload_excludes_record_headers": true,
            "caller_allocator_block_bytes": a.allocator_block_bytes,
            "payload_blocks_ceil": (u64::try_from(a.large_elements)? * 20).div_ceil(a.allocator_block_bytes),
            "block_size_semantics": "caller supplied reference size, not queried through Store API",
            "read_index": 0, "read_casts_per_transaction": 1, "history": "single-version, seeded after graph history updates",
            "validation": large_validation}) } else { Value::Null },
        "validation_post_ns": validation_post_ns, "validation": graph, "old_host_alias_validated": host_alias_validation,
        "temperature": {"mode": a.temperature, "os_cache_evicted": false,
            "first": "no selected read export before interval; setup commits/alias capture may populate runtime and OS caches; only first call is first-touch",
            "warm": "selected export called warmup-calls times before gate; every call remains a separate transaction",
            "cold_transactions": "one scalar read per new tfunc transaction; transaction-local receiver cache starts afresh; not CPU/OS cold"},
        "limitations": ["operation counts describe Wasm semantics; use separate TLS counts/source sampling for native mechanisms",
            "empty preserves the scalar rotate/add checksum recurrence using a runtime value; no reads or host calls inside guest loop",
            "round_robin uses >8 distinct parent receivers; cache miss rate must be established by mechanism counts",
            "array_scalar uses valid variable indices and includes bounds checks; no trapping access is timed"]}),
    )
}

fn main() {
    match run() {
        Ok(v) => println!("{v}"),
        Err(e) => {
            println!(
                "{}",
                json!({"schema": SCHEMA, "ok": false, "error": format!("{e:#}")})
            );
            std::process::exit(1);
        }
    }
}
