//! Cooperative RAM assembly from complete, same-final-barrier native facts.
//! No storage discovery, endpoint classifier, or full allocator clone runs here.
use super::*;
use crate::runtime::transaction::region_runtime::DurableStreamAllocatorHeader;
use crate::runtime::transaction::{Addressing, SelectedAddressing};
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use crate::runtime::vm::block_region::{CompleteFinalCaptureFacts, ObservedCaptureEndpoint};
use core::ops::Bound::{Excluded, Unbounded};

const PHYSICAL: u8 = 1;
const SELECTED: u8 = 2;
const ISSUED: u8 = 4;
const FUTURE: u8 = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Header,
    Scopes,
    Assignments,
    PhysicalNames,
    SelectedNames,
    IssuedNames,
    FutureNames,
    Streams,
    CheckHeader,
    CheckAssignments,
    CheckFinalHeader,
    Done,
}

#[derive(Debug)]
pub(in super::super) struct MetadataSnapshotCursor {
    phase: Phase,
    header: Option<DurableStreamAllocatorHeader>,
    snapshot: Option<MetadataSnapshot>,
    scope_index: usize,
    after_assignment: Option<u32>,
    name_region: usize,
    after_physical: Option<u32>,
    ordinal: usize,
    // One entry records every provenance; no second input-sized name set is
    // left for an uncharged destruction in finish.
    names: BTreeMap<(u32, u32), u8>,
    poisoned: bool,
}

impl MetadataSnapshotCursor {
    pub(in super::super) fn new() -> Self {
        Self {
            phase: Phase::Header,
            header: None,
            snapshot: None,
            scope_index: 0,
            after_assignment: None,
            name_region: 0,
            after_physical: None,
            ordinal: 0,
            names: BTreeMap::new(),
            poisoned: false,
        }
    }

    pub(in super::super) fn step(
        &mut self,
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
        proof: &ReconciledLinearCapture,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "control metadata capture requires restart after error"
        );
        let result = proof.with_fresh(barrier, reader, |facts| {
            let result = (|| {
                self.validate_allocator(runtime, permit)?;
                self.advance(barrier, runtime, permit, facts, budget)
            })();
            // Like the native observation guard, check freshness even when
            // the operation failed. No partially filled output is authorized.
            self.validate_allocator(runtime, permit)?;
            result
        });
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn validate_allocator(
        &self,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
    ) -> Result<()> {
        if let Some(expected) = &self.header {
            ensure!(
                runtime.capture_durable_stream_allocator_header(permit)? == *expected,
                "stream allocator changed during control metadata capture"
            );
        }
        Ok(())
    }

    fn advance(
        &mut self,
        barrier: &CaptureBarrier<'_>,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
        facts: &CompleteFinalCaptureFacts,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut progress = SourcePreparation::default();
        while progress.work < budget.work && self.phase != Phase::Done {
            self.unit(barrier, runtime, permit, facts)?;
            // All native byte reads were completed by the proof owner. This
            // unit charges one fixed header, scope, assignment, name, or end.
            progress.work += 1;
        }
        progress.done = self.phase == Phase::Done;
        Ok(progress)
    }

