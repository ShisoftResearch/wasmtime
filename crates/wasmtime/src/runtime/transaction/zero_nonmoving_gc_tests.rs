//! Non-moving reclamation under Zero logging with object-table addressing
//! (`docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`, "Item D"). The
//! control capture certifies each survivor where it lies with a seal-carried
//! witness (GCIP1) instead of copying it: no object moves, whole dead chunks
//! and chunks of only dead or superseded records are retired, a chunk that
//! holds a live record stays (counted as fragmentation). A later Compacting
//! cycle copies the witnessed survivors out. Crashes at every postmark step of
//! both cycles recover every live object at its record.

use crate::prelude::*;
use crate::runtime::transaction::in_place_home_tests::GC_PROGRAM;
use crate::runtime::transaction::{
    ObjectId, TransactionGcReclamation, TransactionPersistentCollector,
};
use crate::runtime::vm::block_region::ValidatedControlBundle;
use crate::{
    Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionPersistentGcConfig, TransactionPersistentGcReport, TransactionStorageConfig,
    TransactionStorageMode,
};
use std::path::{Path, PathBuf};

fn profile(
    directory: &Path,
    mode: TransactionStorageMode,
    collector: TransactionPersistentCollector,
) -> TransactionComponentConfig {
    let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode,
    });
    profile.persistent_collector = collector;
    profile
}

fn engine_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GC_PROGRAM)?;
    Ok((engine, module))
}

struct Heap {
    engine: Engine,
    module: Module,
    store: Store<()>,
    instance: Instance,
    collector: TransactionPersistentCollector,
    dir: PathBuf,
}

impl Heap {
    fn open(
        engine: Engine,
        module: Module,
        dir: &Path,
        collector: TransactionPersistentCollector,
        mode: TransactionStorageMode,
    ) -> Result<Self> {
        let mut store = Store::new(&engine, ());
        store.configure_transaction_components(&module, &profile(dir, mode, collector))?;
        let instance = Instance::new(&mut store, &module, &[])?;
        Ok(Self {
            engine,
            module,
            store,
            instance,
            collector,
            dir: dir.to_path_buf(),
        })
    }

    fn call(&mut self, name: &str, value: i32) -> Result<()> {
        self.instance
            .get_typed_func::<i32, ()>(&mut self.store, name)?
            .call(&mut self.store, value)
    }

    fn get(&mut self) -> Result<(i32, i32)> {
        self.instance
            .get_typed_func::<(), (i32, i32)>(&mut self.store, "get")?
            .call(&mut self.store, ())
    }

    fn root(&self) -> Result<ObjectId> {
        let roots = self.store.transaction_state().persistent_root_ids()?;
        ensure!(roots.len() == 1, "one root expected, got {roots:?}");
        Ok(*roots.iter().next().unwrap())
    }

    /// The physical offset of the root's current record.
    fn home(&self) -> Result<u64> {
        self.store
            .transaction_object_table()
            .mapped_record_offset_for_test(self.root()?)?
            .context("the root has no mapped durable record")
    }

    /// Drop the Store without any exit hook, as in a crash, and reopen.
    fn reopen(&mut self) -> Result<()> {
        drop(core::mem::replace(
            &mut self.store,
            Store::new(&self.engine, ()),
        ));
        let reopened = Self::open(
            self.engine.clone(),
            self.module.clone(),
            &self.dir,
            self.collector,
            TransactionStorageMode::Open,
        )?;
        *self = reopened;
        Ok(())
    }

    /// Proof kinds the selected control seal carries: (witnesses, copies).
    fn carriers(&self) -> Result<(usize, usize)> {
        let reader = self
            .store
            .transaction_state()
            .durable_log
            .gc_page_reader()?;
        let Some(selected) = ValidatedControlBundle::read_selected(&reader, 0)? else {
            return Ok((0, 0));
        };
        let witnesses = selected
            .copies()
            .filter(|w| w.certificate().is_witness())
            .count();
        Ok((witnesses, selected.copies().count() - witnesses))
    }
}

/// The root (41, 41) then (42, 42) and five 8192-object garbage rounds. The
/// root's second version shares a chunk with garbage from rounds 2 and 3, and
/// round 4 seals that chunk, so it lies below the object floor: a mixed chunk
/// a NonMoving cycle keeps.
fn seed(heap: &mut Heap) -> Result<()> {
    heap.call("seed", 41)?;
    for round in 0..3 {
        heap.call("fill", round)?;
    }
    heap.call("set", 42)?;
    heap.call("fill", 3)?;
    heap.call("fill", 4)?;
    heap.call("prune", 0)
}

