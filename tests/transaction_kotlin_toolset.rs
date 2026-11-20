#![cfg(all(feature = "transaction", unix))]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use wasmparser::{CompositeInnerType, KnownCustom, Name, Operator, Parser, Payload, TypeRef};
use wasmtime::_internal::transaction_persistence::{
    RegisteredModuleDefinedDurableFuncRefForTest, TransactionPersistenceRecoveredRegion,
    create_file_backed_storage_for_test, module_fingerprint_bytes_for_test,
    register_module_defined_durable_func_refs_with_fingerprint_for_test,
    reopen_and_recover_file_backed_region,
};
use wasmtime::anyhow::{Context, Result, bail, ensure};
use wasmtime::{
    Collector, Config, Engine, Instance, Linker, Module, Store, TransactionAddressingMode,
    TransactionBuildComponents, TransactionModuleNamespace,
};
use wasmtime_transaction_tools::kotlin_inspect::{KotlinTableShapeReport, inspect_wasm_shape};
use wasmtime_transaction_tools::kotlin_metadata::parse_kotlin_sidecar;
use wasmtime_transaction_tools::kotlin_rewrite::rewrite_kotlin_module;

static KOTLIN_BANK_BUILD: OnceLock<Mutex<Option<std::path::PathBuf>>> = OnceLock::new();
const OBSOLETE_TRANSACTION_OBJECTS_CUSTOM_SECTION: &str = "shisoft.transaction.objects";

#[test]
fn transactional_memory_growth_is_visible_through_imports_before_commit() -> Result<()> {
    let engine = Engine::default();
    let provider = Module::new(
        &engine,
        r#"(module
      (tmemory (export "memory") 0 2)
      (tdata $bytes "\11\22\33\44")
      (tfunc (export "write") (param i32)
        (tmemory.init $bytes (local.get 0) (i32.const 0) (i32.const 4)))
      (tfunc (export "read") (param i32) (result i32)
        (i32.tload (local.get 0)))
      (tfunc (export "size") (result i32) (tmemory.size)))"#,
    )?;
    let consumer = Module::new(
        &engine,
        r#"(module
      (import "host" "memory" (tmemory 0 2))
      (import "host" "write" (tfunc $write (param i32)))
      (tfunc $grow_write (param $offset i32) (result i32 i32)
        (drop (tmemory.grow (i32.const 1)))
        (i32.tload (local.get $offset))
        (tcall $write (local.get $offset))
        (i32.tload (local.get $offset)))
      (tfunc (export "commit") (result i32 i32)
        (tcall $grow_write (i32.const 0)))
      (tfunc (export "cross_boundary") (result i32 i32)
        (tcall $grow_write (i32.const 65534)))
      (tfunc $abort
        (tcall $grow_write (i32.const 65536)) drop drop
        (tfail (i32.const 0)))
      (func (export "abort") (result i32)
        (ttry (result i32)
          ((tcall $abort) (i32.const 1))
          (else drop (i32.const 7))))
      (tfunc (export "out_of_bounds")
        (drop (tmemory.grow (i32.const 1)))
        (tcall $write (i32.const 131071))))"#,
    )?;
    let mut store = Store::new(&engine, ());
    let host = Instance::new(&mut store, &provider, &[])?;
    let mut linker = Linker::new(&engine);
    linker.instance(&mut store, "host", host)?;
    let program = linker.instantiate(&mut store, &consumer)?;
    let size = host.get_typed_func::<(), i32>(&mut store, "size")?;
    let read = host.get_typed_func::<i32, i32>(&mut store, "read")?;
    ensure!(
        program
            .get_typed_func::<(), (i32, i32)>(&mut store, "commit")?
            .call(&mut store, ())?
            == (0, 0x44332211)
    );
    ensure!(size.call(&mut store, ())? == 1);
    ensure!(read.call(&mut store, 0)? == 0x44332211);
    ensure!(
        program
            .get_typed_func::<(), i32>(&mut store, "abort")?
            .call(&mut store, ())?
            == 7
    );
    ensure!(size.call(&mut store, ())? == 1);
    ensure!(
        program
            .get_typed_func::<(), ()>(&mut store, "out_of_bounds")?
            .call(&mut store, ())
            .is_err()
    );
    ensure!(size.call(&mut store, ())? == 1);
    ensure!(read.call(&mut store, 0)? == 0x44332211);
    let cross_boundary = program.get_typed_func::<(), (i32, i32)>(&mut store, "cross_boundary")?;
    ensure!(cross_boundary.call(&mut store, ())? == (0, 0x44332211));
    ensure!(size.call(&mut store, ())? == 2);
    ensure!(read.call(&mut store, 65534)? == 0x44332211);
    ensure!(cross_boundary.call(&mut store, ())? == (0x44332211, 0x44332211));
    ensure!(size.call(&mut store, ())? == 2);
    Ok(())
}

#[test]
#[ignore = "requires TWASM_REFERENCE_PROGRAM and TWASM_REFERENCE_HOST from the standalone compiler"]
fn kotlin_reference_profile_executes_identical_binaries() -> Result<()> {
    let program = std::fs::read(
        std::env::var_os("TWASM_REFERENCE_PROGRAM").context("TWASM_REFERENCE_PROGRAM")?,
    )?;
    let host =
        std::fs::read(std::env::var_os("TWASM_REFERENCE_HOST").context("TWASM_REFERENCE_HOST")?)?;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config
            .wasm_gc(true)
            .wasm_function_references(true)
            .wasm_tail_call(true)
            .collector(collector);
        let engine = Engine::new(&config)?;
        let host_module = Module::new(&engine, &host)?;
        let module = Module::new(&engine, &program)?;
        let mut store = Store::new(&engine, ());
        let host = Instance::new(&mut store, &host_module, &[])?;
        let mut linker = Linker::new(&engine);
        linker.instance(&mut store, "twasm.reference.host", host)?;
        let instance = linker.instantiate_with_transaction_module_namespace(
            &mut store,
            &module,
            TransactionModuleNamespace::new(module_fingerprint_bytes_for_test(&program)),
        )?;
        instance
            .get_typed_func::<(), ()>(&mut store, "__twasm_initialize")?
            .call(&mut store, ())?;
        instance
            .get_typed_func::<(), ()>(&mut store, "_start")?
            .call(&mut store, ())?;
        let balance = instance.get_typed_func::<(), i64>(&mut store, "balance")?;
        let withdraw = instance.get_typed_func::<i64, i64>(&mut store, "withdraw")?;
        let abort_root =
            instance.get_typed_func::<(), i32>(&mut store, "__twasm_try_abortReplacement")?;
        let abort_field =
            instance.get_typed_func::<(), i32>(&mut store, "__twasm_try_abortFieldWrite")?;
        let identity = instance.get_typed_func::<(), i32>(&mut store, "verifyIdentity")?;
        ensure!(balance.call(&mut store, ())? == 1_000);
        ensure!(
            instance
                .get_typed_func::<(), i32>(&mut store, "__twasm_try_balance")?
                .call(&mut store, ())?
                == 1
        );
        ensure!(withdraw.call(&mut store, 100)? == 900);
        ensure!(abort_root.call(&mut store, ())? == 0);
        ensure!(balance.call(&mut store, ())? == 900);
        ensure!(identity.call(&mut store, ())? == 1);
        ensure!(abort_field.call(&mut store, ())? == 0);
        ensure!(balance.call(&mut store, ())? == 900);
        ensure!(withdraw.call(&mut store, 50)? == 850);
        store.gc(None)?;
        ensure!(identity.call(&mut store, ())? == 1);
        ensure!(abort_root.call(&mut store, ())? == 0);
        ensure!(balance.call(&mut store, ())? == 850);
        ensure!(
            instance
                .get_typed_func::<(), i32>(&mut store, "verifyStrings")?
                .call(&mut store, ())?
                == 1
        );
        ensure!(
            instance
                .get_typed_func::<(), i32>(&mut store, "verifyEntropy")?
                .call(&mut store, ())?
                == 1
        );
        ensure!(
            host.get_typed_func::<(), i32>(&mut store, "entropyWasUsed")?
                .call(&mut store, ())?
                == 1
        );
    }
    Ok(())
}

