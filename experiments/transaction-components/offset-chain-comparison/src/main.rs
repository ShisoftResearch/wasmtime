use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path, path::PathBuf, time::Instant};
use wasmtime::{
    Config, Engine, Instance, Module, OptLevel, OwnedTransactionAnyRef, RootScope, Store,
    TransactionAddressingMode, TransactionAnyRef, TransactionBuildComponents,
    TransactionComponentConfig, TransactionPersistentCollector, TransactionPersistentGcConfig,
    TransactionStorageConfig, TransactionStorageMode,
};

#[cfg(all(feature = "offset", feature = "table"))]
compile_error!(
    "select exactly one addressing feature: offset or table (use --no-default-features for table)"
);
#[cfg(not(any(feature = "offset", feature = "table")))]
compile_error!("select one addressing feature: offset or table");

const SCHEMA: &str = "offset-chain-comparison-v1";
const INITIAL: i64 = 7;

#[derive(Serialize)]
struct Args {
    data_dir: PathBuf,
    parents: i32,
    updates: u32,
    reads: u32,
    repeat_reads: i32,
    trial: u32,
    phase: String,
    log_blocks: u32,
    padding_fields: u32,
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
                    "parents",
                    "updates",
                    "reads",
                    "repeat-reads",
                    "trial",
                    "phase",
                    "log-blocks",
                    "padding-fields",
                    "label"
                ]
                .iter()
                .any(|name| key == format!("--{name}")),
                "unknown option {key}; options take separate values; see README.md"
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
        let args = Self {
            data_dir: values
                .get("--data-dir")
                .context("required: --data-dir")?
                .into(),
            parents: get("--parents", "1").parse()?,
            updates: get("--updates", "64").parse()?,
            reads: get("--reads", "100").parse()?,
            repeat_reads: get("--repeat-reads", "10000").parse()?,
            trial: get("--trial", "1").parse()?,
            phase: get("--phase", "all"),
            log_blocks: get("--log-blocks", "512").parse()?,
            padding_fields: get("--padding-fields", "1").parse()?,
            label: get("--label", "unlabelled"),
        };
        ensure!(
            ["all", "fresh", "reopen", "gc"].contains(&args.phase.as_str()),
            "invalid phase"
        );
        ensure!(
            (0..=16384).contains(&args.parents),
            "parents must be in 0..=16384"
        );
        ensure!(args.padding_fields <= 64, "padding-fields must be <=64");
        ensure!(
            args.updates <= 1_000_000 && args.reads <= 1_000_000,
            "updates/reads must be <=1000000"
        );
        ensure!(
            (0..=10_000_000).contains(&args.repeat_reads),
            "repeat-reads must be in 0..=10000000"
        );
        ensure!(
            args.log_blocks > 0 && args.trial > 0,
            "log-blocks/trial must be positive"
        );
        Ok(args)
    }

    fn value(&self) -> i64 {
        INITIAL + i64::from(self.updates)
    }
}

fn ns(start: Instant) -> u64 {
    start
        .elapsed()
        .as_nanos()
        .try_into()
        .expect("duration exceeds u64 nanoseconds")
}

// Deterministic source generation; neither revision nor visibility affects WAT.
fn wat(padding: u32) -> String {
    let mut fields = String::new();
    let mut values = String::new();
    let mut checks = String::new();
    for k in 0..padding {
        fields.push_str(" (field i64)");
        let value = format!(
            "(i64.add (i64.mul (i64.extend_i32_u (local.get $i)) (i64.const 257)) (i64.const {}))",
            1000 + k
        );
        values.push_str(&value);
        checks.push_str(&format!(
            "(if (i64.ne (tstruct.get $Parent {} (tref.cast_read (local.get $p))) {value}) (then unreachable))\n\
             (local.set $padding_sum (i64.add (local.get $padding_sum) (tstruct.get $Parent {} (tref.cast_read (local.get $p)))))\n",
            k + 1, k + 1
        ));
    }
    let distinct = if padding == 0 {
        r#"(local.set $j (i32.const 0))
        (block $distinct_done (loop $distinct
          (br_if $distinct_done (i32.ge_u (local.get $j) (local.get $i)))
          (if (tref.eq (local.get $p) (tarray.get $Parents
            (tref.cast_read (tglobal.get $parents)) (local.get $j))) (then unreachable))
          (local.set $j (i32.add (local.get $j) (i32.const 1)))
          (br $distinct)))"#
    } else {
        ""
    };
    include_str!("../fixtures/graph.wat")
        .replace("@PADDING_FIELDS@", &fields)
        .replace("@PADDING_VALUES@", &values)
        .replace("@PADDING_CHECKS@", &checks)
        .replace("@DISTINCT_CHECKS@", distinct)
}

