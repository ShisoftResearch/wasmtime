#![cfg(all(feature = "transaction", unix))]

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_derive::{Deserialize, Serialize};
use wasmtime::_internal::transaction_persistence::{
    module_fingerprint_bytes_for_test,
    register_module_defined_durable_func_refs_with_fingerprint_for_test,
};
use wasmtime::{
    Collector, Config, Engine, Instance, Linker, Module, Store, TransactionModuleNamespace,
};
use wasmtime_transaction_tools::kotlin_metadata::parse_kotlin_sidecar;
use wasmtime_transaction_tools::kotlin_rewrite::rewrite_kotlin_module;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseManifest {
    upstream_revision: String,
    source_prefix: String,
    cases: Vec<SemanticCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SemanticCase {
    export: String,
    kind: String,
    sources: Vec<String>,
    checks: Vec<String>,
    adaptation: String,
    category: String,
}

#[derive(Deserialize)]
struct SourceInventory {
    junit: Vec<SourceTest>,
}

#[derive(Deserialize)]
struct SourceTest {
    path: String,
    methods: Vec<String>,
}

#[derive(Serialize)]
struct ExportResult {
    export: String,
    collector: String,
    attempt: usize,
    status: String,
    detail: Option<String>,
}

fn instantiate_pilot(
    engine: &Engine,
    module: &Module,
    rewritten: &[u8],
) -> wasmtime::anyhow::Result<(Store<wasmtime_wasi::p1::WasiP1Ctx>, Instance)> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |context| context)?;
    add_index_oracle(&mut linker)?;
    linker.func_wrap("twasm.transaction", "begin", || ())?;
    linker.func_wrap("twasm.transaction", "end_result", || 1i32)?;
    let mut store = Store::new(engine, wasmtime_wasi::WasiCtxBuilder::new().build_p1());
    store.set_epoch_deadline(1);
    let fingerprint = module_fingerprint_bytes_for_test(rewritten);
    let instance = linker.instantiate_with_transaction_module_namespace(
        &mut store,
        module,
        TransactionModuleNamespace::new(fingerprint),
    )?;
    let registered_functions = register_module_defined_durable_func_refs_with_fingerprint_for_test(
        &mut store,
        &instance,
        fingerprint,
    )?;
    wasmtime::anyhow::ensure!(!registered_functions.is_empty());
    instance
        .get_typed_func::<(), ()>(&mut store, "_start")?
        .call(&mut store, ())?;
    Ok((store, instance))
}

fn add_index_oracle(linker: &mut Linker<wasmtime_wasi::p1::WasiP1Ctx>) -> wasmtime::Result<()> {
    const ABSENT: i64 = 1 << 32;
    let entries = Arc::new(Mutex::new(BTreeMap::<i32, i32>::new()));
    let state = entries.clone();
    linker.func_wrap("deuce.oracle", "reset", move || {
        state.lock().unwrap().clear()
    })?;
    let state = entries.clone();
    linker.func_wrap("deuce.oracle", "get", move |key: i32| {
        state
            .lock()
            .unwrap()
            .get(&key)
            .map(|value| i64::from(*value))
            .unwrap_or(ABSENT)
    })?;
    let state = entries.clone();
    linker.func_wrap("deuce.oracle", "put", move |key: i32, value: i32| {
        state.lock().unwrap().insert(key, value);
    })?;
    let state = entries.clone();
    linker.func_wrap(
        "deuce.oracle",
        "put_if_absent",
        move |key: i32, value: i32| {
            let mut entries = state.lock().unwrap();
            match entries.entry(key) {
                std::collections::btree_map::Entry::Occupied(entry) => i64::from(*entry.get()),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(value);
                    ABSENT
                }
            }
        },
    )?;
    let state = entries.clone();
    linker.func_wrap("deuce.oracle", "remove", move |key: i32| {
        i32::from(state.lock().unwrap().remove(&key).is_some())
    })?;
    linker.func_wrap(
        "deuce.oracle",
        "next",
        move |after: i64, lower: i64, upper: i64| {
            let lower = lower.max(after.saturating_add(1)).max(i64::from(i32::MIN));
            if lower >= upper || lower > i64::from(i32::MAX) {
                return ABSENT;
            }
            let upper = if upper > i64::from(i32::MAX) {
                Bound::Unbounded
            } else {
                Bound::Excluded(upper as i32)
            };
            entries
                .lock()
                .unwrap()
                .range((Bound::Included(lower as i32), upper))
                .next()
                .map(|(key, _)| i64::from(*key))
                .unwrap_or(ABSENT)
        },
    )?;
    Ok(())
}