#[test]
fn kotlin_standalone_shared_subset_matches_reference_contract() -> Result<()> {
    let input = wat::parse_str(include_str!(
        "../tools/transactional-kotlin/tests/fixtures/shared-input.wat"
    ))?;
    let metadata = parse_kotlin_sidecar(
        include_bytes!("../tools/transactional-kotlin/tests/fixtures/shared-metadata.json")
            .as_slice(),
    )?;
    let bytes = if let Some(artifact) = std::env::var_os("TWASM_STANDALONE_SHARED_WASM") {
        std::fs::read(artifact)?
    } else {
        rewrite_kotlin_module(&input, &metadata)?.0
    };
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .wasm_function_references(true)
        .wasm_tail_call(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, &bytes)?;
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[])?;
    let initialize = instance.get_typed_func::<(), i64>(&mut store, "run")?;
    let abort = instance.get_typed_func::<(), i64>(&mut store, "abortAndRead")?;
    ensure!(initialize.call(&mut store, ())? == 123);
    ensure!(abort.call(&mut store, ())? == 123);
    Ok(())
}

#[test]
#[ignore = "build the standalone package and set TWASM_STANDALONE_KOTLIN_WASM"]
fn kotlin_standalone_package_recovers_persistent_bank() -> Result<()> {
    let input = std::env::var_os("TWASM_STANDALONE_KOTLIN_WASM")
        .context("TWASM_STANDALONE_KOTLIN_WASM must identify the packaged compiler output")?;
    let bytes = std::fs::read(input)?;
    let directory = tempfile::tempdir()?;
    let memory = directory.path().join("bank.memory");
    let log = directory.path().join("bank.log");
    let mut root_ids = None;
    for phase in 0..3 {
        let mut config = Config::new();
        config
            .wasm_gc(true)
            .wasm_function_references(true)
            .wasm_tail_call(true)
            .retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, &bytes)?;
        let mut store = Store::new(&engine, wasmtime_wasi::WasiCtxBuilder::new().build_p1());
        if phase == 0 {
            store.create_transaction_storage(&module, &memory, &log, 64)?;
        } else {
            store.open_transaction_storage(&module, &memory, &log)?;
        }
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |context| context)?;
        let instance = linker.instantiate(&mut store, &module)?;
        instance
            .get_typed_func::<(), ()>(&mut store, "_start")?
            .call(&mut store, ())?;
        let balance = instance.get_typed_func::<(), i64>(&mut store, "balance")?;
        ensure!(balance.call(&mut store, ())? == 1_000 - phase * 100);
        if phase < 2 {
            let withdraw = instance.get_typed_func::<i64, i64>(&mut store, "withdraw")?;
            ensure!(withdraw.call(&mut store, 100)? == 900 - phase * 100);
        }
        let abort = instance.get_typed_func::<(), i32>(&mut store, "verifyAbort")?;
        ensure!(abort.call(&mut store, ())? == 1);
        store.gc(None)?;
        ensure!(abort.call(&mut store, ())? == 1);
        drop(store);
        let recovered = reopen_and_recover_file_backed_region(&log)?;
        if let Some(expected) = &root_ids {
            ensure!(&recovered.root_object_ids == expected);
        } else {
            ensure!(recovered.root_object_ids.len() == 1);
            root_ids = Some(recovered.root_object_ids);
        }
    }
    Ok(())
}

#[test]
fn kotlin_native_bulk_arrays_keep_distinct_source_and_destination() -> Result<()> {
    let input = wat::parse_str(
        r#"
        (module
          (type $bytes (array (mut i8)))
          (data "abc")
          (func (export "run") (result i32)
            (local $source (ref null $bytes))
            (local $destination (ref null $bytes))
            i32.const 0 i32.const 3 array.new_data $bytes 0 local.set $source
            i32.const 3 array.new_default $bytes local.set $destination
            local.get $destination i32.const 0 local.get $source i32.const 0 i32.const 3
            array.copy $bytes $bytes
            local.get $destination i32.const 0 i32.const 90 i32.const 1 array.fill $bytes
            local.get $destination i32.const 1 i32.const 0 i32.const 1 array.init_data $bytes 0
            local.get $destination i32.const 0 array.get_u $bytes
            local.get $destination i32.const 1 array.get_u $bytes i32.add
            local.get $source i32.const 0 array.get_u $bytes i32.add))
    "#,
    )?;
    let sidecar = parse_kotlin_sidecar(
        br#"{
        "version": 1, "module": "bulk",
        "gcWasm": { "capture": "allModuleGcTypes", "denyTypes": [] },
        "persistentTypes": [], "transactionFunctions": [], "roots": []
    }"#
        .as_slice(),
    )?;
    let (output, _) = rewrite_kotlin_module(&input, &sidecar)?;
    let mut config = Config::new();
    config.wasm_gc(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, output)?;
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "run")?
            .call(&mut store, ())?,
        284
    );
    Ok(())
}

/// The documented persistent-offset limit Kotlin guests hit (M04 4.9 limit 16,
/// M05 5.8): a module whose exception tag carries a transactional reference is
/// rejected at compile time, since the commit's root inventory cannot see an
/// in-flight exception payload. Rewritten Kotlin modules have such a tag (the
/// `Throwable` payload becomes a transactional reference).
const OFFSET_EXCEPTION_PAYLOAD_LIMIT: &str = "direct-offset transactional references in native exception payloads require heap root disclosure and are not supported";

