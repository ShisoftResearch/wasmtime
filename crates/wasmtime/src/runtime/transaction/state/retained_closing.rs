//! F closing under the caller's exclusive mutator/source-retirement fence.
//!
//! A completed E mark is not permission to clean up. Intermediate Keep-union
//! manifests deliberately have no F reference. Only an acknowledged manifest
//! containing the entire union, F cut and F frontier discharges this stage.
//! C/publication/layout dependencies remain protected until final C authority.

use super::*;
use crate::runtime::vm::retained::{self, RetainedObjectInventory};
use core::ops::Bound::{Excluded, Unbounded};
use std::time::Instant;

#[derive(Clone, Copy, Debug)]
enum Phase {
    Gather,
    Reconcile,
    DurableRoots,
    Handles,
    Bridges,
    Visit,
    AddDelta,
    DrainUnion,
    View,
    ViewFinish,
    Frontier,
    FrontierFinish,
    SetContext,
    Seal,
}

/// Entirely owned restartable process-local preparation. Before the F seal,
/// recovery rederives this from committed E and a fresh F snapshot. No borrowed
/// Store, source view, or log writer survives a call.
pub(super) struct RetainedClosing {
    phase: Phase,
    inventory: RetainedObjectInventory,
    mapped: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    keep: BTreeSet<u64>,
    live: durable_gc::paged::LiveCursor,
    delta: alloc::collections::btree_set::IntoIter<u64>,
    pending_delta: Option<u64>,
    reconciled: Option<u64>,
    roots: alloc::collections::btree_set::IntoIter<ObjectId>,
    handles: alloc::vec::IntoIter<u32>,
    bridge: Option<u32>,
    visit: Option<u64>,
    candidate: Option<ObjectId>,
    current: Option<(ObjectId, u64)>,
    view_bytes: Vec<u8>,
    view_cursor: usize,
    view_pages: GcRootBuilder,
    view_ref: Option<GcPageRef>,
    frontier_bytes: Vec<u8>,
    frontier_cursor: usize,
    frontier_pages: GcRootBuilder,
    frontier_ref: Option<GcPageRef>,
    flush_pending: bool,
    before_seal: Option<GcPageRef>,
}

impl core::fmt::Debug for RetainedClosing {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RetainedClosing")
            .field("phase", &self.phase)
            .field("keep", &self.keep.len())
            .field("pending_delta", &self.pending_delta)
            .field("view_cursor", &self.view_cursor)
            .field("frontier_cursor", &self.frontier_cursor)
            .field("flush_pending", &self.flush_pending)
            .finish()
    }
}

fn charge_sync(report: &mut TransactionPersistentGcReport, start: Instant) {
    report.control_capture_synchronous_nanos = report
        .control_capture_synchronous_nanos
        .saturating_add(u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX));
}

impl RetainedClosing {
    /// Occupied inline/key-value payloads only, excluding tree nodes, builder
    /// allocations, spare capacities, mappings and shared Arc targets.
    pub(super) fn metadata_usage(&self) -> (usize, usize, usize) {
        let inventory = self.inventory.metadata_usage();
        let bytes = core::mem::size_of::<Self>() + inventory.inline_bytes_lower_bound
            - core::mem::size_of::<RetainedObjectInventory>()
            + (self.keep.len() + self.delta.len()) * core::mem::size_of::<u64>()
            + self.roots.len() * core::mem::size_of::<ObjectId>()
            + self.handles.len() * core::mem::size_of::<u32>()
            + self.view_bytes.len()
            + self.frontier_bytes.len();
        (inventory.object_entries, self.keep.len(), bytes)
    }