fn call_bounded_probe(
    engine: &Engine,
    instance: &Instance,
    store: &mut Store<wasmtime_wasi::p1::WasiP1Ctx>,
    name: &str,
) -> wasmtime::Result<i32> {
    store.set_epoch_deadline(1);
    let engine = engine.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        if receiver.recv_timeout(Duration::from_secs(30)).is_err() {
            engine.increment_epoch();
        }
    });
    let outcome = instance
        .get_typed_func::<(), i32>(&mut *store, name)
        .and_then(|function| function.call(&mut *store, ()))
        .and_then(|value| store.gc(None).map(|()| value));
    let _ = sender.send(());
    watchdog.join().unwrap();
    outcome
}

fn case_manifest() -> wasmtime::anyhow::Result<CaseManifest> {
    Ok(serde_json::from_slice(include_bytes!(
        "../reports/deuce-stm-assessment/pilot/cases.json"
    ))?)
}

#[test]
fn deuce_case_manifest_maps_known_source_methods_and_every_kotlin_export()
-> wasmtime::anyhow::Result<()> {
    let manifest = case_manifest()?;
    assert_eq!(
        manifest.upstream_revision,
        "02736869b9c159869b4946cdf3bbefbf9dca7970"
    );
    let inventory: SourceInventory = serde_json::from_slice(include_bytes!(
        "../reports/deuce-stm-assessment/inventory.json"
    ))?;
    let methods = inventory
        .junit
        .iter()
        .flat_map(|source| {
            source
                .methods
                .iter()
                .map(|method| format!("{}#{method}", source.path))
        })
        .collect::<BTreeSet<_>>();
    let mut exports = BTreeSet::new();
    for case in &manifest.cases {
        assert!(exports.insert(case.export.clone()), "duplicate export");
        assert!(!case.checks.is_empty(), "{} has no checks", case.export);
        assert!(case.checks.iter().all(|check| !check.trim().is_empty()));
        assert!(!case.adaptation.trim().is_empty());
        assert!(matches!(case.category.as_str(), "transaction" | "utility"));
        assert!(matches!(
            case.kind.as_str(),
            "adapted" | "partial" | "additional"
        ));
        assert_eq!(case.sources.is_empty(), case.kind == "additional");
        for source in &case.sources {
            assert!(
                methods.contains(&format!("{}{source}", manifest.source_prefix)),
                "unknown source method: {source}"
            );
        }
    }
    let sources = [
        include_str!(
            "../reports/deuce-stm-assessment/pilot/workloads/src/wasmWasiMain/kotlin/Main.kt"
        ),
        include_str!(
            "../reports/deuce-stm-assessment/pilot/workloads/src/wasmWasiMain/kotlin/Updates.kt"
        ),
        include_str!(
            "../reports/deuce-stm-assessment/pilot/workloads/src/wasmWasiMain/kotlin/Layouts.kt"
        ),
        include_str!(
            "../reports/deuce-stm-assessment/pilot/workloads/src/wasmWasiMain/kotlin/BankDispatch.kt"
        ),
        include_str!(
            "../reports/deuce-stm-assessment/pilot/workloads/src/wasmWasiMain/kotlin/ListChecks.kt"
        ),
        include_str!(
            "../reports/deuce-stm-assessment/pilot/workloads/src/wasmWasiMain/kotlin/RemainingSerial.kt"
        ),
        include_str!(
            "../reports/deuce-stm-assessment/pilot/workloads/src/wasmWasiMain/kotlin/Utilities.kt"
        ),
    ];
    let mut declared = BTreeSet::new();
    for source in sources {
        for declaration in source.split("@WasmExport").skip(1) {
            let name = declaration
                .trim_start()
                .strip_prefix("fun ")
                .and_then(|function| function.split_once('('))
                .map(|(name, _)| name)
                .expect("expected named function immediately after @WasmExport");
            assert!(declared.insert(name.to_owned()), "duplicate Kotlin export");
        }
    }
    assert_eq!(exports, declared);
    Ok(())
}