/// Compile a rewritten Kotlin module, or, in a persistent-offset build, check
/// that it is refused with exactly the documented limit and report the skip.
/// The build reports its own addressing mode, so this follows the selected
/// component, not a Cargo feature.
fn compile_kotlin_module(engine: &Engine, bytes: &[u8], test: &str) -> Result<Option<Module>> {
    let module = Module::new(engine, bytes);
    if TransactionBuildComponents::compiled().addressing
        != TransactionAddressingMode::PersistentOffset
    {
        return Ok(Some(module?));
    }
    match module {
        Ok(module) => Ok(Some(module)),
        Err(error) if format!("{error:#}").contains(OFFSET_EXCEPTION_PAYLOAD_LIMIT) => {
            println!(
                "{test}: skipped; persistent-offset addressing rejects transactional references \
                 in exception payloads (Kotlin's exception tag), a documented limit"
            );
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn gradle_available() -> bool {
    Command::new("gradle")
        .arg("--version")
        .status()
        .is_ok_and(|status| status.success())
}

#[test]
fn kotlin_bank_example_builds_to_wasm_wasi() -> Result<()> {
    let Some(wasm_path) = build_kotlin_bank_example()? else {
        println!("skipping kotlin bank example build test: gradle is unavailable");
        return Ok(());
    };
    ensure!(
        wasm_path.is_file(),
        "expected Kotlin bank example wasm artifact at {}",
        wasm_path.display()
    );

    Ok(())
}

#[test]
fn twasm_kotlin_inspects_generated_bank_sidecar() -> Result<()> {
    let Some(_) = build_kotlin_bank_example()? else {
        println!("skipping generated Kotlin sidecar inspect: gradle is unavailable");
        return Ok(());
    };
    let output = Command::new(env!("CARGO"))
        .args([
            "run",
            "-p",
            "wasmtime-transaction-tools",
            "--bin",
            "twasm-kotlin",
            "--",
            "inspect",
            "--metadata",
            "examples/transaction-kotlin/bank/build/txnGlobals/twasm.kotlin.json",
        ])
        .output()
        .context("failed to run twasm-kotlin inspect")?;
    if !output.status.success() {
        bail!(
            "twasm-kotlin inspect failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["module"], "transaction-kotlin-bank");
    assert_eq!(report["persistent_types"], 3);
    assert_eq!(report["transaction_functions"], 2);
    assert_eq!(report["roots"], 1);
    Ok(())
}

#[test]
fn kotlin_annotated_global_initialization_is_atomic_and_idempotent() -> Result<()> {
    let Some(_) = build_kotlin_bank_example()? else {
        println!("skipping Kotlin initialization test: gradle is unavailable");
        return Ok(());
    };
    let project = Path::new("examples/transaction-kotlin/initialization-test");
    let mut files = Vec::new();
    collect_wasm_files(&project.join("build/compileSync"), &mut files)?;
    let input = std::fs::read(
        files
            .into_iter()
            .find(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "wasm")
            })
            .context("missing Kotlin initialization test artifact")?,
    )?;
    let sidecar = parse_kotlin_sidecar(
        std::fs::read(project.join("build/txnGlobals/twasm.kotlin.json"))?.as_slice(),
    )?;
    let (rewritten, _) = rewrite_kotlin_module(&input, &sidecar)?;
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .wasm_function_references(true)
        .wasm_tail_call(true);
    let engine = Engine::new(&config)?;
    let Some(module) = compile_kotlin_module(
        &engine,
        &rewritten,
        "kotlin_annotated_global_initialization_is_atomic_and_idempotent",
    )?
    else {
        return Ok(());
    };
    for abort in [true, false] {
        let temp = tempfile::tempdir()?;
        let log = temp.path().join("initialization.txlog");
        let mut store = Store::new(&engine, wasmtime_wasi::WasiCtxBuilder::new().build_p1());
        create_file_backed_storage_for_test(
            &mut store,
            temp.path().join("initialization.tmemory"),
            log.clone(),
            64,
        )?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |ctx| ctx)?;
        let initializer_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = initializer_calls.clone();
        linker.func_wrap("test", "abortInitialization", move || -> i32 {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            i32::from(abort)
        })?;
        let instance = linker.instantiate_with_transaction_module_namespace(
            &mut store,
            &module,
            TransactionModuleNamespace::new(module_fingerprint_bytes_for_test(&rewritten)),
        )?;
        let result = instance
            .get_typed_func::<(), ()>(&mut store, "_start")?
            .call(&mut store, ());
        if abort {
            ensure!(
                result.is_err(),
                "aborted initializer unexpectedly completed startup"
            );
            drop(store);
            let recovered = reopen_and_recover_file_backed_region(&log)?;
            ensure!(
                recovered.root_object_ids.is_empty(),
                "aborted initializer published a root"
            );
            ensure!(
                !recovered
                    .object_winners
                    .iter()
                    .any(
                        |winner| recovered_object_i64_field(&winner.record_bytes, 1, 0).ok()
                            == Some(123)
                    ),
                "aborted initializer published its Account"
            );
        } else {
            result?;
            let initialize =
                instance.get_typed_func::<(), ()>(&mut store, "__txn_global_initialize_0")?;
            initialize.call(&mut store, ())?;
            ensure!(
                initializer_calls.load(std::sync::atomic::Ordering::SeqCst) == 1,
                "initializer expression ran again for an initialized global"
            );
            let balance = instance.get_typed_func::<(), i64>(&mut store, "balance")?;
            ensure!(
                balance.call(&mut store, ())? == 123,
                "incorrect initial balance"
            );
            let rollback =
                instance.get_typed_func::<(), i32>(&mut store, "globalAssignmentRollback")?;
            ensure!(
                rollback.call(&mut store, ())? == 1,
                "global assignment did not roll back with identity intact"
            );
            drop(store);
            let recovered = reopen_and_recover_file_backed_region(&log)?;
            ensure!(
                recovered.root_object_ids.len() == 1,
                "initializer published duplicate roots"
            );
        }
    }
    Ok(())
}

#[test]
fn twasm_kotlin_inspects_tracked_bank_shape() -> Result<()> {
    let Some(wasm_path) = build_kotlin_bank_example()? else {
        println!("skipping kotlin bank shape inspect test: gradle is unavailable");
        return Ok(());
    };
    let output = Command::new(env!("CARGO"))
        .args([
            "run",
            "-p",
            "wasmtime-transaction-tools",
            "--bin",
            "twasm-kotlin",
            "--",
            "inspect",
            "--metadata",
            "examples/transaction-kotlin/bank/build/txnGlobals/twasm.kotlin.json",
            "--wasm",
        ])
        .arg(&wasm_path)
        .output()
        .context("failed to run twasm-kotlin inspect with --wasm")?;
    if !output.status.success() {
        bail!(
            "twasm-kotlin inspect --wasm failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["module"], "transaction-kotlin-bank");
    assert!(
        report["wasm_shape"]["gc_struct_types"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    );
    assert!(report["wasm_shape"]["struct_new_ops"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(report["wasm_shape"]["ordinary_tables"]["defined"], 0);
    assert_eq!(report["wasm_shape"]["ordinary_tables"]["imported"], 0);
    assert_eq!(report["wasm_shape"]["transactional_tables"]["defined"], 0);
    assert!(report["wasm_shape"]["call_ref_ops"].as_u64().unwrap_or(0) >= 1);
    Ok(())
}

#[test]
fn kotlin_generated_modules_do_not_require_recoverable_tables() -> Result<()> {
    let Some(_) = build_kotlin_bank_example()? else {
        println!("skipping Kotlin table inspection: gradle is unavailable");
        return Ok(());
    };
    for project in ["bank", "initialization-test", "reopen-test"] {
        let project = Path::new("examples/transaction-kotlin").join(project);
        let mut artifacts = Vec::new();
        collect_wasm_files(&project.join("build/compileSync"), &mut artifacts)?;
        ensure!(
            artifacts.len() == 1,
            "expected one Kotlin artifact: {project:?}"
        );
        let input = std::fs::read(&artifacts[0])?;
        let sidecar = parse_kotlin_sidecar(
            std::fs::read(project.join("build/txnGlobals/twasm.kotlin.json"))?.as_slice(),
        )?;
        let (rewritten, _) = rewrite_kotlin_module(&input, &sidecar)?;
        for bytes in [&input, &rewritten] {
            let shape = inspect_wasm_shape(bytes)?;
            for tables in [&shape.ordinary_tables, &shape.transactional_tables] {
                assert_eq!(
                    tables,
                    &KotlinTableShapeReport {
                        declared_segments: tables.declared_segments,
                        ..KotlinTableShapeReport::default()
                    },
                    "Kotlin artifact unexpectedly requires table state: {project:?} {shape:?}"
                );
            }
            ensure!(
                shape.call_ref_ops + shape.transactional_call_ref_ops > 0,
                "expected typed reference dispatch in {project:?}"
            );
            ensure!(
                shape.ordinary_tables.declared_segments
                    + shape.transactional_tables.declared_segments
                    > 0,
                "expected declarative function reference segments in {project:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn kotlin_rewrite_output_must_contain_real_transaction_object_ops() -> Result<()> {
    let Some(wasm_path) = build_kotlin_bank_example()? else {
        println!("skipping kotlin bank rewrite test: gradle is unavailable");
        return Ok(());
    };

    let temp = tempfile::tempdir()?;
    let rewritten = temp.path().join("bank.rewritten.wasm");
    let report_path = temp.path().join("bank.rewrite-report.json");
    let output = Command::new(env!("CARGO"))
        .args([
            "run",
            "-p",
            "wasmtime-transaction-tools",
            "--bin",
            "twasm-kotlin",
            "--",
            "rewrite",
        ])
        .arg(&wasm_path)
        .args([
            "--metadata",
            "examples/transaction-kotlin/bank/build/txnGlobals/twasm.kotlin.json",
            "--output",
        ])
        .arg(&rewritten)
        .args(["--report"])
        .arg(&report_path)
        .output()
        .context("failed to run twasm-kotlin rewrite")?;
    if !output.status.success() {
        bail!(
            "twasm-kotlin rewrite failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(&report_path)?)?;
    let rewritten_bytes = std::fs::read(&rewritten)?;
    let shape = kotlin_transaction_shape(&rewritten_bytes)?;
    assert!(report["rewritten_object_ops"].as_u64().unwrap_or(0) > 0);
    ensure!(
        shape.marker_imports == 0,
        "Kotlin marker imports must be lowered before execution: {shape:?}"
    );
    ensure!(
        shape.tfuncs >= 2,
        "expected transfer and installFreshBank to be transaction functions: {shape:?}"
    );
    ensure!(
        shape.tfunc_names.contains("transfer"),
        "expected transfer to be recorded as a transaction function: {shape:?}"
    );
    ensure!(
        shape.tfunc_names.contains("installFreshBank"),
        "expected installFreshBank to be recorded as a transaction function: {shape:?}"
    );
    ensure!(
        shape.tstruct_gets + shape.tstruct_sets > 0,
        "expected real transactional struct operations: {shape:?}"
    );

    let mut config = Config::new();
    config
        .wasm_bulk_memory(true)
        .wasm_gc(true)
        .wasm_reference_types(true)
        .wasm_function_references(true)
        .wasm_tail_call(true);
    let engine = Engine::new(&config)?;
    compile_kotlin_module(
        &engine,
        &rewritten_bytes,
        "kotlin_rewrite_output_must_contain_real_transaction_object_ops",
    )?;
    Ok(())
}

#[test]
fn kotlin_bank_reopens_live_roots_and_continues_transactions() -> Result<()> {
    let Some(_) = build_kotlin_bank_example()? else {
        println!("skipping Kotlin reopen test: gradle is unavailable");
        return Ok(());
    };
    let project = Path::new("examples/transaction-kotlin/reopen-test");
    let mut artifacts = Vec::new();
    collect_wasm_files(&project.join("build/compileSync"), &mut artifacts)?;
    ensure!(artifacts.len() == 1, "expected one Kotlin reopen artifact");
    let sidecar = parse_kotlin_sidecar(
        std::fs::read(project.join("build/txnGlobals/twasm.kotlin.json"))?.as_slice(),
    )?;
    let (rewritten, _) = rewrite_kotlin_module(&std::fs::read(&artifacts[0])?, &sidecar)?;
    let directory = tempfile::tempdir()?;
    let memory_path = directory.path().join("bank.memory");
    let log_path = directory.path().join("bank.log");
    let mut root_ids = None;
    for phase in 0..3 {
        let mut config = Config::new();
        config
            .wasm_bulk_memory(true)
            .wasm_gc(true)
            .wasm_reference_types(true)
            .wasm_function_references(true)
            .wasm_tail_call(true)
            .retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        let _unrelated = Module::new(&engine, "(module (type (struct (field f64))))")?;
        let Some(module) = compile_kotlin_module(
            &engine,
            &rewritten,
            "kotlin_bank_reopens_live_roots_and_continues_transactions",
        )?
        else {
            return Ok(());
        };
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |ctx| ctx)?;
        let mut store = Store::new(&engine, wasmtime_wasi::WasiCtxBuilder::new().build_p1());
        if phase == 0 {
            store.create_transaction_storage(&module, &memory_path, &log_path, 64)?;
        } else {
            store.open_transaction_storage(&module, &memory_path, &log_path)?;
        }
        let instance = linker.instantiate(&mut store, &module)?;
        instance
            .get_typed_func::<(), ()>(&mut store, "_start")?
            .call(&mut store, ())?;
        instance
            .get_typed_func::<(), ()>(&mut store, "__txn_global_initialize_0")?
            .call(&mut store, ())?;
        ensure!(
            instance
                .get_typed_func::<(), i32>(&mut store, "verifyVolatileInitialization")?
                .call(&mut store, ())?
                == 1,
            "Kotlin reopen phase {phase} retained volatile global state"
        );
        let checks: &[&str] = match phase {
            0 => &["prepareReopen", "verifyReopen"],
            1 => &["verifyReopen", "continueAfterReopen", "verifyContinued"],
            _ => &["verifyContinued"],
        };
        for check in checks {
            ensure!(
                instance
                    .get_typed_func::<(), i32>(&mut store, check)?
                    .call(&mut store, ())?
                    == 1,
                "Kotlin reopen phase {phase} failed {check}"
            );
        }
        ensure!(
            instance
                .get_typed_func::<(), i32>(&mut store, "prepareVolatileGlobals")?
                .call(&mut store, ())?
                == 1,
            "Kotlin reopen phase {phase} lost mixed-global aliases"
        );
        store.gc(None)?;
        ensure!(
            instance
                .get_typed_func::<(), i32>(&mut store, "verifyRecoveredDispatch")?
                .call(&mut store, ())?
                == 1,
            "Kotlin reopen phase {phase} lost interface dispatch"
        );
        ensure!(
            instance
                .get_typed_func::<(), i32>(&mut store, "verifyRetainedAliases")?
                .call(&mut store, ())?
                == 1,
            "Kotlin reopen phase {phase} lost retained aliases or rollback"
        );
        drop(store);
        let recovered = reopen_and_recover_file_backed_region(&log_path)?;
        if let Some(expected) = &root_ids {
            ensure!(
                &recovered.root_object_ids == expected,
                "reopening changed durable Kotlin root identity"
            );
        } else {
            ensure!(
                recovered.root_object_ids.len() == 1,
                "expected one durable bank root"
            );
            root_ids = Some(recovered.root_object_ids);
        }
    }
    Ok(())
}

#[test]
fn kotlin_rewritten_bank_executes_and_recovers_file_backed_roots() -> Result<()> {
    let Some(wasm_path) = build_kotlin_bank_example()? else {
        println!("skipping kotlin bank execution test: gradle is unavailable");
        return Ok(());
    };

    let sidecar = parse_kotlin_sidecar(
        std::fs::read("examples/transaction-kotlin/bank/build/txnGlobals/twasm.kotlin.json")?
            .as_slice(),
    )?;
    let input = std::fs::read(&wasm_path)?;
    let (rewritten, _) = rewrite_kotlin_module(&input, &sidecar)?;

    let temp = tempfile::tempdir()?;
    let tmemory_path = temp.path().join("kotlin-bank.tmemory");
    let tx_log_path = temp.path().join("kotlin-bank.txlog");
    let mut config = Config::new();
    config
        .wasm_bulk_memory(true)
        .wasm_gc(true)
        .wasm_reference_types(true)
        .wasm_function_references(true)
        .wasm_tail_call(true);
    let engine = Engine::new(&config)?;
    let Some(module) = compile_kotlin_module(
        &engine,
        &rewritten,
        "kotlin_rewritten_bank_executes_and_recovers_file_backed_roots",
    )?
    else {
        return Ok(());
    };
    let mut linker = Linker::new(&engine);
    wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |ctx| ctx)?;
    let mut store = Store::new(&engine, wasmtime_wasi::WasiCtxBuilder::new().build_p1());
    create_file_backed_storage_for_test(&mut store, tmemory_path, tx_log_path.clone(), 64)?;
    let module_fingerprint = module_fingerprint_bytes_for_test(&rewritten);
    let instance = linker.instantiate_with_transaction_module_namespace(
        &mut store,
        &module,
        TransactionModuleNamespace::new(module_fingerprint),
    )?;
    let registered_funcs = register_module_defined_durable_func_refs_with_fingerprint_for_test(
        &mut store,
        &instance,
        module_fingerprint,
    )?;
    ensure!(
        !registered_funcs.is_empty(),
        "expected Kotlin module to register durable identities for defined functions"
    );
    let start = instance.get_typed_func::<(), ()>(&mut store, "_start")?;
    start.call(&mut store, ())?;
    let initialize_global =
        instance.get_typed_func::<(), ()>(&mut store, "__txn_global_initialize_0")?;
    initialize_global.call(&mut store, ())?;
    let value_example = instance.get_typed_func::<(), i32>(&mut store, "valueExample")?;
    ensure!(
        value_example.call(&mut store, ())? == 1,
        "initializer overwrote the existing bank"
    );
    let permission_example = instance.get_typed_func::<(), i32>(&mut store, "permissionExample")?;
    ensure!(
        permission_example.call(&mut store, ())? == 1,
        "Kotlin transaction locals did not survive commit or restore on abort"
    );
    let value_example = instance.get_typed_func::<(), i32>(&mut store, "valueExample")?;
    ensure!(
        value_example.call(&mut store, ())? == 1,
        "Kotlin transaction results or abort exceptions were incorrect"
    );
    let implicit_example =
        instance.get_typed_func::<(), i32>(&mut store, "implicitReferenceExample")?;
    ensure!(
        implicit_example.call(&mut store, ())? == 1,
        "implicit references lost identity or survived an aborted field assignment"
    );
    let graph_example =
        instance.get_typed_func::<(), i32>(&mut store, "permissionIdentityGraphExample")?;
    for repetition in 0..3 {
        ensure!(
            graph_example.call(&mut store, ())? == 1,
            "Kotlin cyclic graph identity, permissions, or abort restoration failed on repetition {repetition}"
        );
    }
    drop(store);

    let recovered = reopen_and_recover_file_backed_region(&tx_log_path)?;
    ensure!(
        recovered.root_object_ids.len() == 1,
        "expected one recovered Kotlin root, got {:?}",
        recovered.root_object_ids
    );
    ensure!(
        recovered.object_winners.len() >= 4,
        "expected recovered Bank, Account, and note records, got {}",
        recovered.object_winners.len()
    );
    let root_winner = recovered
        .object_winners
        .iter()
        .find(|winner| winner.object_id == recovered.root_object_ids[0])
        .context("root ObjectId did not have a recovered object record")?;
    let alice_ref = recovered_object_ref_field(&root_winner.record_bytes, 3, 0)?
        .context("recovered Bank alice field was null")?;
    let bob_ref = recovered_object_ref_field(&root_winner.record_bytes, 3, 1)?
        .context("recovered Bank bob field was null")?;
    let note_ref = recovered_object_ref_field(&root_winner.record_bytes, 3, 2)?
        .context("recovered Bank note field was null")?;
    ensure!(
        alice_ref != bob_ref,
        "alice and bob should be distinct accounts"
    );
    let alice = recovered
        .object_winners
        .iter()
        .find(|winner| winner.object_id == alice_ref)
        .context("recovered alice ObjectId did not have an Account record")?;
    let bob = recovered
        .object_winners
        .iter()
        .find(|winner| winner.object_id == bob_ref)
        .context("recovered bob ObjectId did not have an Account record")?;
    ensure!(
        recovered
            .object_winners
            .iter()
            .any(|winner| winner.object_id == note_ref),
        "recovered note ObjectId did not have a persistent object record"
    );
    ensure!(
        recovered_object_i64_field(&alice.record_bytes, 1, 0)? == 0,
        "alice balance was not recovered after withdrawal through the surviving reference"
    );
    ensure!(
        recovered_object_i64_field(&bob.record_bytes, 1, 0)? == 300,
        "bob balance was not recovered after transfer"
    );
    recovered_durable_kotlin_funcref_count(&recovered, module_fingerprint, &registered_funcs)?;
    Ok(())
}

#[test]
fn kotlin_successful_detach_preserves_identity_and_scalar_readout() -> Result<()> {
    let Some(wasm_path) = build_kotlin_bank_example()? else {
        println!("skipping Kotlin detach test: gradle is unavailable");
        return Ok(());
    };
    let sidecar = parse_kotlin_sidecar(
        std::fs::read("examples/transaction-kotlin/bank/build/txnGlobals/twasm.kotlin.json")?
            .as_slice(),
    )?;
    let (rewritten, _) = rewrite_kotlin_module(&std::fs::read(wasm_path)?, &sidecar)?;
    let mut imported_functions = 0;
    let mut body_index = 0;
    let mut detach_index = None;
    let mut functions = BTreeMap::new();
    for payload in Parser::new(0).parse_all(&rewritten) {
        match payload? {
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    if matches!(import?.ty, TypeRef::Func(_) | TypeRef::FuncExact(_)) {
                        imported_functions += 1;
                    }
                }
            }
            Payload::ExportSection(section) => {
                for export in section {
                    let export = export?;
                    if export.name == "successfulDetachExample" {
                        detach_index = Some(export.index);
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                let mut gets = 0;
                let mut sets = 0;
                let mut callees = Vec::new();
                for operator in body.get_operators_reader()? {
                    match operator? {
                        Operator::TStructGet { .. } => gets += 1,
                        Operator::TStructSet { .. } => sets += 1,
                        Operator::Call { function_index }
                        | Operator::ReturnCall { function_index }
                        | Operator::TCall { function_index } => callees.push(function_index),
                        _ => {}
                    }
                }
                functions.insert(imported_functions + body_index, (gets, sets, callees));
                body_index += 1;
            }
            _ => {}
        }
    }
    ensure!(detach_index.is_some(), "missing compiled detach example");
    let mut pending = vec![detach_index.unwrap()];
    let mut visited = BTreeSet::new();
    let mut detach_gets = 0;
    let mut detach_sets = 0;
    while let Some(function_index) = pending.pop() {
        if !visited.insert(function_index) {
            continue;
        }
        if let Some((gets, sets, callees)) = functions.get(&function_index) {
            detach_gets += gets;
            detach_sets += sets;
            pending.extend(callees);
        }
    }
    ensure!(
        detach_gets > 0 && detach_sets > 0,
        "detach example must lower reads and writes into native transactional operations"
    );
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        // Recovery needs the storage's runtime gone, so the durable check
        // compares two runs: startup alone, and startup plus three detaches.
        let mut startup_objects = None;
        for (durable, repetitions) in [(false, 3), (true, 0), (true, 3)] {
            let directory = tempfile::tempdir()?;
            let mut config = Config::new();
            config
                .wasm_gc(true)
                .wasm_function_references(true)
                .wasm_tail_call(true)
                .collector(collector)
                .retain_wasm_bytecode(true);
            let engine = Engine::new(&config)?;
            let Some(module) = compile_kotlin_module(
                &engine,
                &rewritten,
                "kotlin_successful_detach_preserves_identity_and_scalar_readout",
            )?
            else {
                return Ok(());
            };
            let mut linker = Linker::new(&engine);
            wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |ctx| ctx)?;
            let mut store = Store::new(&engine, wasmtime_wasi::WasiCtxBuilder::new().build_p1());
            if durable {
                store.create_transaction_storage(
                    &module,
                    directory.path().join("memory"),
                    directory.path().join("log"),
                    64,
                )?;
            }
            let instance = if durable {
                linker.instantiate(&mut store, &module)?
            } else {
                let fingerprint = module_fingerprint_bytes_for_test(&rewritten);
                let instance = linker.instantiate_with_transaction_module_namespace(
                    &mut store,
                    &module,
                    TransactionModuleNamespace::new(fingerprint),
                )?;
                register_module_defined_durable_func_refs_with_fingerprint_for_test(
                    &mut store,
                    &instance,
                    fingerprint,
                )?;
                instance
            };
            instance
                .get_typed_func::<(), ()>(&mut store, "_start")?
                .call(&mut store, ())?;
            let detach =
                instance.get_typed_func::<(), i32>(&mut store, "successfulDetachExample")?;
            for repetition in 0..repetitions {
                store.gc(None)?;
                ensure!(
                    detach.call(&mut store, ())? == 1,
                    "successful detach lost identity, authority, or scalar readout: {collector:?}, durable={durable}, repetition={repetition}"
                );
            }
            if durable {
                drop(store);
                let objects = reopen_and_recover_file_backed_region(&directory.path().join("log"))?
                    .object_winners
                    .len();
                match startup_objects {
                    None => startup_objects = Some(objects),
                    Some(expected) => ensure!(
                        objects == expected,
                        "local-only Kotlin detach graph must not add durable object records: {objects} after detaches, {expected} after startup"
                    ),
                }
            }
        }
    }
    Ok(())
}

#[test]
fn kotlin_inline_transactions_publish_locals_and_restore_them_on_abort() -> Result<()> {
    let input = wat::parse_str(
        r#"
            (module
              (type $Account (struct (field $balance (mut i64))))
              (import "twasm.transaction" "begin" (func $begin))
              (import "twasm.transaction" "end" (func $end))
              (import "twasm.transaction" "abort" (func $abort (param i32)))
              (func (export "run") (result i64 i64 i32)
                (local $withdraw_amount i64)
                (local $x (ref null $Account))
                (local $z (ref null $Account))
                (local $observed_balance i64)
                (local $scratch (ref $Account))
                (local.set $x (ref.null $Account))
                (call $begin)
                (local.set $x
                  (local.tee $scratch (struct.new $Account (i64.const 42))))
                (local.set $withdraw_amount (struct.get $Account $balance (local.get $x)))
                (call $end)
                (call $begin)
                (local.set $z (local.get $x))
                (struct.set $Account $balance (local.get $z) (i64.const 99))
                (call $end)
                (call $begin)
                (local.set $withdraw_amount (i64.const 999))
                (local.set $x (struct.new $Account (i64.const 777)))
                (struct.set $Account $balance (local.get $z) (i64.const -1))
                (call $abort (i32.const 7))
                (call $end)
                (call $begin)
                (local.set $observed_balance
                  (struct.get $Account $balance (ref.cast (ref $Account) (local.get $x))))
                (call $end)
                (local.get $withdraw_amount)
                (local.get $observed_balance)
                (ref.eq (local.get $x) (local.get $z))))
        "#,
    )?;
    let sidecar = parse_kotlin_sidecar(
        br#"{
          "version": 1,
          "module": "kotlin-inline-permissions",
          "persistentTypes": [{
            "name": "Account", "kind": "struct",
            "fields": [{ "name": "balance", "kind": "i64", "nullable": false }]
          }],
          "transactionFunctions": [], "roots": []
        }"#
        .as_slice(),
    )?;
    let (rewritten, _) = rewrite_kotlin_module(&input, &sidecar)?;
    let printed = wasmprinter::print_bytes(&rewritten)?;
    ensure!(
        !printed.contains("twasm.transaction"),
        "transaction marker imports survived rewrite"
    );
    ensure!(
        printed.matches("tblock").count() == 4,
        "expected four independent transaction blocks: {printed}"
    );
    let mut config = Config::new();
    config.wasm_gc(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, &rewritten)?;
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[])?;
    let run = instance.get_typed_func::<(), (i64, i64, i32)>(&mut store, "run")?;
    assert_eq!(run.call(&mut store, ())?, (42, 99, 1));
    Ok(())
}

#[test]
fn kotlin_checked_transaction_end_distinguishes_commit_from_zero_code_abort() -> Result<()> {
    let input = wat::parse_str(
        r#"
        (module
          (import "twasm.transaction" "begin" (func $begin))
          (import "twasm.transaction" "end_result" (func $end (result i32)))
          (import "twasm.transaction" "abort" (func $abort (param i32)))
          (func (export "commit") (result i64)
            (local $result i64)
            call $begin
            i64.const 42 local.set $result
            call $end
            if else unreachable end
            local.get $result)
          (func (export "abort") (result i32 i64)
            (local $result i64)
            i64.const 7 local.set $result
            call $begin
            i64.const 999 local.set $result
            i32.const 0 call $abort
            call $end
            local.get $result))
    "#,
    )?;
    let sidecar = parse_kotlin_sidecar(
        br#"{
        "version": 1, "module": "checked-result",
        "persistentTypes": [], "transactionFunctions": [], "roots": []
    }"#
        .as_slice(),
    )?;
    let (output, _) = rewrite_kotlin_module(&input, &sidecar)?;
    let engine = Engine::default();
    let module = Module::new(&engine, output)?;
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i64>(&mut store, "commit")?
            .call(&mut store, ())?,
        42
    );
    assert_eq!(
        instance
            .get_typed_func::<(), (i32, i64)>(&mut store, "abort")?
            .call(&mut store, ())?,
        (0, 7)
    );
    Ok(())
}

#[test]
fn kotlin_checked_results_box_and_unbox_scalars_without_leaking_permissions() -> Result<()> {
    let input = wat::parse_str(
        r#"
        (module
          (type $kotlin.Long (struct (field $value (mut i64))))
          (type $kotlin.Byte (struct (field $value (mut i8))))
          (import "twasm.transaction" "begin" (func $begin))
          (import "twasm.transaction" "end_result" (func $end (result i32)))
          (func (export "run") (result i64 i32 i32)
            (local $long (ref null $kotlin.Long))
            (local $byte (ref null $kotlin.Byte))
            i64.const 42 struct.new $kotlin.Long local.set $long
            call $begin
            i32.const -1 struct.new $kotlin.Byte local.set $byte
            call $end drop
            local.get $long struct.get $kotlin.Long $value
            local.get $byte struct.get_s $kotlin.Byte $value
            local.get $byte struct.get_u $kotlin.Byte $value))
    "#,
    )?;
    let sidecar = parse_kotlin_sidecar(
        br#"{
        "version": 1, "module": "boxed-result",
        "gcWasm": { "capture": "allModuleGcTypes", "denyTypes": [] },
        "persistentTypes": [], "transactionFunctions": [], "roots": []
    }"#
        .as_slice(),
    )?;
    let (output, _) = rewrite_kotlin_module(&input, &sidecar)?;
    let mut config = Config::new();
    config.wasm_gc(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, output)?;
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), (i64, i32, i32)>(&mut store, "run")?
            .call(&mut store, ())?,
        (42, -1, 255)
    );
    Ok(())
}

#[test]
fn kotlin_promotes_ordinary_wasmgc_objects() -> Result<()> {
    let input = wat::parse_str(
        r#"
        (module
          (type $account (struct (field (mut i64))))
          (type $accounts (array (mut (ref null $account))))
          (type $bank
            (struct
              (field (mut (ref null $account)))
              (field (mut (ref null $account)))
              (field (mut (ref null $accounts)))))
          (pglobal $root (mut (ref null $bank)) (ref.null $bank))
          (func (export "publish") (local $alice (ref $account))
            i64.const 100
            struct.new $account
            local.tee $alice
            local.get $alice
            local.get $alice
            i32.const 2
            array.new $accounts
            struct.new $bank
            tglobal.set $root))
        "#,
    )?;
    let sidecar = parse_kotlin_sidecar(
        br#"{
          "version": 1,
          "module": "kotlin-shaped-promotion",
          "persistentTypes": [],
          "transactionFunctions": ["publish"],
          "roots": []
        }"#
        .as_slice(),
    )?;

    let (rewritten, report) = rewrite_kotlin_module(&input, &sidecar)?;
    ensure!(
        report.rewritten_tfuncs == 1,
        "expected publish to be marked"
    );
    ensure!(
        report.rewritten_object_ops == 0,
        "ordinary constructors should remain ordinary until promotion: {report:?}"
    );
    let printed = wasmprinter::print_bytes(&rewritten)?;
    ensure!(
        printed.contains("struct.new"),
        "missing ordinary struct.new"
    );
    ensure!(printed.contains("array.new"), "missing ordinary array.new");
    ensure!(
        !printed.contains("tstruct.new"),
        "constructor was eagerly transactional"
    );
    ensure!(
        !printed.contains("tarray.new"),
        "constructor was eagerly transactional"
    );

    let temp = tempfile::tempdir()?;
    let tmemory_path = temp.path().join("kotlin-shaped.tmemory");
    let tx_log_path = temp.path().join("kotlin-shaped.txlog");
    let mut config = Config::new();
    config
        .wasm_bulk_memory(true)
        .wasm_gc(true)
        .wasm_reference_types(true)
        .wasm_function_references(true)
        .wasm_tail_call(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, &rewritten)?;
    let mut store = Store::new(&engine, ());
    create_file_backed_storage_for_test(&mut store, tmemory_path, tx_log_path.clone(), 64)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let publish = instance.get_typed_func::<(), ()>(&mut store, "publish")?;
    publish.call(&mut store, ())?;
    drop(store);

    let recovered = reopen_and_recover_file_backed_region(&tx_log_path)?;
    ensure!(
        recovered.root_object_ids.len() == 1,
        "expected one recovered Kotlin root, got {:?}",
        recovered.root_object_ids
    );
    ensure!(
        recovered.object_winners.len() >= 3,
        "expected recovered Bank, Account, and Accounts records, got {}",
        recovered.object_winners.len()
    );
    ensure!(
        recovered
            .object_winners
            .iter()
            .any(|winner| winner.object_id == recovered.root_object_ids[0]),
        "root ObjectId was not recovered as an object record"
    );
    let root_winner = recovered
        .object_winners
        .iter()
        .find(|winner| winner.object_id == recovered.root_object_ids[0])
        .expect("root ObjectId should have a recovered object record");
    let alice_ref = recovered_object_ref_field(&root_winner.record_bytes, 3, 0)?;
    let mirror_ref = recovered_object_ref_field(&root_winner.record_bytes, 3, 1)?;
    ensure!(
        alice_ref == mirror_ref,
        "promotion did not preserve repeated GC-ref aliasing: {alice_ref:?} != {mirror_ref:?}"
    );
    let alice_object_id =
        alice_ref.context("promoted repeated GC-ref alias resolved to null ObjectId")?;
    ensure!(
        recovered
            .object_winners
            .iter()
            .any(|winner| winner.object_id == alice_object_id),
        "aliased Account ObjectId did not have a recovered object record"
    );
    let accounts_ref = recovered_object_ref_field(&root_winner.record_bytes, 3, 2)?;
    let accounts_object_id =
        accounts_ref.context("Bank accounts field resolved to null ObjectId")?;
    ensure!(
        recovered
            .object_winners
            .iter()
            .any(|winner| winner.object_id == accounts_object_id),
        "Bank accounts field did not point at a recovered persistent array record"
    );
    Ok(())
}

