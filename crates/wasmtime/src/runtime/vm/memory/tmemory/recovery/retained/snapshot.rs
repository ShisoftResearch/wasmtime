//! Owned F metadata preparation. No recovery result or omission authority is
//! fabricated; publication is the surrounding stamp-checked parent's job.
//!
//! Native integration checkpoint: SelectedControlCursor still explicitly uses
//! the old selected-C semantic validator. Its staged replacement is necessary
//! before a complete selected-C bounded-work claim. Replay start preparation,
//! suffix scanning, reduction and encoding below use shared ranged cursors.
//!
//! NOT YET source-qualified pre-cleanup authority: the mandatory nonobject,
//! undo and latest-PGC gate phases below depend on concurrently implemented
//! gate modules. They must be complete and source-audited before runtime F
//! installation. Opaque application GC CRC/identity checks already run in the
//! committed stream scan. Final C runs after cleanup and cannot substitute for
//! any of these gates. All replay/proof reuse requires the same source stamp
//! and physical pin throughout this private preparation.
//!
//! These are cooperative operation/byte budgets, not hard real-time bounds.
//! Allocator latency, BTree node operations and amortized Vec growth remain;
//! layout cloning is bounded by the existing 4096-field schema. Multi-region
//! merging inserts into a fresh unique registry, so it does not copy a shared
//! whole registry. The single-region registry is transferred directly.
use super::super::control::semantic::{
    ControlSelection, SelectedControlCursor, SelectedReplayPreparation,
};
use super::super::control_activation::ControlRegionRecoveryInput;
use super::super::manifests::PgcManifestValidationCursor;
use super::super::nonobject_metadata::{NonobjectValidationCursor, ValidatedNonobjectFacts};
use super::super::relocations::CanonicalCandidateCursor;
use super::super::undo_recovery::UndoValidationCursor;
use super::*;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use core::ops::Bound::{Excluded, Unbounded};

#[derive(Debug)]
pub(crate) struct CapturedRetainedSnapshot {
    pub(crate) inventory: RetainedObjectInventory,
    pub(crate) cut: RetainedObjectCut,
    pub(crate) cut_bytes: Vec<u8>,
    pub(crate) application_frontier: BTreeMap<u32, u64>,
    pub(crate) forgotten_application_commits: u64,
    pub(crate) layouts: TypeLayoutRegistry,
    pub(crate) mapped_source: Arc<dyn MappedRegionSource>,
    /// Transfer the metadata owners, rather than hiding last-Arc full-map
    /// destruction inside finish. Parent must retain or release these owners
    /// through its explicitly accounted preparation/finalization lifecycle.
    pub(crate) selection: ControlSelection,
    /// Cohort input owners are also transferred; dropping a last shared
    /// registry map is not hidden in the final preparation unit.
    pub(crate) source_layouts: Vec<ControlRegionRecoveryInput>,
}

/// Complete native validation for a fresh final capture, without claiming a
/// retained cut or publishing anything. Typed facts are produced only by the
/// materializing gate constructors after the same all-version joins as F.
#[derive(Debug)]
pub(crate) struct FinalSnapshotMetadata {
    pub(crate) selection: ControlSelection,
    pub(crate) nonobjects: ValidatedNonobjectFacts,
    pub(crate) undo: Vec<super::super::RecoveredTMemoryUndoRollback>,
    // Transfer potentially large scan owners. Dropping the builder at finish
    // must not hide input-sized destruction in the last budgeted read unit.
    _inventory: RetainedObjectInventory,
    _scopes: Vec<ControlScope>,
    _cuts: BTreeMap<(u32, u32), Option<ClosedLogPosition>>,
    _frontier: BTreeMap<u32, u64>,
    _layouts: TypeLayoutRegistry,
    _source_layouts: Vec<ControlRegionRecoveryInput>,
    _mapped: Arc<dyn MappedRegionSource>,
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Selection,
    Regions,
    Layouts,
    Copies,
    Moves,
    ContractNames,
    PhysicalNames,
    Stream,
    Replay,
    Scan,
    Ordinary,
    Certificates,
    GcIdentities,
    Publications,
    UndoAdmissions,
    CanonicalJoin,
    PublicationAdmissions,
    UndoSeal,
    NonobjectSeal,
    NonobjectGate,
    UndoGate,
    PgcGate,
    IdentityCleanup,
    Canonical,
    Encode,
    Done,
}

