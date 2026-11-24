//! Private F source preparation. The outer wrapper validates the exact stamp
//! and operational retained-graph pin before EVERY step and exclusive handoff.
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::transaction::persist::GcPageReader;
use crate::runtime::vm::retained::{
    CapturedRetainedSnapshot, RetainedLayoutInputsCursor, RetainedSnapshotCursor,
};

#[derive(Debug, Default)]
pub(super) struct EMarks {
    pub(super) ids: BTreeSet<u64>,
    pub(super) live: durable_gc::paged::LiveCursor,
    pub(super) complete: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Sources,
    Snapshot,
    Delta,
    Frontier,
    Ready,
}

#[derive(Debug)]
pub(super) struct CaptureOwners {
    _cut: retained::RetainedObjectCut,
    _selection: crate::runtime::vm::block_region::ControlSelection,
    _layouts: Vec<crate::runtime::vm::block_region::ControlRegionRecoveryInput>,
}

#[derive(Debug)]
pub(super) struct ClosingPreparation {
    phase: Phase,
    reader: GcPageReader,
    sources: Option<RetainedLayoutInputsCursor>,
    snapshot: Option<RetainedSnapshotCursor>,
    captured: Option<CapturedRetainedSnapshot>,
    delta: Option<DeltaCursor>,
    delta_set: Option<BTreeSet<u64>>,
    delta_extra: usize,
    frontier: Option<FrontierEncoder>,
    frontier_bytes: Option<Vec<u8>>,
    pub(super) marks: EMarks,
    pub(super) stamp: Option<PreparationStamp>,
    pub(super) retries: u8,
    pub(super) poisoned: bool,
    #[cfg(test)]
    pub(super) reconciliation_timing: ReconciliationTiming,
}
impl ClosingPreparation {
    pub(super) fn begin(
        state: &TransactionState,
        cycle: &mut RuntimePagedGc,
        marks: Option<EMarks>,
        retries: u8,
        closed: bool,
    ) -> Result<Self> {
        // This checks the actual gc_state retained-graph protection, not merely
        // an Arc mapping lifetime. None authority keeps the preparation closed.
        let stamp = PreparationStamp::capture(state)?;
        let stamp = if closed { None } else { stamp };
        ensure!(
            decode_final_view_ref(cycle.collector.context())?.is_none(),
            "unfinalized closing already has a durable F descriptor"
        );
        ensure!(
            cycle.retained_view.is_some(),
            "F closing lost its retained E inventory"
        );
        let reader = state.durable_log.gc_page_reader()?;
        let sources = RetainedLayoutInputsCursor::new(reader.clone())?;
        let marks = match marks {
            Some(marks) => marks,
            None => {
                #[cfg(feature = "transaction-gc-parallel")]
                let ready = cycle
                    .parallel_trace
                    .take()
                    .and_then(|trace| trace.take_prepared_marks(cycle.collector.manifest_ref()));
                #[cfg(not(feature = "transaction-gc-parallel"))]
                let ready = None;
                match ready {
                    Some(ids) => EMarks {
                        ids,
                        live: Default::default(),
                        complete: true,
                    },
                    None => EMarks::default(),
                }
            }
        };
        Ok(Self {
            phase: Phase::Sources,
            reader,
            sources: Some(sources),
            snapshot: None,
            captured: None,
            delta: Some(DeltaCursor::default()),
            delta_set: None,
            delta_extra: 0,
            frontier: None,
            frontier_bytes: None,
            marks,
            stamp,
            retries,
            poisoned: false,
            #[cfg(test)]
            reconciliation_timing: ReconciliationTiming::default(),
        })
    }

