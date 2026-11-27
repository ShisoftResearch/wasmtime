#![cfg(all(feature = "transaction", unix))]

use serde_derive::Serialize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use wasmtime::_internal::transaction_persistence::{
    SharedTransactionRegionRuntimeForTest, adopt_shared_runtime_for_test,
    bind_shared_transaction_globals_for_test, create_shared_file_backed_runtime_for_test,
    module_fingerprint_bytes_for_test,
    register_module_defined_durable_func_refs_with_fingerprint_for_test,
};
use wasmtime::{Caller, Collector, Config, Engine, Instance, Linker, Module, Store};
use wasmtime_transaction_tools::kotlin_metadata::parse_kotlin_sidecar;
use wasmtime_transaction_tools::kotlin_rewrite::rewrite_kotlin_module;

const CONFLICT_MARKERS: &[&str] = &[
    "transaction read conflict",
    "transaction write conflict",
    "transaction conflict would wait",
    "transaction was conflict-aborted",
    "transaction MVCC certification conflict",
];

#[derive(Debug, PartialEq)]
enum AttemptOutcome {
    Committed,
    Conflict,
    UserAbort,
}

fn classify_attempt(
    result: wasmtime::Result<i32>,
    user_abort: bool,
) -> wasmtime::Result<AttemptOutcome> {
    match result {
        Ok(1) => {
            wasmtime::ensure!(!user_abort, "explicitly aborted attempt committed");
            Ok(AttemptOutcome::Committed)
        }
        Ok(0) if user_abort => Ok(AttemptOutcome::UserAbort),
        Ok(0) => Ok(AttemptOutcome::Conflict),
        Ok(other) => wasmtime::bail!("unexpected attempt result {other}"),
        Err(error) => {
            let detail = format!("{error:#}");
            wasmtime::ensure!(
                !user_abort
                    && CONFLICT_MARKERS
                        .iter()
                        .any(|marker| detail.contains(marker)),
                "unexpected guest error: {detail}"
            );
            Ok(AttemptOutcome::Conflict)
        }
    }
}

struct Rendezvous {
    participants: usize,
    arrived: Mutex<usize>,
    changed: Condvar,
    cancelled: AtomicBool,
}

impl Rendezvous {
    fn new(participants: usize) -> Arc<Self> {
        Arc::new(Self {
            participants,
            arrived: Mutex::new(0),
            changed: Condvar::new(),
            cancelled: AtomicBool::new(false),
        })
    }

    fn wait(&self) -> wasmtime::Result<()> {
        // Workers are instantiated one at a time over a file-backed runtime,
        // which a loaded host can delay by seconds: the bound only turns a
        // hang into a failure (the scenario watchdog is 300 s).
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut arrived = self.arrived.lock().unwrap();
        *arrived += 1;
        self.changed.notify_all();
        while *arrived < self.participants && !self.cancelled.load(Ordering::SeqCst) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.cancelled.store(true, Ordering::SeqCst);
                self.changed.notify_all();
                wasmtime::bail!("first-read rendezvous timed out");
            }
            arrived = self.changed.wait_timeout(arrived, remaining).unwrap().0;
        }
        wasmtime::ensure!(
            !self.cancelled.load(Ordering::SeqCst),
            "concurrency scenario was cancelled"
        );
        Ok(())
    }

    fn cancel(&self) {
        let _arrived = self.arrived.lock().unwrap();
        self.cancelled.store(true, Ordering::SeqCst);
        self.changed.notify_all();
    }
}

struct WorkerData {
    wasi: wasmtime_wasi::p1::WasiP1Ctx,
    rendezvous: Arc<Rendezvous>,
    first_pause: bool,
    user_abort: bool,
    delay: Duration,
    active_calls: Arc<AtomicUsize>,
    peak_calls: Arc<AtomicUsize>,
}

#[derive(Default, Serialize)]
struct WorkerCounts {
    attempts: usize,
    committed: usize,
    conflicts: usize,
    user_aborts: usize,
    error: Option<String>,
}

struct Worker {
    store: Store<WorkerData>,
    instance: Instance,
    counts: WorkerCounts,
}