    fn unit(
        &mut self,
        barrier: &CaptureBarrier<'_>,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
        facts: &CompleteFinalCaptureFacts,
    ) -> Result<()> {
        match self.phase {
            Phase::Header => {
                let header = runtime.capture_durable_stream_allocator_header(permit)?;
                let previous = facts.selection().selected().cloned();
                ensure!(
                    header.selected_birth_floor == previous.as_ref().map(|p| p.birth_floor()),
                    "control capture allocator does not match selected authority"
                );
                ensure!(
                    facts.selection().inventories().len() == barrier.scopes().len(),
                    "control snapshot cohort size changed"
                );
                self.snapshot = Some(MetadataSnapshot {
                    allocator_header: Some(header.clone()),
                    previous,
                    allocator: region_runtime::DurableStreamAllocatorSnapshot {
                        next_stream_id: header.next_stream_id,
                        selected_birth_floor: header.selected_birth_floor,
                        assigned: Vec::new(),
                    },
                    regions: Vec::new(),
                    type_layouts: if <SelectedAddressing as Addressing>::GC_WITNESSES_SURVIVORS {
                        Some(runtime.recovered_type_layouts()?)
                    } else {
                        None
                    },
                });
                self.header = Some(header);
                self.phase = Phase::Scopes;
            }
            Phase::Scopes => {
                let Some(inventory) = facts.selection().inventories().get(self.scope_index) else {
                    self.phase = Phase::Assignments;
                    return Ok(());
                };
                let scope = inventory.scope;
                // CaptureBarrier::scopes is a mapped slice iterator: nth is
                // indexed, not a new scan or a collected cohort vector.
                ensure!(
                    scope.region as usize == self.scope_index
                        && barrier.scopes().nth(self.scope_index) == Some(scope),
                    "control snapshot scope changed"
                );
                let frontiers = *facts
                    .frontiers()
                    .get(&scope)
                    .context("complete final capture lacks allocation frontiers")?;
                ensure!(frontiers.scope == scope, "control frontier scope changed");
                self.snapshot
                    .as_mut()
                    .unwrap()
                    .regions
                    .push(ObservedRegion {
                        inventory: inventory.clone(),
                        revision: barrier.revision(scope.region)?,
                        streams: Vec::new(),
                        frontiers,
                    });
                self.scope_index += 1;
            }
            Phase::Assignments => {
                let entry = runtime.capture_durable_stream_allocator_entry(
                    permit,
                    self.header.as_ref().unwrap(),
                    self.after_assignment,
                )?;
                if let Some((lease, bound)) = entry {
                    let snapshot = self.snapshot.as_mut().unwrap();
                    if let Some(scope) = bound {
                        ensure!(
                            snapshot
                                .regions
                                .get(scope.region as usize)
                                .is_some_and(|r| r.inventory.scope == scope),
                            "issued stream is bound outside capture cohort"
                        );
                    }
                    self.after_assignment = Some(lease.stream_id());
                    snapshot.allocator.assigned.push((lease, bound));
                } else {
                    ensure!(
                        self.snapshot.as_ref().unwrap().allocator.assigned.len()
                            == self.header.as_ref().unwrap().assigned_len,
                        "stream allocator changed during control metadata capture"
                    );
                    self.phase = Phase::PhysicalNames;
                }
            }
            Phase::PhysicalNames => {
                let snapshot = self.snapshot.as_ref().unwrap();
                let Some(region) = snapshot.regions.get(self.name_region) else {
                    self.ordinal = 0;
                    self.phase = Phase::SelectedNames;
                    return Ok(());
                };
                let bound = self.after_physical.map_or(Unbounded, Excluded);
                if let Some((&stream, _)) =
                    region.inventory.streams.range((bound, Unbounded)).next()
                {
                    merge_name(
                        &mut self.names,
                        region.inventory.scope.region,
                        stream,
                        PHYSICAL,
                    );
                    self.after_physical = Some(stream);
                } else {
                    self.name_region += 1;
                    self.after_physical = None;
                }
            }
            Phase::SelectedNames => {
                let selected = self.snapshot.as_ref().unwrap().previous.as_ref();
                if let Some(stream) = selected.and_then(|p| p.contract().streams.get(self.ordinal))
                {
                    ensure!(
                        self.snapshot
                            .as_ref()
                            .unwrap()
                            .regions
                            .get(stream.scope.region as usize)
                            .is_some_and(|r| r.inventory.scope == stream.scope),
                        "selected stream is outside capture cohort"
                    );
                    merge_name(
                        &mut self.names,
                        stream.scope.region,
                        stream.stream,
                        SELECTED,
                    );
                    self.ordinal += 1;
                } else {
                    self.ordinal = 0;
                    self.phase = Phase::IssuedNames;
                }
            }
            Phase::IssuedNames => {
                if let Some(&(lease, bound)) = self
                    .snapshot
                    .as_ref()
                    .unwrap()
                    .allocator
                    .assigned
                    .get(self.ordinal)
                {
                    if let Some(scope) = bound {
                        merge_name(&mut self.names, scope.region, lease.stream_id(), ISSUED);
                    }
                    self.ordinal += 1;
                } else {
                    self.name_region = 0;
                    self.ordinal = 0;
                    self.phase = Phase::FutureNames;
                }
            }
            Phase::FutureNames => {
                let Some(region) = self
                    .snapshot
                    .as_ref()
                    .unwrap()
                    .regions
                    .get(self.name_region)
                else {
                    self.phase = Phase::Streams;
                    return Ok(());
                };
                let scope = region.inventory.scope;
                let future = [
                    persist::PAGED_GC_STREAM,
                    persist::GC_COPY_STREAM,
                    persist::GC_RELOCATION_STREAM,
                    GC_CONTROL_STREAM,
                    GC_CARRIER_STREAM,
                ];
                let count = if scope.region == 0 { 5 } else { 3 };
                if self.ordinal < count {
                    merge_name(&mut self.names, scope.region, future[self.ordinal], FUTURE);
                    self.ordinal += 1;
                } else {
                    self.name_region += 1;
                    self.ordinal = 0;
                }
            }
            Phase::Streams => {
                if let Some(((region, stream), provenance)) = self.names.pop_first() {
                    let snapshot = self.snapshot.as_mut().unwrap();
                    let region = snapshot
                        .regions
                        .get_mut(region as usize)
                        .context("control name is outside captured cohort")?;
                    let observed = assemble_stream(
                        stream,
                        provenance,
                        facts.endpoints().get(&(region.inventory.scope, stream)),
                        snapshot.allocator.next_stream_id,
                        snapshot.previous.as_ref().map(|p| p.birth_floor()),
                    )?;
                    region.streams.push(observed);
                } else {
                    self.phase = Phase::CheckHeader;
                }
            }
            Phase::CheckHeader => {
                ensure!(
                    runtime.capture_durable_stream_allocator_header(permit)?
                        == *self.header.as_ref().unwrap(),
                    "stream allocator changed during control metadata capture"
                );
                self.after_assignment = None;
                self.ordinal = 0;
                self.phase = Phase::CheckAssignments;
            }
            Phase::CheckAssignments => {
                let actual = runtime.capture_durable_stream_allocator_entry(
                    permit,
                    self.header.as_ref().unwrap(),
                    self.after_assignment,
                )?;
                if let Some(entry) = actual {
                    ensure!(
                        self.snapshot
                            .as_ref()
                            .unwrap()
                            .allocator
                            .assigned
                            .get(self.ordinal)
                            == Some(&entry),
                        "stream allocator changed during control metadata capture"
                    );
                    self.after_assignment = Some(entry.0.stream_id());
                    self.ordinal += 1;
                } else {
                    ensure!(
                        self.ordinal == self.snapshot.as_ref().unwrap().allocator.assigned.len(),
                        "stream allocator changed during control metadata capture"
                    );
                    self.phase = Phase::CheckFinalHeader;
                }
            }
            Phase::CheckFinalHeader => {
                ensure!(
                    runtime.capture_durable_stream_allocator_header(permit)?
                        == *self.header.as_ref().unwrap(),
                    "stream allocator changed during control metadata capture"
                );
                self.phase = Phase::Done;
            }
            Phase::Done => {}
        }
        Ok(())
    }