    fn capture(
        state: &mut TransactionState,
        objects: &mut ObjectTable,
        handles: &[u32],
        cycle: &RuntimePagedGc,
    ) -> Result<Self> {
        ensure!(
            decode_final_view_ref(cycle.collector.context())?.is_none(),
            "unfinalized closing already has a durable F descriptor"
        );
        let reader = state.durable_log.gc_page_reader()?;
        let e = cycle
            .retained_view
            .as_ref()
            .context("F closing lost its retained E inventory")?;
        let mut captured = None;
        let supported = state
            .durable_log
            .with_recovered_region_snapshot(&mut |recovered, _| {
                ensure!(captured.is_none(), "F snapshot callback repeated");
                let inventory = retained::current_inventory(recovered)?;
                let delta = e.changed_versions(inventory.versions())?;
                let mapped = inventory.mapped_source()?;
                let cut = RetainedObjectCut::capture(recovered, &reader)?;
                // Counts and anonymous history come from this same F scan. Birth
                // remains E's frontier because the collector GcView is unchanged.
                let frontier = frontier::encode(
                    &recovered.application_frontier,
                    cycle.collector.view().birth_frontier,
                    recovered.forgotten_application_commits,
                )?;
                let bytes = cut.encode()?;
                objects.merge_recovered_type_layouts(&recovered.type_layouts)?;
                captured = Some((inventory, delta, mapped, bytes, frontier));
                Ok(())
            })?;
        ensure!(supported, "F closing requires mapped recovery inventory");
        let (inventory, delta, mapped, view_bytes, frontier_bytes) =
            captured.context("F snapshot missing")?;
        let roots = state.persistent_root_ids()?.into_iter();
        Ok(Self {
            phase: Phase::Gather,
            inventory,
            mapped,
            keep: delta.clone(),
            live: Default::default(),
            delta: delta.into_iter(),
            pending_delta: None,
            reconciled: None,
            roots,
            handles: handles.to_vec().into_iter(),
            bridge: None,
            visit: None,
            candidate: None,
            current: None,
            view_bytes,
            view_cursor: 0,
            view_pages: GcRootBuilder::new(ContextTag::View),
            view_ref: None,
            frontier_bytes,
            frontier_cursor: 0,
            frontier_pages: GcRootBuilder::new(ContextTag::Frontier),
            frontier_ref: None,
            flush_pending: false,
            before_seal: None,
        })
    }

    fn check_root(&self, object: ObjectId) -> Result<()> {
        ensure!(
            self.keep.contains(&object.object_index)
                && self.inventory.contains(object.object_index),
            "current F root {} is outside committed E marks union current-version delta",
            object.object_index
        );
        Ok(())
    }

    fn schedule_root(&self, objects: &mut ObjectTable, object: ObjectId) -> Result<()> {
        objects.refresh_persistent_object_from_shared_directory(object)?;
        if objects.is_persistent(object)? {
            self.check_root(object)?;
        }
        objects.mark_gc_visited(object, self.visit.context("F root visit epoch missing")?)?;
        Ok(())
    }