fn recovered_object_ref_field(
    record_bytes: &[u8],
    field_count: usize,
    field_index: usize,
) -> Result<Option<u64>> {
    #[cfg(not(feature = "transaction-address-offset"))]
    const OBJECT_VALUE_ABI_TAG_REF: u32 = 5;
    const OBJECT_VALUE_RECORD_LEN: usize = 20;

    ensure!(field_index < field_count, "field index out of range");
    let payload_len = field_count
        .checked_mul(OBJECT_VALUE_RECORD_LEN)
        .context("object payload length overflow")?;
    ensure!(
        record_bytes.len() >= payload_len,
        "recovered object record is shorter than its payload"
    );
    let payload_start = record_bytes.len() - payload_len;
    let field_offset = payload_start + field_index * OBJECT_VALUE_RECORD_LEN;
    let tag = u32::from_le_bytes(
        record_bytes[field_offset..field_offset + 4]
            .try_into()
            .unwrap(),
    );
    let low = u64::from_le_bytes(
        record_bytes[field_offset + 4..field_offset + 12]
            .try_into()
            .unwrap(),
    );
    let high = u64::from_le_bytes(
        record_bytes[field_offset + 12..field_offset + 20]
            .try_into()
            .unwrap(),
    );
    // Direct-offset slots carry the physical address in `low` and the
    // identity plus one in `high`; a null slot is all zero.
    #[cfg(feature = "transaction-address-offset")]
    {
        const OBJECT_VALUE_ABI_TAG_DIRECT_REF: u32 = 9;
        ensure!(
            tag == OBJECT_VALUE_ABI_TAG_DIRECT_REF && (low != 0 || high == 0),
            "expected persistent direct ref slot, got tag={tag} low={low} high={high}"
        );
        Ok(high.checked_sub(1))
    }
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        ensure!(
            tag == OBJECT_VALUE_ABI_TAG_REF && high == 0,
            "expected persistent object ref slot, got tag={tag} low={low} high={high}"
        );
        Ok(low.checked_sub(1))
    }
}

