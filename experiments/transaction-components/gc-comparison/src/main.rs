use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Instant,
};
use wasmtime::{
    Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionPersistentCollector as Collector, TransactionPersistentGcConfig as GcConfig,
    TransactionPersistentGcReport as GcReport, TransactionStorageConfig, TransactionStorageMode,
};

struct Args {
    collector: String,
    shape: String,
    nodes: i32,
    scheduling: String,
    mode: String,
    commits: u32,
    trial: u32,
    data_dir: PathBuf,
    log_blocks: u32,
}
impl Args {
    fn parse() -> Result<Self> {
        let mut args = std::env::args().skip(1);
        let mut values = BTreeMap::new();
        while let Some(key) = args.next() {
            ensure!(
                [
                    "collector",
                    "shape",
                    "nodes",
                    "scheduling",
                    "mode",
                    "commits",
                    "trial",
                    "data-dir",
                    "log-blocks"
                ]
                .iter()
                .any(|name| key == format!("--{name}")),
                "unknown option {key}; see README.md"
            );
            let value = args
                .next()
                .with_context(|| format!("missing value for {key}"))?;
            ensure!(
                values.insert(key.clone(), value).is_none(),
                "duplicate option {key}"
            );
        }
        let required = |key: &str| {
            values
                .get(key)
                .cloned()
                .with_context(|| format!("required: {key}"))
        };
        let default =
            |key: &str, fallback: &str| values.get(key).cloned().unwrap_or_else(|| fallback.into());
        let result = Self {
            collector: required("--collector")?,
            shape: required("--shape")?,
            nodes: required("--nodes")?.parse()?,
            scheduling: default("--scheduling", "natural"),
            mode: default("--mode", "quiescent"),
            commits: default("--commits", "64").parse()?,
            trial: default("--trial", "1").parse()?,
            data_dir: required("--data-dir")?.into(),
            log_blocks: default("--log-blocks", "256").parse()?,
        };
        ensure!(
            ["reference", "retained", "parallel"].contains(&result.collector.as_str()),
            "invalid collector"
        );
        ensure!(
            ["alias", "distinct"].contains(&result.shape.as_str()),
            "invalid shape"
        );
        ensure!(
            ["natural", "full"].contains(&result.scheduling.as_str()),
            "invalid scheduling"
        );
        ensure!(
            ["quiescent", "mutating"].contains(&result.mode.as_str()),
            "invalid mode"
        );
        ensure!(
            result.nodes >= 2 && result.nodes < i32::MAX,
            "nodes must be in 2..i32::MAX"
        );
        ensure!(
            result.commits <= (i32::MAX - 84) as u32,
            "commits would overflow root scalar"
        );
        ensure!(
            result.trial > 0 && result.log_blocks > 0,
            "trial/log-blocks must be positive"
        );
        ensure!(
            result.data_dir.is_dir(),
            "data-dir must already be an existing dedicated directory"
        );
        Ok(result)
    }
    fn collector(&self) -> Collector {
        match self.collector.as_str() {
            "reference" => Collector::Reference,
            "retained" => Collector::RetainedGraph,
            "parallel" => Collector::ParallelSnapshot,
            _ => unreachable!(),
        }
    }
}

