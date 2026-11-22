//! The mark-batching experiment (`transaction-gc-batching-experiment`): count
//! the parallel marker's queue publications and select batched or unbatched
//! discovery with `WASMTIME_GC_MARK_BATCHING`.
use super::*;

#[derive(Debug, Default)]
pub(super) struct MarkMeasurements {
    wall_nanos: u64,
    publication_locks: u64,
    input_ids: u64,
    published_ids: u64,
}

impl MarkMeter for MarkMeasurements {
    type Started = std::time::Instant;
    type Collected = Option<Self>;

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