fn recovered_object_i64_field(
    record_bytes: &[u8],
    field_count: usize,
    field_index: usize,
) -> Result<i64> {
    const OBJECT_VALUE_ABI_TAG_I64: u32 = 1;
    const OBJECT_VALUE_RECORD_LEN: usize = 20;

    ensure!(field_index < field_count, "field index out of range");
    let payload_len = field_count
        .checked_mul(OBJECT_VALUE_RECORD_LEN)
        .context("object payload length overflow")?;
    ensure!(
        record_bytes.len() >= payload_len,
        "recovered object record is shorter than its payload"
    );
    let payload_start = record_bytes.len() - payload_len;
    let field_offset = payload_start + field_index * OBJECT_VALUE_RECORD_LEN;
    let tag = u32::from_le_bytes(
        record_bytes[field_offset..field_offset + 4]
            .try_into()
            .unwrap(),
    );
    let low = u64::from_le_bytes(
        record_bytes[field_offset + 4..field_offset + 12]
            .try_into()
            .unwrap(),
    );
    let high = u64::from_le_bytes(
        record_bytes[field_offset + 12..field_offset + 20]
            .try_into()
            .unwrap(),
    );
    ensure!(
        tag == OBJECT_VALUE_ABI_TAG_I64 && high == 0,
        "expected i64 object field slot, got tag={tag} low={low} high={high}"
    );
    Ok(low as i64)
}