fn fnv64(bytes: &[u8]) -> String {
    let hash = bytes.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    });
    format!("{hash:016x}")
}

fn latency(samples: Vec<u64>, wall_ns: u64) -> Value {
    let mut sorted = samples.clone();
    sorted.sort_unstable();
    let count = sorted.len();
    let quantile = |percent: usize| -> Option<u64> {
        (count > 0).then(|| sorted[(count * percent).div_ceil(100) - 1])
    };
    json!({"count": count, "total_ns": samples.iter().sum::<u64>(),
        "wall_loop_ns": wall_ns, "latency_ns": samples,
        "p50_ns": quantile(50), "p95_ns": quantile(95), "max_ns": sorted.last()})
}

fn no_automatic_gc(store: &Store<()>) -> Result<Value> {
    let s = store.transaction_persistent_gc_status();
    ensure!(
        !s.enabled && s.maintenance_calls == 0 && s.completed_cycles == 0 && s.last_error.is_none(),
        "automatic GC changed benchmark timing: {s:?}"
    );
    Ok(
        json!({"enabled": s.enabled, "maintenance_calls": s.maintenance_calls,
        "completed_cycles": s.completed_cycles, "deferred_calls": s.deferred_calls,
        "last_error": s.last_error}),
    )
}

struct Session {
    store: Store<()>,
    instance: Instance,
}

fn open(engine: &Engine, module: &Module, args: &Args, create: bool) -> Result<(Session, Value)> {
    let all = Instant::now();
    let mut store = Store::new(engine, ());
    let mut config = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: args.data_dir.join("memory"),
        log_path: args.data_dir.join("log"),
        mode: if create {
            TransactionStorageMode::Create {
                log_blocks: args.log_blocks,
            }
        } else {
            TransactionStorageMode::Open
        },
    });
    config.persistent_collector = TransactionPersistentCollector::RetainedGraph;
    config.automatic_gc = None;
    let start = Instant::now();
    store.configure_transaction_components(module, &config)?;
    let configure_ns = ns(start);
    // Explicit on EVERY Store, including both reopen paths.
    store.set_transaction_persistent_gc_schedule(None)?;
    let status = no_automatic_gc(&store)?;
    let start = Instant::now();
    let instance = Instance::new(&mut store, module, &[])?;
    let instantiate_ns = ns(start);
    Ok((
        Session { store, instance },
        json!({"configure_ns": configure_ns,
        "instantiate_ns": instantiate_ns, "store_open_total_ns": ns(all),
        "automatic_gc": status, "reuse_compiled_engine_module": true,
        "os_cache_evicted": false}),
    ))
}

fn verify(s: &mut Session, args: &Args, value: i64, stage: &str) -> Result<Value> {
    let check = s
        .instance
        .get_typed_func::<(i32, i64), (i64, i64)>(&mut s.store, "verify")?;
    let start = Instant::now();
    let (sum, padding_sum) = check.call(&mut s.store, (args.parents, value))?;
    let duration = ns(start);
    let n = i64::from(args.parents);
    let p = i64::from(args.padding_fields);
    let expected_padding = p * 257 * n * (n - 1) / 2 + n * (1000 * p + p * (p - 1) / 2);
    ensure!(
        sum == (n + 1) * value && padding_sum == expected_padding,
        "full graph checksum mismatch at {stage}"
    );
    Ok(json!({"stage": stage, "duration_ns": duration, "ok": true,
        "expected_child_value": value, "observed_child_and_alias_checksum": sum,
        "expected_child_and_alias_checksum": (n + 1) * value,
        "padding_checksum": padding_sum, "expected_padding_checksum": expected_padding,
        "array_length": args.parents, "checked_parent_child_aliases": args.parents,
        "distinct_parents": true, "all_fields_checked": true, "live_objects": n + 2}))
}