fn heap(dir: &Path, collector: TransactionPersistentCollector) -> Result<Heap> {
    let (engine, module) = engine_module()?;
    let mut heap = Heap::open(
        engine,
        module,
        dir,
        collector,
        TransactionStorageMode::Create { log_blocks: 512 },
    )?;
    seed(&mut heap)?;
    Ok(heap)
}

/// The synchronous reference collector runs a cycle in one call; the
/// concurrent ones interleave and take bounded calls.
fn config(
    collector: TransactionPersistentCollector,
    reclamation: TransactionGcReclamation,
) -> TransactionPersistentGcConfig {
    let concurrent = collector != TransactionPersistentCollector::Reference;
    TransactionPersistentGcConfig {
        interleave_transactions: concurrent,
        max_slices: concurrent.then_some(16),
        reclamation,
        ..Default::default()
    }
}

/// One slice per call: a cycle the caller can stop at any step.
fn stepping(
    reclamation: TransactionGcReclamation,
    slice_work: u64,
) -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(1),
        slice_work,
        reclamation,
        ..Default::default()
    }
}

/// Totals of one cycle's calls; `last` is the completing call.
#[derive(Default, Debug)]
struct Cycle {
    copied_objects: u64,
    copied_bytes: u64,
    witnessed_objects: u64,
    reused_certificates: u64,
    reclaimed_chunks: usize,
    control_retired_bytes: u64,
    unreclaimed_mixed_chunks: u64,
    unreclaimed_mixed_live_bytes: u64,
    unreclaimed_mixed_dead_bytes: u64,
    last: TransactionPersistentGcReport,
}

impl Cycle {
    fn add(&mut self, report: TransactionPersistentGcReport) {
        self.copied_objects += report.copied_objects;
        self.copied_bytes += report.copied_bytes;
        self.witnessed_objects += report.witnessed_objects;
        self.reused_certificates += report.reused_copy_certificates;
        self.reclaimed_chunks += report.reclaimed_chunks.len();
        self.control_retired_bytes += report.control_retired_bytes;
        self.unreclaimed_mixed_chunks += report.unreclaimed_mixed_chunks;
        self.unreclaimed_mixed_live_bytes += report.unreclaimed_mixed_live_bytes;
        self.unreclaimed_mixed_dead_bytes += report.unreclaimed_mixed_dead_bytes;
        self.last = report;
    }
}

fn run_cycle(store: &mut Store<()>, config: TransactionPersistentGcConfig) -> Result<Cycle> {
    let mut cycle = Cycle::default();
    for _ in 0..1_000_000 {
        let report = store.transaction_persistent_gc(config)?;
        let complete = report.complete;
        cycle.add(report);
        if complete {
            return Ok(cycle);
        }
    }
    bail!("the cycle never completed")
}

fn collectors() -> impl Iterator<Item = TransactionPersistentCollector> {
    TransactionPersistentCollector::ALL
        .into_iter()
        .filter(|collector| collector.is_available())
}

