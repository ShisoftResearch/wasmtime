//! ParallelSnapshot under `transaction-gc-offset-moving` (item E): the shared
//! relocation step joins running markers before it moves E
//! (`PersistentCollector::quiesce_for_relocation`), keeps their logical marks, and
//! recovers at each crash cut of the unfinished-trace rebind.
use super::*;
use std::path::Path;
use std::process::{Command, Output};

const CHILD_TEST: &str = "runtime::transaction::state::parallel_snapshot::tests::offset_moving::parallel_gc_rebind_crash_child";
const CHILD_DIRECTORY: &str = "WASMTIME_PARALLEL_MOVE_TEST_DIRECTORY";
const CRASH_ENV: &str = "WASMTIME_DIRECT_MOVE_CRASH_AT";
const CUTS: [&str; 4] = ["before-seal", "after-seal", "after-ram", "during-retire"];

const GRAPH: &str = r#"(module
    (type $N (tstruct (field $value (mut i32)) (field $next (mut (tref null $N)))))
    (pglobal $a (mut (tref null $N)) (tref.null $N))
    (pglobal $b (mut (tref null $N)) (tref.null $N))
    (tfunc (export "seed")
        (tglobal.set $a (tstruct.new $N (i32.const 10)
            (tstruct.new $N (i32.const 4) (tref.null $N))))
        (tglobal.set $b (tstruct.new $N (i32.const 20) (tglobal.get $a))))
    (tfunc (export "replace")
        (tglobal.set $a (tstruct.new $N (i32.const 30) (tglobal.get $b))))
    (tfunc (export "sum") (result i32)
        (i32.add
            (tstruct.get $N $value (tref.cast_read (tglobal.get $a)))
            (tstruct.get $N $value (tref.cast_read
                (tstruct.get $N $next (tref.cast_read (tglobal.get $a))))))))"#;

fn engine_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    #[cfg(feature = "debug")]
    config.guest_debug(false);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GRAPH)?;
    Ok((engine, module))
}

fn open(directory: &Path, create: bool) -> Result<(Store<()>, Module)> {
    let (engine, module) = engine_module()?;
    let mut store = Store::new(&engine, ());
    let mode = if create {
        TransactionStorageMode::Create { log_blocks: 128 }
    } else {
        TransactionStorageMode::Open
    };
    store.configure_transaction_components(&module, &setup(mode, directory))?;
    Ok((store, module))
}

fn run(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<()> {
    instance
        .get_typed_func::<(), ()>(&mut *store, name)?
        .call(&mut *store, ())
}

fn sum(store: &mut Store<()>, instance: &Instance) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, "sum")?
        .call(&mut *store, ())
}

/// Committed object versions and record offsets: logical and physical facts.
fn winners(store: &Store<()>) -> Result<BTreeMap<u64, (u32, usize)>> {
    let mut result = None;
    store
        .transaction_state()
        .durable_gc_log_for_test()
        .with_recovered_region_snapshot(&mut |recovered, _| {
            result = Some(
                recovered
                    .committed_object_winners()?
                    .iter()
                    .map(|w| (w.object_id, (w.version, w.data_record_offset)))
                    .collect(),
            );
            Ok(())
        })?;
    result.context("recovered storage callback did not run")
}

fn exclusive_increment() -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        interleave_transactions: false,
        max_slices: Some(1),
        ..Default::default()
    }
}

/// Advance GC until the parallel marker has started (E captured, workers
/// spawned), without finishing the cycle.
fn start_marking(store: &mut Store<()>, gc: TransactionPersistentGcConfig) -> Result<()> {
    for _ in 0..10_000 {
        if store
            .transaction_state()
            .paged_gc
            .as_ref()
            .is_some_and(|cycle| cycle.parallel_trace.is_some())
        {
            return Ok(());
        }
        ensure!(
            !store.transaction_persistent_gc(gc)?.complete,
            "cycle finished before its marker was observed"
        );
    }
    bail!("parallel marker never started")
}

fn assert_moved_same_logical(
    before: &BTreeMap<u64, (u32, usize)>,
    after: &BTreeMap<u64, (u32, usize)>,
) {
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>(),
        "relocation changed object identities"
    );
    for (id, (version, offset)) in before {
        assert_eq!(after[id].0, *version, "relocation changed {id}'s version");
        assert_ne!(after[id].1, *offset, "object {id} was not moved");
    }
}

