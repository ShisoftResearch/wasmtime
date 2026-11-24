//! Cooperative whole copy-context capture under an outer initialization owner.
//! The owner pins the reader and checks its exact native observation before and
//! after every call, including errors and handoff. This cursor grants no writer
//! permission. It never reads an ordinary object's historical body.
use super::*;
use crate::runtime::transaction::SourcePreparation;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::transaction::persist::GcPageReader;
use crate::runtime::vm::StorageIncarnation;
use crate::runtime::vm::block_region::{
    CommittedStreamCursor, ControlPhysicalStream, ControlSelection, CopyContextStreamCursor,
    CopyContextStreamEvent, CopyContextStreamMode, SelectedControlCursor,
    SelectedReplayPreparation, is_application_log_stream,
};
use alloc::collections::BTreeSet;
use core::ops::Bound::{Excluded, Unbounded};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Selection,
    Regions,
    PhysicalNames,
    ContractNames,
    NextStream,
    Replay,
    Scan,
    Carried,
    Certificates,
    Floors,
    GlobalCleanup,
    Done,
}

#[cfg(test)]
#[path = "initialization/tests.rs"]
mod tests;

/// Only the completed, unpoisoned cursor can construct this owner. Its native
/// capture identity is supplied and rechecked by the enclosing initialization.
#[derive(Debug)]
pub(crate) struct CapturedCopyContext {
    context: GcCopyContext,
    selection: ControlSelection,
}
impl CapturedCopyContext {
    #[cfg(test)]
    pub(crate) fn selection(&self) -> &ControlSelection {
        &self.selection
    }
    pub(crate) fn into_parts(self) -> (GcCopyContext, ControlSelection) {
        (self.context, self.selection)
    }
}

#[derive(Debug)]
pub(crate) struct GcCopyContextCaptureCursor {
    reader: GcPageReader,
    selector: Option<SelectedControlCursor>,
    selection: Option<ControlSelection>,
    phase: Phase,
    region: usize,
    after_stream: Option<u32>,
    contract_at: usize,
    names: BTreeSet<(u32, u32)>,
    current: Option<(u32, u32)>,
    replay: Option<SelectedReplayPreparation>,
    stream: Option<CopyContextStreamCursor>,
    context: GcCopyContext,
    // Only one regional index per global key is scratch. Actual origin values
    // remain in the required all-version regional maps, without a second copy.
    global: BTreeMap<(u64, u32), u32>,
    certificates: BTreeMap<(GcCopyScope, u64), GcCopyCertificate>,
    carried_at: usize,
    unbounded_selection_calls: u64,
    unbounded_selection_nanos: u64,
    poisoned: bool,
}

impl GcCopyContextCaptureCursor {
    /// O(cohort) reader/selection ownership only. No inventory, replay, sort,
    /// certificate decoding, global join or body access runs in construction.
    pub(crate) fn new(reader: GcPageReader) -> Result<Self> {
        Ok(Self {
            selector: Some(SelectedControlCursor::new(reader.clone(), 0)?),
            reader,
            selection: None,
            phase: Phase::Selection,
            region: 0,
            after_stream: None,
            contract_at: 0,
            names: BTreeSet::new(),
            current: None,
            replay: None,
            stream: None,
            context: GcCopyContext {
                ordinary: Vec::new(),
                copies: GcCopyOriginIndex::new(),
            },
            global: BTreeMap::new(),
            certificates: BTreeMap::new(),
            carried_at: 0,
            unbounded_selection_calls: 0,
            unbounded_selection_nanos: 0,
            poisoned: false,
        })
    }