fn warmup(s: &mut Session, args: &Args) -> Result<u64> {
    let child = s
        .instance
        .get_typed_func::<(), i64>(&mut s.store, "read_child")?;
    let repeat = s
        .instance
        .get_typed_func::<i32, i64>(&mut s.store, "repeat_child")?;
    let repeat_precast = s
        .instance
        .get_typed_func::<i32, i64>(&mut s.store, "repeat_child_precast")?;
    let alias = s
        .instance
        .get_typed_func::<i32, i64>(&mut s.store, "read_alias")?;
    let repeat_alias = s
        .instance
        .get_typed_func::<i32, i64>(&mut s.store, "repeat_alias")?;
    let start = Instant::now();
    ensure!(child.call(&mut s.store, ())? == INITIAL, "warmup child");
    ensure!(repeat.call(&mut s.store, 1)? == INITIAL, "warmup repeat");
    ensure!(
        repeat_precast.call(&mut s.store, 1)? == INITIAL,
        "warmup precast repeat"
    );
    if args.parents > 0 {
        ensure!(alias.call(&mut s.store, 0)? == INITIAL, "warmup alias");
        ensure!(
            repeat_alias.call(&mut s.store, 1)? == INITIAL,
            "warmup repeat alias"
        );
    }
    Ok(ns(start))
}

fn capture(s: &mut Session, args: &Args) -> Result<Option<OwnedTransactionAnyRef>> {
    if args.parents == 0 {
        return Ok(None);
    }
    let mut scope = RootScope::new(&mut s.store);
    let reference = s
        .instance
        .get_typed_func::<(), Option<TransactionAnyRef>>(&mut scope, "capture_parent")?
        .call(&mut scope, ())?
        .context("null parent alias")?;
    Ok(Some(reference.to_owned_rooted(&mut scope)?))
}

fn writes(s: &mut Session, args: &Args) -> Result<Value> {
    let update = s
        .instance
        .get_typed_func::<(), i64>(&mut s.store, "update")?;
    let mut samples = Vec::with_capacity(args.updates as usize);
    let io_before = proc_io();
    let all = Instant::now();
    for i in 0..args.updates {
        let start = Instant::now();
        let actual = update.call(&mut s.store, ())?;
        let elapsed = ns(start);
        samples.push(elapsed);
        ensure!(
            actual == INITIAL + i64::from(i) + 1,
            "write {i} returned wrong value"
        );
    }
    let wall = ns(all);
    let io_after = proc_io();
    Ok(
        json!({"native_calls": latency(samples, wall), "commits": args.updates,
        "expected_final_value": args.value(), "proc_self_io_delta": io_delta(&io_before, &io_after),
        "automatic_gc": no_automatic_gc(&s.store)?}),
    )
}