fn module(engine: &Engine, args: &Args) -> Result<Module> {
    let build = if args.shape == "alias" {
        r#"
      (local.set $tail (tstruct.new $N (i32.const 7) (tglobal.get $root)))
      (tstruct.set $N 1 (tref.cast_write (tglobal.get $root)) (local.get $tail))"#
    } else {
        r#"
      (local.set $tail (tglobal.get $root))
      (local.set $i (i32.const 1))
      (loop $build
        (local.set $tail (tstruct.new $N (local.get $i) (local.get $tail)))
        (tarray.set $A (tref.cast_write (tglobal.get $array)) (local.get $i) (local.get $tail))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br_if $build (i32.lt_u (local.get $i) (local.get $length))))
      (tstruct.set $N 1 (tref.cast_write (tglobal.get $root)) (local.get $tail))"#
    };
    let walk_limit = if args.shape == "alias" {
        3
    } else {
        args.nodes + 1
    };
    let indexed_check = if args.shape == "distinct" {
        r#"
          (if (i32.eqz (local.get $i))
            (then (if (i32.eqz (tref.eq (local.get $node) (tglobal.get $root))) (then unreachable)))
            (else
              (if (i32.ne (tstruct.get $N 0 (tref.cast_read (local.get $node))) (local.get $i)) (then unreachable))
              (if (i32.eqz (tref.eq
                (tstruct.get $N 1 (tref.cast_read (local.get $node)))
                (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.sub (local.get $i) (i32.const 1)))))
                (then unreachable))))
          (if (i32.eqz (tref.eq
            (tstruct.get $N 1 (tref.cast_read (tglobal.get $root)))
            (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.sub (tarray.len (tglobal.get $array)) (i32.const 1)))))
            (then unreachable))
        "#
    } else {
        ""
    };
    Ok(Module::new(
        engine,
        format!(
            r#"(module
      (rec (type $N (tstruct (field (mut i32)) (field (mut (tref null $N)))))
           (type $A (tarray (mut (tref null $N)))))
      (pglobal $root (mut (tref null $N)) (tref.null $N))
      (pglobal $array (mut (tref null $A)) (tref.null $A))
      (pglobal $garbage (mut (tref null $N)) (tref.null $N))
      (tfunc (export "seed") (param $length i32) (local $tail (tref null $N)) (local $i i32)
        (tglobal.set $root (tstruct.new $N (i32.const 84) (tref.null $N)))
        (tglobal.set $array (tarray.new $A (tglobal.get $root) (local.get $length)))
        {build})
      (tfunc (export "churn")
        (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (i32.const 84))
        (tglobal.set $garbage (tstruct.new $N (i32.const 999) (tglobal.get $root))))
      (tfunc (export "clear_garbage") (tglobal.set $garbage (tref.null $N)))
      (tfunc (export "increment")
        (tstruct.set $N 0 (tref.cast_write (tglobal.get $root))
          (i32.add (tstruct.get $N 0 (tref.cast_read (tglobal.get $root))) (i32.const 1))))
      (tfunc (export "check") (result i32 i64 i32 i64 i32 i32)
        (local $i i32) (local $count i32) (local $aliases i32)
        (local $array_sum i64) (local $node_sum i64) (local $node (tref null $N))
        (loop $array_loop
          (local.set $node (tarray.get $A (tref.cast_read (tglobal.get $array)) (local.get $i)))
          {indexed_check}
          (local.set $array_sum (i64.add (local.get $array_sum)
            (i64.extend_i32_u (tstruct.get $N 0 (tref.cast_read (local.get $node))))))
          (local.set $aliases (i32.add (local.get $aliases) (tref.eq (local.get $node) (tglobal.get $root))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $array_loop (i32.lt_u (local.get $i) (tarray.len (tglobal.get $array)))))
        (local.set $node (tglobal.get $root))
        (loop $walk
          (local.set $node_sum (i64.add (local.get $node_sum)
            (i64.extend_i32_u (tstruct.get $N 0 (tref.cast_read (local.get $node))))))
          (local.set $count (i32.add (local.get $count) (i32.const 1)))
          (local.set $node (tstruct.get $N 1 (tref.cast_read (local.get $node))))
          (br_if $walk (i32.and (i32.lt_u (local.get $count) (i32.const {walk_limit}))
            (i32.eqz (tref.eq (local.get $node) (tglobal.get $root))))))
        (tstruct.get $N 0 (tref.cast_read (tglobal.get $root)))
        (local.get $array_sum) (local.get $count) (local.get $node_sum)
        (local.get $aliases) (tref.eq (local.get $node) (tglobal.get $root))))"#
        ),
    )?)
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Check {
    scalar: i32,
    array_checksum: i64,
    node_count: i32,
    node_checksum: i64,
    root_aliases: i32,
    cycle_closed: i32,
}
fn expected(args: &Args, commits: u32) -> Check {
    let scalar = 84 + commits as i32;
    let n = i64::from(args.nodes);
    if args.shape == "alias" {
        Check {
            scalar,
            array_checksum: n * i64::from(scalar),
            node_count: 2,
            node_checksum: i64::from(scalar) + 7,
            root_aliases: args.nodes,
            cycle_closed: 1,
        }
    } else {
        let checksum = i64::from(scalar) + n * (n - 1) / 2;
        Check {
            scalar,
            array_checksum: checksum,
            node_count: args.nodes,
            node_checksum: checksum,
            root_aliases: 1,
            cycle_closed: 1,
        }
    }
}
fn verify(store: &mut Store<()>, instance: &Instance, expected: &Check) -> Result<Check> {
    let (scalar, array_checksum, node_count, node_checksum, root_aliases, cycle_closed) = instance
        .get_typed_func::<(), (i32, i64, i32, i64, i32, i32)>(&mut *store, "check")?
        .call(store, ())?;
    let actual = Check {
        scalar,
        array_checksum,
        node_count,
        node_checksum,
        root_aliases,
        cycle_closed,
    };
    ensure!(
        &actual == expected,
        "graph mismatch: expected {expected:?}, observed {actual:?}"
    );
    Ok(actual)
}