    pub(crate) fn step(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        ensure!(!self.poisoned, "copy-context capture requires restart");
        let result = self.advance(budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    /// The inherited moving selected-C operation is NOT ReadBudget bounded.
    /// A zero cooperative progress result is valid only with this marker. The
    /// outer owner exports these actual calls/time separately, including errors.
    pub(crate) fn take_unbounded_selection_progress(&mut self) -> (u64, u64) {
        (
            core::mem::take(&mut self.unbounded_selection_calls),
            core::mem::take(&mut self.unbounded_selection_nanos),
        )
    }

    fn advance(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        let mut progress = SourcePreparation::default();
        while progress.work < budget.work && self.phase != Phase::Done {
            let remaining = ReadBudget {
                bytes: budget.bytes - progress.bytes,
                work: budget.work - progress.work,
            };
            let p = match self.phase {
                Phase::Selection => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let synchronous = self.selector.as_ref().unwrap().next_step_is_synchronous();
                    let start = synchronous.then(std::time::Instant::now);
                    let result = self.selector.as_mut().unwrap().step(remaining);
                    if let Some(start) = start {
                        self.unbounded_selection_calls = self
                            .unbounded_selection_calls
                            .checked_add(1)
                            .context("synchronous selection call count overflow")?;
                        self.unbounded_selection_nanos =
                            self.unbounded_selection_nanos.saturating_add(
                                u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX),
                            );
                    }
                    let p = result?;
                    if p.done {
                        self.selection = Some(self.selector.take().unwrap().finish()?);
                        self.phase = Phase::Regions;
                    }
                    if synchronous {
                        // Do not turn a whole synchronous selection into the
                        // selector's legacy work=1. Yield with the explicit
                        // unbounded marker and only prior cooperative work.
                        return Ok(progress);
                    }
                    p
                }
                Phase::Replay => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let (region, stream) = self.current.unwrap();
                    let inventory =
                        &self.selection.as_ref().unwrap().inventories()[region as usize];
                    let empty = ControlPhysicalStream::default();
                    let index = inventory.streams.get(&stream).unwrap_or(&empty);
                    let p = self.reader.with_region_view(region, |view| {
                        self.replay.as_mut().unwrap().step(view, index, remaining)
                    })?;
                    if p.done {
                        self.stream = Some(CopyContextStreamCursor::new(
                            inventory.scope,
                            stream,
                            self.replay.take().unwrap().finish()?,
                            CopyContextStreamMode::Selected,
                        )?);
                        self.phase = Phase::Scan;
                    }
                    p
                }
                Phase::Scan => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let (region, stream) = self.current.unwrap();
                    let selection = self.selection.as_ref().unwrap();
                    let inventory = &selection.inventories()[region as usize];
                    let empty = ControlPhysicalStream::default();
                    let index = inventory.streams.get(&stream).unwrap_or(&empty);
                    let context = &mut self.context;
                    let global = &mut self.global;
                    let certificates = &mut self.certificates;
                    let p = self.reader.with_region_view(region, |view| {
                        self.stream
                            .as_mut()
                            .unwrap()
                            .step(view, index, remaining, &mut |event| {
                                Self::admit(context, global, certificates, region, event)
                            })
                    })?;
                    if p.done {
                        self.stream = None;
                        self.current = None;
                        self.phase = Phase::NextStream;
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
                "copy-context subcursor exceeded budget"
            );
            ensure!(
                p.bytes > 0 || p.work > 0 || p.done,
                "copy-context subcursor made no progress"
            );
            progress.bytes += p.bytes;
            progress.work += p.work;
        }
        progress.done = self.phase == Phase::Done;
        Ok(progress)
    }

    fn eligible(stream: u32) -> bool {
        is_application_log_stream(stream) || stream == super::super::GC_RELOCATION_STREAM
    }