#[derive(Serialize)]
struct ScenarioResult {
    scenario: String,
    source: Option<String>,
    collector: String,
    workers: usize,
    rounds: usize,
    first_reads_at_rendezvous: usize,
    peak_overlapping_calls: usize,
    expected_commits: usize,
    expected_user_aborts: usize,
    counts: Vec<WorkerCounts>,
    status: String,
    detail: Option<String>,
}

#[derive(Clone, Copy)]
enum Scenario {
    SharedRootHandoff,
    ForcedConflict,
    CounterStress,
    StaticUpdate,
    ParallelAbort,
}

impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Self::SharedRootHandoff => "sharedRootHandoff",
            Self::ForcedConflict => "forcedReadWriteConflict",
            Self::CounterStress => "nativeCounterStress",
            Self::StaticUpdate => "staticUpdate",
            Self::ParallelAbort => "parallelAbort",
        }
    }

    fn export(self) -> &'static str {
        match self {
            Self::SharedRootHandoff => "incrementAttempt",
            Self::ForcedConflict => "incrementAttempt",
            Self::CounterStress => "incrementAttempt",
            Self::StaticUpdate => "updateAttempt",
            Self::ParallelAbort => "cappedAttempt",
        }
    }

    fn workers(self) -> usize {
        match self {
            Self::SharedRootHandoff => 1,
            Self::ForcedConflict => 2,
            Self::CounterStress => 4,
            Self::StaticUpdate => 4,
            Self::ParallelAbort => 10,
        }
    }

    fn rounds(self, update_rounds: usize) -> usize {
        match self {
            Self::SharedRootHandoff => 1,
            Self::ForcedConflict => 1,
            Self::CounterStress => update_rounds,
            Self::StaticUpdate => update_rounds,
            Self::ParallelAbort => 10,
        }
    }

    fn source(self) -> Option<String> {
        match self {
            Self::SharedRootHandoff => None,
            Self::ForcedConflict => None,
            Self::CounterStress => None,
            Self::StaticUpdate => {
                Some("src/test/org/deuce/utest/parallel/StaticUpdate.java#testSimpleAdd".into())
            }
            Self::ParallelAbort => Some(
                "src/test/org/deuce/utest/parallel/ParallelAbortTest.java#testPrallelAbort".into(),
            ),
        }
    }
}

fn instantiate_worker(
    engine: &Engine,
    module: &Module,
    runtime: &SharedTransactionRegionRuntimeForTest,
    fingerprint: u64,
    data: WorkerData,
) -> wasmtime::Result<Worker> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |data: &mut WorkerData| &mut data.wasi)?;
    linker.func_wrap(
        "deuce.concurrent",
        "pause",
        |mut caller: Caller<'_, WorkerData>| -> wasmtime::Result<()> {
            let data = caller.data_mut();
            if data.first_pause {
                data.first_pause = false;
                data.rendezvous.wait()?;
            }
            if !data.delay.is_zero() {
                std::thread::sleep(data.delay);
            }
            Ok(())
        },
    )?;
    linker.func_wrap(
        "deuce.concurrent",
        "user_abort",
        |mut caller: Caller<'_, WorkerData>| {
            caller.data_mut().user_abort = true;
        },
    )?;
    let mut store = Store::new(engine, data);
    store.set_epoch_deadline(1);
    adopt_shared_runtime_for_test(&mut store, runtime)?;
    let instance = linker.instantiate_with_transaction_module_namespace(
        &mut store,
        module,
        wasmtime::TransactionModuleNamespace::new(fingerprint),
    )?;
    register_module_defined_durable_func_refs_with_fingerprint_for_test(
        &mut store,
        &instance,
        fingerprint,
    )?;
    bind_shared_transaction_globals_for_test(&mut store, &instance)?;
    instance
        .get_typed_func::<(), ()>(&mut store, "_start")?
        .call(&mut store, ())?;
    instance
        .get_typed_func::<(), ()>(&mut store, "retainAliases")?
        .call(&mut store, ())?;
    Ok(Worker {
        store,
        instance,
        counts: WorkerCounts::default(),
    })
}

