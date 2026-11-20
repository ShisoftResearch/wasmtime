//! Complete, stable metadata observation for the control producer. Observation
//! alone never discharges rollback, committed linear effects, or any class of
//! history. The subsequent assembler must join authentic reconciliation proof.
//!
//! Bootstrap/semantic selection has its own metadata passes. This module then
//! scans physical headers again to own a snapshot shared by producer validation.
//! Those passes, endpoint classification and RAM are proportional to metadata;
//! no bounded-work or bounded-working-buffer claim is made.

use super::*;
mod assembler;
use crate::runtime::transaction::persist::gc_control::{
    CapturedEndpoint, CommittedBoundary, ControlBatchId, ControlScope,
};
use crate::runtime::transaction::persist::{
    ReconciledLinearCapture, gc_control::*, gc_control_writer::ControlPublicationPlan,
};
use crate::runtime::vm::block_region::{
    AppendPolicyRevision, CapturedNonobjects, ControlAllocationFrontiers, ControlPhysicalInventory,
    ControlSuccessorRequest, GC_CARRIER_STREAM, GC_CONTROL_STREAM, GcBlockKind,
    ValidatedControlBundle, is_application_log_stream,
};
pub(super) use assembler::MetadataSnapshotCursor;

#[derive(Debug)]
pub(super) struct ObservedStream {
    pub(super) stream: u32,
    pub(super) endpoint: CapturedEndpoint,
    pub(super) last_committed: Option<CommittedBoundary>,
    pub(super) uncommitted_transactions: u64,
    pub(super) previous_discharge: Option<ControlBatchId>,
}

#[derive(Debug)]
pub(super) struct ObservedRegion {
    pub(super) inventory: Arc<ControlPhysicalInventory>,
    pub(super) revision: AppendPolicyRevision,
    pub(super) streams: Vec<ObservedStream>,
    pub(super) frontiers: ControlAllocationFrontiers,
}

#[derive(Debug)]
pub(super) struct MetadataSnapshot {
    // Retain the opaque RAM observation through later publication consumers.
    allocator_header: Option<region_runtime::DurableStreamAllocatorHeader>,
    pub(super) previous: Option<Arc<ValidatedControlBundle>>,
    pub(super) allocator: region_runtime::DurableStreamAllocatorSnapshot,
    pub(super) regions: Vec<ObservedRegion>,
    /// Only in-place survivors need the recovered layouts of their chains.
    type_layouts: Option<crate::runtime::transaction::type_layout::TypeLayoutRegistry>,
}

impl MetadataSnapshot {
    pub(super) fn validate_allocator(
        &self,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
    ) -> Result<()> {
        if let Some(expected) = &self.allocator_header {
            ensure!(
                runtime.capture_durable_stream_allocator_header(permit)? == *expected,
                "stream allocator changed during control metadata capture"
            );
        }
        Ok(())
    }