    fn metadata_unit(&mut self) -> Result<()> {
        let selection = self
            .selection
            .as_ref()
            .context("copy-context selection missing")?;
        match self.phase {
            Phase::Regions => {
                if self.region < selection.inventories().len() {
                    let inventory = &selection.inventories()[self.region];
                    ensure!(
                        inventory.scope.region as usize == self.region,
                        "copy-context cohort region mismatch"
                    );
                    self.context.ordinary.push(BTreeMap::new());
                    self.region += 1;
                } else {
                    self.region = 0;
                    self.phase = Phase::PhysicalNames;
                }
            }
            Phase::PhysicalNames => {
                if let Some(inventory) = selection.inventories().get(self.region) {
                    let next = match self.after_stream {
                        Some(after) => inventory.streams.range((Excluded(after), Unbounded)).next(),
                        None => inventory.streams.first_key_value(),
                    };
                    if let Some((&stream, _)) = next {
                        if Self::eligible(stream) {
                            self.names.insert((inventory.scope.region, stream));
                        }
                        self.after_stream = Some(stream);
                    } else {
                        self.region += 1;
                        self.after_stream = None;
                    }
                } else {
                    self.phase = Phase::ContractNames;
                }
            }
            Phase::ContractNames => {
                if let Some(stream) = selection
                    .selected()
                    .and_then(|selected| selected.contract().streams.get(self.contract_at))
                {
                    if Self::eligible(stream.stream) {
                        self.names.insert((stream.scope.region, stream.stream));
                    }
                    self.contract_at += 1;
                } else {
                    self.phase = Phase::NextStream;
                }
            }
            Phase::NextStream => {
                let Some((region, stream)) = self.names.pop_first() else {
                    self.phase = Phase::Carried;
                    return Ok(());
                };
                let inventory = selection
                    .inventories()
                    .get(region as usize)
                    .context("copy-context stream region missing")?;
                self.current = Some((region, stream));
                if let Some(selected) = selection.selected() {
                    let plan = selected
                        .replay_stream(inventory.scope, stream)?
                        .context("selected copy-context stream missing")?;
                    if plan.is_discharged() {
                        self.current = None;
                    } else {
                        self.replay = Some(plan.preparation_builder(selected)?);
                        self.phase = Phase::Replay;
                    }
                } else {
                    let scope = inventory.scope;
                    self.stream = Some(CopyContextStreamCursor::new(
                        scope,
                        stream,
                        CommittedStreamCursor::new(
                            StorageIncarnation {
                                high: scope.incarnation_high,
                                low: scope.incarnation_low,
                            },
                            stream,
                        ),
                        CopyContextStreamMode::Genesis,
                    )?);
                    self.phase = Phase::Scan;
                }
            }
            Phase::Carried => {
                if let Some((selected, witness)) = selection.selected().and_then(|selected| {
                    selected
                        .copy_at(self.carried_at)
                        .map(|witness| (selected, witness))
                }) {
                    ensure!(
                        witness.batch() == selected.id(),
                        "GC copy context witness belongs to another selected batch"
                    );
                    Self::admit_certificate(&mut self.certificates, *witness.certificate())?;
                    self.carried_at += 1;
                } else {
                    self.phase = Phase::Certificates;
                }
            }
            Phase::Certificates => {
                if let Some((_, certificate)) = self.certificates.pop_first() {
                    if selection.selected().is_some() {
                        let key = (
                            certificate.origin.initial.object,
                            certificate.origin.initial.version,
                        );
                        if let Some(region) = self.global.get(&key) {
                            let raw = self.context.ordinary[*region as usize]
                                .get(&key)
                                .context("global copy origin missing regional entry")?;
                            ensure!(
                                raw.bind(certificate.origin.initial, certificate.kind)?
                                    == certificate.origin,
                                "GC certificate conflicts with retained ordinary origin"
                            );
                        }
                    }
                    self.context.note_committed(certificate)?;
                } else {
                    self.region = 0;
                    self.phase = Phase::Floors;
                }
            }
            Phase::Floors => {
                if let Some(inventory) = selection.inventories().get(self.region) {
                    if let Some(selected) = selection.selected() {
                        let floor = selected
                            .floor(inventory.scope)
                            .context("selected GC copy scope floor missing")?;
                        self.context.observe_serial_floor(
                            GcCopyScope {
                                incarnation_high: floor.scope.incarnation_high,
                                incarnation_low: floor.scope.incarnation_low,
                                region: floor.scope.region,
                            },
                            floor
                                .next_copy_serial
                                .checked_sub(1)
                                .context("selected GC copy serial floor is zero")?,
                        )?;
                    }
                    self.region += 1;
                } else {
                    self.phase = Phase::GlobalCleanup;
                }
            }
            Phase::GlobalCleanup => {
                if self.global.pop_first().is_none() {
                    self.phase = Phase::Done;
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn admit(
        context: &mut GcCopyContext,
        global: &mut BTreeMap<(u64, u32), u32>,
        certificates: &mut BTreeMap<(GcCopyScope, u64), GcCopyCertificate>,
        region: u32,
        event: CopyContextStreamEvent,
    ) -> Result<()> {
        match event {
            CopyContextStreamEvent::Ordinary(origin) => {
                ensure!(
                    origin.region == region,
                    "copy-context origin region mismatch"
                );
                let (_, object) =
                    crate::runtime::vm::unpack_object_granule_id(origin.entry.logical_id)?;
                let key = (object, origin.entry.version);
                if let Some(previous_region) = global.get(&key) {
                    ensure!(
                        context.ordinary[*previous_region as usize].get(&key) == Some(&origin),
                        "distinct committed ordinary origins for object {} version {}",
                        key.0,
                        key.1
                    );
                }
                let origins = context
                    .ordinary
                    .get_mut(region as usize)
                    .context("copy-context origin region absent")?;
                if let Some(previous) = origins.get(&key) {
                    ensure!(
                        *previous == origin,
                        "distinct committed ordinary origins for object {} version {}",
                        key.0,
                        key.1
                    );
                } else {
                    origins.insert(key, origin);
                }
                global.insert(key, region);
            }
            CopyContextStreamEvent::Certificate(certificate) => {
                Self::admit_certificate(certificates, certificate)?;
            }
        }
        Ok(())
    }

    fn admit_certificate(
        certificates: &mut BTreeMap<(GcCopyScope, u64), GcCopyCertificate>,
        certificate: GcCopyCertificate,
    ) -> Result<()> {
        let key = (GcCopyScope::of(certificate.expected), certificate.serial);
        if let Some(previous) = certificates.get(&key) {
            ensure!(
                *previous == certificate,
                "conflicting GC copy certificate serial"
            );
        } else {
            certificates.insert(key, certificate);
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<CapturedCopyContext> {
        ensure!(
            !self.poisoned && self.phase == Phase::Done,
            "copy-context capture incomplete or failed"
        );
        Ok(CapturedCopyContext {
            context: self.context,
            selection: self.selection.take().unwrap(),
        })
    }
}
