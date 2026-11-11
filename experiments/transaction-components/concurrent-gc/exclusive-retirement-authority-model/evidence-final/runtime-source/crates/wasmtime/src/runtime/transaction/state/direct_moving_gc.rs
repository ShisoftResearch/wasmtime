//! Admission for exclusive physical-offset movement. Normal compaction follows
//! completed E tracing; the explicit checkpoint step rebinds unfinished E.
//! Neither route creates an application version or MVCC timestamp.
use super::*;

/// Owned guards, with shared GC admission released before the MVCC barrier.
/// Source-retirement and control capabilities borrow `permit()` during the move.
pub(crate) struct DirectMovingAdmission {
    shared: region_runtime::PersistentGcRegionAdmission,
    #[cfg(feature = "transaction-mvcc")]
    _mvcc: super::super::mvcc::MvccGcBarrierPermit,
    runtime: TransactionRegionRuntime,
}
impl DirectMovingAdmission {
    pub(crate) fn permit(&self) -> &region_runtime::PersistentGcRegionPermit {
        self.shared.permit()
    }
    pub(crate) fn runtime(&self) -> &TransactionRegionRuntime {
        &self.runtime
    }
}

impl TransactionState {
    pub(crate) fn begin_direct_moving_gc(
        &mut self,
        objects: &mut ObjectTable,
    ) -> Result<DirectMovingAdmission> {
        self.begin_direct_moving_gc_admission(objects, false)
    }

    pub(crate) fn begin_direct_trace_moving_gc(
        &mut self,
        objects: &mut ObjectTable,
    ) -> Result<DirectMovingAdmission> {
        self.validate_unfinished_direct_trace()?;
        self.begin_direct_moving_gc_admission(objects, true)
    }

    fn begin_direct_moving_gc_admission(
        &mut self,
        objects: &mut ObjectTable,
        tracing: bool,
    ) -> Result<DirectMovingAdmission> {
        ensure!(
            self.direct_moving_publication.is_none() && !self.publication_recovery_required,
            "moving GC publication requires storage recovery before further collection"
        );
        ensure!(
            self.can_collect_volatile_objects(),
            "moving GC requires no active or suspended transactions"
        );
        ensure!(
            (tracing || self.paged_gc.is_none())
                && self.gc_capture.is_none()
                && !self.gc_maintenance_replay,
            "moving GC requires a completed cycle or a validated paused E trace"
        );
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("moving GC requires checked shared native storage")?
            .clone();
        #[cfg(feature = "transaction-mvcc")]
        let visibility = runtime.visibility();
        #[cfg(feature = "transaction-mvcc")]
        let mvcc = visibility.begin_gc_barrier()?;
        runtime.ensure_direct_reference_relocation_admitted()?;
        let shared = runtime.begin_durable_gc_with_policy()?;
        #[cfg(feature = "transaction-mvcc")]
        {
            let rebase = visibility.runtime().prepare_full_rebase(&mvcc)?;
            let validated = rebase.validate_current_objects(objects)?;
            visibility
                .runtime()
                .complete_full_rebase(&mvcc, validated)?;
        }
        #[cfg(not(feature = "transaction-mvcc"))]
        let _ = objects;
        // No unfinished collector can read this view now. Its selected durable
        // GCIP authority remains protected until a replacement moving seal.
        runtime.set_durable_gc_pending(true)?;
        self.publication_recovery_required = true;
        Ok(DirectMovingAdmission {
            shared,
            #[cfg(feature = "transaction-mvcc")]
            _mvcc: mvcc,
            runtime,
        })
    }

    pub(crate) fn direct_moving_epoch(&self) -> Result<u64> {
        fresh_gc_epoch(
            self.paged_gc.as_ref().map_or(0, |c| c.collector.epoch()),
            self.gc_epoch_floor,
        )
    }

    pub(crate) fn finish_direct_moving_epoch(&mut self, epoch: u64) {
        // The old completed mark describes identical logical objects but old
        // physical locations. A later cycle must capture a fresh retained view.
        self.paged_gc = None;
        self.gc_epoch_floor = self.gc_epoch_floor.max(epoch);
        self.publication_recovery_required = false;
        self.direct_moving_publication = None;
        self.direct_moving_retirement = None;
    }
}

use super::super::direct_move_install::{DisplacedDirectMoveMetadata, PreparedDirectMoveInstall};
use super::super::persist::direct_move::DirectMoveRecord;
use super::super::persist::direct_move_graph::{self, DirectMoveGraphSource};
use crate::runtime::vm::block_region::ValidatedControlBundle;

/// All fallible graph preparation is owned before the stopped-root publication
/// callback. This is a temporary physical map, never a live address directory.
pub(crate) struct PreparedDirectMovingCollection {
    publication: Option<control_capture::moving::MovingControlPublication>,
    install: Option<PreparedDirectMoveInstall>,
    relocation: BTreeMap<u64, u64>,
    epoch: u64,
    pub(crate) copied_objects: u64,
    pub(crate) copied_bytes: u64,
    tracing: bool,
}