    pub(super) fn step(
        &mut self,
        cycle: &RuntimePagedGc,
        config: TransactionPersistentGcConfig,
    ) -> Result<bool> {
        ensure!(
            !self.poisoned,
            "F source preparation requires recovery after error"
        );
        let budget = ReadBudget {
            bytes: config.slice_bytes,
            work: config.slice_work,
        };
        match self.phase {
            Phase::Sources => {
                let p = self.sources.as_mut().unwrap().step(budget)?;
                if p.done {
                    self.snapshot = Some(RetainedSnapshotCursor::begin(
                        self.reader.clone(),
                        self.sources.take().unwrap().finish()?,
                    )?);
                    self.phase = Phase::Snapshot;
                }
            }
            Phase::Snapshot => {
                let p = self.snapshot.as_mut().unwrap().step(budget)?;
                if p.done {
                    let mut captured = self.snapshot.take().unwrap().finish()?;
                    self.frontier = Some(FrontierEncoder::new(
                        core::mem::take(&mut captured.application_frontier),
                        cycle.collector.view().birth_frontier,
                        captured.forgotten_application_commits,
                    )?);
                    self.captured = Some(captured);
                    self.phase = Phase::Delta;
                }
            }
            Phase::Delta => {
                let e = cycle
                    .retained_view
                    .as_ref()
                    .context("F delta lost retained E inventory")?;
                let p = self.delta.as_mut().unwrap().step(
                    e.versions(),
                    self.captured.as_ref().unwrap().inventory.versions(),
                    &self.marks.ids,
                    budget,
                )?;
                if p.done {
                    let (delta, extra) = self.delta.take().unwrap().finish()?;
                    self.delta_set = Some(delta);
                    self.delta_extra = extra;
                    self.phase = Phase::Frontier;
                }
            }
            Phase::Frontier => {
                if self.frontier.as_mut().unwrap().step(budget)?.done {
                    self.frontier_bytes = Some(self.frontier.take().unwrap().finish()?);
                    self.phase = Phase::Ready;
                }
            }
            Phase::Ready => return Ok(true),
        }
        Ok(self.phase == Phase::Ready)
    }

    #[cfg(test)]
    pub(super) fn metadata_usage(&self) -> (usize, usize, usize) {
        use core::mem::size_of;
        let inventory = self.captured.as_ref().map(|c| c.inventory.metadata_usage());
        let delta_count = self.delta.as_ref().map_or_else(
            || self.delta_set.as_ref().map_or(0, BTreeSet::len),
            DeltaCursor::len,
        );
        let union = self
            .delta
            .as_ref()
            .map_or(self.marks.ids.len() + self.delta_extra, |d| {
                d.union_count(&self.marks.ids)
            });
        // A lower bound: active shared scanner/gate maps and Arc targets are
        // excluded here. Their completed inventory is counted once available.
        let bytes = core::mem::size_of::<Self>()
            + self.marks.ids.len() * size_of::<u64>()
            + delta_count * size_of::<u64>()
            + inventory.map_or(0, |m| m.inline_bytes_lower_bound)
            + self.captured.as_ref().map_or(0, |c| c.cut_bytes.len())
            + self
                .frontier
                .as_ref()
                .map_or(0, FrontierEncoder::encoded_len)
            + self.frontier_bytes.as_ref().map_or(0, Vec::len);
        (inventory.map_or(0, |m| m.object_entries), union, bytes)
    }

    pub(super) fn finish_ready(&mut self) -> Result<ReadyClosing> {
        ensure!(
            !self.poisoned && self.phase == Phase::Ready,
            "F preparation is incomplete"
        );
        let captured = self.captured.take().context("F capture output missing")?;
        let owners = CaptureOwners {
            _cut: captured.cut,
            _selection: captured.selection,
            _layouts: captured.source_layouts,
        };
        let union_count = self.marks.ids.len() + self.delta_extra;
        Ok(ReadyClosing {
            phase: if self.marks.complete {
                super::Phase::Prepare
            } else {
                super::Phase::Gather
            },
            inventory: captured.inventory,
            mapped: captured.mapped_source,
            marked_e: core::mem::take(&mut self.marks.ids),
            live: self.marks.live,
            delta: self.delta_set.take().context("F delta missing")?,
            union_count,
            added_delta: None,
            prepared_through: None,
            prepared: VecDeque::new(),
            layouts: captured.layouts,
            layout_after: None,
            stamp: self.stamp.take(),
            retries: self.retries,
            poisoned: false,
            _capture_owners: owners,
            roots: BTreeSet::new().into_iter(),
            handles: Vec::new().into_iter(),
            bridge: None,
            visit: None,
            candidate: None,
            current: None,
            view_bytes: captured.cut_bytes,
            view_cursor: 0,
            view_pages: GcRootBuilder::new(ContextTag::View),
            view_ref: None,
            frontier_bytes: self.frontier_bytes.take().context("F frontier missing")?,
            frontier_cursor: 0,
            frontier_pages: GcRootBuilder::new(ContextTag::Frontier),
            frontier_ref: None,
            flush_pending: false,
            before_seal: None,
            #[cfg(test)]
            reconciliation_timing: self.reconciliation_timing,
        })
    }
}