    fn roots_step(
        &mut self,
        objects: &mut ObjectTable,
        config: TransactionPersistentGcConfig,
    ) -> Result<()> {
        let visit = self.visit.context("F root visit epoch missing")?;
        let mut bytes = 0;
        for _ in 0..config.slice_work {
            match self.phase {
                Phase::DurableRoots => {
                    if let Some(root) = self.roots.next() {
                        self.check_root(root)?;
                    } else {
                        self.phase = Phase::Handles;
                    }
                }
                Phase::Handles => {
                    if let Some(handle) = self.handles.next() {
                        if let Some(object) =
                            objects.known_object_id_for_transaction_ref_handle(handle)
                        {
                            self.schedule_root(objects, object)?;
                        }
                    } else {
                        self.phase = Phase::Bridges;
                    }
                }
                Phase::Bridges => {
                    if let Some((handle, object)) = objects.next_live_bridge_object(self.bridge) {
                        self.schedule_root(objects, object)?;
                        self.bridge = Some(handle);
                    } else {
                        self.phase = Phase::Visit;
                    }
                }
                Phase::Visit => {
                    if let Some((object, cursor)) = self.current {
                        if objects.is_persistent(object)? {
                            // Persistent roots/targets are membership checks,
                            // never a trace of the current persistent graph.
                            self.check_root(object)?;
                            objects.mark_gc_scanned(object, visit)?;
                            self.current = None;
                        } else {
                            let remaining = config.slice_bytes - bytes;
                            if remaining < 20 {
                                break;
                            }
                            let slot = objects.trace_runtime_slot(object, cursor, remaining)?;
                            bytes += slot.bytes_read;
                            if slot.inspected_slots == 0 && !slot.done {
                                break;
                            }
                            if let Some(child) = slot.child {
                                self.schedule_root(objects, child)?;
                            }
                            if slot.done {
                                objects.mark_gc_scanned(object, visit)?;
                                self.current = None;
                            } else {
                                ensure!(
                                    slot.next_cursor > cursor,
                                    "F volatile root scan made no progress"
                                );
                                self.current = Some((object, slot.next_cursor));
                            }
                        }
                    } else if !objects.has_pending_gc_visits(visit)? {
                        self.phase = Phase::AddDelta;
                        break;
                    } else if let Some((object, pending)) =
                        objects.next_gc_visit_candidate(visit, self.candidate)?
                    {
                        self.candidate = Some(object);
                        if pending {
                            self.current = Some((object, 0));
                        }
                    } else {
                        self.candidate = None;
                    }
                }
                _ => break,
            }
        }
        Ok(())
    }
}