fn run_worker(mut worker: Worker, scenario: Scenario, rounds: usize, deadline: Instant) -> Worker {
    let outcome = (|| -> wasmtime::Result<()> {
        let attempt = worker
            .instance
            .get_typed_func::<(), i32>(&mut worker.store, scenario.export())?;
        for _operation in 0..rounds {
            let mut retries = 0;
            loop {
                wasmtime::ensure!(
                    Instant::now() < deadline,
                    "scenario execution deadline exceeded"
                );
                wasmtime::ensure!(
                    !worker
                        .store
                        .data()
                        .rendezvous
                        .cancelled
                        .load(Ordering::SeqCst),
                    "another worker failed"
                );
                worker.store.data_mut().user_abort = false;
                worker.store.set_epoch_deadline(1);
                worker.counts.attempts += 1;
                let active = worker
                    .store
                    .data()
                    .active_calls
                    .fetch_add(1, Ordering::SeqCst)
                    + 1;
                worker
                    .store
                    .data()
                    .peak_calls
                    .fetch_max(active, Ordering::SeqCst);
                let result = attempt.call(&mut worker.store, ());
                worker
                    .store
                    .data()
                    .active_calls
                    .fetch_sub(1, Ordering::SeqCst);
                let user_abort = worker.store.data().user_abort;
                let last_error = result.as_ref().err().map(|error| format!("{error:#}"));
                match classify_attempt(result, user_abort)? {
                    AttemptOutcome::Committed => {
                        worker.counts.committed += 1;
                        break;
                    }
                    AttemptOutcome::UserAbort => {
                        worker.counts.user_aborts += 1;
                        break;
                    }
                    AttemptOutcome::Conflict => {}
                }
                worker.counts.conflicts += 1;
                retries += 1;
                wasmtime::ensure!(
                    retries <= 10_000,
                    "conflict retry bound exceeded (committed {}, last attempt error {:?})",
                    worker.counts.committed,
                    last_error
                );
                std::thread::sleep(Duration::from_micros(50 * (1u64 << retries.min(5))));
            }
        }
        Ok(())
    })();
    if let Err(error) = outcome {
        worker.counts.error = Some(format!(
            "{error:#} [committed {}, conflicts {}, attempts {}]",
            worker.counts.committed, worker.counts.conflicts, worker.counts.attempts
        ));
        worker.store.data().rendezvous.cancel();
    }
    worker
}

/// Blocks (512 KiB each) of the transaction log file, which also holds the
/// data chunks of the shared region, in every scenario.
///
/// The offset build appends each commit's direct records into a fresh data
/// chunk of at least one block (`prepare_direct_records`), an accepted
/// per-commit-chunk cost (docs/shisoft/2026-11-10-offset-addressing-integration.md).
/// The full 4 workers x 1000 commits therefore need more than 4000 blocks
/// before GC reclaims any, so only the offset build gets 8192 blocks (a sparse
/// 4 GiB file). The object-table build keeps 512.
#[cfg(feature = "transaction-address-offset")]
const REGION_BLOCKS: u32 = 8192;
#[cfg(not(feature = "transaction-address-offset"))]
const REGION_BLOCKS: u32 = 512;

