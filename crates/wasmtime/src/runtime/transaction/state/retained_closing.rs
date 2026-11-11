//! F closing under the caller's exclusive mutator/source-retirement fence.
//!
//! A completed E mark is not permission to clean up. Intermediate Keep-union
//! manifests deliberately have no F reference. Only an acknowledged manifest
//! containing the entire union, F cut and F frontier discharges this stage.
//! C/publication/layout dependencies remain protected until final C authority.

use super::super::persist::gc_control::ControlScope;
use super::super::type_layout::TypeLayoutRegistry;
use super::*;
use crate::runtime::vm::retained::{self, RetainedObjectInventory};
use crate::runtime::vm::{RecoveredObjectWinner, block_region::AppendPolicyRevision};
use alloc::collections::VecDeque;
use core::ops::Bound::{Excluded, Unbounded};
use std::time::Instant;

#[derive(Clone, Copy, Debug)]
enum Phase {
    Gather,
    Prepare,
    Handoff,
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

#[derive(Debug)]
struct PreparationStamp {
    publication: (u64, u64),
    runtime: TransactionRegionRuntime,
    authority: Vec<(ControlScope, AppendPolicyRevision)>,
}

impl PreparationStamp {
    fn capture(state: &TransactionState) -> Result<Option<Self>> {
        let runtime = state
            .shared_region_runtime
            .as_ref()
            .context("F preparation requires shared runtime")?;
        let Some(authority) = runtime.gc_preparation_authority()? else {
            return Ok(None);
        };
        Ok(Some(Self {
            publication: state.durable_log.publication_observation(),
            runtime: runtime.clone(),
            authority,
        }))
    }

    fn is_current(&self, state: &TransactionState) -> Result<bool> {
        let runtime = state
            .shared_region_runtime
            .as_ref()
            .context("F handoff requires shared runtime")?;
        Ok(self.runtime.is_shared_with(runtime)
            && self.publication == state.durable_log.publication_observation()
            && runtime.gc_preparation_authority()?.as_ref() == Some(&self.authority))
    }
}

/// Entirely owned restartable process-local preparation. Before the F seal,
/// recovery rederives this from committed E and a fresh F snapshot. No borrowed
/// Store, source view, or log writer survives a call.
pub(super) struct RetainedClosing {
    phase: Phase,
    inventory: RetainedObjectInventory,
    mapped: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    marked_e: BTreeSet<u64>,
    live: durable_gc::paged::LiveCursor,
    delta: BTreeSet<u64>,
    added_delta: Option<u64>,
    prepared_through: Option<u64>,
    prepared: VecDeque<RecoveredObjectWinner>,
    layouts: TypeLayoutRegistry,
    stamp: Option<PreparationStamp>,
    retries: u8,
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
    #[cfg(test)]
    reconciliation_timing: ReconciliationTiming,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub(in crate::runtime::transaction) struct ReconciliationTiming {
    snapshot_nanos: u128,
    inventory_nanos: u128,
    cut_nanos: u128,
    objects: u64,
    materialize_nanos: u128,
    reconcile_nanos: u128,
    install_nanos: u128,
}

impl core::fmt::Debug for RetainedClosing {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RetainedClosing")
            .field("phase", &self.phase)
            .field("marked_e", &self.marked_e.len())
            .field("delta", &self.delta.len())
            .field("added_delta", &self.added_delta)
            .field("prepared", &self.prepared.len())
            .field("retries", &self.retries)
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
            + (self.marked_e.len() + self.delta.len()) * core::mem::size_of::<u64>()
            + self.roots.len() * core::mem::size_of::<ObjectId>()
            + self.handles.len() * core::mem::size_of::<u32>()
            + self.view_bytes.len()
            + self.frontier_bytes.len()
            + self.prepared.len() * core::mem::size_of::<RecoveredObjectWinner>();
        (
            inventory.object_entries,
            self.marked_e.union(&self.delta).count(),
            bytes,
        )
    }

    #[cfg(all(test, feature = "transaction-gc-parallel"))]
    pub(super) fn gathering_from_storage_for_test(&self) -> bool {
        matches!(self.phase, Phase::Gather)
    }

    pub(super) fn can_interleave(&self) -> bool {
        self.stamp.is_some()
            && matches!(self.phase, Phase::Gather | Phase::Prepare | Phase::Handoff)
    }

