//! Incremental durable mark and checkpoint policy.
use super::*;

struct PagedRuntimeGraph<'a> {
    retained: &'a mut RetainedGraphView,
    view: durable_gc::GcView,
    roots: Vec<u64>,
    start: u64,
    count: u64,
}

impl durable_gc::GcGraph for PagedRuntimeGraph<'_> {
    type Error = crate::Error;
    fn root_at(
        &mut self,
        view: durable_gc::GcView,
        cursor: u64,
        budget: durable_gc::ReadBudget,
    ) -> Result<durable_gc::ScanRead> {
        ensure!(view == self.view, "GC root read changed its retained view");
        ensure!(cursor <= self.count, "GC root cursor exceeds captured cut");
        if budget.work == 0 || budget.bytes < 8 {
            return Ok(durable_gc::ScanRead::Yield);
        }
        if cursor == self.count {
            return Ok(durable_gc::ScanRead::End { bytes: 0, work: 1 });
        }
        let Some(index) = cursor
            .checked_sub(self.start)
            .and_then(|i| usize::try_from(i).ok())
        else {
            return Ok(durable_gc::ScanRead::Yield);
        };
        let Some(&target) = self.roots.get(index) else {
            return Ok(durable_gc::ScanRead::Yield);
        };
        ensure!(
            self.retained.contains(target),
            "GC root is absent from retained view"
        );
        Ok(durable_gc::ScanRead::Item {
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
        budget: durable_gc::ReadBudget,
    ) -> Result<durable_gc::ScanRead> {
        ensure!(view == self.view, "GC edge read changed its retained view");
        self.retained.edge_at(object, cursor, budget)
    }
}

impl TransactionState {
    // Source preparation consumes a host slice without advancing the mark tree.
    pub(super) fn advance_retained_trace(
        &mut self,
        cycle: &mut RuntimePagedGc,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep> {
        let cursor = cycle.collector.report().root_cursor;
        let (roots_ref, count, _) = decode_paged_runtime_context(cycle.collector.context())?;
        let mut store = persist::TxGcPageStore::new(
            &mut self.durable_log,
            persist::PAGED_GC_STREAM,
            cycle.collector.epoch(),
            cycle.next_sequence,
            cycle.next_txid,
        )?;
        let (bytes, at) = if cursor < count {
            read_gc_blob_leaf(&mut store, roots_ref, cursor * 8)?
        } else {
            (Vec::new(), 0)
        };
        if cursor >= count {
            if let Some(object) = cycle.collector.next_pending(&mut store)? {
                let prepared = cycle
                    .retained_view
                    .as_mut()
                    .context("GC retained view missing")?
                    .prepare_object(
                        object,
                        durable_gc::ReadBudget {
                            bytes: config.slice_bytes,
                            work: config.slice_work,
                        },
                    )?;
                if prepared.work > 0 || prepared.bytes > 0 {
                    report.source_preparation_bytes += prepared.bytes;
                    report.source_preparation_work += prepared.work;
                    report.slices += 1;
                    return Ok(TraceStep::PreparedSource);
                }
                ensure!(
                    prepared.done,
                    "retained source preparation made no progress"
                );
            }
        }
        let roots = bytes
            .chunks_exact(8)
            .map(|bytes| u64::from_le_bytes(bytes.try_into().unwrap()))
            .collect();
        let view = cycle.collector.view();
        let slice = cycle.collector.slice(
            &mut PagedRuntimeGraph {
                retained: cycle
                    .retained_view
                    .as_mut()
                    .context("GC retained view missing")?,
                view,
                roots,
                start: cursor - at as u64 / 8,
                count,
            },
            &mut store,
            durable_gc::SliceBudget {
                edges: config.slice_work,
                bytes: config.slice_bytes,
                work: config.slice_work,
            },
        )?;
        ensure!(
            slice.edges > 0 || cycle.collector.needs_flush(),
            "paged GC slice made no progress"
        );
        report.slices += 1;
        Ok(TraceStep::Marked)
    }
}
