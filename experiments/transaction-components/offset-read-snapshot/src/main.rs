use anyhow::{Context, Result, ensure};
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
use wasmtime::transaction_read_cost::{SnapshotReadProbe, SnapshotReadSelection};
use wasmtime::{
    Config, Engine, Instance, Module, OptLevel, Store, TransactionAddressingMode,
    TransactionBuildComponents, TransactionComponentConfig, TransactionPersistentCollector,
    TransactionStorageConfig, TransactionStorageMode, TransactionVisibilityMode,
};

const SCHEMA: &str = "offset-read-snapshot-v1";
const SOURCE: &str = include_str!("../fixtures/child.wat");

#[derive(Serialize)]
struct Args {
    data_dir: PathBuf,
    history: u32,
    selection: String,
    operation: String,
    iterations: u64,
    calls: u64,
    warmup: bool,
    log_blocks: u32,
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
                    "history",
                    "selection",
                    "operation",
                    "iterations",
                    "calls",
                    "warmup",
                    "log-blocks",
                    "ready-file",
                    "go-file",
                    "perf-control",
                    "perf-ack",
                    "gate-timeout-ms",
                    "label"
                ]
                .iter()
                .any(|name| key == format!("--{name}")),
                "unknown option {key}"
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
        let path = |key: &str| values.get(key).map(PathBuf::from);
        let a = Self {
            data_dir: path("--data-dir").context("required --data-dir")?,
            history: get("--history", "64").parse()?,
            selection: get("--selection", "old"),
            operation: get("--operation", "select"),
            iterations: get("--iterations", "10000").parse()?,
            calls: get("--calls", "1").parse()?,
            warmup: get("--warmup", "false").parse()?,
            log_blocks: get("--log-blocks", "512").parse()?,
            ready_file: path("--ready-file"),
            go_file: path("--go-file"),
            perf_control: path("--perf-control"),
            perf_ack: path("--perf-ack"),
            gate_timeout_ms: get("--gate-timeout-ms", "60000").parse()?,
            label: get("--label", "unlabelled"),
        };
        ensure!(
            [0, 1, 8, 64].contains(&a.history),
            "history must be 0,1,8,64"
        );
        ensure!(
            ["old", "current"].contains(&a.selection.as_str()),
            "selection must be old/current"
        );
        ensure!(
            ["select", "admission", "resolve", "project"].contains(&a.operation.as_str()),
            "unknown operation"
        );
        ensure!(
            (1..=1_000_000_000).contains(&a.iterations),
            "iterations must be 1..=1000000000"
        );
        ensure!(
            (1..=1_000_000).contains(&a.calls),
            "calls must be 1..=1000000"
        );
        ensure!(
            a.iterations
                .checked_mul(a.calls)
                .and_then(|n| n.checked_mul(71))
                .is_some(),
            "checksum denominator overflow"
        );
        ensure!(
            a.log_blocks > 0 && a.gate_timeout_ms > 0,
            "blocks/timeout must be positive"
        );
        ensure!(
            a.ready_file.is_some() == a.go_file.is_some(),
            "ready/go must be paired"
        );
        ensure!(
            a.perf_control.is_some() == a.perf_ack.is_some(),
            "control/ack must be paired"
        );
        Ok(a)
    }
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
// Kept local so this supplement never mutates the frozen endpoint harness.
include!("gates.rs");

