//! Concurrent immutable E tracing with a volatile worker frontier.
//!
//! Only the Store thread publishes. The coordinator protects the captured E
//! sources until all workers join and the shared F seal commits.

use super::*;
use crate::runtime::transaction::durable_gc::{ReadBudget, ScanRead};
use core::ops::Bound::{Excluded, Unbounded};
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::thread::{self, JoinHandle};

const WORKER_READ_BUDGET: ReadBudget = ReadBudget {
    bytes: 64 * 1024,
    work: 256,
};
const DISCOVERY_CAPACITY: usize = 64;
const DISCOVERY_EDGE_LIMIT: usize = 256;

#[derive(Debug, Default)]
struct MarkedSnapshot {
    marks: BTreeSet<u64>,
    #[cfg(feature = "transaction-gc-batching-experiment")]
    measurements: MarkMeasurements,
}

#[cfg(feature = "transaction-gc-batching-experiment")]
#[derive(Debug, Default)]
struct MarkMeasurements {
    wall_nanos: u64,
    publication_locks: u64,
    input_ids: u64,
    published_ids: u64,
}

#[derive(Debug)]
pub(super) struct ParallelTrace {
    job: Option<(Arc<MarkQueue>, JoinHandle<Result<MarkedSnapshot>>)>,
    marks: Option<BTreeSet<u64>>,
    #[cfg(feature = "transaction-gc-batching-experiment")]
    measurements: Option<MarkMeasurements>,
    imported_through: Option<u64>,
    completed_e: Option<GcPageRef>,
}

impl ParallelTrace {
    fn start(
        view: &RetainedGraphView,
        reader: persist::GcPageReader,
        roots: GcPageRef,
        count: u64,
    ) -> Result<Self> {
        let queue = Arc::new(MarkQueue {
            #[cfg(all(test, feature = "cranelift", feature = "wat", unix))]
            probe: tests::take_probe(),
            ..Default::default()
        });
        let work = queue.clone();
        let view = view.for_parallel_worker();
        #[cfg(feature = "transaction-gc-batching-experiment")]
        let batched = match std::env::var("WASMTIME_GC_MARK_BATCHING").as_deref() {
            Ok("baseline") => false,
            Ok("batched") | Err(_) => true,
            Ok(value) => bail!("invalid WASMTIME_GC_MARK_BATCHING: {value}"),
        };
        #[cfg(not(feature = "transaction-gc-batching-experiment"))]
        let batched = true;
        let job = thread::Builder::new()
            .name("wasmtime-persistent-gc".into())
            .spawn(move || {
                if batched {
                    mark_snapshot::<true>(&work, &view, reader, roots, count)
                } else {
                    mark_snapshot::<false>(&work, &view, reader, roots, count)
                }
            })?;
        Ok(Self {
            job: Some((queue, job)),
            marks: None,
            #[cfg(feature = "transaction-gc-batching-experiment")]
            measurements: None,
            imported_through: None,
            completed_e: None,
        })
    }

    fn is_running(&self) -> bool {
        self.job.as_ref().is_some_and(|(_, job)| !job.is_finished())
    }

    fn collect_result(&mut self, wait: bool) -> Result<bool> {
        if !wait && self.is_running() {
            return Ok(false);
        }
        if let Some((_queue, job)) = self.job.take() {
            let result = job
                .join()
                .map_err(|_| crate::format_err!("parallel GC coordinator panicked"))??;
            self.marks = Some(result.marks);
            #[cfg(feature = "transaction-gc-batching-experiment")]
            {
                self.measurements = Some(result.measurements);
            }
        }
        Ok(true)
    }

    /// Wait for the coordinator and its workers and keep their marks. After
    /// this no worker view of the E inventory exists.
    pub(super) fn join_for_relocation(&mut self) -> Result<()> {
        self.collect_result(true).map(|_| ())
    }