/// Per available collector (Reference synchronous, RetainedGraph
/// interleaved, ParallelSnapshot under gc-parallel):
///
/// 1. a NonMoving cycle witnesses the root, copies nothing, keeps its home,
///    retires chunks, counts the mixed chunk it keeps, and reads back after a
///    reopen;
/// 2. a second NonMoving cycle carries the witness forward unchanged;
/// 3. an update writes a new version; the next NonMoving cycle witnesses it;
/// 4. a Compacting cycle copies the witnessed root out of its chunk;
/// 5. a NonMoving cycle after it carries the copy certificate forward.
#[test]
fn a_non_moving_zero_cycle_witnesses_survivors_and_moves_nothing() -> Result<()> {
    for collector in collectors() {
        let dir = tempfile::tempdir()?;
        let mut heap = heap(dir.path(), collector).with_context(|| format!("{collector:?}"))?;
        let context = format!("{collector:?}");
        let home = heap.home()?;
        let non_moving = config(collector, TransactionGcReclamation::NonMoving);
        let compacting = config(collector, TransactionGcReclamation::Compacting);

        // 1.
        let cycle = run_cycle(&mut heap.store, non_moving).context(context.clone())?;
        assert_eq!(
            cycle.last.reclamation,
            TransactionGcReclamation::NonMoving,
            "{context}"
        );
        assert_eq!(
            (cycle.copied_objects, cycle.copied_bytes),
            (0, 0),
            "{context}: {cycle:?}"
        );
        assert!(
            cycle.witnessed_objects >= 1,
            "{context}: the root was not witnessed: {cycle:?}"
        );
        assert!(
            cycle.reclaimed_chunks > 0,
            "{context}: nothing retired: {cycle:?}"
        );
        assert!(cycle.control_retired_bytes > 0, "{context}: {cycle:?}");
        assert_eq!(heap.home()?, home, "{context}: the root moved");
        assert!(
            cycle.unreclaimed_mixed_chunks >= 1
                && cycle.unreclaimed_mixed_live_bytes > 0
                && cycle.unreclaimed_mixed_dead_bytes > cycle.unreclaimed_mixed_live_bytes,
            "{context}: the root's mixed chunk was not counted: {cycle:?}"
        );
        let (witnesses, copies) = heap.carriers()?;
        assert!(
            witnesses >= 1 && copies == 0,
            "{context}: carriers {witnesses}/{copies}"
        );
        assert_eq!(heap.get()?, (42, 42), "{context}");
        heap.reopen()?;
        assert_eq!(heap.get()?, (42, 42), "{context}: after reopen");
        assert_eq!(
            heap.home()?,
            home,
            "{context}: reopen selected another record"
        );

        // 2.
        let cycle = run_cycle(&mut heap.store, non_moving)?;
        assert_eq!(
            (cycle.copied_objects, cycle.witnessed_objects),
            (0, 0),
            "{context}: {cycle:?}"
        );
        assert!(
            cycle.reused_certificates >= 1,
            "{context}: witness not carried: {cycle:?}"
        );
        assert_eq!(heap.home()?, home, "{context}");
        heap.reopen()?;
        assert_eq!(heap.get()?, (42, 42), "{context}: after the second reopen");

        // 3.
        heap.call("set", 43)?;
        let updated = heap.home()?;
        assert_ne!(
            updated, home,
            "{context}: Zero writes a new version out of place"
        );
        let cycle = run_cycle(&mut heap.store, non_moving)?;
        assert_eq!(cycle.copied_objects, 0, "{context}");
        assert!(cycle.witnessed_objects >= 1, "{context}: {cycle:?}");
        assert_eq!(heap.home()?, updated, "{context}");
        heap.reopen()?;
        assert_eq!(heap.get()?, (43, 43), "{context}: after the third reopen");
        assert_eq!(heap.home()?, updated, "{context}");

        // 4.
        let cycle = run_cycle(&mut heap.store, compacting)?;
        assert_eq!(
            cycle.last.reclamation,
            TransactionGcReclamation::Compacting,
            "{context}"
        );
        assert!(
            cycle.copied_objects >= 1,
            "{context}: the witnessed root was not copied: {cycle:?}"
        );
        assert_eq!(cycle.witnessed_objects, 0, "{context}");
        assert_eq!(cycle.unreclaimed_mixed_chunks, 0, "{context}");
        let moved = heap.home()?;
        assert_ne!(
            moved, updated,
            "{context}: compaction did not move the root"
        );
        let (witnesses, copies) = heap.carriers()?;
        assert!(
            witnesses == 0 && copies >= 1,
            "{context}: carriers {witnesses}/{copies}"
        );
        assert_eq!(heap.get()?, (43, 43), "{context}");
        heap.reopen()?;
        assert_eq!(heap.get()?, (43, 43), "{context}: after the fourth reopen");
        assert_eq!(heap.home()?, moved, "{context}");

        // 5.
        let cycle = run_cycle(&mut heap.store, non_moving)?;
        assert_eq!(
            (cycle.copied_objects, cycle.witnessed_objects),
            (0, 0),
            "{context}: {cycle:?}"
        );
        assert!(cycle.reused_certificates >= 1, "{context}: {cycle:?}");
        assert_eq!(heap.home()?, moved, "{context}");
        heap.call("set", 44)?;
        heap.reopen()?;
        assert_eq!(heap.get()?, (44, 44), "{context}: final reopen");
    }
    Ok(())
}

