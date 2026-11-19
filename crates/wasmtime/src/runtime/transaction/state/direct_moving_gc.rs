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
    pub(crate) fn direct_gc_address_space(
        &self,
        runtime: TransactionRegionRuntime,
    ) -> Result<persist::direct_address::DirectAddressSpace> {
        self.durable_log.direct_address_space(runtime)
    }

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
            // Step 7: no full rebase while a GC E pin is held (see
            // `with_persistent_gc_admission`). The move needs the rebase, so
            // it is refused until the cycle's pin ends. Unreachable today:
            // schemes with a home version store require object-table
            // addressing, and Zero holds no home pin.
            ensure!(
                !runtime.home_gc_pin_held(),
                "moving GC cannot rebase MVCC history while a GC E pin is held"
            );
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

    pub(crate) fn pending_direct_move_completion(&self) -> Option<DirectMoveCompletion> {
        self.direct_moving_retirement
            .as_ref()
            .and_then(|cursor| cursor.moving_completion())
    }

    /// Maintenance-only admission for the post-install cursor. This never
    /// clears the publication-recovery latch or grants application/volatile-GC
    /// admission; unknown publication outcomes cannot construct this cursor.
    pub(crate) fn can_resume_installed_direct_move(&self) -> bool {
        self.pending_direct_move_completion().is_some()
            && self.publication_recovery_required
            && self.direct_moving_publication.is_none()
            && self.active_publication.is_none()
            && self.ext.commit_quarantine_admission.is_none()
            && !self.gc_maintenance_replay
            && self.application_is_quiescent()
    }

    pub(crate) fn begin_direct_move_retirement_resume(&self) -> Result<DirectMovingAdmission> {
        ensure!(
            self.can_resume_installed_direct_move(),
            "moving retirement resume requires installed topology and no active transactions"
        );
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("moving retirement resume requires its shared runtime")?
            .clone();
        #[cfg(feature = "transaction-mvcc")]
        let visibility = runtime.visibility();
        #[cfg(feature = "transaction-mvcc")]
        let mvcc = visibility.begin_gc_barrier()?;
        runtime.ensure_direct_reference_relocation_admitted()?;
        let shared = runtime.begin_durable_gc_with_policy()?;
        // The original move already rebased history and installed all roots.
        // Hold quiescence again, without preparing another physical move.
        Ok(DirectMovingAdmission {
            shared,
            runtime,
            #[cfg(feature = "transaction-mvcc")]
            _mvcc: mvcc,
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

use super::super::direct_move_install::{
    DirectMoveCompletion, DisplacedDirectMoveMetadata, InstalledDirectMoveTopology,
    PreparedDirectMoveInstall,
};
use super::super::persist::direct_address::{DirectSourceAdmission, DirectSourcePins};
use super::super::persist::direct_move::{
    DirectMoveRecord, DirectMoveSourceAuthority, MOVE_CURRENT, MOVE_RETAINED_E,
};
use super::super::persist::direct_move_graph::{self, DirectMoveGraphSource};
use crate::runtime::vm::block_region::ValidatedControlBundle;

/// All fallible graph preparation is owned before the stopped-root publication
/// callback. This is a temporary physical map, never a live address directory.
pub(crate) struct PreparedDirectMovingCollection {
    publication: Option<control_capture::moving::MovingControlPublication>,
    install: Option<PreparedDirectMoveInstall>,
    current: BTreeMap<u64, u64>,
    _routing_pins: DirectSourcePins,
    epoch: u64,
    pub(crate) copied_objects: u64,
    pub(crate) copied_bytes: u64,
    tracing: bool,
}

pub(crate) struct DisplacedDirectMoveSources {
    _metadata: DisplacedDirectMoveMetadata,
    _retained: Option<RetainedGraphView>,
    topology: InstalledDirectMoveTopology,
}
impl DisplacedDirectMoveSources {
    /// Called after every Store root has been rewritten, outside install locks.
    pub(crate) fn into_retirement_topology(self) -> InstalledDirectMoveTopology {
        let Self {
            _metadata,
            _retained,
            topology,
        } = self;
        drop((_metadata, _retained));
        topology
    }
}
impl PreparedDirectMovingCollection {
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn current_targets(&self) -> &BTreeMap<u64, u64> {
        &self.current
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
            let topology = InstalledDirectMoveTopology::new(runtime, publication.selected()?)?;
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
                topology,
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
        let mut authorities = Vec::new();
        let mut roles = Vec::new();
        let mut copy_context = reader.capture_copy_context()?;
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
            let (reference, authority, kind) = if let Some(c) = ordinary {
                (
                    c.replacement,
                    DirectMoveSourceAuthority::Ordinary(c.origin),
                    c.kind,
                )
            } else if let Some(c) = moving {
                (
                    c.replacement,
                    DirectMoveSourceAuthority::Ordinary(
                        c.authority
                            .ordinary()
                            .context("current moving source lacks ordinary authority")?,
                    ),
                    c.kind,
                )
            } else {
                let proof = self.durable_log.describe_gc_object_source(
                    super::super::PersistentRecoveredRecordLocation {
                        object_id: id,
                        version: entry.record_version,
                        data_block: extent.block,
                        data_offset: extent.offset,
                        record_len: entry
                            .record_source
                            .as_ref()
                            .context("moving current source missing")?
                            .location
                            .record_len,
                    },
                )?;
                let kind = match entry.kind {
                    ObjectKind::Struct => 6,
                    ObjectKind::Array => 7,
                    _ => bail!("moving current source is not an object"),
                };
                let origin = copy_context.prepare_source(proof, kind)?.origin;
                (proof, DirectMoveSourceAuthority::Ordinary(origin), kind)
            };
            let record = reader.with_region_view(0, |view| {
                read_gc_object_ref_in_view(view, view.storage_incarnation()?, reference, false)
            })?;
            sources.push(DirectMoveGraphSource { reference, record });
            authorities.push((authority, kind));
            roles.push(MOVE_CURRENT);
            after = Some(id);
        }
        if trace.is_some() {
            let retained = self
                .paged_gc
                .as_ref()
                .and_then(|c| c.retained_view.as_ref())
                .context("moving E inventory is missing")?;
            for location in retained.direct_move_source_locations()? {
                let reference = self.durable_log.describe_gc_object_source(location)?;
                if let Some(index) = sources.iter().position(|s| s.reference == reference) {
                    roles[index] |= MOVE_RETAINED_E;
                    continue;
                }
                let record = reader.with_region_view(0, |view| {
                    read_gc_object_ref_in_view(view, view.storage_incarnation()?, reference, false)
                })?;
                let kind =
                    crate::runtime::vm::TxDataRecordHeader::from_bytes(&record[..24])?.kind as u32;
                let selected_source = selected
                    .chain_members()
                    .any(|m| same_physical_record(m.reference, reference))
                    || selected
                        .moves()
                        .any(|w| same_physical_record(w.record().replacement, reference))
                    || selected
                        .copies()
                        .any(|w| same_physical_record(w.certificate().replacement, reference));
                let authority = if selected_source {
                    // Fresh authority always comes from THIS selected exact
                    // destination member, never the prior move's source field.
                    DirectMoveSourceAuthority::selected_committed_member(
                        &selected, reference, kind, &record,
                    )?
                } else {
                    DirectMoveSourceAuthority::Ordinary(
                        copy_context.prepare_source(reference, kind)?.origin,
                    )
                };
                sources.push(DirectMoveGraphSource { reference, record });
                authorities.push((authority, kind));
                roles.push(MOVE_RETAINED_E);
            }
        }
        if sources.is_empty() {
            return Ok(None);
        }
        // Authenticate routing words only as physical aliases. Their payloads
        // never join the source set or acquire an ordinary copy origin.
        let space = self.durable_log.direct_address_space(runtime.clone())?;
        let mut routing_pins = DirectSourcePins::default();
        for source in &sources {
            for (raw, object) in direct_move_graph::physical_edges(&source.record)? {
                let super::super::direct_address::DirectRef::Persistent(reference) =
                    super::super::direct_address::DirectRef::decode_durable(raw)?
                else {
                    unreachable!()
                };
                routing_pins.retain(space.resolve_with_cached_identity(
                    reference,
                    ObjectId {
                        object_index: object,
                    },
                    DirectSourceAdmission::Gc(permit),
                )?)?;
            }
        }
        // Native preparation excludes raw backend aliases as well as the
        // Store/runtime guards. All destinations are reserved before any edge.
        let lengths = sources
            .iter()
            .map(|source| {
                persist::direct_chain_format::metadata(&source.record)?
                    .context("moving native offset record lacks chain metadata")?;
                let cell = persist::direct_chain_format::AUX_ALLOCATION_BYTES
                    - persist::direct_chain_format::AUX_IMMUTABLE_BYTES;
                source
                    .record
                    .len()
                    .checked_add(cell)
                    .context("moving allocation length overflow")
            })
            .collect::<Result<Vec<_>>>()?;
        let batch = self
            .durable_log
            .prepare_direct_move_records(runtime, permit, &lengths)
            .context("moving destination reservation")?;
        let graph = direct_move_graph::normalize_graph(
            scope,
            region_bytes,
            &sources,
            &roles,
            batch.pointers(),
        )?;
        let mut roots = selected.read_physical_roots(&reader)?;
        for root in &mut roots {
            for slot in &mut root.slots {
                let raw = u64::from_le_bytes(slot[..8].try_into().unwrap());
                if matches!(
                    super::super::direct_address::DirectRef::decode_durable(raw)?,
                    super::super::direct_address::DirectRef::Persistent(_)
                ) {
                    let object = u64::from_le_bytes(slot[8..].try_into().unwrap())
                        .checked_sub(1)
                        .context("moving durable root lacks cached identity")?;
                    let super::super::direct_address::DirectRef::Persistent(reference) =
                        super::super::direct_address::DirectRef::decode_durable(raw)?
                    else {
                        unreachable!()
                    };
                    routing_pins.retain(space.resolve_with_cached_identity(
                        reference,
                        ObjectId {
                            object_index: object,
                        },
                        DirectSourceAdmission::Gc(permit),
                    )?)?;
                    let replacement = graph
                        .current
                        .get(&object)
                        .context("moving durable root is outside current graph")?;
                    slot[..8].copy_from_slice(&replacement.to_le_bytes());
                }
            }
        }
        // Graph proofs and GC references name only immutable bytes. Native
        // writers reserve/write the complete allocation with a fresh cell.
        let allocations = graph
            .records
            .iter()
            .map(|record| persist::direct_chain_format::allocation_from_immutable(record))
            .collect::<Result<Vec<_>>>()?;
        let ready = self
            .durable_log
            .write_direct_move_records(permit, batch, &allocations)
            .context("moving sequential graph append")?;
        let records = sources
            .iter()
            .zip(&graph.replacements)
            .zip(&graph.semantic_digests)
            .zip(authorities)
            .zip(roles)
            .map(
                |((((source, &replacement), &semantic_digest), (authority, kind)), roles)| {
                    DirectMoveRecord {
                        epoch,
                        kind,
                        roles,
                        authority,
                        expected: source.reference,
                        replacement,
                        semantic_digest,
                    }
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
            current: graph.current,
            _routing_pins: routing_pins,
            epoch,
            copied_objects,
            copied_bytes,
            tracing,
        }))
    }

    pub(crate) fn retire_direct_moving_sources(
        &mut self,
        topology: InstalledDirectMoveTopology,
        completion: DirectMoveCompletion,
        admission: &DirectMovingAdmission,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<bool> {
        ensure!(
            self.direct_moving_retirement.is_none(),
            "moving retirement already exists"
        );
        self.direct_moving_retirement = Some(self.durable_log.prepare_direct_moving_retirement(
            admission.runtime(),
            admission.permit(),
            topology,
            completion,
        )?);
        self.resume_direct_moving_sources(admission, report)
    }

    pub(crate) fn resume_direct_moving_sources(
        &mut self,
        admission: &DirectMovingAdmission,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<bool> {
        loop {
            let step = self.durable_log.retire_control_history_step(
                self.direct_moving_retirement
                    .as_mut()
                    .context("moving retirement cursor missing")?,
                admission.runtime(),
                admission.permit(),
                1,
            )?;
            report.control_retired_bytes += step.retired_bytes;
            report.reclaimed_chunks.extend(step.retired_data_chunks);
            moving_test_crash("during-retire");
            if step.blocked {
                // A known source lease refusal is backpressure. Keep the exact
                // selected authority, preparation exclusion and cursor for the
                // next maintenance call; never republish or normalize again.
                return Ok(false);
            }
            if step.done {
                break;
            }
        }
        self.direct_moving_retirement = None;
        Ok(true)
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
