//! Final-barrier raw endpoint observation. The caller retains the complete
//! selection and its stable native observation across every step and finish.
use super::super::super::super::durable_log::{LogBlockHeader, StorageIncarnation};
use super::super::super::committed_scan::{
    CertifiedReplayCursorBuilder, RawTransactionBoundary, RawTransactionCursor,
};
use super::super::attempts::{ControlAllocationFrontiers, ControlAttemptCursor};
use super::super::semantic::{ControlSelection, SelectedReplayPreparation, ValidatedControlBundle};
use super::*;
use crate::runtime::transaction::persist::GcPageReader;
use crate::runtime::transaction::persist::gc_control::{
    CapturedEndpoint, CapturedStream, CapturedStreamState, CommittedBoundary, ControlLogPosition,
    ControlResume,
};
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use std::ops::Bound::{Excluded, Unbounded};

#[derive(Debug)]
pub(crate) struct FinalCaptureEndpoints {
    pub(crate) endpoints: BTreeMap<(ControlScope, u32), ObservedCaptureEndpoint>,
    pub(crate) frontiers: BTreeMap<ControlScope, ControlAllocationFrontiers>,
}
#[derive(Debug)]
enum Phase {
    PhysicalNames,
    SelectedNames,
    NextStream,
    Stream,
    Attempts,
    Frontier,
    Done,
}
#[derive(Debug)]
pub(crate) struct FinalCaptureEndpointsCursor {
    selected: Option<Arc<ValidatedControlBundle>>,
    inventories: Vec<Arc<PhysicalInventory>>,
    region: usize,
    physical_name: Option<u32>,
    selected_name: usize,
    names: BTreeSet<u32>,
    stream: Option<(u32, StreamEndpointCursor)>,
    attempts: Option<ControlAttemptCursor>,
    phase: Phase,
    result: FinalCaptureEndpoints,
    poisoned: bool,
}
impl FinalCaptureEndpointsCursor {
    /// No native reads or metadata clones. This copies O(cohort) Arc handles;
    /// the separately charged phases visit all names and actual attempt LPs.
    pub(crate) fn new(selection: &ControlSelection) -> Result<Self> {
        Ok(Self {
            selected: selection.selected().cloned(),
            inventories: selection.inventories().to_vec(),
            region: 0,
            physical_name: None,
            selected_name: 0,
            names: BTreeSet::new(),
            stream: None,
            attempts: None,
            phase: Phase::PhysicalNames,
            result: FinalCaptureEndpoints {
                endpoints: BTreeMap::new(),
                frontiers: BTreeMap::new(),
            },
            poisoned: false,
        })
    }
    pub(crate) fn step(
        &mut self,
        reader: &GcPageReader,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let result = self.advance(reader, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn advance(&mut self, reader: &GcPageReader, budget: ReadBudget) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "capture endpoint observation requires restart"
        );
        ensure!(
            budget.bytes > 0 && budget.work > 0,
            "capture endpoint budget must be positive"
        );
        let mut p = SourcePreparation::default();
        while p.work < budget.work && !matches!(self.phase, Phase::Done) {
            let Some(inventory) = self.inventories.get(self.region) else {
                self.phase = Phase::Done;
                p.work += 1;
                break;
            };
            let scope = inventory.scope;
            let remaining = ReadBudget {
                bytes: budget.bytes - p.bytes,
                work: budget.work - p.work,
            };
            match self.phase {
                Phase::PhysicalNames => {
                    if self.physical_name.is_none() {
                        if let Some(bundle) = &self.selected {
                            // The selection owns precisely these Arc inventories.
                            // Re-scanning them with validate_inventory would hide
                            // a full stream/header pass in this one work unit.
                            ensure!(
                                core::ptr::eq(bundle.inventory(scope)?, inventory.as_ref()),
                                "capture endpoint inventory is not selected snapshot"
                            );
                        }
                    }
                    let next = match self.physical_name {
                        Some(name) => inventory.streams.range((Excluded(name), Unbounded)).next(),
                        None => inventory.streams.first_key_value(),
                    };
                    if let Some((&name, _)) = next {
                        self.names.insert(name);
                        self.physical_name = Some(name);
                    } else {
                        self.phase = Phase::SelectedNames;
                    }
                    p.work += 1;
                }
                Phase::SelectedNames => {
                    if let Some(s) = self
                        .selected
                        .as_ref()
                        .and_then(|b| b.contract().streams.get(self.selected_name))
                    {
                        if s.scope == scope {
                            self.names.insert(s.stream);
                        }
                        self.selected_name += 1;
                    } else {
                        self.phase = Phase::NextStream;
                    }
                    p.work += 1;
                }
                Phase::NextStream => {
                    if let Some(name) = self.names.pop_first() {
                        self.stream = Some((
                            name,
                            StreamEndpointCursor::new(inventory, name, self.selected.as_deref())?,
                        ));
                        self.phase = Phase::Stream;
                    } else {
                        self.attempts = Some(ControlAttemptCursor::allocation_only());
                        self.phase = Phase::Attempts;
                    }
                    p.work += 1;
                }
                Phase::Stream => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let (name, scan) = self.stream.as_mut().unwrap();
                    let empty = PhysicalStream::default();
                    let physical = inventory.streams.get(name).unwrap_or(&empty);
                    let q = reader
                        .with_region_view(scope.region, |v| scan.step(v, physical, remaining))?;
                    p.bytes += q.bytes;
                    p.work += q.work;
                    if q.done {
                        let (name, scan) = self.stream.take().unwrap();
                        ensure!(
                            self.result
                                .endpoints
                                .insert((scope, name), scan.finish()?)
                                .is_none(),
                            "duplicate capture endpoint"
                        );
                        self.phase = Phase::NextStream;
                    } else if q.work == 0 {
                        break;
                    }
                }
                Phase::Attempts => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let q = reader.with_region_view(scope.region, |v| {
                        self.attempts
                            .as_mut()
                            .unwrap()
                            .step_ranged(v, inventory, remaining)
                    })?;
                    p.bytes += q.bytes;
                    p.work += q.work;
                    if q.done {
                        self.phase = Phase::Frontier;
                    } else if q.work == 0 {
                        break;
                    }
                }
                Phase::Frontier => {
                    let attempts = self.attempts.take().unwrap().finish()?;
                    // Only two maintenance names and the keyed scope floor are
                    // consulted; no selected stream loop or LP-vector cleanup.
                    let frontier = attempts.allocation_frontiers(self.selected.as_deref())?;
                    ensure!(
                        self.result.frontiers.insert(scope, frontier).is_none(),
                        "duplicate capture frontier scope"
                    );
                    self.region += 1;
                    self.physical_name = None;
                    self.selected_name = 0;
                    self.phase = Phase::PhysicalNames;
                    p.work += 1;
                }
                Phase::Done => unreachable!(),
            }
        }
        p.done = matches!(self.phase, Phase::Done);
        Ok(p)
    }
    pub(crate) fn finish(self) -> Result<FinalCaptureEndpoints> {
        ensure!(
            !self.poisoned && matches!(self.phase, Phase::Done),
            "capture endpoint observation incomplete or failed"
        );
        Ok(self.result)
    }
}