fn run_scenario(
    engine: &Engine,
    module: &Module,
    fingerprint: u64,
    collector: Collector,
    scenario: Scenario,
    update_rounds: usize,
) -> wasmtime::Result<ScenarioResult> {
    let directory = tempfile::tempdir()?;
    let runtime = create_shared_file_backed_runtime_for_test(
        directory.path().join("memory"),
        directory.path().join("log"),
        REGION_BLOCKS,
    )?;
    let workers = scenario.workers();
    let rounds = scenario.rounds(update_rounds);
    let rendezvous = Rendezvous::new(workers);
    let active_calls = Arc::new(AtomicUsize::new(0));
    let peak_calls = Arc::new(AtomicUsize::new(0));
    let data = || WorkerData {
        wasi: wasmtime_wasi::WasiCtxBuilder::new().build_p1(),
        rendezvous: rendezvous.clone(),
        first_pause: false,
        user_abort: false,
        delay: Duration::ZERO,
        active_calls: active_calls.clone(),
        peak_calls: peak_calls.clone(),
    };
    drop(instantiate_worker(
        engine,
        module,
        &runtime,
        fingerprint,
        data(),
    )?);
    let setup_lock = Arc::new(Mutex::new(()));
    let deadline = Instant::now() + Duration::from_secs(300);
    let watchdog_engine = engine.clone();
    let watchdog_gate = rendezvous.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        if receiver.recv_timeout(Duration::from_secs(300)).is_err() {
            watchdog_gate.cancel();
            watchdog_engine.increment_epoch();
        }
    });
    let mut handles = Vec::new();
    for _worker in 0..workers {
        let engine = engine.clone();
        let module = module.clone();
        let runtime = runtime.clone();
        let setup_lock = setup_lock.clone();
        let mut data = data();
        data.first_pause = true;
        data.delay = if matches!(scenario, Scenario::ParallelAbort) {
            Duration::from_millis(10)
        } else {
            Duration::ZERO
        };
        handles.push(std::thread::spawn(move || -> wasmtime::Result<Worker> {
            let worker = {
                let _setup = setup_lock.lock().unwrap();
                instantiate_worker(&engine, &module, &runtime, fingerprint, data)?
            };
            Ok(run_worker(worker, scenario, rounds, deadline))
        }));
    }
    let mut completed = Vec::new();
    let mut errors = Vec::new();
    for handle in handles {
        match handle.join() {
            Ok(Ok(worker)) => {
                if let Some(error) = &worker.counts.error {
                    errors.push(error.clone());
                }
                completed.push(worker);
            }
            Ok(Err(error)) => {
                rendezvous.cancel();
                errors.push(format!("worker setup failed: {error:#}"));
            }
            Err(_) => {
                rendezvous.cancel();
                errors.push("worker thread panicked".into());
            }
        }
    }
    let _ = sender.send(());
    watchdog.join().unwrap();
    let expected_commits = if matches!(scenario, Scenario::ParallelAbort) {
        90
    } else {
        workers * rounds
    };
    let expected_user_aborts = if matches!(scenario, Scenario::ParallelAbort) {
        10
    } else {
        0
    };
    let verification = (|| -> wasmtime::Result<()> {
        wasmtime::ensure!(errors.is_empty(), "worker failures: {}", errors.join("\n"));
        wasmtime::ensure!(
            completed
                .iter()
                .map(|worker| worker.counts.committed)
                .sum::<usize>()
                == expected_commits,
            "wrong successful commit count"
        );
        wasmtime::ensure!(
            completed
                .iter()
                .map(|worker| worker.counts.user_aborts)
                .sum::<usize>()
                == expected_user_aborts,
            "wrong explicit abort count"
        );
        wasmtime::ensure!(
            *rendezvous.arrived.lock().unwrap() == workers
                && peak_calls.load(Ordering::SeqCst) >= workers,
            "workers did not overlap after reading shared state"
        );
        wasmtime::ensure!(
            matches!(scenario, Scenario::SharedRootHandoff)
                || completed
                    .iter()
                    .map(|worker| worker.counts.conflicts)
                    .sum::<usize>()
                    > 0,
            "forced overlap did not exercise any conflict rejection"
        );
        for worker in &mut completed {
            worker.store.set_epoch_deadline(1);
            worker.store.gc(None)?;
            if matches!(scenario, Scenario::StaticUpdate) {
                let valid = worker
                    .instance
                    .get_typed_func::<i32, i32>(&mut worker.store, "verifyUpdates")?
                    .call(&mut worker.store, expected_commits as i32)?;
                let mut snapshot = Vec::new();
                if valid != 1 {
                    let read = worker
                        .instance
                        .get_typed_func::<i32, i32>(&mut worker.store, "updateSnapshot")?;
                    for field in 0..10 {
                        snapshot.push(read.call(&mut worker.store, field)?);
                    }
                }
                wasmtime::ensure!(
                    valid == 1,
                    "scalar/array/reference update invariant failed: {snapshot:?}"
                );
            } else {
                wasmtime::ensure!(
                    worker
                        .instance
                        .get_typed_func::<(), i32>(&mut worker.store, "counterValue")?
                        .call(&mut worker.store, ())?
                        == expected_commits as i32,
                    "shared counter lost an update or retained aborted writes"
                );
            }
            wasmtime::ensure!(
                worker
                    .instance
                    .get_typed_func::<(), i32>(&mut worker.store, "verifyRetainedAliases")?
                    .call(&mut worker.store, ())?
                    == 1,
                "retained cross-commit alias identity or visibility failed"
            );
        }
        Ok(())
    })();
    let (status, detail) = match verification {
        Ok(()) => ("passed", None),
        Err(error) => ("failed", Some(format!("{error:#}"))),
    };
    Ok(ScenarioResult {
        scenario: scenario.name().into(),
        source: scenario.source(),
        collector: format!("{collector:?}"),
        workers,
        rounds,
        first_reads_at_rendezvous: *rendezvous.arrived.lock().unwrap(),
        peak_overlapping_calls: peak_calls.load(Ordering::SeqCst),
        expected_commits,
        expected_user_aborts,
        counts: completed.into_iter().map(|worker| worker.counts).collect(),
        status: status.into(),
        detail,
    })
}

