//! Non-moving reclamation over in-place homes
//! (`docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`, "Non-moving
//! reclamation"): a `NonMoving` cycle ends after the whole-dead pass. Whole
//! dead chunks are retired, nothing is copied, no home moves, and the mixed
//! chunk that holds the live root beside dead records stays (counted as
//! fragmentation). A later `Compacting` cycle still compacts it.

use super::profile;
use crate::prelude::*;
use crate::runtime::transaction::in_place_home_tests::GC_PROGRAM;
use crate::runtime::transaction::{ObjectId, TransactionGcReclamation, TransactionPersistentCollector};
use crate::{
    Config, Engine, Instance, Module, Store, TransactionPersistentGcConfig,
    TransactionPersistentGcReport, TransactionStorageMode,
};
use std::path::Path;

/// The in-place postmark compacts mixed chunks (object table); offsets move
/// homes only in the moving epoch (`components::derived::IN_PLACE_COMPACTION`).
const COMPACTS: bool = crate::runtime::transaction::components::derived::IN_PLACE_COMPACTION;

struct Heap {
    engine: Engine,
    module: Module,
    store: Store<()>,
    instance: Instance,
    collector: TransactionPersistentCollector,
    _guard: tempfile::TempDir,
}

impl Heap {
    fn dir(&self) -> &Path {
        self._guard.path()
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

    fn home(&self) -> Result<u64> {
        self.store
            .transaction_object_table()
            .mapped_record_offset_for_test(self.root()?)?
            .context("the root has no mapped durable record")
    }

    /// Drop the Store (no exit hook runs, as in a crash) and open the
    /// storage again.
    fn reopen(&mut self) -> Result<()> {
        drop(core::mem::replace(&mut self.store, Store::new(&self.engine, ())));
        let mut store = Store::new(&self.engine, ());
        store.configure_transaction_components(
            &self.module,
            &profile(self.dir(), TransactionStorageMode::Open, self.collector),
        )?;
        self.instance = Instance::new(&mut store, &self.module, &[])?;
        self.store = store;
        Ok(())
    }
}

/// The root (41, 41) and about 3 MiB of garbage: three fill rounds, then the
/// root updated to (42, 42) and the garbage dropped. The rounds fill whole
/// chunks; the root's chunk also holds garbage (a mixed chunk).
fn heap(collector: TransactionPersistentCollector) -> Result<Heap> {
    let guard = tempfile::tempdir()?;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GC_PROGRAM)?;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(
            guard.path(),
            TransactionStorageMode::Create { log_blocks: 256 },
            collector,
        ),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let mut heap = Heap {
        engine,
        module,
        store,
        instance,
        collector,
        _guard: guard,
    };
    heap.call("seed", 41)?;
    for round in 0..3 {
        heap.call("fill", round)?;
    }
    heap.call("set", 42)?;
    heap.call("prune", 0)?;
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

/// One slice per call (an interleaved cycle the test can stop anywhere),
/// with the default work budgets: the heap holds about 24k garbage objects.
fn stepping(reclamation: TransactionGcReclamation) -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        interleave_transactions: true,
        max_slices: Some(1),
        reclamation,
        ..Default::default()
    }
}

/// Totals of one cycle's calls; `last` is the completing call.
#[derive(Default)]
struct Cycle {
    copied_objects: u64,
    copied_bytes: u64,
    reclaimed_chunks: usize,
    marked_objects: u64,
    unreclaimed_mixed_chunks: u64,
    unreclaimed_mixed_live_bytes: u64,
    unreclaimed_mixed_dead_bytes: u64,
    last: TransactionPersistentGcReport,
}

impl Cycle {
    fn add(&mut self, report: TransactionPersistentGcReport) {
        self.copied_objects += report.copied_objects;
        self.copied_bytes += report.copied_bytes;
        self.reclaimed_chunks += report.reclaimed_chunks.len();
        self.marked_objects = self.marked_objects.max(report.marked_objects);
        self.unreclaimed_mixed_chunks += report.unreclaimed_mixed_chunks;
        self.unreclaimed_mixed_live_bytes += report.unreclaimed_mixed_live_bytes;
        self.unreclaimed_mixed_dead_bytes += report.unreclaimed_mixed_dead_bytes;
        self.last = report;
    }
}

