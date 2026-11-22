//! Throw+catch cost with transactional references in the exception payload
//! (M04 4.5, `ExternAddressing::EXCEPTION_PAYLOAD_CONVERTS`).
//!
//! Ignored measurement. Run it in release, once per build:
//!
//! ```text
//! cargo test -p wasmtime --release --test transaction_exception_payload_cost \
//!     [--features transaction-address-offset] -- --ignored --nocapture
//! ```
//!
//! Each row throws a tag with `n` fields and catches it with `catch`, `iters`
//! times in one Wasm loop. Field kinds: `i32` (no conversion in any build),
//! `volatile` (a shared volatile object) and `persistent` (a committed root's
//! record). The `i32` rows are the cost of the exception itself; the other
//! rows add the payload conversions (two libcalls per reference field under
//! offset addressing, none under the object table). A build that refuses
//! transactional payload fields reports the row as refused.
#![cfg(all(feature = "transaction", feature = "cranelift", feature = "wat", unix))]

use std::path::Path;
use std::time::Instant;
use wasmtime::{
    Config, Engine, Instance, Module, Store, TransactionBuildComponents,
    TransactionComponentConfig, TransactionStorageConfig, TransactionStorageMode,
};

const ITERS: i32 = 200_000;
const RUNS: usize = 7;

fn module(n: usize, kind: &str) -> String {
    let field = if kind == "i32" {
        "i32"
    } else {
        "(tref null $s)"
    };
    let params = vec![field; n].join(" ");
    let arg = if kind == "i32" {
        "(local.get $i)"
    } else {
        "(local.get $r)"
    };
    let args = vec![arg; n].join(" ");
    let drops = "(drop)".repeat(n);
    let source = match kind {
        "persistent" => "(tcall $root_ref)",
        _ => "(tcall $fresh)",
    };
    format!(
        r#"
(module
  (type $s (tstruct (field (mut i32))))
  (tag $t (param {params}))
  (pglobal $root (mut (tref null $s)) (tref.null $s))
  (tfunc $root_ref (result (tref null $s)) (tglobal.get $root))
  (tfunc $fresh (result (tref null $s)) (tstruct.new $s (i32.const 1)))
  (tfunc (export "init") (tglobal.set $root (tstruct.new $s (i32.const 1))))
  (func (export "run") (param $iters i32) (result i32)
    (local $i i32)
    (local $r (tref null $s))
    (local.set $r {source})
    (loop $l
      (block $h (result {params})
        (try_table (catch $t $h) (throw $t {args}))
        unreachable)
      {drops}
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $l (i32.lt_u (local.get $i) (local.get $iters))))
    (local.get $i)))
"#
    )
}

fn engine() -> Engine {
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .wasm_exceptions(true)
        .retain_wasm_bytecode(true);
    #[cfg(feature = "debug")]
    config.guest_debug(false);
    Engine::new(&config).unwrap()
}

/// Best-of-`RUNS` nanoseconds per throw+catch, or `None` if refused.
///
/// With `EXN_DUMP_DIR` set, also writes each precompiled module there, so the
/// generated code of two builds can be compared (`<n>-<kind>.cwasm`).
fn measure(engine: &Engine, n: usize, kind: &str) -> Option<f64> {
    if let Some(directory) = std::env::var_os("EXN_DUMP_DIR") {
        if let Ok(bytes) = engine.precompile_module(module(n, kind).as_bytes()) {
            std::fs::write(
                Path::new(&directory).join(format!("{n}-{kind}.cwasm")),
                bytes,
            )
            .unwrap();
        }
    }
    let module = match Module::new(engine, module(n, kind)) {
        Ok(module) => module,
        Err(error) => {
            println!("  n={n} {kind}: refused: {error:#}");
            return None;
        }
    };
    let directory = tempfile::tempdir().unwrap();
    let mut store = Store::new(engine, ());
    let components = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.path().join("memory"),
        log_path: directory.path().join("log"),
        mode: TransactionStorageMode::Create { log_blocks: 64 },
    });
    store
        .configure_transaction_components(&module, &components)
        .unwrap();
    let instance = Instance::new(&mut store, &module, &[]).unwrap();
    instance
        .get_typed_func::<(), ()>(&mut store, "init")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    let run = instance
        .get_typed_func::<i32, i32>(&mut store, "run")
        .unwrap();
    assert_eq!(run.call(&mut store, 1000).unwrap(), 1000); // warm up
    let mut best = f64::MAX;
    for _ in 0..RUNS {
        let start = Instant::now();
        assert_eq!(run.call(&mut store, ITERS).unwrap(), ITERS);
        best = best.min(start.elapsed().as_nanos() as f64 / f64::from(ITERS));
    }
    Some(best)
}

#[test]
#[ignore]
fn exception_payload_throw_catch_cost() {
    let engine = engine();
    let components = TransactionBuildComponents::compiled();
    println!(
        "exception payload cost: addressing={:?} visibility={:?} iters={ITERS} best-of={RUNS}",
        components.addressing, components.visibility
    );
    println!("n kind ns_per_throw_catch");
    for n in [0usize, 1, 4, 8] {
        for kind in ["i32", "volatile", "persistent"] {
            if n == 0 && kind != "i32" {
                continue;
            }
            // `EXN_ONLY=<n>-<kind>` measures one row (for profiling).
            if std::env::var("EXN_ONLY").is_ok_and(|only| only != format!("{n}-{kind}")) {
                continue;
            }
            if let Some(ns) = measure(&engine, n, kind) {
                println!("{n} {kind} {ns:.1}");
            }
        }
    }
}