    /// Complete producer assembly, not a caller-supplied payload vector. The
    /// private object copier supplies every current survivor's genuine proof;
    /// exact application endpoints require actual linear reconciliation.
    pub(super) fn publication(
        &self,
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
        reconciled: &ReconciledLinearCapture,
        copy_floors: &BTreeMap<GcCopyScope, u64>,
        copies: &[GcCopyCertificate],
        #[cfg(feature = "transaction-gc-offset-moving")]
        moving: &[crate::runtime::transaction::persist::direct_move::DirectMoveRecord],
        #[cfg(feature = "transaction-gc-offset-moving")] physical_roots: Option<
            &[crate::runtime::transaction::persist::direct_move::DirectMoveRoot],
        >,
        #[cfg(feature = "transaction-gc-offset-moving")] trace: Option<
            &crate::runtime::transaction::persist::direct_trace_rebind::DirectTraceRebind,
        >,
        object_floor: u64,
        epoch: u64,
        epoch_floor: u64,
    ) -> Result<(
        ControlPublicationPlan,
        BTreeMap<u32, Vec<ControlSuccessorRequest>>,
    )> {
        for copy in copies {
            ensure!(
                object_floor > copy.origin.initial.object,
                "control capture object allocation floor omits copied object"
            );
        }
        // read_reconciled validates this same proof before and after projection;
        // avoid a third immediately adjacent full metadata-stamp scan here.
        let nonobjects = CapturedNonobjects::read_reconciled(barrier, reader, 0, reconciled)?;
        ensure!(
            nonobjects.selected_batch() == self.selected_batch(),
            "control capture head changed"
        );
        let publisher = self
            .regions
            .first()
            .context("control capture has no regions")?;
        ensure!(
            publisher.inventory.scope.region == 0,
            "control capture publisher must be region zero"
        );
        let id = ControlBatchId {
            scope: publisher.inventory.scope,
            serial: publisher.frontiers.next_control_serial,
            nonce: publisher.frontiers.next_attempt_nonce,
        };
        let physical_epoch = epoch;
        #[cfg(feature = "transaction-gc-offset-moving")]
        let physical_epoch = moving.iter().map(|r| r.epoch).fold(epoch, u64::max);
        let mut streams = Vec::new();
        let mut successors: BTreeMap<u32, Vec<ControlSuccessorRequest>> = BTreeMap::new();
        let mut floors = Vec::new();
        for region in &self.regions {
            let scope = region.inventory.scope;
            ensure!(
                region.revision == barrier.revision(scope.region)?,
                "control metadata revision changed"
            );
            let mut commits = 0u64;
            for observed in &region.streams {
                let stream = observed.stream;
                let end = &observed.endpoint;
                let physical = region.inventory.streams.get(&stream);
                let prior = self
                    .previous
                    .as_ref()
                    .and_then(|p| p.streams().find(|s| s.scope == scope && s.stream == stream));
                let state = if is_application_log_stream(stream) {
                    ensure!(
                        stream < self.allocator.next_stream_id,
                        "application name exceeds captured issuer floor"
                    );
                    if physical.is_some() || prior.is_some() {
                        reconciled.validate_application_endpoint(scope, stream, end)?;
                        commits = commits
                            .checked_add(end.application_commits)
                            .context("capture application count overflow")?;
                        CapturedStreamState::Abandoned(AbandonedStream {
                            endpoint: end.clone(),
                            last_committed: observed.last_committed,
                        })
                    } else {
                        genesis(observed, None)
                    }
                } else if matches!(
                    stream,
                    persist::PAGED_GC_STREAM | GC_CONTROL_STREAM | GC_CARRIER_STREAM
                ) {
                    #[cfg(feature = "transaction-gc-offset-moving")]
                    if stream == persist::PAGED_GC_STREAM && trace.is_some() {
                        streams.push(CapturedStream {
                            scope,
                            stream,
                            state: prior
                                .context("trace move lacks prior PGC membership")?
                                .state
                                .clone(),
                        });
                        continue;
                    }
                    if stream == persist::PAGED_GC_STREAM
                        && end.last_log.is_none()
                        && end.next_log_sequence == 0
                        && end.next_object_data_sequence == 0
                        && end.next_undo_data_sequence == 0
                        && prior.is_none_or(|s| {
                            matches!(s.state, CapturedStreamState::GenesisRetained { .. })
                        })
                    {
                        // Explicit future maintenance membership is not a cut:
                        // its first real allocation must still begin at zero.
                        streams.push(CapturedStream {
                            scope,
                            stream,
                            state: genesis(observed, None),
                        });
                        continue;
                    }
                    if scope.region != 0 && matches!(stream, GC_CONTROL_STREAM | GC_CARRIER_STREAM)
                    {
                        // Older complete inventories can explicitly include an
                        // unallocated namespace in a nonpublisher region. It
                        // must survive the union, without granting it control
                        // authority or a maintenance-prefix replacement.
                        ensure!(
                            end.last_log.is_none()
                                && end.next_log_sequence == 0
                                && end.next_object_data_sequence == 0
                                && end.next_undo_data_sequence == 0
                                && end.application_commits == 0
                                && end.next_txid == 1
                                && observed.uncommitted_transactions == 0,
                            "nonpublisher control namespace contains history"
                        );
                        streams.push(CapturedStream {
                            scope,
                            stream,
                            state: genesis(observed, None),
                        });
                        continue;
                    }
                    ensure!(
                        scope.region == 0
                            || !matches!(stream, GC_CONTROL_STREAM | GC_CARRIER_STREAM),
                        "control history outside selected publisher"
                    );
                    let replacement = match stream {
                        persist::PAGED_GC_STREAM => MaintenanceReplacement::Pgc {
                            through_epoch: epoch,
                        },
                        GC_CONTROL_STREAM => MaintenanceReplacement::PreviousControl,
                        _ => MaintenanceReplacement::PreviousCarriers,
                    };
                    if stream == persist::PAGED_GC_STREAM {
                        let requests = successors.entry(scope.region).or_default();
                        requests.push(log_successor(stream, end.next_log_sequence));
                        requests.push(data_successor(stream, end.next_object_data_sequence));
                    }
                    // The control/carrier records themselves initialize fresh
                    // tails through the reserved publication plan, seal last.
                    CapturedStreamState::SupersededPrefix(MaintenancePrefix {
                        endpoint: end.clone(),
                        resume: MaintenanceResume::EmptyFrontier,
                        replacement,
                    })
                } else if stream == persist::GC_RELOCATION_STREAM {
                    ensure!(
                        observed.uncommitted_transactions == 0,
                        "unresolved GC certificate transaction"
                    );
                    let old = prior.and_then(|s| match &s.state {
                        CapturedStreamState::Closed(c) => Some(c.clone()),
                        _ => None,
                    });
                    let closing = reader.with_region_view(scope.region, |view| {
                        if let Some(physical) = physical {
                            for block in physical.logs.iter().rev() {
                                let header = view.log_block_header(block.block)?;
                                if header.entry_count == 0 {
                                    continue;
                                }
                                let e =
                                    view.log_block_entry(block.block, header.entry_count - 1)?;
                                ensure!(
                                    e.validate_crc32()
                                        && e.role()? == crate::runtime::vm::TxLogEntryRole::Gc
                                        && e.tx_meta & 1 == 1
                                        && e.version == e.tx_meta >> 1,
                                    "GC certificate endpoint is not a final LP"
                                );
                                return Ok(Some((
                                    ControlLogPosition {
                                        block: block.block,
                                        generation: block.generation,
                                        sequence: block.sequence,
                                        entry: header.entry_count,
                                    },
                                    e.tx_meta >> 1,
                                )));
                            }
                        }
                        Ok(old.as_ref().map(|c| (c.closed, c.final_txid)))
                    })?;
                    if let Some((closed, final_txid)) = closing {
                        let next = closed
                            .sequence
                            .checked_add(1)
                            .context("GC log sequence exhausted")?;
                        let retained =
                            physical.and_then(|p| p.logs.iter().find(|b| b.sequence >= next));
                        let resume = if let Some(b) = retained {
                            ensure!(b.sequence == next, "GC retained tail skips exact successor");
                            ControlResume::RetiredThroughBlock {
                                first_retained: ControlLogPosition {
                                    block: b.block,
                                    generation: b.generation,
                                    sequence: b.sequence,
                                    entry: 0,
                                },
                            }
                        } else {
                            ensure!(
                                end.next_log_sequence == next,
                                "GC empty frontier omits log history"
                            );
                            successors
                                .entry(scope.region)
                                .or_default()
                                .push(log_successor(stream, next));
                            ControlResume::FullyRetiredEmpty {
                                next_log_sequence: next,
                            }
                        };
                        successors
                            .entry(scope.region)
                            .or_default()
                            .push(data_successor(stream, end.next_object_data_sequence));
                        CapturedStreamState::Closed(ControlCut {
                            scope,
                            stream,
                            closed,
                            final_txid,
                            application_commits: 0,
                            next_object_data_sequence: end.next_object_data_sequence,
                            next_undo_data_sequence: end.next_undo_data_sequence,
                            resume,
                        })
                    } else {
                        // Data-only abandoned GC attempts have no fabricated
                        // closing LP. Retain genesis until genuine proof exists.
                        genesis(
                            observed,
                            physical
                                .and_then(|p| p.logs.first())
                                .map(|b| ControlLogPosition {
                                    block: b.block,
                                    generation: b.generation,
                                    sequence: b.sequence,
                                    entry: 0,
                                }),
                        )
                    }
                } else {
                    // Raw copy chunks contain current physical objects, not a
                    // transaction history. Their source/pin retirement checks
                    // remain mandatory; a scalar floor cannot trim live bytes.
                    genesis(
                        observed,
                        physical
                            .and_then(|p| p.logs.first())
                            .map(|b| ControlLogPosition {
                                block: b.block,
                                generation: b.generation,
                                sequence: b.sequence,
                                entry: 0,
                            }),
                    )
                };
                streams.push(CapturedStream {
                    scope,
                    stream,
                    state,
                });
            }
            let previous = self
                .previous
                .as_ref()
                .and_then(|p| p.floors().find(|f| f.scope == scope));
            floors.push(ControlFloors {
                scope,
                next_object_id: object_floor.max(previous.map_or(0, |f| f.next_object_id)),
                next_stream_id: self.allocator.next_stream_id,
                next_copy_serial: *copy_floors
                    .get(&GcCopyScope {
                        incarnation_high: scope.incarnation_high,
                        incarnation_low: scope.incarnation_low,
                        region: scope.region,
                    })
                    .context("GC copy serial scope absent from exhaustive preparation")?,
                next_control_serial: if scope == id.scope {
                    id.serial
                        .checked_add(1)
                        .context("control serial exhausted")?
                } else {
                    region.frontiers.next_control_serial
                },
                next_attempt_nonce: if scope == id.scope {
                    id.nonce.checked_add(1).context("control nonce exhausted")?
                } else {
                    region.frontiers.next_attempt_nonce
                },
                next_gc_epoch: physical_epoch
                    .checked_add(1)
                    .context("GC epoch exhausted")?
                    .max(epoch_floor)
                    .max(previous.map_or(0, |f| f.next_gc_epoch)),
                application_commits: commits
                    .checked_add(previous.map_or(0, |f| f.forgotten_application_commits))
                    .context("capture cumulative application count overflow")?,
                forgotten_application_commits: previous
                    .map_or(0, |f| f.forgotten_application_commits),
            });
        }
        streams.sort_by_key(|s| (s.scope, s.stream));
        let contract = CaptureContract {
            regions: self.scopes().collect(),
            streams,
            dependencies: CaptureDependencyPolicy::RetainImmutableLayouts,
        };
        if let Some(previous) = &self.previous {
            previous.validate_transition(&contract, &floors)?;
        }
        let mut payloads = Vec::new();
        if WITNESS_SURVIVORS {
            let live = copies
                .iter()
                .map(|c| c.replacement.object)
                .collect::<BTreeSet<_>>();
            #[cfg(feature = "transaction-gc-offset-moving")]
            let live = live
                .into_iter()
                .chain(moving.iter().map(|r| r.replacement.object))
                .collect::<BTreeSet<_>>();
            #[cfg(feature = "transaction-gc-offset-moving")]
            let members = if physical_roots.is_some() {
                ChainMember::normalized(reader, moving)?
            } else {
                let recovered = reader.with_region_view(0, |view| {
                    crate::runtime::vm::block_region::recover_region_with_region_index(
                        view,
                        self.type_layouts
                            .clone()
                            .context("control capture lacks type layouts")?,
                        crate::runtime::vm::RecoveryOptions::default(),
                        0,
                    )
                })?;
                ChainMember::capture(&recovered, reader, &live)?
            };
            #[cfg(not(feature = "transaction-gc-offset-moving"))]
            let members = {
                let recovered = reader.with_region_view(0, |view| {
                    crate::runtime::vm::block_region::recover_region_with_region_index(
                        view,
                        self.type_layouts
                            .clone()
                            .context("control capture lacks type layouts")?,
                        crate::runtime::vm::RecoveryOptions::default(),
                        0,
                    )
                })?;
                ChainMember::capture(&recovered, reader, &live)?
            };
            payloads.extend(members.into_iter().map(ControlPayload::ChainMember));
        }
        for copy in copies {
            payloads.push(ControlPayload::Copy(copy.encode()?));
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        {
            for record in moving {
                ensure!(
                    object_floor > record.replacement.object,
                    "moving capture object floor omits survivor"
                );
                payloads.push(ControlPayload::Move(*record));
            }
            let nonobjects = nonobjects.into_payloads();
            let mut roots = Vec::new();
            for payload in nonobjects {
                match payload {
                    ControlPayload::PhysicalRoot(root) => roots.push(root),
                    other => payloads.push(other),
                }
            }
            if let Some(rewritten) = physical_roots {
                ensure!(
                    roots.len() == rewritten.len(),
                    "moving control root omission"
                );
                for root in rewritten {
                    let old = roots
                        .iter()
                        .find(|r| r.key == root.key)
                        .context("moving root key absent")?;
                    ensure!(root.version == old.version, "moving root version changed");
                }
                roots = rewritten.to_vec();
            }
            if trace.is_some()
                || !moving.is_empty()
                || self
                    .previous
                    .as_ref()
                    .is_some_and(|p| p.moving_epoch().is_some())
            {
                payloads.push(ControlPayload::MovingEpoch(
                    crate::runtime::transaction::persist::direct_move::DirectMoveEpoch {
                        epoch: moving.iter().map(|r| r.epoch).fold(epoch, u64::max),
                        predecessor: self
                            .selected_batch()
                            .context("moving control lacks predecessor")?,
                        records: moving.len() as u64,
                        roots: roots.len() as u64,
                        normalized: physical_roots.is_some(),
                    },
                ));
            }
            payloads.extend(roots.into_iter().map(ControlPayload::PhysicalRoot));
            if let Some(trace) = trace {
                payloads.push(ControlPayload::TraceRebind(trace.clone()));
            }
        }
        #[cfg(not(feature = "transaction-gc-offset-moving"))]
        payloads.extend(nonobjects.into_payloads());
        for stream in &contract.streams {
            if let CapturedStreamState::Closed(cut) = &stream.state {
                payloads.push(ControlPayload::Cut(cut.clone()));
            }
        }
        payloads.extend(floors.into_iter().map(ControlPayload::Floors));
        payloads.push(ControlPayload::CaptureContract(contract));
        let mut batch = ControlBatchAccumulator::new(id)?;
        for (ordinal, payload) in payloads.into_iter().enumerate() {
            batch.push(ControlCarrier {
                id,
                ordinal: u64::try_from(ordinal)?
                    .checked_add(1)
                    .context("control ordinal exhausted")?,
                payload,
            })?;
        }
        let (envelope, carriers) = batch.finish()?;
        reconciled.validate(barrier, reader)?;
        Ok((
            ControlPublicationPlan::new(envelope, carriers, &publisher.frontiers)?,
            successors,
        ))
    }

    pub(super) fn read(
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
    ) -> Result<Self> {
        barrier.validate_reader(reader)?;
        let previous = ValidatedControlBundle::read_selected(reader, 0)?.map(Arc::new);
        let allocator = runtime.capture_durable_stream_allocator(permit)?;
        ensure!(
            allocator.selected_birth_floor == previous.as_ref().map(|p| p.birth_floor()),
            "control capture allocator does not match selected authority"
        );
        let scopes = barrier.scopes().collect::<Vec<_>>();
        for (_, scope) in &allocator.assigned {
            if let Some(scope) = scope {
                ensure!(
                    scopes.contains(scope),
                    "issued stream is bound outside capture cohort"
                );
            }
        }
        let mut regions = Vec::with_capacity(scopes.len());
        for scope in scopes {
            let region = reader.with_region_view(scope.region, |view| {
                let inventory = ControlPhysicalInventory::scan(view, scope.region)?;
                ensure!(inventory.scope == scope, "control snapshot scope changed");
                if let Some(previous) = &previous {
                    previous.validate_inventory(view, &inventory)?;
                }
                let mut keys = inventory.streams.keys().copied().collect::<BTreeSet<_>>();
                if let Some(previous) = &previous {
                    keys.extend(
                        previous
                            .streams()
                            .filter(|s| s.scope == scope)
                            .map(|s| s.stream),
                    );
                }
                keys.extend(allocator.assigned.iter().filter_map(|(lease, bound)| {
                    (*bound == Some(scope)).then_some(lease.stream_id())
                }));
                // Any cohort region can first receive GC pages, raw copies or
                // relocation proofs after this seal. Declare their genuine
                // unallocated state now; absence grants no prefix authority.
                keys.extend([
                    persist::PAGED_GC_STREAM,
                    persist::GC_COPY_STREAM,
                    persist::GC_RELOCATION_STREAM,
                ]);
                // Even a first publication needs explicit empty observations
                // for its control/carrier namespaces. These are allocation
                // intents and supply no prefix or ordinary-commit authority.
                if scope.region == 0 {
                    keys.insert(GC_CONTROL_STREAM);
                    keys.insert(GC_CARRIER_STREAM);
                }
                let mut streams = Vec::with_capacity(keys.len());
                for stream in keys {
                    ensure!(
                        is_application_log_stream(stream)
                            || matches!(
                                stream,
                                persist::GC_RELOCATION_STREAM
                                    | persist::GC_COPY_STREAM
                                    | persist::PAGED_GC_STREAM
                                    | GC_CONTROL_STREAM
                                    | GC_CARRIER_STREAM
                            ),
                        "unsupported control capture namespace {stream}"
                    );
                    let captured = previous
                        .as_ref()
                        .and_then(|p| p.streams().find(|s| s.scope == scope && s.stream == stream));
                    if inventory.streams.contains_key(&stream) || captured.is_some() {
                        let observed = inventory.observe_capture_endpoint(
                            view,
                            stream,
                            previous.as_deref(),
                        )?;
                        streams.push(ObservedStream {
                            stream,
                            endpoint: observed.endpoint,
                            last_committed: observed.last_committed,
                            uncommitted_transactions: observed.uncommitted_transactions,
                            previous_discharge: observed.previous_discharge,
                        });
                    } else {
                        // Only an authenticated scoped RAM lease or an explicit
                        // future maintenance namespace reaches this case. A raw
                        // physical stream is never inferred absent here.
                        if is_application_log_stream(stream) {
                            ensure!(
                                stream < allocator.next_stream_id,
                                "headerless issued stream exceeds allocator floor"
                            );
                            if let Some(p) = &previous {
                                ensure!(
                                    stream >= p.birth_floor(),
                                    "headerless unknown stream is below selected birth floor"
                                );
                            }
                        }
                        streams.push(ObservedStream {
                            stream,
                            endpoint: CapturedEndpoint {
                                last_log: None,
                                next_log_sequence: 0,
                                next_object_data_sequence: 0,
                                next_undo_data_sequence: 0,
                                application_commits: 0,
                                next_txid: 1,
                            },
                            last_committed: None,
                            uncommitted_transactions: 0,
                            previous_discharge: None,
                        });
                    }
                }
                Ok(ObservedRegion {
                    frontiers: inventory.observe_control_frontiers(view, previous.as_deref())?,
                    inventory: Arc::new(inventory),
                    revision: barrier.revision(scope.region)?,
                    streams,
                })
            })?;
            regions.push(region);
        }
        barrier.validate_reader(reader)?;
        ensure!(
            allocator == runtime.capture_durable_stream_allocator(permit)?,
            "stream allocator changed during control metadata capture"
        );
        Ok(Self {
            allocator_header: None,
            previous,
            allocator,
            regions,
            type_layouts: if WITNESS_SURVIVORS {
                Some(runtime.recovered_type_layouts()?)
            } else {
                None
            },
        })
    }

    pub(super) fn selected_batch(&self) -> Option<ControlBatchId> {
        self.previous.as_ref().map(|previous| previous.id())
    }

    pub(super) fn scopes(&self) -> impl Iterator<Item = ControlScope> + '_ {
        self.regions.iter().map(|r| r.inventory.scope)
    }
}

fn genesis(
    observed: &ObservedStream,
    first_log: Option<ControlLogPosition>,
) -> CapturedStreamState {
    CapturedStreamState::GenesisRetained {
        first_log,
        next_log_sequence: observed.endpoint.next_log_sequence,
        next_object_data_sequence: observed.endpoint.next_object_data_sequence,
        next_undo_data_sequence: observed.endpoint.next_undo_data_sequence,
    }
}
fn log_successor(stream: u32, sequence: u32) -> ControlSuccessorRequest {
    ControlSuccessorRequest {
        kind: GcBlockKind::Log,
        stream,
        sequence,
        data_bytes: 0,
    }
}
fn data_successor(stream: u32, sequence: u32) -> ControlSuccessorRequest {
    ControlSuccessorRequest {
        kind: GcBlockKind::ObjectData,
        stream: 0x4000_0000 | stream,
        sequence,
        data_bytes: 64,
    }
}