fn recovered_durable_kotlin_funcref_count(
    recovered: &TransactionPersistenceRecoveredRegion,
    module_fingerprint: u64,
    registered_funcs: &[RegisteredModuleDefinedDurableFuncRefForTest],
) -> Result<usize> {
    const OBJECT_KIND_STRUCT: u16 = 0;
    const OBJECT_KIND_ARRAY: u16 = 1;
    const OBJECT_VALUE_ABI_TAG_FUNCREF: u32 = 6;
    const OBJECT_VALUE_RECORD_LEN: usize = 20;
    const TX_OBJECT_HEADER_LEN: usize = 32;
    const TX_ARRAY_HEADER_LEN: usize = 40;
    const BUILTIN_FUNC_TYPE_LAYOUT_ID: u32 = 5;

    let registered_function_indices = registered_funcs
        .iter()
        .map(|func| func.function_index)
        .collect::<BTreeSet<_>>();
    let mut count = 0;
    for winner in &recovered.object_winners {
        let bytes = &winner.record_bytes;
        if bytes.len() < TX_OBJECT_HEADER_LEN {
            continue;
        }
        let kind = u16::from_le_bytes(bytes[20..22].try_into().unwrap());
        let payload_start = match kind {
            OBJECT_KIND_STRUCT => TX_OBJECT_HEADER_LEN,
            OBJECT_KIND_ARRAY => TX_ARRAY_HEADER_LEN,
            _ => continue,
        };
        if bytes.len() < payload_start {
            continue;
        }
        let payload = &bytes[payload_start..];
        ensure!(
            payload.len() % OBJECT_VALUE_RECORD_LEN == 0,
            "recovered Kotlin object payload has non-canonical ABI slot length"
        );
        for slot in payload.chunks_exact(OBJECT_VALUE_RECORD_LEN) {
            let tag = u32::from_le_bytes(slot[0..4].try_into().unwrap());
            if tag != OBJECT_VALUE_ABI_TAG_FUNCREF {
                continue;
            }
            let low = u64::from_le_bytes(slot[4..12].try_into().unwrap());
            let high = u64::from_le_bytes(slot[12..20].try_into().unwrap());
            let function_index = u32::try_from(high & u64::from(u32::MAX)).unwrap();
            let type_layout_id = u32::try_from(high >> 32).unwrap();
            ensure!(
                low == module_fingerprint,
                "recovered Kotlin funcref used unexpected module fingerprint"
            );
            ensure!(
                type_layout_id == BUILTIN_FUNC_TYPE_LAYOUT_ID,
                "recovered Kotlin funcref used unexpected type layout id"
            );
            ensure!(
                registered_function_indices.contains(&function_index),
                "recovered Kotlin funcref used unregistered function index {function_index}"
            );
            count += 1;
        }
    }
    Ok(count)
}

