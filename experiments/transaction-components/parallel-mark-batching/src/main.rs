use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf, time::Instant};
use wasmtime::{
    Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionPersistentCollector, TransactionPersistentGcConfig, TransactionStorageConfig,
    TransactionStorageMode,
};

fn graph(shape: &str) -> Result<String> {
    ensure!(
        ["chain", "broad", "duplicate", "star"].contains(&shape),
        "unknown graph shape"
    );
    let degree = match shape {
        "chain" => "(i32.const 1)",
        "broad" => "(i32.const 8)",
        "duplicate" => "(i32.const 64)",
        "star" => {
            "(if (result i32) (i32.eqz (local.get $i)) (then (i32.sub (local.get $n) (i32.const 1))) (else (i32.const 0)))"
        }
        _ => unreachable!(),
    };
    let child = match shape {
        "chain" => "(i32.rem_u (i32.add (local.get $i) (i32.const 1)) (local.get $n))",
        "broad" => {
            "(i32.rem_u (i32.add (i32.add (i32.mul (local.get $i) (i32.const 8)) (local.get $j)) (i32.const 1)) (local.get $n))"
        }
        "duplicate" => {
            "(i32.rem_u (i32.add (i32.add (i32.mul (local.get $i) (i32.const 8)) (i32.rem_u (local.get $j) (i32.const 8))) (i32.const 1)) (local.get $n))"
        }
        "star" => "(i32.add (local.get $j) (i32.const 1))",
        _ => unreachable!(),
    };
    Ok(format!(
        r#"(module
      (rec (type $N (tstruct (field i32) (field (tref null $A))))
           (type $A (tarray (mut (tref null $N)))))
      (pglobal $root (mut (tref null $N)) (tref.null $N))
      (pglobal $catalog (mut (tref null $A)) (tref.null $A))
      (tfunc (export "seed") (param $n i32)
        (local $i i32) (local $j i32) (local $links (tref null $A))
        (tglobal.set $catalog (tarray.new $A (tref.null $N) (local.get $n)))
        (loop $nodes
          (tarray.set $A (tref.cast_write (tglobal.get $catalog)) (local.get $i)
            (tstruct.new $N (local.get $i) (tarray.new $A (tref.null $N) {degree})))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $nodes (i32.lt_u (local.get $i) (local.get $n))))
        (local.set $i (i32.const 0))
        (loop $edges
          (local.set $links (tstruct.get $N 1 (tref.cast_read
            (tarray.get $A (tref.cast_read (tglobal.get $catalog)) (local.get $i)))))
          (local.set $j (i32.const 0))
          (block $done
            (loop $fill
              (br_if $done (i32.ge_u (local.get $j) (tarray.len (local.get $links))))
              (tarray.set $A (tref.cast_write (local.get $links)) (local.get $j)
                (tarray.get $A (tref.cast_read (tglobal.get $catalog)) {child}))
              (local.set $j (i32.add (local.get $j) (i32.const 1)))
              (br $fill)))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $edges (i32.lt_u (local.get $i) (local.get $n))))
        (tglobal.set $root (tarray.get $A (tref.cast_read (tglobal.get $catalog)) (i32.const 0)))
        (tglobal.set $catalog (tref.null $A)))
      (tfunc (export "check") (param $n i32) (result i64)
        (local $catalog (tref null write $A)) (local $node (tref null $N))
        (local $links (tref null $A)) (local $target (tref null $N))
        (local $i i32) (local $j i32) (local $expected i32) (local $sum i64)
        (local.set $catalog (tref.cast_write (tarray.new $A (tref.null $N) (local.get $n))))
        (tarray.set $A (local.get $catalog) (i32.const 0) (tglobal.get $root))
        (loop $nodes
          (local.set $node (tarray.get $A (tref.cast_read (local.get $catalog)) (local.get $i)))
          (if (i32.ne (tstruct.get $N 0 (tref.cast_read (local.get $node))) (local.get $i)) (then unreachable))
          (local.set $sum (i64.add (local.get $sum) (i64.extend_i32_u (local.get $i))))
          (local.set $links (tstruct.get $N 1 (tref.cast_read (local.get $node))))
          (if (i32.ne (tarray.len (local.get $links)) {degree}) (then unreachable))
          (local.set $j (i32.const 0))
          (block $done
            (loop $edges
              (br_if $done (i32.ge_u (local.get $j) (tarray.len (local.get $links))))
              (local.set $expected {child})
              (local.set $target (tarray.get $A (tref.cast_read (local.get $links)) (local.get $j)))
              (if (i32.ne (tstruct.get $N 0 (tref.cast_read (local.get $target))) (local.get $expected)) (then unreachable))
              (if (tref.eq (tarray.get $A (tref.cast_read (local.get $catalog)) (local.get $expected)) (tref.null $N))
                (then (tarray.set $A (local.get $catalog) (local.get $expected) (local.get $target)))
                (else (if (i32.eqz (tref.eq (local.get $target)
                   (tarray.get $A (tref.cast_read (local.get $catalog)) (local.get $expected)))) (then unreachable))))
              (local.set $j (i32.add (local.get $j) (i32.const 1)))
              (br $edges)))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $nodes (i32.lt_u (local.get $i) (local.get $n))))
        (local.get $sum)))"#
    ))
}