pub(crate) struct DisplacedDirectMoveSources {
    _metadata: DisplacedDirectMoveMetadata,
    _retained: Option<RetainedGraphView>,
}
impl PreparedDirectMovingCollection {
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn relocation(&self) -> &BTreeMap<u64, u64> {
        &self.relocation
    }

    /// The caller still owns sole-Store, GC, MVCC and the native publisher
    /// exclusion. Validation is immediately before the sole durable decision.
    pub(crate) fn publish(
        mut self,
        state: &mut TransactionState,
        objects: &mut ObjectTable,
        runtime: &TransactionRegionRuntime,
    ) -> Result<DisplacedDirectMoveSources> {
        self.install.as_ref().unwrap().validate(objects, runtime)?;
        let publication = self.publication.as_mut().unwrap();
        let result = (|| {
            publication
                .publish_seal(&mut state.durable_log)
                .context("moving main seal publication")?;
            moving_test_crash("after-seal");
            // A failed selected-head readback is fail-closed, not permission
            // to resume or retire. The owned native reservation is retained.
            publication
                .verify()
                .context("moving main seal recovery readback")?;
            // Resolve the unchanged original E context only through the newly
            // selected rebind authority. This can fail after the seal; until
            // it succeeds neither RAM roots nor old storage are changed.
            let replacement_e = if self.tracing {
                let reader = state.durable_log.gc_page_reader()?;
                let context = state.paged_gc.as_ref().unwrap().collector.context();
                let mut context_reader = reader.clone();
                let mut bytes = Vec::new();
                visit_recovery_context(
                    &mut context_reader,
                    decode_retained_view_ref(context)?,
                    ContextTag::View,
                    |_, part| {
                        bytes.extend_from_slice(part);
                        Ok(())
                    },
                )?;
                let cut = RetainedObjectCut::decode(&bytes)?;
                let mut replacement = None;
                state
                    .durable_log
                    .with_recovered_region_snapshot(&mut |recovered, _| {
                        replacement = Some(RetainedGraphView::new(recovered, &cut, &reader)?);
                        Ok(())
                    })?;
                replacement
            } else {
                None
            };
            let mut displaced = None;
            let mut displaced_e = None;
            let cycle = &mut state.paged_gc;
            publication.install(&mut state.durable_log, runtime, || {
                // SAFETY: the producer proof and both source plans were
                // validated before the LP under the same continuous exclusion.
                // This callback only replaces preallocated existing metadata.
                displaced = Some(unsafe { self.install.take().unwrap().apply(objects, runtime) });
                if let Some(replacement) = replacement_e {
                    displaced_e = cycle.as_mut().unwrap().retained_view.replace(replacement);
                }
            })?;
            Ok(DisplacedDirectMoveSources {
                _metadata: displaced.unwrap(),
                _retained: displaced_e,
            })
        })();
        if result.is_err() {
            state.publication_recovery_required = true;
            state.direct_moving_publication = self.publication.take();
        }
        result
    }
}