    pub(in super::super) fn finish(mut self) -> Result<MetadataSnapshot> {
        ensure!(
            !self.poisoned && self.phase == Phase::Done,
            "control metadata capture is incomplete or requires restart"
        );
        // The name map was already drained one entry per charged unit. All
        // growing output vectors and Arc owners move to the final snapshot.
        debug_assert!(self.names.is_empty());
        self.snapshot
            .take()
            .context("complete control metadata snapshot missing")
    }
}

fn merge_name(names: &mut BTreeMap<(u32, u32), u8>, region: u32, stream: u32, origin: u8) {
    *names.entry((region, stream)).or_default() |= origin;
}

fn assemble_stream(
    stream: u32,
    provenance: u8,
    observed: Option<&ObservedCaptureEndpoint>,
    next_stream_id: u32,
    selected_birth_floor: Option<u32>,
) -> Result<ObservedStream> {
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
    if provenance & (PHYSICAL | SELECTED) != 0 {
        let observed = observed.context("complete final capture lacks exact stream endpoint")?;
        return Ok(ObservedStream {
            stream,
            endpoint: observed.endpoint.clone(),
            last_committed: observed.last_committed,
            uncommitted_transactions: observed.uncommitted_transactions,
            previous_discharge: observed.previous_discharge,
        });
    }
    if is_application_log_stream(stream) {
        ensure!(
            provenance & ISSUED != 0,
            "headerless stream lacks an issued scoped lease"
        );
        ensure!(
            stream < next_stream_id,
            "headerless issued stream exceeds allocator floor"
        );
        if let Some(floor) = selected_birth_floor {
            ensure!(
                stream >= floor,
                "headerless unknown stream is below selected birth floor"
            );
        }
    }
    Ok(ObservedStream {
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
    })
}

#[cfg(test)]
mod tests;