/// The mode is fixed when the cycle starts: calls that pass `Compacting` to a
/// cycle started `NonMoving` continue it as NonMoving.
#[test]
fn a_zero_cycle_keeps_the_reclamation_it_started_with() -> Result<()> {
    let collector = TransactionPersistentCollector::RetainedGraph;
    if !collector.is_available() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let mut heap = heap(dir.path(), collector)?;
    let home = heap.home()?;
    let first = heap
        .store
        .transaction_persistent_gc(stepping(TransactionGcReclamation::NonMoving, 64))?;
    ensure!(!first.complete, "the cycle ended in its first slice");
    let rest = run_cycle(
        &mut heap.store,
        stepping(TransactionGcReclamation::Compacting, 64),
    )?;
    assert_eq!(rest.last.reclamation, TransactionGcReclamation::NonMoving);
    assert_eq!(first.copied_objects + rest.copied_objects, 0);
    assert!(rest.witnessed_objects >= 1);
    assert_eq!(heap.home()?, home);
    assert_eq!(heap.get()?, (42, 42));
    Ok(())
}

// ---------------------------------------------------------------- crashes

const CHILD: &str = "runtime::transaction::zero_nonmoving_gc_tests::zero_non_moving_crash_child";
const DIRECTORY: &str = "WASMTIME_ZERO_NONMOVING_CRASH_DIR";
const POINT: &str = "WASMTIME_ZERO_NONMOVING_CRASH_POINT";
const RECLAMATION: &str = "WASMTIME_ZERO_NONMOVING_CRASH_RECLAMATION";
const EXIT: i32 = 73;

/// The steps a crash interrupts, with the postmark phase they name. A plain
/// point crashes right after the call that entered the phase; a `-partial`
/// point crashes right after a call made in that phase that retired
/// something, copied or witnessed (so the crash lands inside the step).
const NON_MOVING_POINTS: &[(&str, &str)] = &[
    ("mark", "mark"),
    ("control-init", "control-init"),
    ("whole-dead", "whole-dead"),
    ("whole-dead-partial", "whole-dead"),
    ("control-prepare", "control-prepare"),
    ("control-prepare-partial", "control-prepare"),
    ("control-finalize", "control-finalize"),
    ("control-retire", "control-retire"),
    ("control-retire-partial", "control-retire"),
    ("forget-control", "forget-control"),
    ("complete", "complete"),
];
// In this fixture the sliced cleaner copies nothing in `Mixed` (measured: the
// one copy is made in `control-prepare`), so the copy of the witnessed root,
// with the witness as predecessor, is cut there.
const COMPACTING_POINTS: &[(&str, &str)] = &[
    ("mixed", "mixed"),
    ("control-prepare-partial", "control-prepare"),
    ("control-finalize", "control-finalize"),
    ("control-retire-partial", "control-retire"),
];

fn reclamation_named(name: &str) -> Result<TransactionGcReclamation> {
    Ok(match name {
        "non-moving" => TransactionGcReclamation::NonMoving,
        "compacting" => TransactionGcReclamation::Compacting,
        _ => bail!("unknown reclamation {name}"),
    })
}

/// Subprocess: open the storage, step a cycle one slice per call and exit
/// without any destructor once the named point is reached.
#[test]
#[ignore = "subprocess helper; requires the crash directory, point and reclamation"]
fn zero_non_moving_crash_child() -> Result<()> {
    use std::io::Write;
    let dir = PathBuf::from(std::env::var_os(DIRECTORY).context("crash directory")?);
    let point = std::env::var(POINT)?;
    let reclamation = reclamation_named(&std::env::var(RECLAMATION)?)?;
    let points = if reclamation.moves_survivors() {
        COMPACTING_POINTS
    } else {
        NON_MOVING_POINTS
    };
    let phase = points
        .iter()
        .find(|(name, _)| *name == point)
        .map(|(_, phase)| *phase)
        .context("unknown crash point")?;
    let partial = point.ends_with("-partial");
    let (engine, module) = engine_module()?;
    let mut heap = Heap::open(
        engine,
        module,
        &dir,
        TransactionPersistentCollector::RetainedGraph,
        TransactionStorageMode::Open,
    )?;
    let mut progress = Cycle::default();
    for _ in 0..1_000_000 {
        // Small slices inside the steps a crash should split.
        let current = heap.store.transaction_state().gc_postmark_phase_for_test();
        let work = if matches!(current, Some("control-retire" | "whole-dead" | "mixed")) {
            1
        } else {
            64
        };
        let report = heap
            .store
            .transaction_persistent_gc(stepping(reclamation, work))?;
        ensure!(
            !report.complete,
            "the cycle completed before {point}: {progress:?}"
        );
        let reclaimed = !report.reclaimed_chunks.is_empty() || report.control_retired_bytes > 0;
        let wrote = report.copied_objects + report.witnessed_objects > 0;
        progress.add(report);
        let now = heap.store.transaction_state().gc_postmark_phase_for_test();
        let reached = if partial {
            current == Some(phase) && (reclaimed || wrote)
        } else {
            now == Some(phase)
        };
        if reached {
            println!("zero_non_moving_crash point={point} reached {progress:?}");
            std::io::stdout().flush()?;
            std::process::exit(EXIT);
        }
    }
    bail!("never reached {point}")
}