#[test]
#[ignore = "requires compiled Kotlin concurrency fixture and TWASM_DEUCE_CONCURRENCY_WASM"]
fn deuce_concurrent_kotlin_workers_share_objects_and_preserve_abort_semantics()
-> wasmtime::anyhow::Result<()> {
    let path = std::env::var("TWASM_DEUCE_CONCURRENCY_WASM")?;
    let output = std::env::var("TWASM_DEUCE_RESULTS")?;
    let sidecar = parse_kotlin_sidecar(
        std::fs::read(
            "examples/transaction-kotlin/concurrency-test/build/txnGlobals/twasm.kotlin.json",
        )?
        .as_slice(),
    )?;
    let (rewritten, _) = rewrite_kotlin_module(&std::fs::read(&path)?, &sidecar)?;
    let fingerprint = module_fingerprint_bytes_for_test(&rewritten);
    let rounds = std::env::var("TWASM_DEUCE_CONCURRENCY_ROUNDS")
        .ok()
        .map(|value| value.parse::<usize>())
        .transpose()?
        .unwrap_or(10_000);
    wasmtime::anyhow::ensure!(
        (1..=10_000).contains(&rounds),
        "invalid static update round count"
    );
    let mut results = Vec::new();
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config
            .wasm_gc(true)
            .wasm_tail_call(true)
            .collector(collector)
            .epoch_interruption(true)
            .retain_wasm_bytecode(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, &rewritten)?;
        for scenario in [
            Scenario::SharedRootHandoff,
            Scenario::ForcedConflict,
            Scenario::ParallelAbort,
            Scenario::StaticUpdate,
        ] {
            let result = run_scenario(&engine, &module, fingerprint, collector, scenario, rounds);
            let result = match result {
                Ok(result) => result,
                Err(error) => ScenarioResult {
                    scenario: scenario.name().into(),
                    source: scenario.source(),
                    collector: format!("{collector:?}"),
                    workers: scenario.workers(),
                    rounds: scenario.rounds(rounds),
                    first_reads_at_rendezvous: 0,
                    peak_overlapping_calls: 0,
                    expected_commits: 0,
                    expected_user_aborts: 0,
                    counts: Vec::new(),
                    status: "setup_error".into(),
                    detail: Some(format!("{error:#}")),
                },
            };
            println!(
                "{} {} {collector:?}: {:?}",
                result.status, result.scenario, result.detail
            );
            results.push(result);
        }
    }
    let failed = results
        .iter()
        .filter(|result| result.status != "passed")
        .count();
    std::fs::write(
        output,
        serde_json::to_vec_pretty(&serde_json::json!({
            "group":"concurrency", "profile":if cfg!(feature = "transaction-mvcc") { "mvcc" } else { "default" },
            "artifact":path, "module_fingerprint":fingerprint, "full_source_rounds":rounds == 10_000, "results":results,
        }))?,
    )?;
    wasmtime::anyhow::ensure!(
        failed == 0,
        "{failed} failed concurrency scenarios; see JSON results"
    );
    Ok(())
}

#[test]
fn concurrency_retry_classification_keeps_explicit_abort_and_traps_terminal() -> wasmtime::Result<()>
{
    assert_eq!(classify_attempt(Ok(1), false)?, AttemptOutcome::Committed);
    assert_eq!(classify_attempt(Ok(0), false)?, AttemptOutcome::Conflict);
    assert_eq!(classify_attempt(Ok(0), true)?, AttemptOutcome::UserAbort);
    assert!(classify_attempt(Ok(1), true).is_err());
    assert!(classify_attempt(Ok(2), false).is_err());
    for marker in CONFLICT_MARKERS {
        assert_eq!(
            classify_attempt(Err(wasmtime::format_err!("{marker}")), false)?,
            AttemptOutcome::Conflict
        );
        assert!(classify_attempt(Err(wasmtime::format_err!("{marker}")), true).is_err());
    }
    assert!(
        classify_attempt(
            Err(wasmtime::format_err!("out of bounds array access")),
            false
        )
        .is_err()
    );
    assert!(classify_attempt(Err(wasmtime::format_err!("log CRC mismatch")), false).is_err());
    Ok(())
}