#[derive(Debug)]
pub(crate) struct RetainedSnapshotCursor {
    reader: GcPageReader,
    inputs: Vec<ControlRegionRecoveryInput>,
    selector: Option<SelectedControlCursor>,
    selection: Option<ControlSelection>,
    phase: Phase,
    region: usize,
    ordinal: usize,
    after_stream: Option<u32>,
    after_layout: Option<TypeLayoutId>,
    scopes: Vec<ControlScope>,
    sources: Vec<(usize, Option<MappedGcReadBackend>)>,
    segments: Vec<CompositeMappedRegionSegment>,
    byte_base: usize,
    mapped: Option<Arc<dyn MappedRegionSource>>,
    layouts: TypeLayoutRegistry,
    names: BTreeSet<(u32, u32)>,
    current: Option<(u32, u32)>,
    stream: Option<RetainedStreamCursor>,
    replay: Option<SelectedReplayPreparation>,
    pending: Option<RetainedStreamMetadata>,
    canonical: Option<CanonicalCandidateCursor>,
    inventory: Option<RetainedObjectInventory>,
    cuts: BTreeMap<(u32, u32), Option<ClosedLogPosition>>,
    frontier: BTreeMap<u32, u64>,
    forgotten: u64,
    gc_identities: BTreeSet<(u64, u64)>,
    publications: BTreeMap<u64, (u32, CommittedScanEvent)>,
    publication_ordinal: u64,
    nonobjects: Option<NonobjectValidationCursor>,
    undo: Option<UndoValidationCursor>,
    pgc: Option<PgcManifestValidationCursor>,
    encoder: Option<RetainedCutEncodingCursor>,
    result: Option<CapturedRetainedSnapshot>,
    final_capture: bool,
    final_nonobjects: Option<ValidatedNonobjectFacts>,
    final_undo: Option<Vec<super::super::RecoveredTMemoryUndoRollback>>,
    final_result: Option<FinalSnapshotMetadata>,
    poisoned: bool,
}

impl RetainedSnapshotCursor {
    /// O(cohort) reader ownership only; no storage discovery in this constructor.
    pub(crate) fn begin(
        reader: GcPageReader,
        mut inputs: Vec<ControlRegionRecoveryInput>,
    ) -> Result<Self> {
        let count = usize::try_from(reader.region_count()?)?;
        ensure!(
            count > 0 && inputs.len() == count,
            "retained input cohort mismatch"
        );
        let layouts = if count == 1 {
            inputs.pop().unwrap().type_layouts
        } else {
            TypeLayoutRegistry::default()
        };
        let selector = SelectedControlCursor::new(reader.clone(), 0)?;
        Ok(Self {
            reader,
            inputs,
            selector: Some(selector),
            selection: None,
            phase: Phase::Selection,
            region: 0,
            ordinal: 0,
            after_stream: None,
            after_layout: None,
            scopes: Vec::with_capacity(count),
            sources: Vec::with_capacity(count),
            segments: Vec::with_capacity(count),
            byte_base: 0,
            mapped: None,
            layouts,
            names: BTreeSet::new(),
            current: None,
            stream: None,
            replay: None,
            pending: None,
            canonical: Some(CanonicalCandidateCursor::new_snapshot()),
            inventory: None,
            cuts: BTreeMap::new(),
            frontier: BTreeMap::new(),
            forgotten: 0,
            gc_identities: BTreeSet::new(),
            publications: BTreeMap::new(),
            publication_ordinal: 0,
            nonobjects: None,
            undo: Some(UndoValidationCursor::new()),
            pgc: Some(PgcManifestValidationCursor::new()),
            encoder: None,
            result: None,
            final_capture: false,
            final_nonobjects: None,
            final_undo: None,
            final_result: None,
            poisoned: false,
        })
    }