fn reads(s: &mut Session, args: &Args, host: Option<&OwnedTransactionAnyRef>) -> Result<Value> {
    let child = s
        .instance
        .get_typed_func::<(), i64>(&mut s.store, "read_child")?;
    let alias = s
        .instance
        .get_typed_func::<i32, i64>(&mut s.store, "read_alias")?;
    let repeat_child = s
        .instance
        .get_typed_func::<i32, i64>(&mut s.store, "repeat_child")?;
    let repeat_precast = s
        .instance
        .get_typed_func::<i32, i64>(&mut s.store, "repeat_child_precast")?;
    let repeat_alias = s
        .instance
        .get_typed_func::<i32, i64>(&mut s.store, "repeat_alias")?;
    // Include all read-phase effects, including mutable forwarding-cache work.
    // Process accounting is sampled outside every native-call/loop clock.
    let io_before = proc_io();
    // The first persistent parent path is touched BEFORE host-alias reads,
    // steady-state loops, repeat calls, or the post-write/reopen graph oracle.
    let first_alias = if args.parents > 0 {
        let start = Instant::now();
        let value = alias.call(&mut s.store, 0)?;
        let elapsed = ns(start);
        ensure!(value == args.value(), "first alias value");
        json!({"duration_ns": elapsed, "checksum": value, "index": 0})
    } else {
        Value::Null
    };
    let host_alias = if let Some(host) = host {
        let mut scope = RootScope::new(&mut s.store);
        let reference = host.to_rooted(&mut scope)?;
        let read = s
            .instance
            .get_typed_func::<Option<TransactionAnyRef>, i64>(&mut scope, "read_host_alias")?;
        let start = Instant::now();
        let value = read.call(&mut scope, Some(reference))?;
        let elapsed = ns(start);
        ensure!(
            value == args.value(),
            "old host alias did not see latest committed value"
        );
        let same = s
            .instance
            .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut scope, "verify_host_alias")?
            .call(&mut scope, Some(reference))?;
        ensure!(same == 1, "old host alias identity mismatch");
        json!({"duration_ns": elapsed, "checksum": value, "identity_and_child_alias_ok": true,
            "captured_before_updates": true, "root_conversion_outside_timer": true})
    } else {
        Value::Null
    };
    let mut alias_samples = Vec::with_capacity(args.reads as usize);
    let all = Instant::now();
    if args.parents > 0 {
        for i in 0..args.reads {
            let index = (i % args.parents as u32) as i32;
            let start = Instant::now();
            let value = alias.call(&mut s.store, index)?;
            let elapsed = ns(start);
            alias_samples.push(elapsed);
            ensure!(value == args.value(), "per-transaction alias read");
        }
    }
    let alias_wall = ns(all);
    let mut child_samples = Vec::with_capacity(args.reads as usize);
    let all = Instant::now();
    for _ in 0..args.reads {
        let start = Instant::now();
        let value = child.call(&mut s.store, ())?;
        let elapsed = ns(start);
        child_samples.push(elapsed);
        ensure!(value == args.value(), "per-transaction direct read");
    }
    let child_wall = ns(all);
    let n = i64::from(args.repeat_reads);
    let expected = n * args.value() + n * (n - 1) / 2;
    let mut repeat = json!({"iterations_per_transaction": args.repeat_reads,
        "expected_checksum": expected, "alias": null, "child": null, "child_precast": null});
    if args.repeat_reads > 0 {
        if args.parents > 0 {
            let start = Instant::now();
            let checksum = repeat_alias.call(&mut s.store, args.repeat_reads)?;
            let elapsed = ns(start);
            ensure!(checksum == expected, "repeat alias checksum");
            repeat["alias"] = json!({"duration_ns": elapsed, "checksum": checksum});
        }
        let start = Instant::now();
        let checksum = repeat_child.call(&mut s.store, args.repeat_reads)?;
        let elapsed = ns(start);
        ensure!(checksum == expected, "repeat child checksum");
        repeat["child"] = json!({"duration_ns": elapsed, "checksum": checksum});
        let start = Instant::now();
        let checksum = repeat_precast.call(&mut s.store, args.repeat_reads)?;
        let elapsed = ns(start);
        ensure!(checksum == expected, "repeat precast child checksum");
        repeat["child_precast"] = json!({"duration_ns": elapsed, "checksum": checksum});
    }
    let io_after = proc_io();
    // A seeded object with no updates has one published version. Reuse the
    // existing direct-child sample; this adds neither a call nor a new raw ref.
    let zero_history_repeat_child = if args.updates == 0 {
        repeat["child"].clone()
    } else {
        Value::Null
    };
    Ok(
        json!({"snapshot": "current snapshot in a fresh transaction per native call",
        "first_alias": first_alias, "old_host_alias": host_alias,
        "alias_per_transaction": latency(alias_samples, alias_wall),
        "child_per_transaction": latency(child_samples, child_wall),
        "repeat_in_one_transaction": repeat,
        "zero_history_repeat_child": zero_history_repeat_child,
        "proc_self_io_delta": io_delta(&io_before, &io_after),
        "automatic_gc": no_automatic_gc(&s.store)?}),
    )
}

fn proc_io() -> Option<BTreeMap<String, u64>> {
    let text = fs::read_to_string("/proc/self/io").ok()?;
    let mut counters = BTreeMap::new();
    for line in text.lines() {
        let (key, value) = line.split_once(':')?;
        if ["write_bytes", "wchar", "syscw", "cancelled_write_bytes"].contains(&key) {
            counters.insert(key.into(), value.trim().parse().ok()?);
        }
    }
    Some(counters)
}