#[derive(Serialize)]
struct Process {
    user_ns: u128,
    sys_ns: u128,
    lifetime_maxrss_kib: i64,
    vmrss_bytes: Option<u64>,
    lifetime_vmhwm_bytes: Option<u64>,
}
fn process() -> Result<Process> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: getrusage initializes this correctly sized output on success.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        bail!("getrusage failed: {}", std::io::Error::last_os_error());
    }
    let usage = unsafe { usage.assume_init() };
    let ns = |t: libc::timeval| t.tv_sec as u128 * 1_000_000_000 + t.tv_usec as u128 * 1000;
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let bytes = |key: &str| {
        status
            .lines()
            .find(|line| line.starts_with(key))
            .and_then(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
            .and_then(|kib| kib.checked_mul(1024))
    };
    Ok(Process {
        user_ns: ns(usage.ru_utime),
        sys_ns: ns(usage.ru_stime),
        lifetime_maxrss_kib: usage.ru_maxrss,
        vmrss_bytes: bytes("VmRSS:"),
        lifetime_vmhwm_bytes: bytes("VmHWM:"),
    })
}
fn cpu_delta(before: &Process, after: &Process) -> Value {
    json!({"user_ns": after.user_ns - before.user_ns, "sys_ns": after.sys_ns - before.sys_ns})
}
#[derive(Default, Serialize)]
struct Windows {
    count: u64,
    total_ns: u128,
    max_ns: u128,
}
impl Windows {
    fn add(&mut self, ns: u128) {
        self.count += 1;
        self.total_ns += ns;
        self.max_ns = self.max_ns.max(ns);
    }
}
fn latency(samples: &mut [u128]) -> Value {
    if samples.is_empty() {
        return json!({"count": 0, "total_ns": 0, "p50_ns": null, "p95_ns": null, "max_ns": null});
    }
    samples.sort_unstable();
    json!({"count": samples.len(), "total_ns": samples.iter().sum::<u128>(),
        "p50_ns": samples[(50 * samples.len()).div_ceil(100) - 1],
        "p95_ns": samples[(95 * samples.len()).div_ceil(100) - 1], "max_ns": samples.last()})
}
fn profile(
    path: &Path,
    collector: Collector,
    mode: TransactionStorageMode,
) -> TransactionComponentConfig {
    let mut config = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: path.join("memory"),
        log_path: path.join("log"),
        mode,
    });
    config.persistent_collector = collector;
    config
}
fn counters(totals: &mut BTreeMap<&'static str, u64>, r: &GcReport) {
    for (name, amount) in [
        ("slices", r.slices),
        ("durable_batches", r.durable_batches),
        ("metadata_payload_bytes", r.durable_metadata_bytes),
        ("copied_objects", r.copied_objects),
        ("copied_record_bytes", r.copied_bytes),
        ("control_retired_bytes", r.control_retired_bytes),
        ("control_forget_batches", r.control_forget_batches),
        ("control_encoded_bytes", r.control_capture_encoded_bytes),
        ("control_encoded_records", r.control_capture_encoded_records),
        ("source_preparation_bytes", r.source_preparation_bytes),
        ("source_preparation_work", r.source_preparation_work),
        ("root_inventories", r.root_inventories),
        ("root_handles", r.root_handles),
        ("root_enumeration_ns", r.root_enumeration_nanos),
        ("closing_retries", r.closing_retries),
        ("retained_close_ns", r.retained_close_nanos),
        ("resident_cleanup_ns", r.resident_cleanup_nanos),
        ("whole_dead_ns", r.whole_dead_nanos),
        ("mixed_clean_ns", r.mixed_clean_nanos),
        ("control_prepare_ns", r.control_prepare_nanos),
        (
            "control_prepare_unbounded_calls",
            r.control_prepare_unbounded_calls,
        ),
        (
            "control_prepare_unbounded_ns",
            r.control_prepare_unbounded_nanos,
        ),
        ("control_finalize_ns", r.control_finalize_nanos),
        ("control_retire_ns", r.control_retire_nanos),
        ("forget_control_ns", r.forget_control_nanos),
        (
            "control_capture_synchronous_ns",
            r.control_capture_synchronous_nanos,
        ),
        ("reclaimed_chunk_entries", r.reclaimed_chunks.len() as u64),
    ] {
        *totals.entry(name).or_default() += amount;
    }
}