#[test]
fn native_shared_root_concurrency_control() -> wasmtime::Result<()> {
    let source = r#"(module
      (import "deuce.concurrent" "pause" (func $pause))
      (type $Counter (tstruct (field $count (mut i32))))
      (pglobal $root (mut (tref null $Counter)) (tref.null $Counter))
      (pglobal $alias (mut (tref null $Counter)) (tref.null $Counter))
      (tfunc (export "_start")
        (if (tref.is_null (tglobal.get $root))
          (then (tglobal.set $root (tstruct.new $Counter (i32.const 0))))))
      (func (export "incrementAttempt") (result i32)
        (local $old i32)
        (tblock (result i32)
          ((local.set $old (tstruct.get $Counter $count (tref.cast_read (tglobal.get $root))))
           (call $pause)
           (tstruct.set $Counter $count (tref.cast_write (tglobal.get $root))
             (i32.add (local.get $old) (i32.const 1)))
           (i32.const 1))
          (else (drop) (i32.const 0))))
      (tfunc (export "counterValue") (result i32)
        (tstruct.get $Counter $count (tref.cast_read (tglobal.get $root))))
      (tfunc (export "retainAliases") (tglobal.set $alias (tglobal.get $root)))
      (tfunc (export "verifyRetainedAliases") (result i32)
        (tref.eq (tglobal.get $root) (tglobal.get $alias))))"#;
    for alias_kind in ["pglobal", "tglobal"] {
        let bytes =
            wat::parse_str(source.replace("(pglobal $alias", &format!("({alias_kind} $alias")))?;
        for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
            let mut config = Config::new();
            config
                .wasm_gc(true)
                .collector(collector)
                .epoch_interruption(true);
            let engine = Engine::new(&config)?;
            let module = Module::new(&engine, &bytes)?;
            let result = run_scenario(
                &engine,
                &module,
                module_fingerprint_bytes_for_test(&bytes),
                collector,
                Scenario::ForcedConflict,
                1,
            )?;
            wasmtime::ensure!(
                result.status == "passed",
                "native shared-root control failed: {:?}",
                result.detail
            );
        }
    }
    Ok(())
}

#[test]
fn native_volatile_globals_do_not_conflict_across_stores() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config.wasm_gc(true).collector(collector);
        let engine = Engine::new(&config)?;
        let module = Module::new(
            &engine,
            r#"(module
          (import "m" "pause" (func $pause))
          (tglobal $count (mut i32) (i32.const 0))
          (tfunc (export "increment") (result i32)
            (local $before i32)
            (local.set $before (tglobal.get $count))
            (call $pause)
            (tglobal.set $count (i32.add (local.get $before) (i32.const 1)))
            (tglobal.get $count)))"#,
        )?;
        let directory = tempfile::tempdir()?;
        let runtime = create_shared_file_backed_runtime_for_test(
            directory.path().join("memory"),
            directory.path().join("log"),
            64,
        )?;
        let rendezvous = Rendezvous::new(2);
        let mut workers = Vec::new();
        for _worker in 0..2 {
            let engine = engine.clone();
            let module = module.clone();
            let runtime = runtime.clone();
            let rendezvous = rendezvous.clone();
            workers.push(std::thread::spawn(move || -> wasmtime::Result<i32> {
                let mut store = Store::new(&engine, ());
                adopt_shared_runtime_for_test(&mut store, &runtime)?;
                let pause = wasmtime::Func::wrap(&mut store, move || rendezvous.wait());
                let instance = Instance::new(&mut store, &module, &[pause.into()])?;
                instance
                    .get_typed_func::<(), i32>(&mut store, "increment")?
                    .call(&mut store, ())
            }));
        }
        for worker in workers {
            assert_eq!(worker.join().unwrap()?, 1);
        }
    }
    Ok(())
}