    pub(super) fn acknowledge_completed_e(&mut self, reference: GcPageRef) {
        self.completed_e = Some(reference);
    }

    pub(super) fn take_prepared_marks(self, selected: Option<GcPageRef>) -> Option<BTreeSet<u64>> {
        if self.completed_e.is_none() || self.completed_e != selected {
            return None;
        }
        // This proof is tied to the exact selected Complete manifest. The
        // worker already joined before its complete result could be imported.
        let mut trace = self;
        trace.marks.take()
    }
}

impl Drop for ParallelTrace {
    fn drop(&mut self) {
        // Workers only borrow their own read views, but the Store owns source
        // admission and storage attachment. Join before either can be dropped.
        if let Some((queue, job)) = self.job.take() {
            queue.cancel();
            let _ = job.join();
        }
    }
}

#[derive(Debug, Default)]
struct MarkQueue {
    state: Mutex<QueueState>,
    wake: Condvar,
    cancelled: AtomicBool,
    #[cfg(all(test, feature = "cranelift", feature = "wat", unix))]
    probe: Option<Arc<tests::WorkerProbe>>,
}

#[derive(Debug, Default)]
struct QueueState {
    pending: VecDeque<u64>,
    seen: BTreeSet<u64>,
    active: usize,
    #[cfg(feature = "transaction-gc-batching-experiment")]
    measurements: MarkMeasurements,
}

impl MarkQueue {
    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn cancel(&self) {
        // Synchronize with the condition variable wait to avoid a lost wakeup.
        let _state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.cancelled.store(true, Ordering::Release);
        self.wake.notify_all();
    }

    fn discover(&self, object: u64) {
        let mut state = self.state.lock().unwrap();
        #[cfg(feature = "transaction-gc-batching-experiment")]
        {
            state.measurements.publication_locks += 1;
            state.measurements.input_ids += 1;
            state.measurements.published_ids += 1;
        }
        if state.seen.insert(object) {
            state.pending.push_back(object);
            self.wake.notify_one();
        }
    }

    /// Sorting and local deduplication happen before acquiring the shared lock.
    /// Final publication and active-count decrement are one critical section.
    fn publish_batch(&self, pending: &mut Vec<u64>, finish: bool) {
        #[cfg(feature = "transaction-gc-batching-experiment")]
        let input = pending.len() as u64;
        pending.sort_unstable();
        pending.dedup();
        let mut state = self.state.lock().unwrap();
        #[cfg(feature = "transaction-gc-batching-experiment")]
        {
            state.measurements.publication_locks += 1;
            state.measurements.input_ids += input;
            state.measurements.published_ids += pending.len() as u64;
        }
        let mut added = false;
        for object in pending.drain(..) {
            if state.seen.insert(object) {
                state.pending.push_back(object);
                added = true;
            }
        }
        if finish {
            state.active -= 1;
        }
        // Wake every sleeping worker when a batch makes several jobs available.
        // Terminal wakeups are required even when the final batch was empty.
        if added || state.active == 0 {
            self.wake.notify_all();
        }
    }

    fn claim(&self) -> Option<u64> {
        let mut state = self.state.lock().unwrap();
        loop {
            if self.cancelled() {
                return None;
            }
            if let Some(object) = state.pending.pop_front() {
                state.active += 1;
                return Some(object);
            }
            if state.active == 0 {
                return None;
            }
            state = self.wake.wait(state).unwrap();
        }
    }

    fn finish(&self) {
        let mut state = self.state.lock().unwrap();
        #[cfg(feature = "transaction-gc-batching-experiment")]
        {
            state.measurements.publication_locks += 1;
        }
        state.active -= 1;
        if state.active == 0 {
            self.wake.notify_all();
        }
    }
}