    pub(super) fn is_private_preparation(&self) -> bool {
        self.stamp.is_some() && matches!(self.phase, Phase::Gather | Phase::Prepare)
    }

    pub(super) fn needs_root_handles(&self, config: TransactionPersistentGcConfig) -> bool {
        // One step can enter Handoff but cannot execute it. Larger calls may
        // execute Handoff immediately and therefore need fresh entry roots.
        self.can_interleave() && !(config.max_slices == Some(1) && self.is_private_preparation())
    }

    fn capture(
        state: &mut TransactionState,
        handles: &[u32],
        cycle: &mut RuntimePagedGc,
        marks: Option<BTreeSet<u64>>,
    ) -> Result<Self> {
        let stamp = PreparationStamp::capture(state)?;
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
        #[cfg(test)]
        let capture_start = Instant::now();
        #[cfg(test)]
        let mut reconciliation_timing = ReconciliationTiming::default();
        let supported = state
            .durable_log
            .with_recovered_region_snapshot(&mut |recovered, _| {
                ensure!(captured.is_none(), "F snapshot callback repeated");
                #[cfg(test)]
                let inventory_start = Instant::now();
                let inventory = retained::current_inventory(recovered)?;
                let delta = e.changed_versions(inventory.versions())?;
                let mapped = inventory.mapped_source()?;
                #[cfg(test)]
                let cut_start = Instant::now();
                let cut = RetainedObjectCut::capture_current_snapshot(recovered, &reader)?;
                #[cfg(test)]
                {
                    reconciliation_timing.snapshot_nanos =
                        inventory_start.duration_since(capture_start).as_nanos();
                    reconciliation_timing.inventory_nanos =
                        cut_start.duration_since(inventory_start).as_nanos();
                    reconciliation_timing.cut_nanos = cut_start.elapsed().as_nanos();
                }
                // Counts and anonymous history come from this same F scan. Birth
                // remains E's frontier because the collector GcView is unchanged.
                let frontier = frontier::encode(
                    &recovered.application_frontier,
                    cycle.collector.view().birth_frontier,
                    recovered.forgotten_application_commits,
                )?;
                let bytes = cut.encode()?;
                captured = Some((
                    inventory,
                    delta,
                    mapped,
                    bytes,
                    frontier,
                    recovered.type_layouts.clone(),
                ));
                Ok(())
            })?;
        ensure!(supported, "F closing requires mapped recovery inventory");
        let (inventory, delta, mapped, view_bytes, frontier_bytes, layouts) =
            captured.context("F snapshot missing")?;
        let roots = state.persistent_root_ids()?.into_iter();
        #[cfg(feature = "transaction-gc-parallel")]
        let prepared = marks.or_else(|| {
            cycle
                .parallel_trace
                .take()
                .and_then(|trace| trace.take_prepared_marks(cycle.collector.manifest_ref()))
        });
        #[cfg(not(feature = "transaction-gc-parallel"))]
        let prepared = marks;
        let (phase, marked_e) = match prepared {
            Some(marks) => (Phase::Prepare, marks),
            None => (Phase::Gather, BTreeSet::new()),
        };
        Ok(Self {
            phase,
            inventory,
            mapped,
            marked_e,
            live: Default::default(),
            delta,
            added_delta: None,
            prepared_through: None,
            prepared: VecDeque::new(),
            layouts,
            stamp,
            retries: 0,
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
            #[cfg(test)]
            reconciliation_timing,
        })
    }