#[derive(Debug)]
enum Start {
    Selected(SelectedReplayPreparation),
    Prefix(CertifiedReplayCursorBuilder),
}
#[derive(Debug)]
struct StreamEndpointCursor {
    stream: u32,
    start: Option<Start>,
    raw: Option<RawTransactionCursor>,
    observed: ObservedCaptureEndpoint,
    scratch: Vec<u8>,
    scanning_done: bool,
    untrimmed_at: Option<usize>,
    done: bool,
}
fn captured(
    bundle: &ValidatedControlBundle,
    scope: ControlScope,
    stream: u32,
) -> Option<&CapturedStream> {
    let streams = &bundle.contract().streams;
    streams
        .binary_search_by_key(&(scope, stream), |s| (s.scope, s.stream))
        .ok()
        .map(|i| &streams[i])
}
impl StreamEndpointCursor {
    fn new(
        inventory: &PhysicalInventory,
        stream: u32,
        selected: Option<&ValidatedControlBundle>,
    ) -> Result<Self> {
        let scope = inventory.scope;
        let inc = StorageIncarnation {
            high: scope.incarnation_high,
            low: scope.incarnation_low,
        };
        let empty = PhysicalStream::default();
        let physical = inventory.streams.get(&stream).unwrap_or(&empty);
        let previous = selected.and_then(|b| captured(b, scope, stream));
        let last_committed = previous.and_then(|s| match &s.state {
            CapturedStreamState::Closed(c) => Some(CommittedBoundary {
                position: c.closed,
                txid: c.final_txid,
            }),
            CapturedStreamState::Abandoned(a) => a.last_committed,
            _ => None,
        });
        let mut endpoint = CapturedEndpoint {
            last_log: previous.and_then(|s| match &s.state {
                CapturedStreamState::Closed(c) => Some(c.closed),
                _ => s.state.endpoint().and_then(|e| e.last_log),
            }),
            next_log_sequence: physical.next_log_sequence,
            next_object_data_sequence: physical.next_object_sequence,
            next_undo_data_sequence: physical.next_undo_sequence,
            application_commits: previous.map_or(0, |s| s.state.application_commits()),
            next_txid: previous.map_or(1, |s| s.state.next_txid_floor()),
        };
        if let Some(s) = previous {
            let (object, undo) = s.state.data_floors();
            endpoint.next_object_data_sequence = endpoint.next_object_data_sequence.max(object);
            endpoint.next_undo_data_sequence = endpoint.next_undo_data_sequence.max(undo);
            let floor = match &s.state {
                CapturedStreamState::Closed(c) => match c.resume {
                    ControlResume::RetainedBoundary(p) => p
                        .sequence
                        .checked_add(1)
                        .context("capture log sequence exhausted")?,
                    ControlResume::RetiredThroughBlock { first_retained } => {
                        first_retained.sequence
                    }
                    ControlResume::FullyRetiredEmpty { next_log_sequence } => next_log_sequence,
                },
                CapturedStreamState::GenesisRetained {
                    next_log_sequence, ..
                } => *next_log_sequence,
                _ => {
                    s.state
                        .endpoint()
                        .context("selected capture endpoint missing")?
                        .next_log_sequence
                }
            };
            endpoint.next_log_sequence = endpoint.next_log_sequence.max(floor);
        }
        let mut this = Self {
            stream,
            start: None,
            raw: None,
            observed: ObservedCaptureEndpoint {
                endpoint,
                last_committed,
                uncommitted_transactions: 0,
                previous_discharge: None,
            },
            scratch: Vec::new(),
            scanning_done: false,
            untrimmed_at: None,
            done: false,
        };
        if let Some(bundle) = selected {
            let plan = bundle
                .replay_stream(scope, stream)?
                .context("capture observation missing selected stream")?;
            if plan.is_discharged() {
                this.observed.endpoint = previous
                    .context("discharged observation lacks capture")?
                    .state
                    .endpoint()
                    .context("discharged endpoint missing")?
                    .clone();
                this.observed.previous_discharge = Some(bundle.id());
                this.done = true;
            } else if super::super::semantic::is_prefix_eligible_stream(stream)? {
                this.start = Some(Start::Selected(plan.preparation_builder(bundle)?));
            } else if bundle.maintenance_prefix(scope, stream)?.is_some() {
                let prefix = super::super::semantic::CertifiedPrefixStart::from_bundle(
                    bundle, scope, stream,
                )?;
                this.start = Some(Start::Prefix(CertifiedReplayCursorBuilder::from_prefix(
                    prefix,
                    scope.region,
                )));
            } else {
                this.raw = Some(CommittedStreamCursor::new(inc, stream).into_raw_classifier()?);
            }
        } else {
            ensure!(
                inventory.streams.contains_key(&stream),
                "unselected capture stream is not physically inventoried"
            );
            // Preserve the old preflight's failure order before any LP reads,
            // while charging each descriptor instead of a hidden windows scan.
            this.untrimmed_at = Some(0);
            this.raw = Some(CommittedStreamCursor::new(inc, stream).into_raw_classifier()?);
        }
        Ok(this)
    }
    fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &PhysicalStream,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        if self.done {
            p.work = 1;
            p.done = true;
            return Ok(p);
        }
        if let Some(at) = self.untrimmed_at {
            if let Some(log) = index.logs.get(at) {
                ensure!(
                    if at == 0 {
                        log.sequence == 0
                    } else {
                        index.logs[at - 1].sequence.checked_add(1) == Some(log.sequence)
                    },
                    "raw capture history is not untrimmed"
                );
                self.untrimmed_at =
                    Some(at.checked_add(1).context("capture log ordinal overflow")?);
            } else {
                self.untrimmed_at = None;
            }
            p.work = 1;
            return Ok(p);
        }
        if let Some(start) = &mut self.start {
            p = match start {
                Start::Selected(s) => s.step(view, index, budget)?,
                Start::Prefix(s) => {
                    let q = s.step_ranged(view, index, budget)?;
                    SourcePreparation {
                        bytes: q.bytes,
                        work: q.operations as u64,
                        done: q.status == ScanStatus::Exhausted,
                    }
                }
            };
            if p.done {
                let cursor = match self.start.take().unwrap() {
                    Start::Selected(s) => s.finish()?,
                    Start::Prefix(s) => s.finish()?,
                };
                self.raw = Some(cursor.into_raw_classifier()?);
            }
            p.done = false;
            return Ok(p);
        }
        if !self.scanning_done {
            let observed = &mut self.observed;
            let stream = self.stream;
            let q = self.raw.as_mut().unwrap().step_ranged_with_boundary(
                view,
                index,
                budget,
                &mut |_| Ok(()),
                &mut |b| observe_boundary(observed, stream, b),
            )?;
            self.scanning_done = q.status == ScanStatus::Exhausted;
            return Ok(SourcePreparation {
                bytes: q.bytes,
                work: q.operations as u64,
                done: false,
            });
        }
        if let Some(b) = index.logs.last() {
            let len = size_of::<LogBlockHeader>();
            let n =
                (len - self.scratch.len()).min(usize::try_from(budget.bytes).unwrap_or(usize::MAX));
            let at = (b.block as usize)
                .checked_mul(view.block_size())
                .and_then(|v| v.checked_add(self.scratch.len()))
                .context("endpoint tail address overflow")?;
            let bytes = view.read(at, n)?;
            ensure!(bytes.len() == n, "truncated endpoint tail header");
            self.scratch.extend_from_slice(&bytes);
            p.bytes = n as u64;
            if self.scratch.len() == len {
                let h = LogBlockHeader::from_bytes(&self.scratch)?;
                ensure!(
                    h.magic == LOG_BLOCK_MAGIC
                        && h.stream_id == self.stream
                        && h.block_seq == b.sequence,
                    "capture endpoint tail identity changed"
                );
                self.observed.endpoint.last_log = Some(ControlLogPosition {
                    block: b.block,
                    generation: b.generation,
                    sequence: b.sequence,
                    entry: h.entry_count,
                });
                self.done = true;
            }
        } else {
            self.done = true;
        }
        p.work = 1;
        p.done = self.done;
        Ok(p)
    }
    fn finish(self) -> Result<ObservedCaptureEndpoint> {
        ensure!(self.done, "stream endpoint observation incomplete");
        Ok(self.observed)
    }
}
fn observe_boundary(
    observed: &mut ObservedCaptureEndpoint,
    stream: u32,
    b: RawTransactionBoundary,
) -> Result<()> {
    observed.endpoint.next_txid = observed
        .endpoint
        .next_txid
        .max(b.txid.checked_add(1).context("capture txid exhausted")?);
    if let Some(p) = b.final_lp {
        if crate::runtime::vm::block_region::is_application_log_stream(stream) {
            observed.endpoint.application_commits = observed
                .endpoint
                .application_commits
                .checked_add(1)
                .context("capture application count exhausted")?;
            observed.last_committed = Some(CommittedBoundary {
                position: ControlLogPosition {
                    block: p.block,
                    generation: p.generation,
                    sequence: p.sequence,
                    entry: p
                        .entry
                        .checked_add(1)
                        .context("capture final entry exhausted")?,
                },
                txid: b.txid,
            });
        }
    } else {
        observed.uncommitted_transactions = observed
            .uncommitted_transactions
            .checked_add(1)
            .context("capture abandoned count exhausted")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