fn main() -> Result<()> {
    let args = Args::parse()?;
    ensure!(
        args.collector().is_available(),
        "selected collector is unavailable"
    );
    let mut engine_config = Config::new();
    engine_config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&engine_config)?;
    let module = module(&engine, &args)?; // Compilation is outside every GC/transaction measurement.
    let directory = tempfile::Builder::new()
        .prefix("gc-compare-")
        .tempdir_in(&args.data_dir)?;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(
            directory.path(),
            args.collector(),
            TransactionStorageMode::Create {
                log_blocks: args.log_blocks,
            },
        ),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, args.nodes)?;
    let churn = instance.get_typed_func::<(), ()>(&mut store, "churn")?;
    for _ in 0..8 {
        churn.call(&mut store, ())?;
    }
    instance
        .get_typed_func::<(), ()>(&mut store, "clear_garbage")?
        .call(&mut store, ())?;
    let before = verify(&mut store, &instance, &expected(&args, 0))?;
    let increment = instance.get_typed_func::<(), ()>(&mut store, "increment")?;
    let mut config = GcConfig::default();
    if args.scheduling == "natural" {
        config.slice_bytes = 4096;
        config.slice_work = 128;
        if args.collector != "reference" {
            config.interleave_transactions = true;
            config.max_slices = Some(1);
        }
    }
    let wanted = if args.mode == "mutating" {
        args.commits
    } else {
        0
    };
    let mut done = 0;
    let mut during_latencies = Vec::new();
    let mut after_latencies = Vec::new();
    let mut totals = BTreeMap::new();
    let mut windows = Windows::default();
    let mut window_start = None;
    let mut calls = 0u64;
    let mut open_returns = 0u64;
    let mut gc_api_ns = 0u128;
    let mut max_call_ns = 0;
    let mut peak_call_details = Value::Null;
    let mut first_call_ns = None;
    let process_before = process()?;
    let matched_start = Instant::now();
    let (final_report, gc_finished) = loop {
        let started = Instant::now();
        let report = store.transaction_persistent_gc(config)?;
        let finished = Instant::now();
        let ns = finished.duration_since(started).as_nanos();
        if calls == 0 {
            first_call_ns = Some(ns);
        }
        window_start.get_or_insert(started);
        calls += 1;
        gc_api_ns += ns;
        if ns > max_call_ns {
            max_call_ns = ns;
            let mut phases = BTreeMap::new();
            counters(&mut phases, &report);
            peak_call_details = json!({"call": calls, "duration_ns": ns,
                "transactions_allowed": report.transactions_allowed, "complete": report.complete,
                "marked_objects": report.marked_objects, "counters": phases});
        }
        open_returns += u64::from(report.transactions_allowed);
        if !report.transactions_allowed {
            window_start.get_or_insert(started);
        } else if let Some(start) = window_start.take() {
            windows.add(finished.duration_since(start).as_nanos());
        }
        counters(&mut totals, &report);
        if report.complete {
            ensure!(
                report.transactions_allowed,
                "completed collector kept admission closed"
            );
            break (report, finished);
        }
        ensure!(calls < 10_000_000, "GC exceeded driver poll limit");
        if report.transactions_allowed && done < wanted {
            let start = Instant::now();
            increment.call(&mut store, ())?;
            during_latencies.push(start.elapsed().as_nanos());
            done += 1;
        }
        if report.slices == 0 {
            std::thread::yield_now();
        }
    };
    ensure!(
        windows.max_ns >= max_call_ns && windows.total_ns >= gc_api_ns,
        "unavailable windows omitted GC API time"
    );
    let process_after_gc = process()?;
    let during = done;
    while done < wanted {
        let start = Instant::now();
        increment.call(&mut store, ())?;
        after_latencies.push(start.elapsed().as_nanos());
        done += 1;
    }
    let matched_ns = matched_start.elapsed().as_nanos();
    let process_after_matched = process()?;
    let final_expected = expected(&args, wanted);
    let after = verify(&mut store, &instance, &final_expected)?;
    let graph_live = before.node_count as u64 + 1;
    // With concurrent offset publications, F conservatively retains republished
    // records. This workload allocates no objects during the timed interval:
    // only its eight setup garbage identities can be retained in addition.
    let conservative = cfg!(feature = "offsets") && config.interleave_transactions && during > 0;
    let marked_upper = graph_live + if conservative { 8 } else { 0 };
    ensure!(
        (graph_live..=marked_upper).contains(&final_report.marked_objects),
        "marked count {} outside fixture bounds {graph_live}..={marked_upper}",
        final_report.marked_objects
    );
    drop(store);
    // A fresh Store/recovery, without claiming an OS-cache eviction or cold device.
    let mut reopened = Store::new(&engine, ());
    let start = Instant::now();
    reopened.configure_transaction_components(
        &module,
        &profile(
            directory.path(),
            args.collector(),
            TransactionStorageMode::Open,
        ),
    )?;
    let configure_ns = start.elapsed().as_nanos();
    let instantiate = Instant::now();
    let instance = Instance::new(&mut reopened, &module, &[])?;
    let instantiate_ns = instantiate.elapsed().as_nanos();
    let recovery_and_instance_ns = start.elapsed().as_nanos();
    let reopened_check = verify(&mut reopened, &instance, &final_expected)?;
    let precision_check = if final_report.marked_objects > graph_live {
        let cleanup = reopened.transaction_persistent_gc(GcConfig::default())?;
        ensure!(
            cleanup.complete && cleanup.marked_objects == graph_live,
            "exclusive follow-up did not reclaim conservative retained identities"
        );
        verify(&mut reopened, &instance, &final_expected)?;
        Some(cleanup.marked_objects)
    } else {
        None
    };
    let mut all_latencies = during_latencies.clone();
    all_latencies.extend_from_slice(&after_latencies);
    let transactions = json!({"requested_commits": wanted, "commits_argument": args.commits, "performed_commits": done,
        "during_gc": during, "after_gc": done - during, "all": latency(&mut all_latencies),
        "during_gc_latency": latency(&mut during_latencies), "after_gc_latency": latency(&mut after_latencies)});
    let gc = json!({"wall_interval_ns": gc_finished.duration_since(matched_start).as_nanos(), "api_time_sum_ns": gc_api_ns,
        "max_public_call_ns": max_call_ns, "peak_call_details": peak_call_details,
        "first_public_call_ns": first_call_ns, "calls": calls,
        "open_admission_returns": open_returns, "closed_admission_returns": calls - open_returns,
        "application_unavailable_windows": windows, "marked_objects": final_report.marked_objects, "graph_live_objects": graph_live,
        "conservative_marked_excess": final_report.marked_objects - graph_live, "marked_fixture_upper": marked_upper,
        "counters": totals});
    let processes = json!({"before_gc": process_before, "after_gc": process_after_gc, "after_all_transactions": process_after_matched,
        "gc_interval_cpu": cpu_delta(&process_before, &process_after_gc),
        "matched_interval_cpu": cpu_delta(&process_before, &process_after_matched),
        "scope": "process-wide CPU includes driver and interleaved transactions; RSS/HWM include compilation/setup and are not a GC-exclusive peak"});
    let parameters = json!({"collector": args.collector, "shape": args.shape, "nodes_argument": args.nodes,
        "scheduling": args.scheduling, "mode": args.mode, "trial": args.trial, "log_blocks": args.log_blocks,
        "offsets": cfg!(feature = "offsets"), "mvcc": cfg!(feature = "mvcc"), "data_dir": args.data_dir,
        "moving_offsets": cfg!(feature = "moving-offsets"),
        "collector_supports_moving_objects": args.collector().supports_moving_objects(),
        "setup_root_rewrites": 8, "setup_garbage_allocations": 8,
        "interleave_transactions": config.interleave_transactions, "max_slices": config.max_slices,
        "slice_bytes": config.slice_bytes, "slice_work": config.slice_work,
        "slices_per_batch": config.slices_per_batch, "metadata_cache_bytes": config.metadata_cache_bytes, "metadata_work": config.metadata_work});
    let compiled = wasmtime::TransactionBuildComponents::compiled();
    println!(
        "{}",
        json!({"schema_version": 1, "parameters": parameters, "gc": gc,
        "compiled_components": {
            "concurrency_control": format!("{:?}", compiled.concurrency_control),
            "visibility": format!("{:?}", compiled.visibility),
            "addressing": format!("{:?}", compiled.addressing)},
        "gc_plus_all_transactions_wall_ns": matched_ns, "transactions": transactions, "process": processes,
        "outputs": {"before": before, "after": after, "reopened": reopened_check, "expected_final": final_expected},
        "reopen": {"configure_ns": configure_ns, "instantiate_ns": instantiate_ns, "combined_ns": recovery_and_instance_ns,
            "scope": "fresh Store; same precompiled Engine/Module; OS/device caches not evicted", "exclusive_precision_check_marked": precision_check},
        "storage_backend": "common FileBacked storage on caller-selected filesystem; fsdax when mounted there; not raw DaxPmem",
        "source_preparation_counter_coverage": if args.collector == "parallel" { "unavailable: worker preparation totals are not exported; zero is not zero reads" } else { "native adapter preparation accounting" },
        "counter_scope": "reported payload/control/record counters; no device-traffic or persistence-latency attribution"})
    );
    Ok(())
}