    fn check_root(&self, object: ObjectId) -> Result<()> {
        ensure!(
            (self.marked_e.contains(&object.object_index)
                || self.delta.contains(&object.object_index))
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
    #[cfg(test)]
    pub(in crate::runtime::transaction) fn gc_reconciliation_timing_for_test(
        &self,
    ) -> Option<ReconciliationTiming> {
        Some(
            self.paged_gc
                .as_ref()?
                .closing
                .as_ref()?
                .reconciliation_timing,
        )
    }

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
            // Synchronous unfiltered metadata scan/encoding happens before
            // ANY F-stage page/manifest writes. Layout merge waits for handoff. These
            // costs are explicit, not claimed to fit the payload byte budget.
            let start = Instant::now();
            let captured = RetainedClosing::capture(self, handles, cycle, None);
            charge_sync(report, start);
            let mut captured = captured?;
            if config.max_slices.is_none() {
                captured.stamp = None;
            }
            cycle.closing = Some(captured);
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
                let sealed = self.retained_closing_step(
                    objects,
                    handles,
                    config,
                    cycle,
                    &mut closing,
                    report,
                )?;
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

    fn retained_closing_step(
        &mut self,
        objects: &mut ObjectTable,
        handles: &[u32],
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
                        closing.marked_e.insert(id);
                    } else {
                        closing.phase = Phase::Prepare;
                        break;
                    }
                }
            }
            Phase::Prepare => {
                let bound = closing.prepared_through.map_or(Unbounded, Excluded);
                let next_e = closing.marked_e.range((bound, Unbounded)).next();
                let next_delta = closing.delta.range((bound, Unbounded)).next();
                if let Some(&object) = next_e.into_iter().chain(next_delta).min() {
                    let start = Instant::now();
                    let winner = closing.inventory.materialize(object);
                    #[cfg(test)]
                    {
                        closing.reconciliation_timing.materialize_nanos +=
                            start.elapsed().as_nanos();
                    }
                    charge_sync(report, start);
                    closing.prepared.push_back(winner?);
                    closing.prepared_through = Some(object);
                } else {
                    closing.phase = Phase::Handoff;
                }
            }
            Phase::Handoff => {
                if let Some(stamp) = &closing.stamp {
                    if !stamp.is_current(self)? {
                        report.closing_retries += 1;
                        let start = Instant::now();
                        let marks = core::mem::take(&mut closing.marked_e);
                        let retries = closing.retries + 1;
                        let replacement =
                            RetainedClosing::capture(self, handles, cycle, Some(marks));
                        charge_sync(report, start);
                        let mut replacement = replacement?;
                        replacement.retries = retries;
                        if retries >= 2 || config.max_slices.is_none() {
                            replacement.stamp = None;
                        }
                        *closing = replacement;
                        return Ok(false);
                    }
                    closing.roots = self.persistent_root_ids()?.into_iter();
                    closing.handles = handles.to_vec().into_iter();
                }
                // Stamp validation and the first install share one exclusive
                // admission interval. The tail keeps admission closed.
                closing.stamp = None;
                objects.merge_recovered_type_layouts(&closing.layouts)?;
                closing.phase = Phase::Reconcile;
            }
            Phase::Reconcile => {
                if let Some(winner) = closing.prepared.pop_front() {
                    let start = Instant::now();
                    let reconciled: Result<()> = (|| {
                        let runtime = self
                            .shared_region_runtime
                            .as_ref()
                            .context("F closing requires shared runtime")?;
                        let entry = runtime
                            .reconcile_recovered_persistent_object_winner(
                                &winner,
                                closing.mapped.clone(),
                            )?
                            .context("F reconciliation lost its exclusive current source")?;
                        ensure!(
                            entry.record_version == winner.version,
                            "current directory advanced beyond captured F version"
                        );
                        #[cfg(test)]
                        let installed_at = Instant::now();
                        objects.install_persistent_object_directory_entry(entry)?;
                        #[cfg(test)]
                        {
                            let timing = &mut closing.reconciliation_timing;
                            timing.objects += 1;
                            timing.reconcile_nanos += installed_at.duration_since(start).as_nanos();
                            timing.install_nanos += installed_at.elapsed().as_nanos();
                        }
                        Ok(())
                    })();
                    charge_sync(report, start);
                    reconciled?;
                } else {
                    closing.visit = Some(objects.begin_gc_visit_epoch()?);
                    closing.phase = Phase::DurableRoots;
                }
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
                let bound = closing.added_delta.map_or(Unbounded, Excluded);
                let mut remaining = closing.delta.range((bound, Unbounded));
                for _ in 0..config.slice_work {
                    let Some(&id) = remaining.next() else {
                        closing.phase = Phase::DrainUnion;
                        break;
                    };
                    if !cycle.collector.retain_completed(&mut store, id)? {
                        closing.flush_pending = true;
                        break;
                    }
                    closing.added_delta = Some(id);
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
                    runtime_context_collector(cycle.collector.context())?,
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