impl TransactionState {
    /// Return true only after the Keep union and exact F context are durably
    /// published and their flush has drained. Caller keeps admission/retirement
    /// fenced across false returns and performs no cleanup before true.
    pub(super) fn advance_retained_closing(
        &mut self,
        objects: &mut ObjectTable,
        handles: &[u32],
        config: TransactionPersistentGcConfig,
        cycle: &mut RuntimePagedGc,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<bool> {
        if cycle.finalized {
            return Ok(true);
        }
        ensure!(
            cycle.interleave && cycle.collector.complete(),
            "F closing requires completed interleaved E tracing"
        );
        ensure!(
            self.can_collect_volatile_objects(),
            "F closing requires quiescent host boundary"
        );
        if config
            .max_slices
            .is_some_and(|limit| report.slices >= limit)
        {
            return Ok(false);
        }
        if cycle.closing.is_none() {
            // Synchronous unfiltered metadata scan/encoding and RAM layout
            // merge happen before ANY F-stage page/manifest writes. These
            // costs are explicit, not claimed to fit the payload byte budget.
            let start = Instant::now();
            let captured = RetainedClosing::capture(self, objects, handles, cycle);
            charge_sync(report, start);
            cycle.closing = Some(captured?);
            report.slices += 1;
        }
        let mut closing = cycle.closing.take().context("F closing state missing")?;
        let result = (|| {
            while config.max_slices.is_none_or(|limit| report.slices < limit) {
                if closing.flush_pending {
                    Self::flush_paged_gc(&mut self.durable_log, cycle, report)?;
                    closing.flush_pending = cycle.collector.needs_flush();
                    continue;
                }
                let sealed =
                    self.retained_closing_step(objects, config, cycle, &mut closing, report)?;
                report.slices += 1;
                if sealed {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        report.marked_objects = cycle.collector.report().discovered;
        if matches!(result, Ok(true)) {
            cycle.finalized = true;
            cycle.retained_view = None;
        } else {
            // On uncertainty the caller must reconstruct committed authority,
            // not retry a poisoned builder or reopen application admission.
            cycle.closing = Some(closing);
        }
        result
    }

    fn reconcile_retained_sources(
        &self,
        objects: &mut ObjectTable,
        config: TransactionPersistentGcConfig,
        closing: &mut RetainedClosing,
    ) -> Result<()> {
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("F closing requires shared runtime")?;
        let mut remaining = config.slice_bytes;
        for completed in 0..config.slice_work {
            let bound = closing.reconciled.map_or(Unbounded, Excluded);
            let Some(&id) = closing.keep.range((bound, Unbounded)).next() else {
                closing.visit = Some(objects.begin_gc_visit_epoch()?);
                closing.phase = Phase::DurableRoots;
                break;
            };
            let object = ObjectId { object_index: id };

            // Use a resident descriptor only to size this batch. The selected
            // F record still receives the same full validation and install.
            let expected_size = runtime
                .persistent_object_directory_entry(object)?
                .filter(|entry| {
                    closing.inventory.versions().get(&id) == Some(&entry.record_version)
                })
                .and_then(|entry| entry.record_source)
                .map(|source| source.location.record_len);
            let cost = expected_size.and_then(|size| size.checked_add(24));
            if completed != 0 && cost.is_none_or(|cost| cost > remaining) {
                break;
            }

            let winner = closing.inventory.materialize(id)?;
            ensure!(
                expected_size.is_none_or(|size| size == winner.record_len),
                "resident record size differs from captured F version"
            );
            let entry = runtime
                .reconcile_recovered_persistent_object_winner(&winner, closing.mapped.clone())?
                .context("F reconciliation lost its exclusive current source")?;
            ensure!(
                entry.record_version == winner.version,
                "current directory advanced beyond captured F version"
            );
            objects.install_persistent_object_directory_entry(entry)?;
            closing.reconciled = Some(id);

            // Large records and sources without a resident size keep the
            // existing one-record step. Record bytes are a scheduling charge,
            // separate from metadata reads and repeated validation.
            remaining = cost.map_or(0, |bytes| remaining.saturating_sub(bytes));
            if remaining < 56 {
                break;
            }
        }
        Ok(())
    }

    fn retained_closing_step(
        &mut self,
        objects: &mut ObjectTable,
        config: TransactionPersistentGcConfig,
        cycle: &mut RuntimePagedGc,
        closing: &mut RetainedClosing,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<bool> {
        match closing.phase {
            Phase::Gather => {
                let mut reader = self.durable_log.gc_page_reader()?;
                let mut marks = cycle.collector.completed_mark_reads(&mut reader)?;
                for _ in 0..config.slice_work {
                    if let Some(id) = marks.next_live(&mut closing.live)? {
                        closing.keep.insert(id);
                    } else {
                        closing.phase = Phase::Reconcile;
                        break;
                    }
                }
            }
            Phase::Reconcile => {
                let start = Instant::now();
                let result = self.reconcile_retained_sources(objects, config, closing);
                charge_sync(report, start);
                result?;
            }
            Phase::DurableRoots | Phase::Handles | Phase::Bridges | Phase::Visit => {
                let start = Instant::now();
                let result = closing.roots_step(objects, config);
                charge_sync(report, start);
                result?;
            }
            Phase::AddDelta => {
                let mut store = persist::TxGcPageStore::new(
                    &mut self.durable_log,
                    persist::PAGED_GC_STREAM,
                    cycle.collector.epoch(),
                    cycle.next_sequence,
                    cycle.next_txid,
                )?;
                for _ in 0..config.slice_work {
                    if closing.pending_delta.is_none() {
                        closing.pending_delta = closing.delta.next();
                    }
                    let Some(id) = closing.pending_delta else {
                        closing.phase = Phase::DrainUnion;
                        break;
                    };
                    if !cycle.collector.retain_completed(&mut store, id)? {
                        closing.flush_pending = true;
                        break;
                    }
                    closing.pending_delta = None;
                }
                cycle.next_sequence = store.next_sequence();
                cycle.next_txid = store.next_txid();
            }
            Phase::DrainUnion => {
                if cycle.collector.needs_flush() {
                    closing.flush_pending = true;
                } else {
                    closing.phase = Phase::View;
                }
            }
            Phase::View | Phase::ViewFinish | Phase::Frontier | Phase::FrontierFinish => {
                let mut store = persist::TxGcPageStore::new(
                    &mut self.durable_log,
                    persist::PAGED_GC_STREAM,
                    cycle.collector.epoch(),
                    cycle.next_sequence,
                    cycle.next_txid,
                )?;
                let before =
                    closing.view_pages.bytes_written + closing.frontier_pages.bytes_written;
                let sequence = store.next_sequence();
                match closing.phase {
                    Phase::View => {
                        if closing.view_cursor < closing.view_bytes.len() {
                            let end = closing
                                .view_cursor
                                .saturating_add(context::LEAF_BYTES)
                                .min(closing.view_bytes.len());
                            closing
                                .view_pages
                                .write(&mut store, &closing.view_bytes[closing.view_cursor..end])?;
                            closing.view_cursor = end;
                        } else {
                            closing.phase = Phase::ViewFinish;
                        }
                    }
                    Phase::ViewFinish => {
                        closing.view_ref = Some(closing.view_pages.finish(&mut store)?);
                        closing.view_pages.release_buffers()?;
                        closing.view_bytes = Vec::new();
                        closing.phase = Phase::Frontier;
                    }
                    Phase::Frontier => {
                        if closing.frontier_cursor < closing.frontier_bytes.len() {
                            let end = closing
                                .frontier_cursor
                                .saturating_add(context::LEAF_BYTES)
                                .min(closing.frontier_bytes.len());
                            closing.frontier_pages.write(
                                &mut store,
                                &closing.frontier_bytes[closing.frontier_cursor..end],
                            )?;
                            closing.frontier_cursor = end;
                        } else {
                            closing.phase = Phase::FrontierFinish;
                        }
                    }
                    Phase::FrontierFinish => {
                        closing.frontier_ref = Some(closing.frontier_pages.finish(&mut store)?);
                        closing.frontier_pages.release_buffers()?;
                        closing.frontier_bytes = Vec::new();
                        closing.phase = Phase::SetContext;
                    }
                    _ => unreachable!(),
                }
                cycle.next_sequence = store.next_sequence();
                cycle.next_txid = store.next_txid();
                let written = closing.view_pages.bytes_written
                    + closing.frontier_pages.bytes_written
                    - before;
                let framing = (store.next_sequence() - sequence) * 44;
                report.durable_metadata_bytes += written
                    .checked_sub(framing)
                    .context("F context metadata accounting underflow")?;
            }
            Phase::SetContext => {
                ensure!(
                    !cycle.collector.needs_flush(),
                    "F context changed during mark flush"
                );
                let (roots, count, _) = decode_paged_runtime_context(cycle.collector.context())?;
                let e = decode_retained_view_ref(cycle.collector.context())?;
                let context = paged_runtime_context_for_mode(
                    roots,
                    count,
                    closing.frontier_ref.context("F frontier not sealed")?,
                    e,
                    true,
                    parallel_runtime_context(cycle.collector.context())?,
                    Some(closing.view_ref.context("F cut not sealed")?),
                );
                closing.before_seal = cycle.collector.manifest_ref();
                cycle.collector.set_context(&context)?;
                closing.phase = Phase::Seal;
            }
            Phase::Seal => {
                if cycle.collector.needs_flush() {
                    closing.flush_pending = true;
                } else {
                    ensure!(
                        cycle.collector.complete()
                            && cycle.collector.manifest_ref().is_some()
                            && cycle.collector.manifest_ref() != closing.before_seal,
                        "F context has not reached a fresh committed manifest"
                    );
                    ensure!(
                        decode_final_view_ref(cycle.collector.context())? == closing.view_ref,
                        "committed F reference differs from closing cut"
                    );
                    ensure!(
                        decode_paged_runtime_context(cycle.collector.context())?.2
                            == closing.frontier_ref.context("F frontier missing")?,
                        "committed F frontier differs from captured counts"
                    );
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