fn proc_memory() -> Option<BTreeMap<String, u64>> {
    let text = fs::read_to_string("/proc/self/status").ok()?;
    let mut bytes = BTreeMap::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if ["VmRSS", "RssAnon", "RssFile"].contains(&key) {
            let mut parts = value.split_whitespace();
            let kib: u64 = parts.next()?.parse().ok()?;
            if parts.next()? != "kB" {
                return None;
            }
            bytes.insert(key.into(), kib.checked_mul(1024)?);
        }
    }
    (bytes.len() == 3).then_some(bytes)
}

fn io_delta(
    before: &Option<BTreeMap<String, u64>>,
    after: &Option<BTreeMap<String, u64>>,
) -> Value {
    match (before, after) {
        (Some(b), Some(a)) => json!(
            a.iter()
                .filter_map(|(k, v)| b
                    .get(k)
                    .map(|old| (k.clone(), i128::from(*v) - i128::from(*old))))
                .collect::<BTreeMap<_, _>>()
        ),
        _ => Value::Null,
    }
}

fn storage(path: &Path) -> Result<Value> {
    fn walk(base: &Path, path: &Path, files: &mut BTreeMap<String, u64>) -> Result<()> {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                walk(base, &entry.path(), files)?;
            } else if kind.is_file() {
                files.insert(
                    entry
                        .path()
                        .strip_prefix(base)?
                        .to_string_lossy()
                        .into_owned(),
                    entry.metadata()?.len(),
                );
            } else {
                anyhow::bail!(
                    "unexpected nonregular storage entry {}",
                    entry.path().display()
                );
            }
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    walk(path, path, &mut files)?;
    Ok(
        json!({"storage_file_bytes_logical": files.values().sum::<u64>(), "files_logical_bytes": files}),
    )
}

fn gc(s: &mut Session, args: &Args) -> Result<Value> {
    let config = TransactionPersistentGcConfig {
        interleave_transactions: false,
        slice_bytes: 65536,
        slice_work: 1024,
        slices_per_batch: 8,
        metadata_cache_bytes: None,
        metadata_work: 16384,
        max_slices: None,
    };
    let before = proc_io();
    let mut calls = Vec::new();
    let mut totals = BTreeMap::<&str, u64>::new();
    let all = Instant::now();
    let final_report = loop {
        let start = Instant::now();
        let r = s.store.transaction_persistent_gc(config)?;
        calls.push(ns(start));
        for (name, value) in [
            ("slices", r.slices),
            ("durable_batches", r.durable_batches),
            ("durable_metadata_payload_bytes", r.durable_metadata_bytes),
            ("copied_objects", r.copied_objects),
            ("copied_record_bytes", r.copied_bytes),
            ("control_retired_bytes", r.control_retired_bytes),
            ("control_encoded_bytes", r.control_capture_encoded_bytes),
            ("source_preparation_bytes", r.source_preparation_bytes),
            ("source_preparation_work", r.source_preparation_work),
        ] {
            *totals.entry(name).or_default() += value;
        }
        if r.complete {
            break r;
        }
        ensure!(calls.len() < 100000, "GC exceeded completion-call limit");
    };
    let wall = ns(all);
    let after = proc_io();
    ensure!(
        final_report.transactions_allowed,
        "completed GC kept admission closed"
    );
    ensure!(
        final_report.marked_objects == args.parents as u64 + 2,
        "GC marked-object oracle mismatch"
    );
    Ok(
        json!({"native_calls": latency(calls, wall), "complete": true,
        "marked_objects": final_report.marked_objects, "epoch": final_report.epoch,
        "transactions_allowed": final_report.transactions_allowed, "counters": totals,
        "proc_self_io_delta": io_delta(&before, &after), "host_roots_released": true,
        "config": {"interleave_transactions": false, "slice_bytes": 65536, "slice_work": 1024,
            "slices_per_batch": 8, "metadata_cache_bytes": null, "metadata_work": 16384, "max_slices": null}}),
    )
}