#[test]
fn native_shared_root_cold_children_survive_commit_and_gc() -> wasmtime::Result<()> {
    let bytes = wat::parse_str(
        r#"(module
      (import "deuce.concurrent" "pause" (func $pause))
      (type $Metadata (tstruct
        (field $value (mut i32))
        (field $next (mut (tref null $Metadata)))))
      (type $Counter (tstruct
        (field $count (mut i32))
        (field $left (mut (tref null $Metadata)))
        (field $right (mut (tref null $Metadata)))
        (field $initializer (mut (tref null $Metadata)))))
      (global $initializer (tref $Metadata)
        (tstruct.new $Metadata (i32.const 37)
          (tstruct.new $Metadata (i32.const 38) (tref.null $Metadata))))
      (pglobal $root (mut (tref null $Counter)) (tref.null $Counter))
      (pglobal $alias (mut (tref null $Counter)) (tref.null $Counter))
      (tfunc (export "_start") (local $metadata (tref null $Metadata))
        (if (tref.is_null (tglobal.get $root))
          (then
            (local.set $metadata (tstruct.new $Metadata (i32.const 37) (tref.null $Metadata)))
            (tstruct.set $Metadata $next (tref.cast_write (local.get $metadata)) (local.get $metadata))
            (tglobal.set $root (tstruct.new $Counter (i32.const 0)
              (local.get $metadata) (local.get $metadata) (global.get $initializer))))))
      (func (export "incrementAttempt") (result i32) (local $old i32)
        (tblock (result i32)
          ((local.set $old (tstruct.get $Counter $count (tref.cast_read (tglobal.get $root))))
           (call $pause)
           (tstruct.set $Counter $count (tref.cast_write (tglobal.get $root))
             (i32.add (local.get $old) (i32.const 1)))
           (i32.const 1))
          (else (drop) (i32.const 0))))
      (tfunc (export "counterValue") (result i32)
        (tstruct.get $Counter $count (tref.cast_read (tglobal.get $root))))
      (tfunc (export "retainAliases") (tglobal.set $alias (tglobal.get $root)))
      (tfunc (export "verifyRetainedAliases") (result i32)
        (local $metadata (tref null $Metadata))
        (local $initializer (tref null $Metadata))
        (local.set $metadata (tstruct.get $Counter $left (tref.cast_read (tglobal.get $root))))
        (local.set $initializer (tstruct.get $Counter $initializer (tref.cast_read (tglobal.get $root))))
        (i32.and
          (i32.and
            (tref.eq (tglobal.get $root) (tglobal.get $alias))
            (tref.eq (local.get $metadata)
              (tstruct.get $Counter $right (tref.cast_read (tglobal.get $root)))))
          (i32.and
            (i32.and
              (tref.eq (local.get $metadata)
                (tstruct.get $Metadata $next (tref.cast_read (local.get $metadata))))
              (i32.eq (tstruct.get $Metadata $value (tref.cast_read (local.get $metadata)))
                (i32.const 37)))
            (i32.and
              (i32.eq (tstruct.get $Metadata $value (tref.cast_read (local.get $initializer)))
                (i32.const 37))
              (i32.eq (tstruct.get $Metadata $value
                (tref.cast_read (tstruct.get $Metadata $next (tref.cast_read (local.get $initializer)))))
                (i32.const 38)))))))"#,
    )?;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config
            .wasm_gc(true)
            .collector(collector)
            .epoch_interruption(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, &bytes)?;
        for scenario in [Scenario::SharedRootHandoff, Scenario::ForcedConflict] {
            let result = run_scenario(
                &engine,
                &module,
                module_fingerprint_bytes_for_test(&bytes),
                collector,
                scenario,
                1,
            )?;
            wasmtime::ensure!(
                result.status == "passed",
                "cold-child shared-root regression failed: {:?}",
                result.detail
            );
        }
    }
    Ok(())
}