fn mark_snapshot<const BATCHED: bool>(
    queue: &MarkQueue,
    source: &RetainedGraphView,
    mut reader: persist::GcPageReader,
    roots: GcPageRef,
    count: u64,
) -> Result<MarkedSnapshot> {
    #[cfg(feature = "transaction-gc-batching-experiment")]
    let started = std::time::Instant::now();
    let mut cursor = 0;
    let mut pending = Vec::with_capacity(if BATCHED { DISCOVERY_CAPACITY } else { 0 });
    while cursor < count && !queue.cancelled() {
        let (page, at) = read_gc_blob_leaf(&mut reader, roots, cursor * 8)?;
        let bytes = &page[at..];
        ensure!(
            !bytes.is_empty() && bytes.len() % 8 == 0,
            "invalid parallel GC root page"
        );
        for root in bytes.chunks_exact(8) {
            ensure!(cursor < count, "parallel GC root count mismatch");
            let object = u64::from_le_bytes(root.try_into().unwrap());
            if BATCHED {
                pending.push(object);
                if pending.len() == DISCOVERY_CAPACITY {
                    queue.publish_batch(&mut pending, false);
                }
            } else {
                queue.discover(object);
            }
            cursor += 1;
        }
    }
    if BATCHED && !pending.is_empty() {
        queue.publish_batch(&mut pending, false);
    }
    let workers = thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
    thread::scope(|scope| {
        let mut jobs = Vec::with_capacity(workers);
        for _ in 0..workers {
            let view = source.for_parallel_worker();
            let job = thread::Builder::new()
                .name("wasmtime-persistent-marker".into())
                .spawn_scoped(scope, move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        mark_worker::<BATCHED>(queue, view)
                    }))
                    .unwrap_or_else(|_| Err(crate::format_err!("parallel GC marker panicked")));
                    if result.is_err() {
                        queue.cancel();
                    }
                    result
                });
            match job {
                Ok(job) => jobs.push(job),
                Err(error) => {
                    queue.cancel();
                    return Err(error.into());
                }
            }
        }
        for job in jobs {
            job.join()
                .map_err(|_| crate::format_err!("parallel GC marker panicked"))??;
        }
        Ok::<(), crate::Error>(())
    })?;
    ensure!(!queue.cancelled(), "parallel GC tracing cancelled");
    let mut state = queue.state.lock().unwrap();
    ensure!(
        state.pending.is_empty() && state.active == 0,
        "parallel GC finished with outstanding work"
    );
    #[cfg(feature = "transaction-gc-batching-experiment")]
    {
        state.measurements.wall_nanos = gc_measurement_nanos(started);
    }
    Ok(MarkedSnapshot {
        marks: core::mem::take(&mut state.seen),
        #[cfg(feature = "transaction-gc-batching-experiment")]
        measurements: core::mem::take(&mut state.measurements),
    })
}

fn mark_worker<const BATCHED: bool>(queue: &MarkQueue, mut view: RetainedGraphView) -> Result<()> {
    let mut pending = Vec::with_capacity(if BATCHED { DISCOVERY_CAPACITY } else { 0 });
    while let Some(object) = queue.claim() {
        #[cfg(all(test, feature = "cranelift", feature = "wat", unix))]
        if let Some(probe) = &queue.probe {
            probe.claimed(queue, object);
        }
        let mut cursor = 0;
        loop {
            if queue.cancelled() {
                return Ok(());
            }
            let prepared = view.prepare_object(object, WORKER_READ_BUDGET)?;
            if prepared.done {
                break;
            }
            ensure!(
                prepared.bytes > 0 || prepared.work > 0,
                "parallel GC source preparation stalled"
            );
        }
        let mut previous_target = None;
        let mut edge_items = 0;
        while !queue.cancelled() {
            match view.edge_at(object, cursor, WORKER_READ_BUDGET)? {
                ScanRead::Item {
                    target,
                    next_cursor,
                    ..
                } => {
                    ensure!(next_cursor > cursor, "parallel GC edge cursor stalled");
                    if let Some(child) = target
                        && previous_target != Some(child)
                    {
                        if BATCHED {
                            pending.push(child);
                        } else {
                            queue.discover(child);
                        }
                        previous_target = Some(child);
                    }
                    if BATCHED {
                        edge_items += 1;
                        if pending.len() == DISCOVERY_CAPACITY || edge_items == DISCOVERY_EDGE_LIMIT
                        {
                            if !pending.is_empty() {
                                queue.publish_batch(&mut pending, false);
                            }
                            edge_items = 0;
                        }
                    }
                    cursor = next_cursor;
                }
                ScanRead::End { .. } => break,
                ScanRead::Yield => bail!("parallel GC edge exceeded its read budget"),
            }
        }
        view.release_prepared_object(object);
        // A worker remains active until every child has been published.
        if BATCHED {
            queue.publish_batch(&mut pending, true);
        } else {
            queue.finish();
        }
    }
    Ok(())
}