fn run() -> Result<Value> {
    let args = Args::parse()?;
    let build = TransactionBuildComponents::compiled();
    let expected_addressing = if cfg!(feature = "offset") {
        TransactionAddressingMode::PersistentOffset
    } else {
        TransactionAddressingMode::ObjectTable
    };
    ensure!(
        build.addressing == expected_addressing,
        "harness addressing feature expects {expected_addressing:?}, linked runtime provides {:?}",
        build.addressing
    );
    let addressing = match build.addressing {
        TransactionAddressingMode::PersistentOffset => "offset",
        TransactionAddressingMode::ObjectTable => "table",
    };
    let host_before = fs::read_to_string("/proc/loadavg").ok();
    let cpu_affinity = fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("Cpus_allowed_list:"))
                .map(str::to_owned)
        });
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .retain_wasm_bytecode(true)
        .collector(wasmtime::Collector::Copying)
        .cranelift_opt_level(OptLevel::Speed);
    let start = Instant::now();
    let engine = Engine::new(&config)?;
    let engine_ns = ns(start);
    let source = wat(args.padding_fields);
    let start = Instant::now();
    let module = Module::new(&engine, &source)?;
    let module_compile_ns = ns(start);
    let create = ["all", "fresh"].contains(&args.phase.as_str());
    if create {
        fs::create_dir_all(&args.data_dir)?;
        ensure!(
            fs::read_dir(&args.data_dir)?.next().is_none(),
            "fresh/all requires an empty data-dir"
        );
    } else {
        ensure!(
            args.data_dir.join("log").is_file(),
            "reopen/gc requires existing storage"
        );
    }
    let (mut s, initial_open) = open(&engine, &module, &args, create)?;
    let mut setup = json!({"engine_ns": engine_ns, "module_compile_ns": module_compile_ns,
        "initial_open": initial_open, "seed_ns": null, "warmup_read_exports_ns": null,
        "close_before_reopen_ns": null, "pre_gc_reopen": null, "post_gc_reopen": null});
    let mut validation = Vec::new();
    let mut files = BTreeMap::new();
    let mut memory = BTreeMap::new();
    let mut write_metrics = Value::Null;
    let first_reads;
    if create {
        let seed = s.instance.get_typed_func::<i32, ()>(&mut s.store, "seed")?;
        let start = Instant::now();
        seed.call(&mut s.store, args.parents)?;
        setup["seed_ns"] = json!(ns(start));
        setup["warmup_read_exports_ns"] = json!(warmup(&mut s, &args)?);
        validation.push(verify(&mut s, &args, INITIAL, "initialized")?);
        // Capture an unchanged parent BEFORE any measured update. Its child
        // edge is not dereferenced again until the post-history first reads.
        let old_host_alias = capture(&mut s, &args)?;
        files.insert("before_updates", storage(&args.data_dir)?);
        memory.insert("before_updates", proc_memory());
        write_metrics = writes(&mut s, &args)?;
        memory.insert("after_updates", proc_memory());
        files.insert("after_updates", storage(&args.data_dir)?);
        first_reads = reads(&mut s, &args, old_host_alias.as_ref())?;
        drop(old_host_alias); // No host aliases/snapshots retained across GC.
        validation.push(verify(
            &mut s,
            &args,
            args.value(),
            "after_updates_and_reads",
        )?);
    } else {
        memory.insert("after_initial_reopen", proc_memory());
        files.insert("after_initial_reopen", storage(&args.data_dir)?);
        first_reads = reads(&mut s, &args, None)?;
        validation.push(verify(&mut s, &args, args.value(), "reopened_before_gc")?);
    }
    let mut reopened_reads = Value::Null;
    let mut gc_metrics = Value::Null;
    if args.phase == "all" {
        let start = Instant::now();
        drop(s);
        setup["close_before_reopen_ns"] = json!(ns(start));
        let (reopened, timing) = open(&engine, &module, &args, false)?;
        s = reopened;
        setup["pre_gc_reopen"] = timing;
        memory.insert("after_pre_gc_reopen", proc_memory());
        files.insert("after_pre_gc_reopen", storage(&args.data_dir)?);
        reopened_reads = reads(&mut s, &args, None)?;
        validation.push(verify(&mut s, &args, args.value(), "reopened_before_gc")?);
    }
    if ["all", "gc"].contains(&args.phase.as_str()) {
        files.insert("before_gc", storage(&args.data_dir)?);
        gc_metrics = gc(&mut s, &args)?;
        files.insert("after_gc", storage(&args.data_dir)?);
        validation.push(verify(&mut s, &args, args.value(), "after_gc")?);
        drop(s);
        let (reopened, timing) = open(&engine, &module, &args, false)?;
        s = reopened;
        setup["post_gc_reopen"] = timing;
        validation.push(verify(&mut s, &args, args.value(), "reopened_after_gc")?);
    }
    let final_status = no_automatic_gc(&s.store)?;
    drop(s);
    files.insert("after_final_close", storage(&args.data_dir)?);
    let logical_growth = if create {
        Some(
            i128::from(
                files["after_updates"]["storage_file_bytes_logical"]
                    .as_u64()
                    .unwrap(),
            ) - i128::from(
                files["before_updates"]["storage_file_bytes_logical"]
                    .as_u64()
                    .unwrap(),
            ),
        )
    } else {
        None
    };
    let output = json!({"schema": SCHEMA, "ok": true, "args": args,
        "build": {"compiled_components": format!("{build:?}"),
            "addressing": addressing, "addressing_mode": format!("{:?}", build.addressing),
            "mvcc": cfg!(feature = "mvcc"), "concurrency_control": "transaction-cc-lockbased",
            "wasmtime_default_features": false, "persistent_collector": "RetainedGraph",
            "volatile_gc_collector": "Copying", "cranelift_opt_level": "Speed",
            "retain_wasm_bytecode": true, "debug_assertions": cfg!(debug_assertions),
            "compile_time_rustflags": option_env!("RUSTFLAGS"),
            "revision_label": args.label},
        "fixture": {"wat_fnv1a64": fnv64(source.as_bytes()), "wat_bytes": source.len(),
            "read_case": if args.updates == 0 { "seeded-single-version" } else { "post-update-alias" },
            "initial_value": INITIAL, "expected_final_value": args.value(),
            "parents": args.parents, "padding_fields": args.padding_fields,
            "persistent_root_slots": 2, "live_objects": args.parents + 2,
            "history_parameter_is_committed_updates_not_measured_chain_length": true},
        "setup": setup, "writes": write_metrics, "reads": first_reads,
        "reopened_reads": reopened_reads, "gc": gc_metrics, "validation": validation,
        "automatic_gc_final": final_status,
        "storage": {"snapshots": files, "update_logical_growth_bytes": logical_growth,
            "size_semantics": "regular-file metadata.len: logical lengths including capacity; not allocated bytes or bytes written"},
        "memory": {"snapshots": memory, "source": "/proc/self/status", "unit": "bytes",
            "semantics": "process-wide VmRSS/RssAnon/RssFile converted from Linux kB; approximate resident accounting, not exact heap or object-payload usage; sampled outside timing windows"},
        "measurement": {"clock": "std::time::Instant", "duration_unit": "ns",
            "native_call_timing": "typed guest call through transaction commit/return; excludes vector push and checksum validation",
            "wall_loop_timing": "includes native calls, clock reads, sample recording and checksum guards",
            "read_order": "first persistent alias, old host alias if present, separate alias transactions, separate direct transactions, repeat alias, repeat direct, repeat precast scalar, full oracle",
            "proc_io_semantics": "Linux process counters around writes, each reads() invocation and GC, outside call clocks; read scope includes host-alias identity checks and loop guards; unflushed mmap cache stores may yield zero deltas; writeback and delayed I/O attribution do not establish device or PMEM traffic",
            "reopen_semantics": "fresh Store with reused compiled Engine/Module and warm OS caches; no cache eviction or full-process startup timing",
            "runtime_write_byte_counter": null, "runtime_hooks": false},
        "host": {"cpus_allowed_list": cpu_affinity, "loadavg_before": host_before,
            "loadavg_after": fs::read_to_string("/proc/loadavg").ok()}});
    ensure!(
        output["validation"]
            .as_array()
            .is_some_and(|v| !v.is_empty() && v.iter().all(|x| x["ok"] == true)),
        "output oracle schema"
    );
    ensure!(
        output["fixture"]["expected_final_value"].as_i64().is_some(),
        "output numeric schema"
    );
    Ok(output)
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