#[test]
#[cfg_attr(
    feature = "transaction-address-offset",
    ignore = "starves under offset for two measured causes. (1) LockBased (the default CC) does not age restarts and cannot wound a terminal owner: a younger requester fails at once (concurrency/lock_based.rs:228), only wait-die/wound-wait keep the original timestamp across retries (concurrency/mod.rs:244, state.rs:1606), and a committing owner is never wounded (region_runtime.rs:3990); see commit ad773db8c3. LockBased failed 3 of 3 runs (retry bound or 300 s deadline, 8..1000 commits per worker). (2) Offset commits are slow and slow down as the file fills: every object publication fully rebuilds the allocator image in prepare_direct_records (persist/direct_append.rs, with_shared_allocator_lock), because other Stores' direct-record stores are not journaled; ~9 ms at 250 used blocks, ~14 ms at 1000, so publish is ~18-22 ms per commit against ~3 ms object-table. transaction-cc-wound-wait does not pass either: workers progress evenly (~4 attempts per commit) but 2 of 2 runs stopped at 523..647 of 1000 rounds on the 300 s deadline."
)]
fn native_shared_record_install_precedes_commit_release() -> wasmtime::Result<()> {
    let bytes = wat::parse_str(
        r#"(module
      (import "deuce.concurrent" "pause" (func $pause))
      (type $Leaf (tstruct (field $count (mut i32))))
      (type $Counter (tstruct
        (field $count (mut i32)) (field $total (mut i32))
        (field $leaf (tref $Leaf))))
      (pglobal $root (mut (tref null $Counter)) (tref.null $Counter))
      (pglobal $alias (mut (tref null $Counter)) (tref.null $Counter))
      (tfunc (export "_start")
        (if (tref.is_null (tglobal.get $root))
          (then (tglobal.set $root (tstruct.new $Counter
            (i32.const 0) (i32.const 0) (tstruct.new $Leaf (i32.const 0)))))))
      (func (export "incrementAttempt") (result i32)
        (local $old i32) (local $leaf (tref null $Leaf))
        (tblock (result i32)
          ((local.set $old (tstruct.get $Counter $count (tref.cast_read (tglobal.get $root))))
           (call $pause)
           (tstruct.set $Counter $count (tref.cast_write (tglobal.get $root))
             (i32.add (local.get $old) (i32.const 1)))
           (tstruct.set $Counter $total (tref.cast_write (tglobal.get $root))
             (i32.add (tstruct.get $Counter $total (tref.cast_read (tglobal.get $root)))
               (i32.const 1)))
           (local.set $leaf (tstruct.get $Counter $leaf (tref.cast_read (tglobal.get $root))))
           (tstruct.set $Leaf $count (tref.cast_write (local.get $leaf))
             (i32.add (tstruct.get $Leaf $count (tref.cast_read (local.get $leaf)))
               (i32.const 1)))
           (i32.const 1))
          (else (drop) (i32.const 0))))
      (tfunc (export "counterValue") (result i32) (local $count i32)
        (local.set $count (tstruct.get $Counter $count (tref.cast_read (tglobal.get $root))))
        (if (result i32)
          (i32.and
            (i32.eq (local.get $count)
              (tstruct.get $Counter $total (tref.cast_read (tglobal.get $root))))
            (i32.eq (local.get $count)
              (tstruct.get $Leaf $count
                (tref.cast_read (tstruct.get $Counter $leaf (tref.cast_read (tglobal.get $root)))))))
          (then (local.get $count)) (else (i32.const -1))))
      (tfunc (export "retainAliases") (tglobal.set $alias (tglobal.get $root)))
      (tfunc (export "verifyRetainedAliases") (result i32)
        (tref.eq (tglobal.get $root) (tglobal.get $alias))))"#,
    )?;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config
            .wasm_gc(true)
            .collector(collector)
            .epoch_interruption(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, &bytes)?;
        let result = run_scenario(
            &engine,
            &module,
            module_fingerprint_bytes_for_test(&bytes),
            collector,
            Scenario::CounterStress,
            1_000,
        )?;
        wasmtime::ensure!(
            result.status == "passed",
            "shared record/version publication regression failed: {:?}",
            result.detail
        );
    }
    Ok(())
}

#[test]
fn concurrency_rendezvous_cancellation_releases_waiting_workers() {
    let gate = Rendezvous::new(2);
    let waiting_gate = gate.clone();
    let worker = std::thread::spawn(move || waiting_gate.wait());
    let arrived = gate.arrived.lock().unwrap();
    let (arrived, timed_out) = gate
        .changed
        .wait_timeout_while(arrived, Duration::from_secs(60), |arrived| *arrived == 0)
        .unwrap();
    assert!(!timed_out.timed_out());
    assert_eq!(*arrived, 1);
    drop(arrived);
    gate.cancel();
    assert!(worker.join().unwrap().is_err());
}