#[derive(Debug, Default)]
struct KotlinTransactionShape {
    tfuncs: usize,
    tfunc_names: BTreeSet<String>,
    tstruct_gets: usize,
    tstruct_sets: usize,
    tarray_gets: usize,
    tarray_sets: usize,
    marker_imports: usize,
}

fn kotlin_transaction_shape(bytes: &[u8]) -> Result<KotlinTransactionShape> {
    let mut shape = KotlinTransactionShape::default();
    let mut transaction_types = Vec::new();
    let mut function_types = Vec::new();
    let mut function_names = BTreeMap::<u32, BTreeSet<String>>::new();

    for payload in Parser::new(0).parse_all(bytes) {
        match payload.context("failed to parse rewritten Kotlin wasm payload")? {
            Payload::TypeSection(section) => {
                for group in section {
                    for ty in group
                        .context("failed to parse rewritten Kotlin type group")?
                        .into_types()
                    {
                        transaction_types.push(matches!(
                            ty.composite_type.inner,
                            CompositeInnerType::Func(ref func) if func.transaction()
                        ));
                    }
                }
            }
            Payload::ImportSection(section) => {
                for import in section.into_imports() {
                    let import = import.context("failed to parse rewritten Kotlin import")?;
                    if import.module.starts_with("twasm") {
                        shape.marker_imports += 1;
                    }
                    if let TypeRef::Func(index) | TypeRef::FuncExact(index) = import.ty {
                        function_types.push(index);
                    }
                }
            }
            Payload::FunctionSection(section) => {
                for ty in section {
                    function_types.push(ty.context("failed to parse rewritten Kotlin function")?);
                }
            }
            Payload::CustomSection(section)
                if section.name() == OBSOLETE_TRANSACTION_OBJECTS_CUSTOM_SECTION =>
            {
                bail!("rewritten Kotlin module retained obsolete transaction object metadata");
            }
            Payload::CustomSection(section) => {
                let KnownCustom::Name(name_section) = section.as_known() else {
                    continue;
                };
                for subsection in name_section {
                    let subsection =
                        subsection.context("failed to parse rewritten Kotlin name subsection")?;
                    let Name::Function(map) = subsection else {
                        continue;
                    };
                    for naming in map {
                        let naming =
                            naming.context("failed to parse rewritten Kotlin function name")?;
                        function_names
                            .entry(naming.index)
                            .or_default()
                            .insert(naming.name.to_string());
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                let mut reader = body
                    .get_operators_reader()
                    .context("failed to read rewritten Kotlin operators")?;
                while !reader.eof() {
                    match reader
                        .read()
                        .context("failed to parse rewritten Kotlin operator")?
                    {
                        Operator::TStructGet { .. }
                        | Operator::TStructGetS { .. }
                        | Operator::TStructGetU { .. } => {
                            shape.tstruct_gets += 1;
                        }
                        Operator::TStructSet { .. } => {
                            shape.tstruct_sets += 1;
                        }
                        Operator::TArrayGet { .. }
                        | Operator::TArrayGetS { .. }
                        | Operator::TArrayGetU { .. }
                        | Operator::TArrayLen => {
                            shape.tarray_gets += 1;
                        }
                        Operator::TArraySet { .. } => {
                            shape.tarray_sets += 1;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let tfunc_indices = function_types
        .into_iter()
        .enumerate()
        .filter_map(|(function, ty)| {
            transaction_types
                .get(ty as usize)
                .copied()
                .unwrap_or(false)
                .then_some(function as u32)
        })
        .collect::<Vec<_>>();
    shape.tfuncs = tfunc_indices.len();
    for index in tfunc_indices {
        if let Some(names) = function_names.get(&index) {
            shape.tfunc_names.extend(names.iter().cloned());
        }
    }

    Ok(shape)
}

fn build_kotlin_bank_example() -> Result<Option<std::path::PathBuf>> {
    let build = KOTLIN_BANK_BUILD.get_or_init(|| Mutex::new(None));
    let mut cached = build.lock().expect("Kotlin bank build mutex poisoned");
    if let Some(wasm_path) = cached.as_ref() {
        if wasm_path.is_file() {
            return Ok(Some(wasm_path.clone()));
        }
    }

    if !gradle_available() {
        return Ok(None);
    }

    let example_dir = Path::new("examples/transaction-kotlin");
    let status = Command::new("gradle")
        .arg(":bank:clean")
        .arg(":bank:compileDevelopmentExecutableKotlinWasmWasi")
        .arg(":initialization-test:compileDevelopmentExecutableKotlinWasmWasi")
        .arg(":reopen-test:compileDevelopmentExecutableKotlinWasmWasi")
        .current_dir(example_dir)
        .status()
        .with_context(|| format!("failed to run gradle in {}", example_dir.display()))?;

    if !status.success() {
        bail!("gradle :bank:compileDevelopmentExecutableKotlinWasmWasi failed with {status}");
    }

    let wasm_path = find_bank_wasm_artifact(example_dir)?;
    *cached = Some(wasm_path.clone());
    Ok(Some(wasm_path))
}

fn find_bank_wasm_artifact(example_dir: &Path) -> Result<std::path::PathBuf> {
    let build_dir = example_dir.join("bank/build/compileSync/wasmWasi/main/developmentExecutable");
    let mut wasm_files = Vec::new();
    collect_wasm_files(&build_dir, &mut wasm_files)
        .with_context(|| format!("failed to scan {}", build_dir.display()))?;

    ensure!(
        !wasm_files.is_empty(),
        "Kotlin bank build did not emit a wasm artifact under {}",
        build_dir.display()
    );
    ensure!(
        wasm_files.len() == 1,
        "Kotlin bank build emitted multiple wasm artifacts under {}: {:?}",
        build_dir.display(),
        wasm_files
    );

    Ok(wasm_files.remove(0))
}

fn collect_wasm_files(dir: &Path, wasm_files: &mut Vec<std::path::PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_wasm_files(&path, wasm_files)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "wasm")
        {
            wasm_files.push(path);
        }
    }
    Ok(())
}