#[test]
fn parallel_gc_relocation_joins_running_markers_and_keeps_their_marks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let before;
    {
        let (mut store, module) = open(dir.path(), true)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        run(&mut store, &instance, "seed")?;
        before = winners(&store)?;
        assert_eq!(before.len(), 3);

        // Hold a marker inside its first claim, so the coordinator is still
        // running and its workers' views name the current E backing.
        let probe = Arc::new(WorkerProbe::default());
        PROBE.with(|slot| *slot.borrow_mut() = Some(probe.clone()));
        let gc = exclusive_increment();
        let mut polls = parallel_polls("a marker claims an object");
        while probe.active.lock().unwrap().is_empty() {
            let progress = store.transaction_persistent_gc(gc)?;
            polls
                .observe(progress.clone())
                .context("marker never claimed an object")?;
            assert!(!progress.complete && !progress.transactions_allowed);
            thread::yield_now();
        }
        assert!(
            store
                .transaction_state()
                .parallel_trace_waiting_report(gc)
                .is_some()
        );

        // The relocation must not start its move while the marker runs: it
        // returns only after the marker was released and joined.
        let releaser = thread::spawn({
            let probe = probe.clone();
            move || {
                thread::sleep(Duration::from_millis(200));
                let released = Instant::now();
                probe.release();
                released
            }
        });
        let moved = store.transaction_persistent_gc_relocate()?;
        let returned = Instant::now();
        let released = releaser.join().unwrap();
        assert!(
            returned >= released,
            "relocation did not wait for the marker"
        );
        assert!(!moved.complete && !moved.transactions_allowed);
        assert!(moved.copied_objects >= 3, "{moved:?}");
        assert_moved_same_logical(&before, &winners(&store)?);
        {
            // The joined marks survive the move: no re-marking pass follows.
            let trace = store
                .transaction_state()
                .paged_gc
                .as_ref()
                .context("rebind dropped the unfinished cycle")?
                .parallel_trace
                .as_ref()
                .context("rebind dropped the joined marks")?;
            assert!(trace.job.is_none());
            assert_eq!(trace.marks.as_ref().map(BTreeSet::len), Some(3));
        }
        let done = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
        assert!(done.complete, "{done:?}");
        assert_eq!(done.marked_objects, 3);
        assert!(
            done.copied_objects >= 3,
            "completion epoch did not move: {done:?}"
        );
        assert_eq!(sum(&mut store, &instance)?, 14);
    }
    let (mut store, module) = open(dir.path(), false)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(sum(&mut store, &instance)?, 14);
    run(&mut store, &instance, "replace")?;
    let next = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    assert!(next.complete);
    assert_eq!(sum(&mut store, &instance)?, 50);
    Ok(())
}

/// The rebind admits only an exclusive unfinished trace, as for RetainedGraph;
/// refusing an interleaved one writes nothing.
#[test]
fn parallel_gc_relocation_rejects_an_unfinished_interleaved_trace() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, module) = open(dir.path(), true)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    run(&mut store, &instance, "seed")?;
    let before = winners(&store)?;
    let gc = TransactionPersistentGcConfig {
        interleave_transactions: true,
        ..exclusive_increment()
    };
    start_marking(&mut store, gc)?;
    let error = store.transaction_persistent_gc_relocate().unwrap_err();
    assert!(
        format!("{error:#}").contains("relocation requires an unfinished exclusive E trace"),
        "{error:#}"
    );
    assert_eq!(winners(&store)?, before, "refused relocation moved storage");
    let mut finish = gc;
    finish.max_slices = None;
    assert!(store.transaction_persistent_gc(finish)?.complete);
    assert_eq!(sum(&mut store, &instance)?, 14);
    Ok(())
}

fn child(directory: &Path, cut: &str) -> Result<Output> {
    Ok(Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            CHILD_TEST,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_DIRECTORY, directory)
        .env(CRASH_ENV, cut)
        .output()?)
}

#[test]
#[ignore = "subprocess entry; invoked with a private directory and crash boundary"]
fn parallel_gc_rebind_crash_child() -> Result<()> {
    let directory =
        std::path::PathBuf::from(std::env::var_os(CHILD_DIRECTORY).context("missing directory")?);
    let (mut store, module) = open(&directory, true)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    run(&mut store, &instance, "seed")?;
    std::fs::write(
        directory.join("before.json"),
        serde_json::to_vec(
            &winners(&store)?
                .iter()
                .map(|(id, (v, _))| (*id, *v))
                .collect::<Vec<_>>(),
        )?,
    )?;
    start_marking(&mut store, exclusive_increment())?;
    store.transaction_persistent_gc_relocate()?;
    bail!("rebind did not terminate at its requested crash cut")
}

/// Each crash cut of a ParallelSnapshot rebind recovers the same logical graph,
/// resumes the unfinished cycle from its manifest, and completes with the
/// moving epoch.
#[test]
fn parallel_gc_rebind_crash_matrix_recovers_and_completes() -> Result<()> {
    for cut in CUTS {
        let directory = tempfile::tempdir()?;
        let output = child(directory.path(), cut)?;
        assert_eq!(
            output.status.code(),
            Some(77),
            "{cut} did not reach its crash hook:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let before: Vec<(u64, u32)> =
            serde_json::from_slice(&std::fs::read(directory.path().join("before.json"))?)?;
        {
            let (mut store, module) = open(directory.path(), false)?;
            let logical: Vec<(u64, u32)> = winners(&store)?
                .iter()
                .map(|(id, (v, _))| (*id, *v))
                .collect();
            assert_eq!(logical, before, "{cut} changed identities or versions");
            let done = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
            assert!(done.complete, "{cut}: {done:?}");
            assert_eq!(done.marked_objects, 3, "{cut}");
            let instance = Instance::new(&mut store, &module, &[])?;
            assert_eq!(sum(&mut store, &instance)?, 14, "{cut}");
            run(&mut store, &instance, "replace")?;
            assert!(
                store
                    .transaction_persistent_gc(TransactionPersistentGcConfig::default())?
                    .complete
            );
        }
        let (mut store, module) = open(directory.path(), false)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        assert_eq!(sum(&mut store, &instance)?, 50, "{cut}");
    }
    Ok(())
}

/// Rule 5 for ParallelSnapshot under offset-moving: its moving control is
/// bootstrapped before marking, so NonMoving is refused like RetainedGraph.
#[test]
fn parallel_gc_offset_moving_rejects_non_moving_reclamation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut store, module) = open(dir.path(), true)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    run(&mut store, &instance, "seed")?;
    let error = store
        .transaction_persistent_gc(TransactionPersistentGcConfig {
            reclamation: crate::TransactionGcReclamation::NonMoving,
            ..Default::default()
        })
        .unwrap_err();
    assert_eq!(
        format!("{error}"),
        "ParallelSnapshot collection relocates the live PersistentOffset graph when a cycle completes: NonMoving reclamation is unsupported"
    );
    Ok(())
}