fn run() -> Result<Value> {
    let a = Args::parse()?;
    if let Some(go) = &a.go_file {
        ensure!(!go.try_exists()?, "go-file must not exist");
    }
    let build = TransactionBuildComponents::compiled();
    ensure!(
        build.addressing == TransactionAddressingMode::PersistentOffset
            && build.visibility == TransactionVisibilityMode::Mvcc,
        "requires offset MVCC"
    );
    let total_setup = Instant::now();
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .retain_wasm_bytecode(true)
        .collector(wasmtime::Collector::Copying)
        .cranelift_opt_level(OptLevel::Speed);
    let start = Instant::now();
    let engine = Engine::new(&config)?;
    let engine_ns = ns(start);
    let start = Instant::now();
    let module = Module::new(&engine, SOURCE)?;
    let module_compile_ns = ns(start);
    fs::create_dir_all(&a.data_dir)?;
    ensure!(
        fs::read_dir(&a.data_dir)?.next().is_none(),
        "requires empty data-dir"
    );
    let mut store = Store::new(&engine, ());
    let mut components = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: a.data_dir.join("memory"),
        log_path: a.data_dir.join("log"),
        mode: TransactionStorageMode::Create {
            log_blocks: a.log_blocks,
        },
    });
    components.persistent_collector = TransactionPersistentCollector::RetainedGraph;
    components.automatic_gc = None;
    let start = Instant::now();
    store.configure_transaction_components(&module, &components)?;
    store.set_transaction_persistent_gc_schedule(None)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let store_setup_ns = ns(start);
    let seed = instance.get_typed_func::<(), ()>(&mut store, "seed")?;
    let update = instance.get_typed_func::<(), i64>(&mut store, "update")?;
    let read_current = instance.get_typed_func::<(), i64>(&mut store, "read_current")?;
    let start = Instant::now();
    seed.call(&mut store, ())?;
    let seed_ns = ns(start);
    let start = Instant::now();
    let probe = SnapshotReadProbe::register_after_seed(&mut store)?;
    let registration_and_introspection_ns = ns(start);
    let old_registered_before_updates = probe.old_timestamp();
    let start = Instant::now();
    for i in 0..a.history {
        ensure!(
            update.call(&mut store, ())? == 8 + i64::from(i),
            "setup update {i} oracle"
        );
    }
    let update_ns = ns(start);
    let selection = if a.selection == "old" {
        SnapshotReadSelection::Old
    } else {
        SnapshotReadSelection::Current
    };
    let start = Instant::now();
    let mut session = probe.prepare(&mut store, selection, a.history)?;
    let admission_ns = ns(start);
    let info = session.info().clone();
    ensure!(
        info.old_timestamp == old_registered_before_updates,
        "old registration changed"
    );
    let start = Instant::now();
    let warmup_value = if a.warmup {
        Some(session.warmup()?)
    } else {
        None
    };
    let warmup_ns = ns(start);
    fs::write(a.data_dir.join("fixture.wat"), SOURCE)?;
    let setup = json!({"engine_ns": engine_ns, "module_compile_ns": module_compile_ns,
        "store_setup_ns": store_setup_ns, "seed_ns": seed_ns,
        "registration_and_introspection_ns": registration_and_introspection_ns,
        "update_ns": update_ns, "admission_ns": admission_ns, "warmup_ns": warmup_ns,
        "warmup_value": warmup_value, "total_before_gate_ns": ns(total_setup)});
    let mut perf = PerfControl::open(&a)?;
    let gate_wait_ns = gates(
        &a,
        json!({"schema": SCHEMA, "ready": true, "pid": std::process::id(),
        "selection": a.selection, "operation": a.operation, "old_timestamp": info.old_timestamp,
        "current_timestamp": info.current_timestamp, "selected_timestamp": info.selected_timestamp,
        "observe": cfg!(feature = "observe"), "setup": setup}),
    )?;
    let mut batches = Vec::with_capacity(a.calls as usize);
    let mut checksum = 0u64;
    let mut batch_elapsed_ns = 0u64;
    if let Some(p) = perf.as_mut() {
        p.command(b"enable\n")?;
    }
    let interval = Instant::now();
    let outcome: Result<()> = (|| {
        for _ in 0..a.calls {
            let batch = match a.operation.as_str() {
                "select" => session.measure_batch(a.iterations)?,
                "admission" => session.measure_admission_batch(a.iterations)?,
                "resolve" => session.measure_resolve_batch(a.iterations)?,
                "project" => session.measure_project_batch(a.iterations)?,
                _ => unreachable!(),
            };
            checksum = checksum.wrapping_add(batch.checksum);
            batch_elapsed_ns = batch_elapsed_ns
                .checked_add(batch.elapsed_ns)
                .context("batch time overflow")?;
            batches.push(batch);
        }
        Ok(())
    })();
    let read_elapsed_ns = ns(interval);
    let disable = if let Some(p) = perf.as_mut() {
        p.command(b"disable\n")
    } else {
        Ok(())
    };
    outcome?;
    disable?;
    let total_iterations = a.iterations * a.calls;
    let checksum_factor = match a.operation.as_str() {
        "admission" => 1,
        "resolve" => info.object_id,
        _ => info.expected_value as u64,
    };
    let expected_checksum = checksum_factor.wrapping_mul(total_iterations);
    let mechanism_counts = if cfg!(feature = "observe") {
        let mut counts = BTreeMap::<&str, u64>::new();
        for batch in &batches {
            for &(name, count) in batch
                .mechanism_counts
                .as_ref()
                .context("missing batch counts")?
            {
                let slot = counts.entry(name).or_default();
                *slot = slot.checked_add(count).context("counter overflow")?;
            }
        }
        Some(counts)
    } else {
        None
    };
    ensure!(
        checksum == expected_checksum,
        "snapshot aggregate checksum oracle"
    );
    let validation = Instant::now();
    let observed_selected_value = session.validate()?;
    session.finish()?;
    let observed_current_value = read_current.call(&mut store, ())?;
    ensure!(
        observed_current_value == 7 + i64::from(a.history),
        "current Wasm post-oracle"
    );
    let gc = store.transaction_persistent_gc_status();
    ensure!(
        !gc.enabled
            && gc.maintenance_calls == 0
            && gc.completed_cycles == 0
            && gc.last_error.is_none(),
        "GC changed"
    );
    let validation_post_ns = ns(validation);
    let batches: Vec<Value> = batches
        .iter()
        .map(|batch| {
            json!({
                "elapsed_ns": batch.elapsed_ns, "iterations": batch.iterations,
                "checksum": batch.checksum, "expected_checksum": batch.expected_checksum,
                "mechanism_counts": batch.mechanism_counts,
            })
        })
        .collect();
    Ok(
        json!({"schema": SCHEMA, "ok": true, "kind": "registered_snapshot_physical_selection",
        "args": a, "build": {"compiled_components": format!("{build:?}"), "addressing": "offset",
            "visibility": "mvcc", "observe": cfg!(feature = "observe"), "debug_assertions": cfg!(debug_assertions)},
        "fixture": {"wat_fnv1a64": fnv64(SOURCE.as_bytes()), "wat_bytes": SOURCE.len(),
            "initial_raw_reference": info.initial_raw_reference, "object_id": info.object_id,
            "persistent_objects": 1, "persistent_root_slots": 1, "committed_updates": info.committed_updates},
        "snapshots": {"old_registered_before_updates": true, "old_timestamp": info.old_timestamp,
            "current_timestamp": info.current_timestamp, "selected_timestamp": info.selected_timestamp,
            "both_registrations_retained_through_read_interval": true, "explicitly_finished": true},
        "setup": setup, "gate_wait_ns": gate_wait_ns,
        "read": {"calls": a.calls, "iterations_per_call": a.iterations, "iterations": total_iterations,
            "operation": a.operation, "operations": total_iterations, "checksum_factor": checksum_factor,
            "physical_selections": if a.operation == "select" { total_iterations } else { 0 },
            "frame_resolution_operations": if a.operation == "resolve" { total_iterations } else { 0 },
            "fast_admission_checks": if a.operation == "admission" { total_iterations } else { 0 },
            "scalar_projections": if a.operation == "select" || a.operation == "project" { total_iterations } else { 0 },
            "project_setup_selections_outside_batch_intervals": if a.operation == "project" { a.calls } else { 0 },
            "expected_value": info.expected_value, "checksum_wrapping_u64": checksum,
            "expected_checksum_wrapping_u64": expected_checksum, "checksum_mismatches": 0,
            "elapsed_ns": read_elapsed_ns, "batch_elapsed_ns_sum": batch_elapsed_ns,
            "mechanism_counts": mechanism_counts, "batches": batches},
        "validation_post_ns": validation_post_ns,
        "validation": {"ok": true, "selected_value": observed_selected_value,
            "current_wasm_value": observed_current_value, "expected_current_value": 7 + i64::from(a.history),
            "automatic_gc": gc.enabled, "gc_maintenance_calls": gc.maintenance_calls,
            "gc_completed_cycles": gc.completed_cycles, "gc_last_error": gc.last_error},
        "measurement": {"clock": "Instant, one batch timer around repeated selected helper operations; no per-stage clocks",
            "source_protection": "real User permit and collective admission held across all batches",
            "snapshot_protection": "real coordinator registrations before and after committed updates",
            "scope": "standalone physical helper operation, not complete Wasm permission or CC endpoint",
            "batch_scope": "select: resolve/select/read; admission: validate_user_admission_fast; resolve: scope.resolve/identity; project: selected.read scalar with selection before batch timer",
            "counter_scope": "sum of per-batch loop counts; excludes all scope setup and project preselection, unlike outer perf interval",
            "outer_scope": "all batch calls, result/checksum accumulation and batch result recording",
            "cache": "no endpoint borrowed view; first real selector may install normal forward shortcut even when warmup=false",
            "os_cache_evicted": false, "additive_cost_claim": false}}),
    )
}
fn main() {
    match run() {
        Ok(value) => println!("{value}"),
        Err(error) => {
            println!(
                "{}",
                json!({"schema": SCHEMA, "ok": false, "error": format!("{error:#}")})
            );
            std::process::exit(1);
        }
    }
}
