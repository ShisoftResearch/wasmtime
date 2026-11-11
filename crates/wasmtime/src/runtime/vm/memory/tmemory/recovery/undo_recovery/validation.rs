//! Validation-only pre-F undo gate. Every cohort floor is admitted before any
//! pending body is considered. No rollback payload is copied or authenticated.
use super::super::super::durable_log::StorageIncarnation;
use super::super::committed_scan::{
    CommittedScanEvent, CommittedStreamCursor, RawClassifiedEntry, RawTransactionCursor, ScanStatus,
};
use super::super::control::inventory::{PhysicalInventory, PhysicalStream};
use super::super::control::semantic::{SelectedReplayPreparation, ValidatedControlBundle};
use super::super::nonobject_metadata::FramedRecordCursor;
use super::*;
use crate::runtime::transaction::persist::gc_control::ControlScope;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use core::ops::Bound::{Excluded, Unbounded};

#[derive(Debug, Default)]
pub(crate) struct UndoValidationCursor {
    floors: BTreeMap<u64, u32>,
    entries: BTreeMap<u64, (ControlScope, TxLogEntry, bool)>,
    ordinal: u64,
    sealed: bool,
    region: usize,
    after_stream: Option<u32>,
    current: Option<u32>,
    replay: Option<SelectedReplayPreparation>,
    raw: Option<RawTransactionCursor>,
    raw_done: bool,
    frame: Option<(u32, FramedRecordCursor)>,
    done: bool,
    poisoned: bool,
}
impl UndoValidationCursor {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    pub(crate) fn admit_committed(
        &mut self,
        scope: ControlScope,
        event: CommittedScanEvent,
    ) -> Result<()> {
        let result = (|| {
            ensure!(
                !self.poisoned && !self.sealed,
                "undo admission closed or poisoned"
            );
            if let CommittedScanEvent::Entry {
                entry, position, ..
            } = event
            {
                Self::scope(scope, position)?;
                if entry.role()? == TxLogEntryRole::TMemoryUndo {
                    self.floors
                        .entry(entry.logical_id)
                        .and_modify(|v| *v = (*v).max(entry.version))
                        .or_insert(entry.version);
                    self.queue(scope, entry, true)?;
                }
            }
            Ok(())
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn scope(
        scope: ControlScope,
        position: super::super::committed_scan::ReplayPosition,
    ) -> Result<()> {
        ensure!(
            scope.incarnation_high == position.incarnation.high
                && scope.incarnation_low == position.incarnation.low,
            "undo event storage scope mismatch"
        );
        Ok(())
    }
    fn queue(&mut self, scope: ControlScope, entry: TxLogEntry, committed: bool) -> Result<()> {
        let ordinal = self.ordinal;
        self.ordinal = ordinal
            .checked_add(1)
            .context("undo observation count overflow")?;
        self.entries.insert(ordinal, (scope, entry, committed));
        Ok(())
    }
    fn admit_raw(&mut self, scope: ControlScope, event: RawClassifiedEntry) -> Result<()> {
        Self::scope(scope, event.position)?;
        if !event.committed && event.entry.role()? == TxLogEntryRole::TMemoryUndo {
            self.queue(scope, event.entry, false)?;
        }
        Ok(())
    }
    pub(crate) fn seal_committed(&mut self) -> Result<()> {
        if self.poisoned || self.sealed {
            self.poisoned = true;
            bail!("undo gate cannot seal");
        }
        self.sealed = true;
        Ok(())
    }
    pub(crate) fn step(
        &mut self,
        reader: &GcPageReader,
        inventories: &[Arc<PhysicalInventory>],
        selected: Option<&ValidatedControlBundle>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let result = self.advance(reader, inventories, selected, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn advance(
        &mut self,
        reader: &GcPageReader,
        inventories: &[Arc<PhysicalInventory>],
        selected: Option<&ValidatedControlBundle>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned && self.sealed,
            "undo gate unsealed or poisoned"
        );
        ensure!(
            inventories.len() == reader.region_count()? as usize,
            "undo gate cohort mismatch"
        );
        let mut p = SourcePreparation::default();
        while p.work < budget.work && !self.done {
            if !self.raw_done {
                if self.region == inventories.len() {
                    self.raw_done = true;
                    p.work += 1;
                    continue;
                }
                let inventory = &inventories[self.region];
                let scope = inventory.scope;
                ensure!(
                    scope.region as usize == self.region,
                    "undo inventory region mismatch"
                );
                let empty = PhysicalStream::default();
                if let Some(stream) = self.current {
                    if p.bytes == budget.bytes {
                        break;
                    }
                    let index = inventory.streams.get(&stream).unwrap_or(&empty);
                    let remaining = ReadBudget {
                        bytes: budget.bytes - p.bytes,
                        work: 1,
                    };
                    if let Some(replay) = &mut self.replay {
                        let q = reader.with_region_view(scope.region, |view| {
                            replay.step(view, index, remaining)
                        })?;
                        p.bytes += q.bytes;
                        p.work += q.work;
                        if q.done {
                            self.raw = Some(
                                self.replay
                                    .take()
                                    .unwrap()
                                    .finish()?
                                    .into_raw_classifier()?,
                            );
                        }
                    } else {
                        let mut raw = self.raw.take().context("undo raw cursor missing")?;
                        let q = reader.with_region_view(scope.region, |view| {
                            raw.step_ranged(view, index, remaining, &mut |event| {
                                self.admit_raw(scope, event)
                            })
                        })?;
                        p.bytes += q.bytes;
                        p.work += q.operations as u64;
                        if q.status == ScanStatus::Exhausted {
                            self.current = None;
                        } else {
                            self.raw = Some(raw);
                        }
                    }
                    continue;
                }
                let next = match self.after_stream {
                    None => inventory.streams.iter().next(),
                    Some(after) => inventory.streams.range((Excluded(after), Unbounded)).next(),
                };
                p.work += 1;
                let Some((&stream, _)) = next else {
                    self.region += 1;
                    self.after_stream = None;
                    continue;
                };
                self.after_stream = Some(stream);
                if let Some(bundle) = selected {
                    if !super::super::closed_cuts::is_application_log_stream(stream) {
                        continue;
                    }
                    let plan = bundle
                        .replay_stream(scope, stream)?
                        .context("selected undo stream missing")?;
                    if plan.is_discharged() {
                        continue;
                    }
                    self.replay = Some(plan.preparation_builder(bundle)?);
                } else {
                    if !genesis_replayed_stream(stream) {
                        continue;
                    }
                    self.raw = Some(
                        CommittedStreamCursor::new(
                            StorageIncarnation {
                                high: scope.incarnation_high,
                                low: scope.incarnation_low,
                            },
                            stream,
                        )
                        .into_raw_classifier()?,
                    );
                }
                self.current = Some(stream);
                continue;
            }
            if let Some((region, frame)) = &mut self.frame {
                if p.bytes == budget.bytes {
                    break;
                }
                let q = reader.with_region_view(*region, |view| {
                    frame.step(
                        view,
                        ReadBudget {
                            bytes: budget.bytes - p.bytes,
                            work: budget.work - p.work,
                        },
                    )
                })?;
                p.bytes += q.bytes;
                p.work += q.work;
                if q.done {
                    if let Some(frame) = self.frame.take().unwrap().1.finish()? {
                        ensure!(
                            frame.header.kind == PackedGranuleDomain::TMemory as u16,
                            "committed tmemory undo header identity mismatch"
                        );
                    }
                }
                continue;
            }
            p.work += 1;
            if let Some((_, (scope, entry, committed))) = self.entries.pop_first() {
                if committed
                    || self
                        .floors
                        .get(&entry.logical_id)
                        .is_none_or(|floor| entry.version > *floor)
                {
                    self.frame = Some((
                        scope.region,
                        FramedRecordCursor::undo(
                            StorageIncarnation {
                                high: scope.incarnation_high,
                                low: scope.incarnation_low,
                            },
                            entry,
                            committed,
                        )?,
                    ));
                }
            } else if self.floors.pop_first().is_none() {
                self.done = true;
            }
        }
        p.done = self.done;
        Ok(p)
    }
    pub(crate) fn finish(self) -> Result<()> {
        ensure!(
            self.done && !self.poisoned,
            "undo validation incomplete or poisoned"
        );
        Ok(())
    }
}
fn genesis_replayed_stream(stream: u32) -> bool {
    !matches!(
        stream,
        crate::runtime::transaction::PAGED_GC_STREAM
            | crate::runtime::transaction::GC_RELOCATION_STREAM
            | super::super::closed_cuts::REMOVED_DIRECTORY_STREAM
            | super::super::control::GC_CONTROL_STREAM
            | super::super::control::GC_CARRIER_STREAM
    )
}