impl TransactionState {
    pub(crate) fn parallel_trace_waiting_report(
        &self,
        config: TransactionPersistentGcConfig,
    ) -> Option<TransactionPersistentGcReport> {
        config.max_slices?;
        let cycle = self.paged_gc.as_ref()?;
        if !cycle.parallel_trace.as_ref()?.is_running() {
            return None;
        }
        // The prior call left E pinned and admission in its requested mode.
        // A pending poll skips root collection, exclusive admission and MVCC rebase.
        Some(TransactionPersistentGcReport {
            transactions_allowed: cycle.interleave,
            epoch: cycle.collector.epoch(),
            marked_objects: cycle.collector.report().discovered,
            ..Default::default()
        })
    }

    pub(super) fn advance_parallel_trace(
        &mut self,
        cycle: &mut RuntimePagedGc,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep> {
        let (roots, count, _) = decode_paged_runtime_context(cycle.collector.context())?;
        if cycle.parallel_trace.is_none() {
            let source = cycle
                .retained_view
                .as_ref()
                .context("parallel GC has no retained E")?;
            cycle.parallel_trace = Some(ParallelTrace::start(
                source,
                self.durable_log.gc_page_reader()?,
                roots,
                count,
            )?);
            // A bounded caller gets an open admission boundary immediately.
            if config.max_slices.is_some() {
                report.slices += 1;
                return Ok(TraceStep::Waiting);
            }
        }
        let trace = cycle.parallel_trace.as_mut().unwrap();
        if !trace.collect_result(config.max_slices.is_none())? {
            return Ok(TraceStep::Waiting);
        }
        #[cfg(feature = "transaction-gc-batching-experiment")]
        if let Some(measured) = trace.measurements.take() {
            report.parallel_mark_wall_nanos = measured.wall_nanos;
            report.parallel_publication_locks = measured.publication_locks;
            report.parallel_discovery_input_ids = measured.input_ids;
            report.parallel_published_ids = measured.published_ids;
        }
        let marks = trace.marks.as_ref().context("parallel GC result missing")?;
        let bound = trace.imported_through.map_or(Unbounded, Excluded);
        let mut remaining = marks.range((bound, Unbounded));
        let mut store = persist::TxGcPageStore::new(
            &mut self.durable_log,
            persist::PAGED_GC_STREAM,
            cycle.collector.epoch(),
            cycle.next_sequence,
            cycle.next_txid,
        )?;
        for _ in 0..config.slice_work {
            if cycle.collector.needs_flush() {
                break;
            }
            let Some(&id) = remaining.next() else {
                cycle
                    .collector
                    .finish_completed_import(count, u64::try_from(marks.len())?)?;
                if !cycle.interleave {
                    cycle.parallel_trace = None;
                }
                break;
            };
            cycle.collector.import_completed_mark(&mut store, id)?;
            trace.imported_through = Some(id);
        }
        report.slices += 1;
        Ok(TraceStep::Marked)
    }
}

#[cfg(all(test, feature = "cranelift", feature = "wat", unix))]
mod tests;