fn profile(path: &std::path::Path, mode: TransactionStorageMode) -> TransactionComponentConfig {
    let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: path.join("memory"),
        log_path: path.join("log"),
        mode,
    });
    profile.persistent_collector = TransactionPersistentCollector::ParallelSnapshot;
    profile
}
fn verify(store: &mut Store<()>, instance: &Instance, n: i32) -> Result<i64> {
    let sum = instance
        .get_typed_func::<i32, i64>(&mut *store, "check")?
        .call(store, n)?;
    ensure!(
        sum == i64::from(n) * i64::from(n - 1) / 2,
        "graph checksum mismatch"
    );
    Ok(sum)
}
fn main() -> Result<()> {
    let mut options = BTreeMap::new();
    let mut args = std::env::args().skip(1);
    while let Some(key) = args.next() {
        ensure!(
            ["--shape", "--nodes", "--data-dir", "--log-blocks"].contains(&key.as_str()),
            "unknown option {key}"
        );
        ensure!(!options.contains_key(&key), "duplicate option {key}");
        options.insert(key, args.next().context("missing option value")?);
    }
    let shape = options.get("--shape").context("--shape required")?;
    let n: i32 = options
        .get("--nodes")
        .context("--nodes required")?
        .parse()?;
    ensure!((2..=65536).contains(&n), "nodes out of range");
    let data = PathBuf::from(options.get("--data-dir").context("--data-dir required")?);
    ensure!(data.is_dir(), "data-dir must exist");
    let log_blocks = options
        .get("--log-blocks")
        .map_or(Ok(4096), |s| s.parse::<u32>())?;
    let mode = std::env::var("WASMTIME_GC_MARK_BATCHING").unwrap_or_else(|_| "batched".into());
    ensure!(
        ["baseline", "batched"].contains(&mode.as_str()),
        "invalid mark mode"
    );
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let wat = graph(shape)?;
    let module = Module::new(&engine, &wat)?;
    let directory = tempfile::Builder::new()
        .prefix("parallel-mark-")
        .tempdir_in(&data)?;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(
            directory.path(),
            TransactionStorageMode::Create { log_blocks },
        ),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let setup_started = Instant::now();
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, n)?;
    let setup_ns = setup_started.elapsed().as_nanos();
    let before = verify(&mut store, &instance, n)?;
    let started = Instant::now();
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    let gc_ns = started.elapsed().as_nanos();
    ensure!(
        report.complete && report.transactions_allowed,
        "GC did not complete"
    );
    ensure!(
        report.marked_objects == 2 * n as u64,
        "wrong mark set size: {}",
        report.marked_objects
    );
    ensure!(report.parallel_mark_wall_nanos > 0, "missing mark timer");
    let after = verify(&mut store, &instance, n)?;
    drop(store);
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(directory.path(), TransactionStorageMode::Open),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let reopened = verify(&mut store, &instance, n)?;
    let edges = match shape.as_str() {
        "chain" => n as u64,
        "broad" => 8 * n as u64,
        "duplicate" => 64 * n as u64,
        "star" => n as u64 - 1,
        _ => unreachable!(),
    };
    println!(
        "{}",
        json!({"schema":1, "mode":mode, "shape":shape, "nodes":n,
        "live_objects":2*n, "node_link_edges":edges, "reachable_edges_including_link_arrays":edges+n as u64,
        "setup_ns":setup_ns, "gc_ns":gc_ns, "mark_ns":report.parallel_mark_wall_nanos,
        "publication_locks":report.parallel_publication_locks,
        "discovery_input_ids":report.parallel_discovery_input_ids,
        "published_ids":report.parallel_published_ids,
        "marked_objects":report.marked_objects, "before":before,"after":after,"reopened":reopened,
        "offsets":cfg!(feature="offsets"), "mvcc":cfg!(feature="mvcc"),
        "workers":std::thread::available_parallelism()?.get().clamp(2,4),
        "wat_bytes":wat.len(), "backend":"FileBacked", "data_dir":data})
    );
    Ok(())
}
