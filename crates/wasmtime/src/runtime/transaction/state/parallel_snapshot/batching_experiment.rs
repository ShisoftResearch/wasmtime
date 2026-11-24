//! The mark-batching experiment (`transaction-gc-batching-experiment`): count
//! the parallel marker's queue publications and select batched or unbatched
//! discovery with `WASMTIME_GC_MARK_BATCHING`.
use super::*;

/// The mark-batching experiment's meter: implements `MarkMeter` by counting
/// the parallel marker's queue-lock acquisitions and the ids they publish,
/// timing the whole mark, and letting `WASMTIME_GC_MARK_BATCHING` choose
/// batched or unbatched discovery.
///
/// **Selected by:** `transaction-gc-batching-experiment` (implies
/// `transaction-gc-parallel`) through `SelectedMarkMeter`'s `cfg_select!`;
/// the `_` arm is `()`. Research only, never in default builds. At run time
/// `WASMTIME_GC_MARK_BATCHING=baseline` selects unbatched discovery and
/// `batched` (or no variable) batched discovery; see `batched`.
///
/// **Compared with siblings:** `()` counts nothing and always batches. This
/// meter adds counter updates under the queue lock at every publication and
/// two clock reads per trace, and fills the four `parallel_*` report fields.
/// Like every meter it changes only what is counted, never what is marked.
///
/// **State:** four counters, updated under the `MarkQueue` mutex while they
/// sit in its `QueueState`; taken into `MarkedSnapshot` when the trace ends,
/// then held as `Some(self)` in `ParallelTrace` until one GC report takes
/// them.
///
/// **Hot path:** off the transaction path; in the marker, three additions
/// per queue-lock acquisition.
///
/// Manual: M03 3.4.4 (Marking); report fields M03 3.3.3.
#[derive(Debug, Default)]
pub(super) struct MarkMeasurements {
    /// Mark wall time in nanoseconds (`gc_measurement_nanos`): from `start`,
    /// on the coordinator thread before the roots are read, to `finish`,
    /// after every worker joined with no work left. Reported as
    /// `parallel_mark_wall_nanos`.
    wall_nanos: u64,
    /// Queue-lock acquisitions that published: one per `publication_lock`
    /// call (unbatched `discover` and `finish`, every `publish_batch`).
    /// Reported as `parallel_publication_locks`.
    publication_locks: u64,
    /// Discovered ids handed to the queue, summed before each batch's local
    /// sort and dedup (`discover` adds 1, `finish` 0). Reported as
    /// `parallel_discovery_input_ids`.
    input_ids: u64,
    /// Ids offered to the shared seen set after local dedup, new or not,
    /// summed. Reported as `parallel_published_ids`.
    published_ids: u64,
}

impl MarkMeter for MarkMeasurements {
    type Started = std::time::Instant;
    type Collected = Option<Self>;

    /// Reads `WASMTIME_GC_MARK_BATCHING`: `baseline` is unbatched; `batched`,
    /// an unset variable or a non-Unicode value is batched; any other value
    /// is an error that fails the GC step.
    fn batched() -> Result<bool> {
        Ok(
            match std::env::var("WASMTIME_GC_MARK_BATCHING").as_deref() {
                Ok("baseline") => false,
                Ok("batched") | Err(_) => true,
                Ok(value) => bail!("invalid WASMTIME_GC_MARK_BATCHING: {value}"),
            },
        )
    }
    fn start() -> std::time::Instant {
        std::time::Instant::now()
    }
    fn finish(&mut self, started: std::time::Instant) {
        self.wall_nanos = gc_measurement_nanos(started);
    }
    fn publication_lock(&mut self, input: u64, published: u64) {
        self.publication_locks += 1;
        self.input_ids += input;
        self.published_ids += published;
    }
    fn collect(self) -> Option<Self> {
        Some(self)
    }
    fn report(collected: &mut Option<Self>, report: &mut TransactionPersistentGcReport) {
        if let Some(measured) = collected.take() {
            report.parallel_mark_wall_nanos = measured.wall_nanos;
            report.parallel_publication_locks = measured.publication_locks;
            report.parallel_discovery_input_ids = measured.input_ids;
            report.parallel_published_ids = measured.published_ids;
        }
    }
}
