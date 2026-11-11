//! Synchronous reference tracing through the common graph/publication interface.

use super::*;
use crate::runtime::transaction::durable_gc::{GcGraph, ReadBudget, ScanRead};

struct ReferenceGraph<'a> {
    retained: &'a mut RetainedGraphView,
    roots: GcPageRef,
    count: u64,
    reader: persist::GcPageReader,
    view: durable_gc::GcView,
    preparation_bytes: u64,
    preparation_work: u64,
}

impl GcGraph for ReferenceGraph<'_> {
    type Error = crate::Error;

    fn root_at(
        &mut self,
        view: durable_gc::GcView,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead> {
        ensure!(
            view == self.view && cursor <= self.count,
            "reference GC root cut changed"
        );
        if budget.bytes < 8 || budget.work == 0 {
            return Ok(ScanRead::Yield);
        }
        if cursor == self.count {
            return Ok(ScanRead::End { bytes: 0, work: 1 });
        }
        let offset = cursor
            .checked_mul(8)
            .context("reference GC root offset overflow")?;
        let (page, at) = read_gc_blob_leaf(&mut self.reader, self.roots, offset)?;
        let bytes = page
            .get(at..at + 8)
            .context("reference GC root is truncated")?;
        let target = u64::from_le_bytes(bytes.try_into().unwrap());
        self.retained.validate_root(target)?;
        Ok(ScanRead::Item {
            target: Some(target),
            next_cursor: cursor + 1,
            bytes: 8,
            work: 1,
        })
    }

    fn edge_at(
        &mut self,
        view: durable_gc::GcView,
        object: u64,
        cursor: u64,
        budget: ReadBudget,
    ) -> Result<ScanRead> {
        ensure!(view == self.view, "reference GC edge cut changed");
        if cursor == 0 {
            loop {
                let prepared = self.retained.prepare_object(object, budget)?;
                self.preparation_bytes = self
                    .preparation_bytes
                    .checked_add(prepared.bytes)
                    .context("reference GC preparation byte count overflow")?;
                self.preparation_work = self
                    .preparation_work
                    .checked_add(prepared.work)
                    .context("reference GC preparation work count overflow")?;
                if prepared.done {
                    break;
                }
                ensure!(
                    prepared.work > 0 || prepared.bytes > 0,
                    "reference GC source validation stalled"
                );
            }
        }
        let read = self.retained.edge_at(object, cursor, budget)?;
        if matches!(read, ScanRead::End { .. }) {
            self.retained.release_prepared_object(object);
        }
        Ok(read)
    }
}

impl TransactionState {
    pub(super) fn advance_reference_trace(
        &mut self,
        cycle: &mut RuntimePagedGc,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep> {
        ensure!(!cycle.interleave, "reference GC requires a stable graph");
        let (roots, count, _) = decode_paged_runtime_context(cycle.collector.context())?;
        let mut graph = ReferenceGraph {
            retained: cycle
                .retained_view
                .as_mut()
                .context("reference GC source view missing")?,
            roots,
            count,
            reader: self.durable_log.gc_page_reader()?,
            view: cycle.collector.view(),
            preparation_bytes: 0,
            preparation_work: 0,
        };
        let live = durable_gc::reference::trace(&mut graph, cycle.collector.view())?;
        report.source_preparation_bytes += graph.preparation_bytes;
        report.source_preparation_work += graph.preparation_work;

        // A complete trace precedes any import. Partial durable imports are
        // non-authoritative and idempotent; recovery repeats the full trace.
        for &id in &live {
            while cycle.collector.needs_flush() {
                Self::flush_paged_gc(&mut self.durable_log, cycle, report)?;
            }
            let mut store = persist::TxGcPageStore::new(
                &mut self.durable_log,
                persist::PAGED_GC_STREAM,
                cycle.collector.epoch(),
                cycle.next_sequence,
                cycle.next_txid,
            )?;
            cycle.collector.import_completed_mark(&mut store, id)?;
        }
        while cycle.collector.needs_flush() {
            Self::flush_paged_gc(&mut self.durable_log, cycle, report)?;
        }
        cycle
            .collector
            .finish_completed_import(count, u64::try_from(live.len())?)?;
        report.slices += 1;
        Ok(TraceStep::Marked)
    }
}

#[cfg(test)]
mod tests;
