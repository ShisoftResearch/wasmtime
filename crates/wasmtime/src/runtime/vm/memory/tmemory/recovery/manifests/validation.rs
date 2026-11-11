//! Validation-only PGC gate for the complete retained cohort. A selected bundle
//! certifies covered authority, not its later suffix root; validate both here.
use super::super::super::durable_log::{BlockMeta, RegionHeader, StorageIncarnation};
use super::super::committed_scan::{
    CommittedStreamCursor, IndexedLogBlock, PhysicalLogEntryCursor, ScanStatus,
};
use super::super::control::inventory::{PhysicalInventory, PhysicalStream};
use super::super::control::semantic::{SelectedReplayPreparation, ValidatedControlBundle};
use super::record::{ManifestCandidateCursor, ManifestRootCursor, Parts, meta_at, region_parts};
use super::*;
use crate::runtime::transaction::persist::gc_control::{ControlScope, MaintenanceReplacement};
use crate::runtime::transaction::{PAGED_GC_STREAM, SourcePreparation, durable_gc::ReadBudget};

#[derive(Clone, Copy, Debug)]
enum PhysicalPhase {
    Region,
    Meta,
    Header,
    Entries,
    Done,
}
#[derive(Debug)]
struct NoControlScan {
    scope: ControlScope,
    phase: PhysicalPhase,
    parts: Parts,
    region: Option<RegionHeader>,
    block: u32,
    meta: Option<BlockMeta>,
    entries: Option<PhysicalLogEntryCursor>,
}
impl NoControlScan {
    fn new(scope: ControlScope) -> Self {
        Self {
            scope,
            phase: PhysicalPhase::Region,
            parts: Parts::default(),
            region: None,
            block: 0,
            meta: None,
            entries: None,
        }
    }
    /// Physical block order deliberately matches the original manifest scan;
    /// independent snapshot LPs need no sequence-zero or gap-free log prefix.
    fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<(SourcePreparation, Option<TxLogEntry>)> {
        let mut p = SourcePreparation::default();
        let mut entry = None;
        while p.work < budget.work
            && p.bytes < budget.bytes
            && !matches!(self.phase, PhysicalPhase::Done)
            && entry.is_none()
        {
            match self.phase {
                PhysicalPhase::Region => {
                    let (n, bytes) = self.parts.part(
                        view,
                        0,
                        size_of::<RegionHeader>(),
                        budget.bytes - p.bytes,
                    )?;
                    p.bytes += n;
                    p.work += 1;
                    if let Some(bytes) = bytes {
                        self.region = Some(region_parts(view, self.scope, &bytes)?);
                        self.phase = PhysicalPhase::Meta;
                    }
                }
                PhysicalPhase::Meta => {
                    if self.block as usize >= view.num_blocks() {
                        self.phase = PhysicalPhase::Done;
                        p.work += 1;
                        continue;
                    }
                    let (n, bytes) = self.parts.part(
                        view,
                        meta_at(view, self.region.unwrap(), self.block)?,
                        BlockMeta::BYTE_LEN,
                        budget.bytes - p.bytes,
                    )?;
                    p.bytes += n;
                    p.work += 1;
                    if let Some(bytes) = bytes {
                        let meta = BlockMeta::from_bytes(bytes)?;
                        if meta.is_active_or_sealed()? && meta.kind()? == BlockKind::Log {
                            self.meta = Some(meta);
                            self.phase = PhysicalPhase::Header;
                        } else {
                            self.next()?;
                        }
                    }
                }
                PhysicalPhase::Header => {
                    let at = (self.block as usize)
                        .checked_mul(view.block_size())
                        .context("PGC log address overflow")?;
                    let (n, bytes) = self.parts.part(
                        view,
                        at,
                        size_of::<super::super::super::durable_log::LogBlockHeader>(),
                        budget.bytes - p.bytes,
                    )?;
                    p.bytes += n;
                    p.work += 1;
                    if let Some(bytes) = bytes {
                        let header =
                            super::super::super::durable_log::LogBlockHeader::from_bytes(bytes)?;
                        if header.stream_id != PAGED_GC_STREAM || header.entry_count == 0 {
                            self.next()?;
                        } else {
                            let address = IndexedLogBlock {
                                block: self.block,
                                generation: self.meta.unwrap().generation,
                                sequence: header.block_seq,
                            };
                            self.entries = Some(PhysicalLogEntryCursor::new(
                                StorageIncarnation {
                                    high: self.scope.incarnation_high,
                                    low: self.scope.incarnation_low,
                                },
                                PAGED_GC_STREAM,
                                address,
                            ));
                            self.phase = PhysicalPhase::Entries;
                        }
                    }
                }
                PhysicalPhase::Entries => {
                    let q = self.entries.as_mut().unwrap().step_ranged(
                        view,
                        ReadBudget {
                            bytes: budget.bytes - p.bytes,
                            work: 1,
                        },
                        &mut |e, _| {
                            entry = Some(e);
                            Ok(())
                        },
                    )?;
                    p.bytes += q.bytes;
                    p.work += q.operations as u64;
                    if q.status == ScanStatus::Exhausted {
                        self.entries = None;
                        self.next()?;
                    }
                }
                PhysicalPhase::Done => {}
            }
        }
        p.done = matches!(self.phase, PhysicalPhase::Done);
        Ok((p, entry))
    }
    fn next(&mut self) -> Result<()> {
        self.block = self
            .block
            .checked_add(1)
            .context("PGC physical block overflow")?;
        self.phase = PhysicalPhase::Meta;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Region,
    Prepare,
    Scan,
    Candidate,
    Root,
    Join,
    Done,
}
#[derive(Debug)]
pub(crate) struct PgcManifestValidationCursor {
    phase: Phase,
    region: usize,
    replay: Option<SelectedReplayPreparation>,
    selected_scan: Option<CommittedStreamCursor>,
    no_control: Option<NoControlScan>,
    candidate: Option<ManifestCandidateCursor>,
    root: Option<ManifestRootCursor>,
    latest: Option<GcPageRef>,
    global_latest: Option<GcPageRef>,
    through_epoch: Option<u64>,
    poisoned: bool,
}
impl Default for PgcManifestValidationCursor {
    fn default() -> Self {
        Self::new()
    }
}
impl PgcManifestValidationCursor {
    pub(crate) fn new() -> Self {
        Self {
            phase: Phase::Region,
            region: 0,
            replay: None,
            selected_scan: None,
            no_control: None,
            candidate: None,
            root: None,
            latest: None,
            global_latest: None,
            through_epoch: None,
            poisoned: false,
        }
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
            !self.poisoned,
            "PGC validation requires restart after error"
        );
        ensure!(
            inventories.len() == reader.region_count()? as usize,
            "PGC validation cohort mismatch"
        );
        let mut p = SourcePreparation::default();
        while p.work < budget.work && !matches!(self.phase, Phase::Done) {
            if self.region == inventories.len() {
                self.phase = Phase::Done;
                p.work += 1;
                continue;
            }
            let inventory = &inventories[self.region];
            let scope = inventory.scope;
            ensure!(
                scope.region as usize == self.region,
                "PGC inventory region mismatch"
            );
            let empty = PhysicalStream::default();
            let index = inventory.streams.get(&PAGED_GC_STREAM).unwrap_or(&empty);
            let remaining = ReadBudget {
                bytes: budget.bytes - p.bytes,
                work: budget.work - p.work,
            };
            match self.phase {
                Phase::Region => {
                    self.latest = None;
                    self.through_epoch = None;
                    if let Some(bundle) = selected {
                        if let Some(plan) = bundle.replay_stream(scope, PAGED_GC_STREAM)? {
                            self.replay = Some(plan.maintenance_preparation_builder(bundle)?);
                            self.through_epoch = bundle
                                .pgc_supersession(scope)?
                                .map(|prefix| match prefix.replacement {
                                    MaintenanceReplacement::Pgc { through_epoch } => {
                                        Ok(through_epoch)
                                    }
                                    _ => bail!(
                                        "selected PGC prefix has another maintenance replacement"
                                    ),
                                })
                                .transpose()?;
                            self.phase = Phase::Prepare;
                        } else {
                            self.phase = Phase::Join;
                        }
                    } else {
                        self.no_control = Some(NoControlScan::new(scope));
                        self.phase = Phase::Scan;
                    }
                    p.work += 1;
                }
                Phase::Prepare => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let q = reader.with_region_view(scope.region, |view| {
                        self.replay.as_mut().unwrap().step(view, index, remaining)
                    })?;
                    p.bytes += q.bytes;
                    p.work += q.work;
                    if q.done {
                        self.selected_scan = Some(
                            self.replay
                                .take()
                                .unwrap()
                                .finish()?
                                .require_complete_transactions(),
                        );
                        self.phase = Phase::Scan;
                    }
                }
                Phase::Scan => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let mut entry = None;
                    let done = if let Some(scan) = &mut self.selected_scan {
                        let through = self.through_epoch;
                        let q=reader.with_region_view(scope.region,|view|scan.step_ranged(view,index,ReadBudget {bytes:remaining.bytes,work:1},&mut |event| {
                            if let super::super::committed_scan::CommittedScanEvent::Entry {entry:e,publication,..}=event {
                                ensure!(e.role()?==TxLogEntryRole::Gc && is_final_lp(e) && publication.ordinal==0,"paged GC stream contains a mixed or provisional log entry");
                                if let Some(epoch)=through {ensure!(e.logical_id>epoch,"PGC publication appears after its superseded epoch endpoint");}
                                entry=Some(e);
                            } Ok(())
                        }))?;
                        p.bytes += q.bytes;
                        p.work += q.operations as u64;
                        ensure!(
                            q.status != ScanStatus::AwaitingCommit,
                            "paged GC stream has an unresolved suffix transaction"
                        );
                        q.status == ScanStatus::Exhausted
                    } else {
                        let (q, e) = reader.with_region_view(scope.region, |view| {
                            self.no_control.as_mut().unwrap().step(
                                view,
                                ReadBudget {
                                    bytes: remaining.bytes,
                                    work: 1,
                                },
                            )
                        })?;
                        p.bytes += q.bytes;
                        p.work += q.work;
                        entry = e;
                        q.done
                    };
                    if let Some(entry) = entry {
                        self.candidate = Some(ManifestCandidateCursor::new(scope, entry)?);
                        self.phase = Phase::Candidate;
                    } else if done {
                        self.selected_scan = None;
                        self.no_control = None;
                        self.phase = Phase::Root;
                    }
                }
                Phase::Candidate => {
                    if remaining.bytes == 0 {
                        break;
                    }
                    let q = reader.with_region_view(scope.region, |view| {
                        self.candidate.as_mut().unwrap().step(view, remaining)
                    })?;
                    p.bytes += q.bytes;
                    p.work += q.work;
                    if q.done {
                        let reference = self.candidate.take().unwrap().finish()?;
                        select_latest_ref(&mut self.latest, reference)?;
                        self.phase = Phase::Scan;
                    }
                }
                Phase::Root => {
                    if let Some(reference) = self.latest {
                        if self.root.is_none() {
                            self.root = Some(ManifestRootCursor::new(reference)?);
                            p.work += 1;
                            continue;
                        }
                        if remaining.bytes == 0 {
                            break;
                        }
                        let q = reader.with_region_view(scope.region, |view| {
                            self.root.as_mut().unwrap().step(view, remaining)
                        })?;
                        p.bytes += q.bytes;
                        p.work += q.work;
                        if q.done {
                            self.root = None;
                            self.phase = Phase::Join;
                        }
                    } else {
                        self.phase = Phase::Join;
                        p.work += 1;
                    }
                }
                Phase::Join => {
                    if let Some(reference) = self.latest.take() {
                        select_latest_ref(&mut self.global_latest, reference)?;
                    }
                    self.region += 1;
                    self.phase = Phase::Region;
                    p.work += 1;
                }
                Phase::Done => {}
            }
        }
        p.done = matches!(self.phase, Phase::Done);
        Ok(p)
    }
    pub(crate) fn finish(self) -> Result<()> {
        ensure!(
            !self.poisoned && matches!(self.phase, Phase::Done),
            "PGC validation incomplete or poisoned"
        );
        Ok(())
    }
}