/// Copy every storage file of a closed fixture (flat directory).
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        ensure!(
            entry.file_type()?.is_file(),
            "unexpected storage entry {:?}",
            entry.path()
        );
        std::fs::copy(entry.path(), to.join(entry.file_name()))?;
    }
    Ok(())
}

/// Run the child at `point` over a copy of `fixture`, then recover: the root
/// reads back, the interrupted or a fresh cycle completes, an update and a
/// Compacting cycle survive reopen.
fn crash_and_recover(
    fixture: &Path,
    reclamation: &str,
    point: &str,
    expected: (i32, i32),
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    copy_dir(fixture, dir.path())?;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            CHILD,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DIRECTORY, dir.path())
        .env(POINT, point)
        .env(RECLAMATION, reclamation)
        .output()?;
    ensure!(
        output.status.code() == Some(EXIT),
        "child exited {:?}: stdout={} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let collector = TransactionPersistentCollector::RetainedGraph;
    let gc = config(collector, reclamation_named(reclamation)?);
    let (engine, module) = engine_module()?;
    let mut store = Store::new(&engine, ());
    store
        .configure_transaction_components(
            &module,
            &profile(dir.path(), TransactionStorageMode::Open, collector),
        )
        .context("reopen after crash")?;
    // A crash before the cycle's completed authority leaves it pending:
    // instantiation mutates, so the recovered cycle finishes first (as the
    // automatic schedule would).
    let pending = store.transaction_state().durable_gc_pending_for_test();
    let mut cycle = Cycle::default();
    if pending {
        cycle = run_cycle(&mut store, gc).context("recovered collection")?;
    }
    let instance = Instance::new(&mut store, &module, &[]).context("instantiate")?;
    let mut heap = Heap {
        engine,
        module,
        store,
        instance,
        collector,
        dir: dir.path().to_path_buf(),
    };
    ensure!(
        heap.get()? == expected,
        "root value lost after the crash (pending={pending})"
    );
    if !pending {
        cycle = run_cycle(&mut heap.store, gc).context("collection after crash")?;
    }
    if reclamation == "non-moving" {
        ensure!(
            cycle.copied_objects == 0,
            "a NonMoving cycle copied: {cycle:?}"
        );
    }
    ensure!(heap.get()? == expected, "root value lost after collection");
    heap.call("set", 50)?;
    heap.reopen()?;
    ensure!(heap.get()? == (50, 50), "update after recovery lost");
    run_cycle(
        &mut heap.store,
        config(collector, TransactionGcReclamation::Compacting),
    )
    .context("compacting collection after recovery")?;
    heap.reopen()?;
    ensure!(heap.get()? == (50, 50), "value lost after compaction");
    Ok(())
}

/// A process crash at every postmark step of a NonMoving Zero cycle (and in
/// the middle of the whole-dead pass, the witnessing preparation and control
/// retirement) recovers the root at its record.
#[test]
fn zero_non_moving_cycle_recovers_from_a_crash_at_every_step() -> Result<()> {
    if !TransactionPersistentCollector::RetainedGraph.is_available() {
        return Ok(());
    }
    let fixture = tempfile::tempdir()?;
    drop(heap(
        fixture.path(),
        TransactionPersistentCollector::RetainedGraph,
    )?);
    let mut failures = Vec::new();
    for (point, _) in NON_MOVING_POINTS {
        if let Err(error) = crash_and_recover(fixture.path(), "non-moving", point, (42, 42)) {
            failures.push(format!("{point}: {error:#}"));
        }
    }
    ensure!(failures.is_empty(), "crash failures: {failures:#?}");
    Ok(())
}