fn run_cycle(store: &mut Store<()>, config: TransactionPersistentGcConfig) -> Result<Cycle> {
    let mut cycle = Cycle::default();
    for _ in 0..100_000 {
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
        .filter(|collector| collector.is_available() && admits_non_moving(*collector))
}

/// Rule 5: a collector whose cycles end with the offset moving epoch
/// (`transaction-gc-offset-moving`) runs no NonMoving cycle.
fn admits_non_moving(collector: TransactionPersistentCollector) -> bool {
    !collector.runs_moving_epoch()
}

/// One NonMoving cycle per available collector (Reference synchronous,
/// RetainedGraph interleaved, ParallelSnapshot under gc-parallel): whole dead
/// chunks retired, nothing copied, the home unchanged, only the root marked,
/// the mixed chunk counted; live data reads back before and after a reopen.
/// A Compacting cycle then compacts the leftover mixed chunk.
#[test]
fn a_non_moving_cycle_retires_whole_dead_chunks_and_moves_nothing() -> Result<()> {
    for collector in collectors() {
        let mut heap = heap(collector).with_context(|| format!("{collector:?} setup"))?;
        let home = heap.home()?;
        let cycle = run_cycle(
            &mut heap.store,
            config(collector, TransactionGcReclamation::NonMoving),
        )
        .with_context(|| format!("{collector:?} NonMoving cycle"))?;
        let context = format!("{collector:?}");
        assert_eq!(cycle.last.reclamation, TransactionGcReclamation::NonMoving, "{context}");
        assert!(cycle.reclaimed_chunks > 0, "{context}: no whole dead chunk retired");
        assert_eq!(cycle.copied_objects, 0, "{context}: a NonMoving cycle copied");
        assert_eq!(cycle.copied_bytes, 0, "{context}");
        assert_eq!(heap.home()?, home, "{context}: the root's home moved");
        // Only the root is live: the garbage was not marked.
        assert_eq!(cycle.marked_objects, 1, "{context}");
        if COMPACTS {
            assert_eq!(cycle.unreclaimed_mixed_chunks, 1, "{context}: the root's chunk");
            assert!(cycle.unreclaimed_mixed_live_bytes > 0, "{context}");
            assert!(
                cycle.unreclaimed_mixed_dead_bytes > cycle.unreclaimed_mixed_live_bytes,
                "{context}: the root shares its chunk with garbage"
            );
        }
        // A NonMoving cycle leaves no state behind that a later cycle needs.
        assert_eq!(super::runtime(&heap.store).gc_e_pin_stamp(), None, "{context}");
        assert_eq!(heap.get()?, (42, 42), "{context}");
        // Updates stay in place at the unmoved home.
        heap.call("set", 43)?;
        assert_eq!(heap.home()?, home, "{context}");
        heap.reopen()?;
        assert_eq!(heap.get()?, (43, 43), "{context}: after reopen");
        assert_eq!(heap.home()?, home, "{context}: reopen selected another home");
        if !COMPACTS {
            // Offsets: homes move only in the moving epoch, so a Compacting
            // cycle leaves the root's home where it is too.
            let cycle = run_cycle(
                &mut heap.store,
                config(collector, TransactionGcReclamation::Compacting),
            )
            .with_context(|| format!("{context} Compacting cycle"))?;
            assert_eq!(cycle.copied_objects, 0, "{context}");
            assert_eq!(heap.home()?, home, "{context}");
            heap.call("set", 44)?;
            heap.reopen()?;
            assert_eq!(heap.get()?, (44, 44), "{context}: after the second reopen");
            assert_eq!(heap.home()?, home, "{context}");
            continue;
        }

        // The garbage beside the root is unreachable: a Compacting cycle
        // copies the root out of the mixed chunk. (This fixture's first
        // chunk also holds the type layouts, retained metadata, so it is not
        // retired either way; what changes is that no live record is left
        // in it.)
        let cycle = run_cycle(
            &mut heap.store,
            config(collector, TransactionGcReclamation::Compacting),
        )
        .with_context(|| format!("{context} Compacting cycle"))?;
        assert_eq!(cycle.last.reclamation, TransactionGcReclamation::Compacting, "{context}");
        assert!(cycle.copied_objects > 0, "{context}: the mixed chunk was not compacted");
        // In-place compaction counts the bytes it copies like every copy path:
        // each copy is a whole data record (24-byte header, then the object
        // record of at least a 32-byte header).
        assert!(
            cycle.copied_bytes >= cycle.copied_objects * 56,
            "{context}: {} bytes for {} copies",
            cycle.copied_bytes,
            cycle.copied_objects
        );
        assert_eq!(cycle.unreclaimed_mixed_chunks, 0, "{context}");
        let moved = heap.home()?;
        assert_ne!(moved, home, "{context}: compaction did not move the root");
        assert_eq!(heap.get()?, (43, 43), "{context}");
        heap.call("set", 44)?;
        heap.reopen()?;
        assert_eq!(heap.get()?, (44, 44), "{context}: after the second reopen");
        assert_eq!(heap.home()?, moved, "{context}");
        // No mixed chunk is left for a later NonMoving cycle to count.
        let cycle = run_cycle(
            &mut heap.store,
            config(collector, TransactionGcReclamation::NonMoving),
        )
        .with_context(|| format!("{context} second NonMoving cycle"))?;
        assert_eq!(cycle.copied_objects, 0, "{context}");
        assert_eq!(cycle.unreclaimed_mixed_chunks, 0, "{context}");
        assert_eq!(heap.home()?, moved, "{context}");
        assert_eq!(heap.get()?, (44, 44), "{context}");
    }
    Ok(())
}

/// The mode is fixed when the cycle starts: calls that pass `Compacting` to a
/// cycle started `NonMoving` continue it as NonMoving (as for
/// `interleave_transactions`), and the report says which mode ran.
#[test]
fn a_cycle_keeps_the_reclamation_it_started_with() -> Result<()> {
    let collector = TransactionPersistentCollector::RetainedGraph;
    if !admits_non_moving(collector) {
        return Ok(());
    }
    let mut heap = heap(collector)?;
    let home = heap.home()?;
    let stepping = |reclamation| stepping(reclamation);
    let first = heap
        .store
        .transaction_persistent_gc(stepping(TransactionGcReclamation::NonMoving))?;
    ensure!(!first.complete, "the cycle ended in its first slice");
    assert_eq!(first.reclamation, TransactionGcReclamation::NonMoving);
    let mut cycle = Cycle::default();
    cycle.add(first);
    let rest = run_cycle(
        &mut heap.store,
        stepping(TransactionGcReclamation::Compacting),
    )?;
    assert_eq!(rest.last.reclamation, TransactionGcReclamation::NonMoving);
    assert_eq!(cycle.copied_objects + rest.copied_objects, 0);
    assert!(rest.reclaimed_chunks > 0);
    if COMPACTS {
        assert_eq!(rest.unreclaimed_mixed_chunks, 1);
    }
    assert_eq!(heap.home()?, home);
    assert_eq!(heap.get()?, (42, 42));
    Ok(())
}

/// Crash once the NonMoving cycle has retired the whole dead chunks and only
/// its last bookkeeping step is left. The F seal is durable, so recovery
/// takes the completed cycle as authority and resumes nothing; the root
/// reads back at its unmoved home, and the next (Compacting) cycle completes
/// and compacts the mixed chunk the NonMoving cycle left.
#[test]
fn crash_after_the_whole_dead_pass_of_a_non_moving_cycle_recovers() -> Result<()> {
    let collector = TransactionPersistentCollector::RetainedGraph;
    if !admits_non_moving(collector) {
        return Ok(());
    }
    let mut heap = heap(collector)?;
    let home = heap.home()?;
    let stepping = stepping(TransactionGcReclamation::NonMoving);
    let mut cycle = Cycle::default();
    let mut reached = false;
    for _ in 0..100_000 {
        let report = heap.store.transaction_persistent_gc(stepping)?;
        ensure!(!report.complete, "the cycle completed before the crash point");
        cycle.add(report);
        if heap.store.transaction_state().gc_postmark_complete_for_test() {
            reached = true;
            break;
        }
    }
    ensure!(reached, "never reached the end of the whole-dead pass");
    assert!(cycle.reclaimed_chunks > 0);
    assert_eq!(cycle.copied_objects, 0);
    if COMPACTS {
        assert_eq!(cycle.unreclaimed_mixed_chunks, 1);
    }
    heap.reopen()?;
    assert_eq!(heap.home()?, home, "recovery moved the root");
    assert_eq!(heap.get()?, (42, 42));
    if !COMPACTS {
        // Offsets: no compaction; the home stays and updates still land there.
        heap.call("set", 45)?;
        heap.reopen()?;
        assert_eq!(heap.get()?, (45, 45));
        assert_eq!(heap.home()?, home);
        return Ok(());
    }
    let next = run_cycle(
        &mut heap.store,
        config(collector, TransactionGcReclamation::Compacting),
    )?;
    assert!(next.copied_objects > 0, "the leftover mixed chunk was not compacted");
    assert_ne!(heap.home()?, home);
    assert_eq!(heap.get()?, (42, 42));
    heap.call("set", 45)?;
    heap.reopen()?;
    assert_eq!(heap.get()?, (45, 45));
    Ok(())
}