#[test]
#[ignore = "requires the compiled Deuce Kotlin pilot and TWASM_DEUCE_PILOT_WASM"]
fn deuce_bank_dispatch_gc_reclaims_between_calls() -> wasmtime::anyhow::Result<()> {
    let input = std::env::var_os("TWASM_DEUCE_PILOT_WASM")
        .ok_or_else(|| wasmtime::anyhow::anyhow!("set TWASM_DEUCE_PILOT_WASM"))?;
    let metadata = parse_kotlin_sidecar(
        std::fs::read("reports/deuce-stm-assessment/pilot/metadata.json")?.as_slice(),
    )?;
    let (rewritten, _) = rewrite_kotlin_module(&std::fs::read(input)?, &metadata)?;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config
            .wasm_gc(true)
            .wasm_tail_call(true)
            .collector(collector);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, &rewritten)?;
        let (mut store, instance) = instantiate_pilot(&engine, &module, &rewritten)?;
        let transfer = instance.get_typed_func::<(), i32>(&mut store, "bankInterfaceTransfer")?;
        assert_eq!(transfer.call(&mut store, ())?, 1);
        let baseline = store.transaction_gc()?;
        assert!(!baseline.deferred);
        assert!(baseline.reclaimed_objects >= 3);
        for round in 0..200 {
            assert_eq!(transfer.call(&mut store, ())?, 1);
            let report = store.transaction_gc()?;
            assert!(!report.deferred);
            assert!(report.reclaimed_objects >= 3, "round={round}, {report:?}");
            assert_eq!(report.live_objects, baseline.live_objects, "round={round}");
            assert_eq!(
                report.retained_records, baseline.retained_records,
                "round={round}"
            );
            assert_eq!(
                report.volatile_record_bytes, baseline.volatile_record_bytes,
                "round={round}"
            );
            assert_eq!(
                report.volatile_capacity_bytes, baseline.volatile_capacity_bytes,
                "round={round}"
            );
            store.gc(None)?;
        }
        println!("BankDispatch GC bounded after 201 calls: collector={collector:?}, {baseline:?}");
    }
    Ok(())
}

#[test]
#[ignore = "requires the compiled Deuce Kotlin pilot and TWASM_DEUCE_PILOT_WASM"]
fn deuce_semantic_pilot_executes_compiled_transactional_kotlin() -> wasmtime::anyhow::Result<()> {
    let input = std::env::var_os("TWASM_DEUCE_PILOT_WASM").ok_or_else(|| {
        wasmtime::anyhow::anyhow!("set TWASM_DEUCE_PILOT_WASM to the compiled workload Wasm")
    })?;
    let metadata = parse_kotlin_sidecar(
        std::fs::read("reports/deuce-stm-assessment/pilot/metadata.json")?.as_slice(),
    )?;
    let (rewritten, report) = rewrite_kotlin_module(&std::fs::read(&input)?, &metadata)?;
    let manifest = case_manifest()?;
    assert!(report.rewritten_tfuncs >= metadata.transaction_functions.len());
    assert!(report.rewritten_object_ops > 0);
    std::fs::write(
        "reports/deuce-stm-assessment/pilot/rewritten.wasm",
        &rewritten,
    )?;
    let mut results = Vec::new();
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config
            .wasm_gc(true)
            .wasm_tail_call(true)
            .collector(collector);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, &rewritten)?;
        for case in &manifest.cases {
            let name = case.export.as_str();
            let (mut store, instance) = match instantiate_pilot(&engine, &module, &rewritten) {
                Ok(instance) => instance,
                Err(error) => {
                    results.push(ExportResult {
                        export: name.to_owned(),
                        collector: format!("{collector:?}"),
                        attempt: 0,
                        status: "setup_error".to_owned(),
                        detail: Some(format!("{error:#}")),
                    });
                    continue;
                }
            };
            for attempt in 0..3 {
                let outcome = instance
                    .get_typed_func::<(), i32>(&mut store, name)
                    .and_then(|function| function.call(&mut store, ()))
                    .and_then(|value| store.gc(None).map(|()| value));
                let (status, detail) = match outcome {
                    Ok(1) => ("passed", None),
                    Ok(value) => (
                        "assertion_failure",
                        Some(format!("expected true (1), got {value}")),
                    ),
                    Err(error) => ("runtime_error", Some(format!("{error:#}"))),
                };
                println!("{status} {name}, collector={collector:?}, attempt={attempt}");
                results.push(ExportResult {
                    export: name.to_owned(),
                    collector: format!("{collector:?}"),
                    attempt,
                    status: status.to_owned(),
                    detail,
                });
            }
        }
    }
    let failed = results
        .iter()
        .filter(|result| result.status != "passed")
        .count();
    let path = std::env::var_os("TWASM_DEUCE_RESULTS")
        .unwrap_or_else(|| "reports/deuce-stm-assessment/results-current.json".into());
    std::fs::write(
        path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "upstream_revision": manifest.upstream_revision,
            "profile": if cfg!(feature = "transaction-mvcc") { "mvcc" } else { "default" },
            "artifact": input.to_string_lossy(),
            "module_fingerprint": module_fingerprint_bytes_for_test(&rewritten),
            "results": results,
        }))?,
    )?;
    wasmtime::anyhow::ensure!(
        failed == 0,
        "{failed} failed invocations; see the JSON results ledger"
    );
    Ok(())
}