impl TransactionState {
    pub(crate) fn prepare_direct_moving_collection(
        &mut self,
        objects: &ObjectTable,
        admission: &DirectMovingAdmission,
        config: &TransactionConfig,
        trace: Option<persist::direct_trace_rebind::TraceMoveRequest>,
    ) -> Result<Option<PreparedDirectMovingCollection>> {
        let runtime = admission.runtime();
        let permit = admission.permit();
        let reader = self.durable_log.gc_page_reader()?;
        ensure!(
            reader.region_count()? == 1,
            "moving GC requires one native region"
        );
        let selected = ValidatedControlBundle::read_selected(&reader, 0)?
            .context("moving GC requires completed control authority")?;
        let epoch = self.direct_moving_epoch()?;
        let (scope, region_bytes) = reader.with_region_view(0, |view| {
            let incarnation = view.storage_incarnation()?;
            Ok((
                persist::GcCopyScope {
                    incarnation_high: incarnation.high,
                    incarnation_low: incarnation.low,
                    region: 0,
                },
                view.bytes_len() as u64,
            ))
        })?;
        let mut sources = Vec::new();
        let mut origins = Vec::new();
        let mut after = None;
        while let Some((id, entry)) = runtime.next_persistent_directory_candidate(after)? {
            let entry = entry.context("moving survivor lacks resident metadata")?;
            let extent = self
                .durable_log
                .describe_gc_resident_object_extent(&entry)?
                .address();
            let ordinary = selected
                .copies()
                .map(|w| w.certificate())
                .find(|c| same_physical_record(extent, c.replacement));
            let moving = selected
                .moves()
                .map(|w| w.record())
                .find(|c| same_physical_record(extent, c.replacement));
            let (reference, origin, kind) = if let Some(c) = ordinary {
                (c.replacement, c.origin, c.kind)
            } else if let Some(c) = moving {
                (c.replacement, c.origin, c.kind)
            } else {
                bail!("moving survivor lacks selected physical provenance");
            };
            let record = reader.with_region_view(0, |view| {
                read_gc_object_ref_in_view(view, view.storage_incarnation()?, reference, false)
            })?;
            sources.push(DirectMoveGraphSource { reference, record });
            origins.push((origin, kind));
            after = Some(id);
        }
        if sources.is_empty() {
            return Ok(None);
        }
        // Native preparation excludes raw backend aliases as well as the
        // Store/runtime guards. All destinations are reserved before any edge.
        let lengths = sources.iter().map(|s| s.record.len()).collect::<Vec<_>>();
        let batch = self
            .durable_log
            .prepare_direct_move_records(runtime, permit, &lengths)
            .context("moving destination reservation")?;
        let graph = direct_move_graph::transform_graph(
            scope,
            region_bytes,
            &sources,
            batch.pointers(),
            &[],
        )?;
        let mut roots = selected.read_physical_roots(&reader)?;
        for root in &mut roots {
            for slot in &mut root.slots {
                let raw = u64::from_le_bytes(slot[..8].try_into().unwrap());
                if matches!(
                    super::super::direct_address::DirectRef::decode_durable(raw)?,
                    super::super::direct_address::DirectRef::Persistent(_)
                ) {
                    let replacement = graph
                        .relocation
                        .get(&raw)
                        .context("moving durable root is outside live closure")?;
                    slot[..8].copy_from_slice(&replacement.to_le_bytes());
                }
            }
        }
        let ready = self
            .durable_log
            .write_direct_move_records(permit, batch, &graph.records)
            .context("moving sequential graph append")?;
        let records = sources
            .iter()
            .zip(&graph.replacements)
            .zip(&graph.semantic_digests)
            .zip(origins)
            .map(
                |(((source, &replacement), &semantic_digest), (origin, kind))| DirectMoveRecord {
                    epoch,
                    kind,
                    origin,
                    expected: source.reference,
                    replacement,
                    semantic_digest,
                },
            )
            .collect::<Vec<_>>();
        let tracing = trace.is_some();
        let proof = match trace {
            Some(request) => ready.validate_trace_epoch(
                &self.durable_log,
                records,
                roots,
                epoch,
                self.paged_gc
                    .as_ref()
                    .unwrap()
                    .retained_view
                    .as_ref()
                    .unwrap(),
                request,
            ),
            None => ready.validate_epoch(&self.durable_log, records, roots, epoch),
        }
        .context("moving transform proof validation")?;
        let install = PreparedDirectMoveInstall::prepare(objects, runtime, &proof)
            .context("moving RAM mapping preparation")?;
        let copied_objects = u64::try_from(sources.len())?;
        let copied_bytes = sources.iter().try_fold(0u64, |n, s| {
            n.checked_add(u64::from(s.reference.len))
                .context("moving byte count overflow")
        })?;
        let mut publication = control_capture::moving::prepare_moving_control(
            &mut self.durable_log,
            ready,
            proof,
            permit,
            config,
            runtime.persistent_object_allocation_frontier()?,
            self.gc_epoch_floor,
        )
        .context("moving control reservation")?;
        loop {
            match publication.step_before_seal(&mut self.durable_log) {
                Ok(true) => break,
                Ok(false) => {}
                Err(error) => {
                    // Even a carrier/header write can have an uncertain
                    // outcome. Retain its exact native claim until reopen.
                    self.direct_moving_publication = Some(publication);
                    return Err(error);
                }
            }
        }
        Ok(Some(PreparedDirectMovingCollection {
            publication: Some(publication),
            install: Some(install),
            relocation: graph.relocation,
            epoch,
            copied_objects,
            copied_bytes,
            tracing,
        }))
    }

    pub(crate) fn retire_direct_moving_sources(
        &mut self,
        admission: &DirectMovingAdmission,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<()> {
        let runtime = admission.runtime();
        let permit = admission.permit();
        self.direct_moving_retirement = Some(
            self.durable_log
                .prepare_control_retirement(runtime, permit)?,
        );
        loop {
            let step = self.durable_log.retire_control_history_step(
                self.direct_moving_retirement.as_mut().unwrap(),
                runtime,
                permit,
                1,
            )?;
            report.control_retired_bytes += step.retired_bytes;
            report.reclaimed_chunks.extend(step.retired_data_chunks);
            moving_test_crash("during-retire");
            ensure!(
                !step.blocked,
                "moving retirement is pinned; reopen storage before resuming"
            );
            if step.done {
                break;
            }
        }
        // Drop the source-intent/preparation session before reopening runtime
        // admission. Failure above keeps this exact cursor for cold recovery.
        self.direct_moving_retirement = None;
        Ok(())
    }
}

fn same_physical_record(a: persist::GcObjectRecordRef, b: persist::GcObjectRecordRef) -> bool {
    persist::GcObjectRecordRef {
        checksum: b.checksum,
        ..a
    } == b
}

/// Unit-test subprocess cuts use real files and terminate without destructors.
/// No environment-driven fault hook is present in a production library.
pub(crate) fn moving_test_crash(_step: &str) {
    #[cfg(test)]
    if std::env::var("WASMTIME_DIRECT_MOVE_CRASH_AT").as_deref() == Ok(_step) {
        std::process::exit(77);
    }
}