/// After a completed NonMoving cycle the root is carried by a witness. A
/// crash inside the next, Compacting cycle (copies committed with the witness
/// as predecessor, before or after their seal) recovers the root through the
/// witness and its committed copy successor.
#[test]
fn compacting_after_non_moving_recovers_from_a_crash_at_every_step() -> Result<()> {
    let collector = TransactionPersistentCollector::RetainedGraph;
    if !collector.is_available() {
        return Ok(());
    }
    let fixture = tempfile::tempdir()?;
    {
        let mut heap = heap(fixture.path(), collector)?;
        let cycle = run_cycle(
            &mut heap.store,
            config(collector, TransactionGcReclamation::NonMoving),
        )?;
        ensure!(cycle.copied_objects == 0 && cycle.witnessed_objects >= 1);
        // Fresh garbage beside nothing live, so the Compacting cycle has a
        // whole-dead pass, a mixed chunk to clean and the witness to copy.
        heap.call("fill", 7)?;
        heap.call("prune", 0)?;
    }
    let mut failures = Vec::new();
    for (point, _) in COMPACTING_POINTS {
        if let Err(error) = crash_and_recover(fixture.path(), "compacting", point, (42, 42)) {
            failures.push(format!("{point}: {error:#}"));
        }
    }
    ensure!(failures.is_empty(), "crash failures: {failures:#?}");
    Ok(())
}

/// A call that stops on backpressure still reports the cycle's marks. A
/// reader's source lease over the whole region pins every whole dead chunk,
/// so each call stops at the whole-dead pass (`advance_paged_postmark`
/// blocked) and retires nothing; each such report states the marks the cycle
/// holds (the root), not 0. Releasing the lease lets the cycle finish.
#[test]
fn a_call_stopped_by_a_source_lease_reports_the_cycles_marks() -> Result<()> {
    use crate::runtime::transaction::SourceKey;
    for collector in collectors() {
        let dir = tempfile::tempdir()?;
        let mut heap = heap(dir.path(), collector)?;
        let context = format!("{collector:?}");
        let runtime = heap
            .store
            .transaction_state()
            .shared_region_runtime_for_publication()
            .context("a persistent Store has a shared runtime")?
            .clone();
        let incarnation = heap
            .store
            .transaction_state()
            .durable_log
            .gc_page_reader()?
            .with_region_view(0, |view| view.storage_incarnation())?;
        let user = runtime.begin_user_transaction_region()?;
        let lease = runtime.acquire_source_lease(
            SourceKey {
                incarnation_high: incarnation.high,
                incarnation_low: incarnation.low,
                region: 0,
                chunk: 0,
                span_blocks: u32::MAX,
                generation: 0,
            },
            &user,
        )?;
        drop(user);
        // Exclusive, unbounded calls: each runs until it completes or stops.
        // (An interleaved call that ends its trace first reports the marks
        // from that pass, which hid the missing count.)
        let config = TransactionPersistentGcConfig {
            interleave_transactions: false,
            max_slices: None,
            reclamation: TransactionGcReclamation::NonMoving,
            ..Default::default()
        };
        let mut stopped = Vec::new();
        for _ in 0..10_000 {
            let report = heap.store.transaction_persistent_gc(config)?;
            assert!(!report.complete, "{context}: a pinned chunk was retired");
            if heap.store.transaction_state().gc_postmark_phase_for_test() == Some("whole-dead") {
                assert!(report.reclaimed_chunks.is_empty(), "{context}: {report:?}");
                stopped.push(report.marked_objects);
                if stopped.len() == 3 {
                    break;
                }
            }
        }
        // The root (and its chain) is marked; each stopped call says so.
        assert!(
            stopped
                .iter()
                .all(|marks| *marks > 0 && *marks == stopped[0]),
            "{context}: marks reported by the stopped calls: {stopped:?}"
        );
        ensure!(
            stopped.len() == 3,
            "{context}: never stopped at the whole-dead pass"
        );
        drop(lease);
        let cycle = run_cycle(&mut heap.store, config)?;
        assert!(cycle.last.complete, "{context}");
        assert!(cycle.reclaimed_chunks > 0, "{context}");
        assert_eq!(heap.get()?, (42, 42), "{context}");
    }
    Ok(())
}