#[test]
#[ignore = "requires TWASM_DEUCE_PROBE_WASM, TWASM_DEUCE_PROBE_KIND, and TWASM_DEUCE_RESULTS"]
fn deuce_remaining_probe_executes_compiled_kotlin() -> wasmtime::anyhow::Result<()> {
    let path = std::env::var("TWASM_DEUCE_PROBE_WASM")?;
    let kind = std::env::var("TWASM_DEUCE_PROBE_KIND")?;
    let output = std::env::var("TWASM_DEUCE_RESULTS")?;
    let names = match kind.as_str() {
        "bounds" | "bounds-ordinary" => vec!["lowerBound", "upperBound"],
        "index" => vec![
            "indexPut",
            "indexPutIfAbsent",
            "indexGet",
            "indexRange",
            "indexRemove",
            "indexIterator",
            "indexRandom",
        ],
        _ => wasmtime::anyhow::bail!("unknown probe kind: {kind}"),
    };
    let metadata = parse_kotlin_sidecar(br#"{
        "version":1,"module":"deuce-probe",
        "gcWasm":{"capture":"allModuleGcTypes","denyTypes":["kotlin.coroutines.*","kotlin.Throwable","kotlin.io.File"]},
        "persistentTypes":[],"transactionFunctions":[],"roots":[]
    }"#.as_slice())?;
    let mut results = Vec::new();
    let input = std::fs::read(&path)?;
    let rewritten = if kind == "bounds-ordinary" {
        Ok((input, Default::default()))
    } else {
        rewrite_kotlin_module(&input, &metadata)
    };
    match rewritten {
        Err(error) => {
            for name in names {
                results.push(ExportResult {
                    export: name.to_owned(),
                    collector: "not_run".to_owned(),
                    attempt: 0,
                    status: "rewrite_error".to_owned(),
                    detail: Some(format!("{error:#}")),
                });
            }
        }
        Ok((rewritten, _)) => {
            for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
                let mut config = Config::new();
                config
                    .wasm_gc(true)
                    .wasm_tail_call(true)
                    .collector(collector)
                    .epoch_interruption(true);
                let engine = Engine::new(&config)?;
                let module = Module::new(&engine, &rewritten)?;
                for name in &names {
                    let (mut store, instance) = instantiate_pilot(&engine, &module, &rewritten)?;
                    let repetitions = if *name == "indexRandom" { 1 } else { 3 };
                    for attempt in 0..repetitions {
                        let outcome = call_bounded_probe(&engine, &instance, &mut store, name);
                        let (status, detail) = match outcome {
                            Ok(1) => ("passed", None),
                            Ok(value) => (
                                "assertion_failure",
                                Some(format!("expected true (1), got {value}")),
                            ),
                            Err(error) => (
                                if matches!(
                                    error.downcast_ref::<wasmtime::Trap>(),
                                    Some(wasmtime::Trap::Interrupt)
                                ) {
                                    "timeout"
                                } else {
                                    "runtime_error"
                                },
                                Some(format!("{error:#}")),
                            ),
                        };
                        println!("{status} {name}, collector={collector:?}, attempt={attempt}");
                        results.push(ExportResult {
                            export: (*name).to_owned(),
                            collector: format!("{collector:?}"),
                            attempt,
                            status: status.to_owned(),
                            detail,
                        });
                    }
                }
            }
        }
    }
    let failed = results
        .iter()
        .filter(|result| result.status != "passed")
        .count();
    std::fs::write(
        output,
        serde_json::to_vec_pretty(&serde_json::json!({
            "group":kind,"profile":if cfg!(feature = "transaction-mvcc") { "mvcc" } else { "default" },
            "artifact":path,"results":results
        }))?,
    )?;
    wasmtime::anyhow::ensure!(
        failed == 0,
        "{failed} failed probe outcomes; see JSON results"
    );
    Ok(())
}