    /// Fresh final-barrier caller only. This is the same validation coordinator,
    /// with real typed outputs and required undo bytes; only cut encoding is
    /// omitted. Earlier F outputs are never an input to this constructor.
    pub(crate) fn begin_final_capture(
        reader: GcPageReader,
        inputs: Vec<ControlRegionRecoveryInput>,
    ) -> Result<Self> {
        let mut cursor = Self::begin(reader, inputs)?;
        cursor.final_capture = true;
        cursor.undo = Some(UndoValidationCursor::new_with_facts());
        Ok(cursor)
    }

    /// Bytes account mapped ranges during scanning and encoded RAM output in
    /// the Encode phase. They do not represent device traffic. The selector's
    /// remaining synchronous metadata/semantic calls are its explicit source
    /// audit gap and must be closed before claiming a whole-cursor byte bound.
    pub(crate) fn step(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "retained snapshot requires restart after error"
        );
        let result = self.advance(budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn advance(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        let mut progress = SourcePreparation::default();
        ensure!(
            budget.work == 0 || budget.bytes > 0 || !matches!(self.phase, Phase::Selection),
            "retained selection needs positive byte budget"
        );
        while progress.work < budget.work && !matches!(self.phase, Phase::Done) {
            let remaining = ReadBudget {
                bytes: budget.bytes - progress.bytes,
                work: budget.work - progress.work,
            };
            let p = match self.phase {
                Phase::Selection => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let p = self.selector.as_mut().unwrap().step(remaining)?;
                    if p.done {
                        self.selection = Some(self.selector.take().unwrap().finish()?);
                        let selected = self.selection.as_ref().unwrap().selected().cloned();
                        self.nonobjects = Some(if self.final_capture {
                            NonobjectValidationCursor::new_with_facts(selected)
                        } else {
                            NonobjectValidationCursor::new(selected)
                        });
                        self.phase = Phase::Regions;
                    }
                    p
                }
                Phase::Scan => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let (region, stream) = self.current.unwrap();
                    let empty = PhysicalStream::default();
                    let index = self.selection.as_ref().unwrap().inventories()[region as usize]
                        .streams
                        .get(&stream)
                        .unwrap_or(&empty);
                    let cursor = self.stream.as_mut().unwrap();
                    let p = self
                        .reader
                        .with_region_view(region, |view| cursor.step(view, index, remaining))?;
                    if p.done {
                        let metadata = self.stream.take().unwrap().finish()?;
                        if is_application_log_stream(stream) {
                            self.cuts.insert((region, stream), metadata.last);
                        }
                        if stream != crate::runtime::transaction::GC_RELOCATION_STREAM {
                            Self::add_count(
                                &mut self.frontier,
                                stream,
                                metadata.application_commits,
                            )?;
                        }
                        self.pending = Some(metadata);
                        self.phase = Phase::Ordinary;
                    }
                    p
                }
                Phase::Replay => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let (region, stream) = self.current.unwrap();
                    let physical = &self.selection.as_ref().unwrap().inventories()[region as usize];
                    let empty = PhysicalStream::default();
                    let index = physical.streams.get(&stream).unwrap_or(&empty);
                    let builder = self.replay.as_mut().unwrap();
                    let p = self
                        .reader
                        .with_region_view(region, |view| builder.step(view, index, remaining))?;
                    if p.done {
                        let scan = self.replay.take().unwrap().finish()?;
                        self.stream =
                            Some(RetainedStreamCursor::new(physical.scope, stream, scan, 0)?);
                        self.phase = Phase::Scan;
                    }
                    p
                }
                Phase::Canonical => {
                    let p = self.canonical.as_mut().unwrap().step(remaining)?;
                    if p.done {
                        let (entries, versions) = self.canonical.take().unwrap().finish()?;
                        self.inventory = Some(RetainedObjectInventory {
                            entries,
                            versions,
                            regions: core::mem::take(&mut self.sources),
                            source: self.mapped.clone(),
                        });
                        if self.final_capture {
                            self.final_result = Some(FinalSnapshotMetadata {
                                selection: self.selection.take().unwrap(),
                                nonobjects: self
                                    .final_nonobjects
                                    .take()
                                    .context("final capture nonobject facts incomplete")?,
                                undo: self
                                    .final_undo
                                    .take()
                                    .context("final capture undo facts incomplete")?,
                                _inventory: self.inventory.take().unwrap(),
                                _scopes: core::mem::take(&mut self.scopes),
                                _cuts: core::mem::take(&mut self.cuts),
                                _frontier: core::mem::take(&mut self.frontier),
                                _layouts: core::mem::take(&mut self.layouts),
                                _source_layouts: core::mem::take(&mut self.inputs),
                                _mapped: self.mapped.take().unwrap(),
                            });
                            self.phase = Phase::Done;
                        } else {
                            let baseline =
                                self.selection
                                    .as_ref()
                                    .unwrap()
                                    .selected()
                                    .map(|c| Baseline {
                                        id: c.id(),
                                        digest: c.envelope().digest,
                                    });
                            self.encoder =
                                Some(RetainedCutEncodingCursor::new(RetainedObjectCut {
                                    regions: core::mem::take(&mut self.scopes),
                                    baseline,
                                    streams: core::mem::take(&mut self.cuts),
                                }));
                            self.phase = Phase::Encode;
                        }
                    }
                    p
                }
                Phase::CanonicalJoin => {
                    let p = self.canonical.as_mut().unwrap().step_join(remaining)?;
                    if p.done {
                        self.phase = Phase::PublicationAdmissions;
                    }
                    p
                }
                Phase::NonobjectGate => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let p = self
                        .nonobjects
                        .as_mut()
                        .unwrap()
                        .step(&self.reader, remaining)?;
                    if p.done {
                        let gate = self.nonobjects.take().unwrap();
                        if self.final_capture {
                            self.final_nonobjects = Some(gate.finish_facts()?);
                        } else {
                            gate.finish()?;
                        }
                        self.phase = Phase::UndoGate;
                    }
                    p
                }
                Phase::UndoGate => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let selection = self.selection.as_ref().unwrap();
                    let p = self.undo.as_mut().unwrap().step(
                        &self.reader,
                        selection.inventories(),
                        selection.selected().map(Arc::as_ref),
                        remaining,
                    )?;
                    if p.done {
                        let gate = self.undo.take().unwrap();
                        if self.final_capture {
                            self.final_undo = Some(gate.finish_facts()?);
                        } else {
                            gate.finish()?;
                        }
                        self.phase = Phase::PgcGate;
                    }
                    p
                }
                Phase::PgcGate => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let selection = self.selection.as_ref().unwrap();
                    let p = self.pgc.as_mut().unwrap().step(
                        &self.reader,
                        selection.inventories(),
                        selection.selected().map(Arc::as_ref),
                        remaining,
                    )?;
                    if p.done {
                        self.pgc.take().unwrap().finish()?;
                        self.phase = Phase::IdentityCleanup;
                    }
                    p
                }
                Phase::Encode => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let p = self.encoder.as_mut().unwrap().step(remaining)?;
                    if p.done {
                        let (cut, cut_bytes) = self.encoder.take().unwrap().finish()?;
                        ensure!(
                            self.nonobjects.is_none() && self.undo.is_none() && self.pgc.is_none(),
                            "retained pre-cleanup validation gates are incomplete"
                        );
                        self.result = Some(CapturedRetainedSnapshot {
                            inventory: self.inventory.take().unwrap(),
                            cut,
                            cut_bytes,
                            application_frontier: core::mem::take(&mut self.frontier),
                            forgotten_application_commits: self.forgotten,
                            layouts: core::mem::take(&mut self.layouts),
                            mapped_source: self.mapped.take().unwrap(),
                            selection: self.selection.take().unwrap(),
                            source_layouts: core::mem::take(&mut self.inputs),
                        });
                        self.phase = Phase::Done;
                    }
                    p
                }
                _ => {
                    self.metadata_unit()?;
                    SourcePreparation {
                        bytes: 0,
                        work: 1,
                        done: false,
                    }
                }
            };
            ensure!(
                p.bytes <= remaining.bytes && p.work <= remaining.work,
                "retained subcursor exceeded budget"
            );
            ensure!(
                p.bytes > 0 || p.work > 0 || p.done,
                "retained subcursor made no progress"
            );
            progress.bytes += p.bytes;
            progress.work += p.work;
        }
        progress.done = matches!(self.phase, Phase::Done);
        Ok(progress)
    }

    fn add_count(frontier: &mut BTreeMap<u32, u64>, stream: u32, count: u64) -> Result<()> {
        if count > 0 {
            let total = frontier.entry(stream).or_default();
            *total = total
                .checked_add(count)
                .context("retained application count overflow")?;
        }
        Ok(())
    }

    fn metadata_unit(&mut self) -> Result<()> {
        match self.phase {
            Phase::Regions => {
                let selection = self.selection.as_ref().unwrap();
                if self.region == selection.inventories().len() {
                    let source: Arc<dyn MappedRegionSource> = if self.segments.len() == 1 {
                        self.segments.pop().unwrap().source
                    } else {
                        Arc::new(CompositeMappedRegionSource::new(
                            core::mem::take(&mut self.segments),
                            self.byte_base,
                        ))
                    };
                    self.mapped = Some(source);
                    self.region = 0;
                    self.phase = Phase::Layouts;
                    return Ok(());
                }
                let scope = selection.inventories()[self.region].scope;
                ensure!(
                    scope.region as usize == self.region,
                    "retained inventory region slot mismatch"
                );
                if let Some(selected) = selection.selected() {
                    ensure!(
                        selected.contract().regions.get(self.region) == Some(&scope),
                        "retained selected cohort mismatch"
                    );
                    let floor = selected
                        .floor(scope)
                        .context("selected scope has no floors")?;
                    self.forgotten = self
                        .forgotten
                        .checked_add(floor.forgotten_application_commits)
                        .context("retained forgotten count overflow")?;
                }
                let base = self.byte_base;
                let (backend, source, len) =
                    self.reader.with_region_view(scope.region, |view| {
                        Ok((
                            MappedGcReadBackend::from_view(view)?,
                            view.mapped_region_source()
                                .context("retained snapshot requires mapped storage")?,
                            view.bytes_len(),
                        ))
                    })?;
                self.byte_base = base
                    .checked_add(len)
                    .context("retained mapped cohort length overflow")?;
                self.sources.push((base, Some(backend)));
                self.segments.push(CompositeMappedRegionSegment {
                    byte_base: base,
                    byte_len: len,
                    source,
                });
                self.scopes.push(scope);
                self.region += 1;
            }
            Phase::Layouts => {
                if self.region == self.inputs.len() {
                    self.ordinal = 0;
                    self.phase = Phase::Copies;
                    return Ok(());
                }
                if let Some(layout) = self.inputs[self.region]
                    .type_layouts
                    .next_layout_after(self.after_layout)
                {
                    self.after_layout = Some(layout.id());
                    self.layouts.insert(layout)?;
                } else {
                    self.region += 1;
                    self.after_layout = None;
                }
            }
            Phase::Copies => {
                let witness = self
                    .selection
                    .as_ref()
                    .unwrap()
                    .selected()
                    .and_then(|s| s.copy_at(self.ordinal))
                    .copied();
                if let Some(witness) = witness {
                    let candidate = ObjectCandidate::from_carried(witness)?;
                    self.canonical
                        .as_mut()
                        .unwrap()
                        .admit(candidate.region(), candidate)?;
                    self.ordinal += 1;
                } else {
                    self.ordinal = 0;
                    self.phase = Phase::Moves;
                }
            }
            Phase::Moves => {
                #[cfg(feature = "transaction-gc-offset-moving")]
                {
                    let witness = self
                        .selection
                        .as_ref()
                        .unwrap()
                        .selected()
                        .and_then(|s| s.move_at(self.ordinal))
                        .copied();
                    if let Some(witness) = witness {
                        let candidate = ObjectCandidate::from_moving(witness)?;
                        self.canonical
                            .as_mut()
                            .unwrap()
                            .admit(candidate.region(), candidate)?;
                        self.ordinal += 1;
                        return Ok(());
                    }
                }
                self.ordinal = 0;
                self.phase = Phase::ContractNames;
            }
            Phase::ContractNames => {
                if let Some(captured) = self
                    .selection
                    .as_ref()
                    .unwrap()
                    .selected()
                    .and_then(|s| s.contract().streams.get(self.ordinal))
                {
                    if self.eligible(captured.stream) {
                        self.names.insert((captured.scope.region, captured.stream));
                    }
                    self.ordinal += 1;
                } else {
                    self.region = 0;
                    self.after_stream = None;
                    self.phase = Phase::PhysicalNames;
                }
            }
            Phase::PhysicalNames => {
                let inventories = self.selection.as_ref().unwrap().inventories();
                if self.region == inventories.len() {
                    self.phase = Phase::Stream;
                    return Ok(());
                }
                let lower = self.after_stream.map_or(Unbounded, Excluded);
                if let Some((&stream, _)) = inventories[self.region]
                    .streams
                    .range((lower, Unbounded))
                    .next()
                {
                    if self.eligible(stream) {
                        self.names.insert((self.region as u32, stream));
                    }
                    self.after_stream = Some(stream);
                } else {
                    self.region += 1;
                    self.after_stream = None;
                }
            }
            Phase::Stream => {
                let Some((region, stream)) = self.names.pop_first() else {
                    self.canonical.as_mut().unwrap().seal()?;
                    self.phase = Phase::CanonicalJoin;
                    return Ok(());
                };
                let selection = self.selection.as_ref().unwrap();
                let scope = selection.inventories()[region as usize].scope;
                self.current = Some((region, stream));
                let cursor = if let Some(selected) = selection.selected() {
                    let plan = selected
                        .replay_stream(scope, stream)?
                        .context("retained selected stream missing")?;
                    if is_application_log_stream(stream) {
                        Self::add_count(
                            &mut self.frontier,
                            stream,
                            plan.baseline_application_commits(),
                        )?;
                    }
                    if plan.is_discharged() {
                        if is_application_log_stream(stream) {
                            self.cuts.insert((region, stream), None);
                        }
                        self.current = None;
                        return Ok(());
                    }
                    self.replay = Some(plan.preparation_builder(selected)?);
                    self.phase = Phase::Replay;
                    return Ok(());
                } else {
                    let empty = PhysicalStream::default();
                    let index = selection.inventories()[region as usize]
                        .streams
                        .get(&stream)
                        .unwrap_or(&empty);
                    ensure!(
                        index.logs.first().is_none_or(|b| b.sequence == 0),
                        "retained genesis lost log prefix"
                    );
                    committed_scan::CommittedStreamCursor::new(
                        super::super::super::durable_log::StorageIncarnation {
                            high: scope.incarnation_high,
                            low: scope.incarnation_low,
                        },
                        stream,
                    )
                };
                self.stream = Some(RetainedStreamCursor::new(scope, stream, cursor, 0)?);
                self.phase = Phase::Scan;
            }
            Phase::Ordinary => {
                if let Some((_, raw)) = self.pending.as_mut().unwrap().ordinary.pop_first() {
                    self.canonical
                        .as_mut()
                        .unwrap()
                        .admit(raw.region, ObjectCandidate::from_ordinary(raw, None)?)?;
                } else {
                    self.phase = Phase::Certificates;
                }
            }
            Phase::Certificates => {
                if let Some((_, certificate)) =
                    self.pending.as_mut().unwrap().certificates.pop_first()
                {
                    self.canonical
                        .as_mut()
                        .unwrap()
                        .admit_committed_certificate(certificate)?;
                } else {
                    self.phase = Phase::GcIdentities;
                }
            }
            Phase::GcIdentities => {
                if let Some(identity) = self.pending.as_mut().unwrap().gc_identities.pop_first() {
                    ensure!(
                        self.gc_identities.insert(identity),
                        "duplicate committed GC record"
                    );
                } else {
                    self.phase = Phase::Publications;
                }
            }
            Phase::Publications => {
                if let Some((_, event)) = self.pending.as_mut().unwrap().publications.pop_first() {
                    let ordinal = self.publication_ordinal;
                    self.publication_ordinal = ordinal
                        .checked_add(1)
                        .context("snapshot publication count overflow")?;
                    self.publications
                        .insert(ordinal, (self.current.unwrap().0, event));
                } else {
                    self.phase = Phase::UndoAdmissions;
                }
            }
            Phase::PublicationAdmissions => {
                if let Some((_, (region, event))) = self.publications.pop_first() {
                    if self.selection.as_ref().unwrap().selected().is_none()
                        && let CommittedScanEvent::Entry { entry, .. } = event
                        && unpack_object_granule_id(entry.logical_id).is_ok()
                    {
                        self.canonical
                            .as_ref()
                            .unwrap()
                            .replay_candidate(region, entry)?;
                    }
                    // The generic gate returns validation only, never current
                    // addresses. After the complete typed origin/chain join
                    // and exact regional APP-entry check above, raw equality
                    // is equivalent to redirected equality for typed entries:
                    // equal raw origins have one deterministic redirect, and
                    // unequal typed origins already failed the canonical join.
                    // Actual object locations come solely from that inventory.
                    // Selected-C replay used raw generic winners originally.
                    self.nonobjects.as_mut().unwrap().admit(region, event)?;
                } else {
                    self.phase = Phase::UndoSeal;
                }
            }
            Phase::UndoAdmissions => {
                if let Some((_, event)) = self.pending.as_mut().unwrap().committed_undo.pop_first()
                {
                    let region = self.current.unwrap().0;
                    let scope =
                        self.selection.as_ref().unwrap().inventories()[region as usize].scope;
                    self.undo.as_mut().unwrap().admit_committed(scope, event)?;
                } else {
                    self.pending = None;
                    self.current = None;
                    self.phase = Phase::Stream;
                }
            }
            Phase::UndoSeal => {
                self.undo.as_mut().unwrap().seal_committed()?;
                self.phase = Phase::NonobjectSeal;
            }
            Phase::NonobjectSeal => {
                self.nonobjects.as_mut().unwrap().seal()?;
                self.phase = Phase::NonobjectGate;
            }
            Phase::IdentityCleanup => {
                if self.gc_identities.pop_first().is_none() {
                    self.phase = Phase::Canonical;
                }
            }
            _ => bail!("retained snapshot phase requires its subcursor"),
        }
        Ok(())
    }

    fn eligible(&self, stream: u32) -> bool {
        is_application_log_stream(stream)
            || stream == crate::runtime::transaction::GC_RELOCATION_STREAM
            || (self.selection.as_ref().unwrap().selected().is_none()
                && super::stream::genesis_replayed_stream(stream))
    }

    pub(crate) fn finish(mut self) -> Result<CapturedRetainedSnapshot> {
        ensure!(
            !self.poisoned
                && !self.final_capture
                && matches!(self.phase, Phase::Done)
                && self.nonobjects.is_none()
                && self.undo.is_none()
                && self.pgc.is_none(),
            "retained snapshot is incomplete"
        );
        self.result
            .take()
            .context("retained snapshot result missing")
    }

    pub(crate) fn finish_final(mut self) -> Result<FinalSnapshotMetadata> {
        ensure!(
            self.final_capture
                && !self.poisoned
                && matches!(self.phase, Phase::Done)
                && self.nonobjects.is_none()
                && self.undo.is_none()
                && self.pgc.is_none(),
            "final capture snapshot is incomplete"
        );
        self.final_result
            .take()
            .context("final capture snapshot result missing")
    }
}

#[cfg(test)]
mod tests;
