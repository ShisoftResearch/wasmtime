//! Owned cohort selection for retained preparation. No shared effect occurs
//! before a complete result is transferred to the caller.

use super::super::super::committed_scan::RecoveryLogIndex;
use super::super::inventory::PhysicalInventoryCursor;
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::transaction::{GcRecordFormat, SelectedGcFormat, SourcePreparation};

/// Not public replay authority. Only SelectionClosure constructs a claim after
/// selecting the actual seal and authenticating its exact carrier contract.
#[derive(Debug)]
pub(in crate::runtime::vm::memory::tmemory::recovery) struct SelectionReplayClaim {
    id: ControlBatchId,
    cut: ControlCut,
}
impl SelectionReplayClaim {
    pub(in crate::runtime::vm::memory::tmemory::recovery) fn id(&self) -> ControlBatchId {
        self.id
    }
    pub(in crate::runtime::vm::memory::tmemory::recovery) fn cut(&self) -> &ControlCut {
        &self.cut
    }
}

#[cfg(not(feature = "transaction-gc-offset-moving"))]
mod closure;
#[cfg(not(feature = "transaction-gc-offset-moving"))]
mod plan;
#[cfg(not(feature = "transaction-gc-offset-moving"))]
mod protection;
#[cfg(not(feature = "transaction-gc-offset-moving"))]
mod read;

/// Per-publisher synchronous API: drains the same ranged primitives and private
/// closure as F without strengthening the historic cohort-head rule.
#[cfg(not(feature = "transaction-gc-offset-moving"))]
pub(super) fn read_selected(
    reader: &GcPageReader,
    publisher: u32,
) -> Result<Option<ValidatedControlBundle>> {
    let budget = ReadBudget {
        bytes: u64::MAX,
        work: u64::MAX,
    };
    let mut physical = PhysicalInventoryCursor::log_only(publisher);
    while !reader
        .with_region_view(publisher, |v| physical.step(v, budget))?
        .complete
    {}
    let inventory = physical.finish()?;
    let mut attempts = ControlAttemptCursor::default();
    while !reader
        .with_region_view(publisher, |v| attempts.step_ranged(v, &inventory, budget))?
        .done
    {}
    let attempts = attempts.finish()?;
    let mut seals = ControlSealCursor::from_attempts(Arc::clone(&attempts));
    while !seals.step_authenticated(publisher, usize::MAX)? {}
    let seal = seals.latest()?;
    while seals.discard_one()? {}
    let Some(seal) = seal else {
        return Ok(None);
    };
    let mut closure = closure::SelectionClosure::new(seal, attempts);
    while !closure.step(reader, budget)?.done {}
    Ok(Some(closure.finish()?.0))
}

#[derive(Debug)]
enum ReplayPreparationKind {
    Certified(CertifiedReplayCursorBuilder),
    Untrimmed(CommittedStreamCursor),
}

/// A start prepared only from a complete selected bundle. This owns no backend
/// borrow and exposes no partial committed cursor.
#[derive(Debug)]
pub(crate) struct SelectedReplayPreparation {
    inner: ReplayPreparationKind,
    ready: bool,
}
impl SelectedReplayPreparation {
    pub(super) fn certified(builder: CertifiedReplayCursorBuilder) -> Self {
        Self {
            inner: ReplayPreparationKind::Certified(builder),
            ready: false,
        }
    }
    pub(super) fn untrimmed(cursor: CommittedStreamCursor) -> Self {
        Self {
            inner: ReplayPreparationKind::Untrimmed(cursor),
            ready: false,
        }
    }
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut progress = SourcePreparation::default();
        if self.ready {
            progress.done = true;
            return Ok(progress);
        }
        if budget.work == 0 {
            return Ok(progress);
        }
        match &mut self.inner {
            ReplayPreparationKind::Certified(builder) => {
                let p = builder.step_ranged(view, index, budget)?;
                progress.bytes = p.bytes;
                progress.work = u64::try_from(p.operations)?;
                self.ready = p.status == ScanStatus::Exhausted;
            }
            ReplayPreparationKind::Untrimmed(_) => {
                progress.work = 1;
                self.ready = true;
            }
        }
        progress.done = self.ready;
        Ok(progress)
    }
    pub(crate) fn finish(self) -> Result<CommittedStreamCursor> {
        ensure!(self.ready, "selected replay preparation incomplete");
        match self.inner {
            ReplayPreparationKind::Certified(builder) => builder.finish(),
            ReplayPreparationKind::Untrimmed(cursor) => Ok(cursor),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ControlSelection {
    selected: Option<Arc<ValidatedControlBundle>>,
    inventories: Vec<Arc<PhysicalInventory>>,
}
impl ControlSelection {
    pub(crate) fn selected(&self) -> Option<&Arc<ValidatedControlBundle>> {
        self.selected.as_ref()
    }
    pub(crate) fn inventories(&self) -> &[Arc<PhysicalInventory>] {
        &self.inventories
    }
    pub(crate) fn into_parts(
        self,
    ) -> (
        Option<Arc<ValidatedControlBundle>>,
        Vec<Arc<PhysicalInventory>>,
    ) {
        (self.selected, self.inventories)
    }
}

#[derive(Debug)]
enum Phase {
    Bootstrap,
    Attempts,
    Seals,
    SealCleanup,
    Selected,
    Physical,
    Done,
}

/// The surrounding preparation checks its stamp before every step and handoff,
/// and pins the physical source. Reader ownership alone is not a source pin.
#[derive(Debug)]
pub(crate) struct SelectedControlCursor {
    reader: GcPageReader,
    publisher: u32,
    regions: u32,
    region: u32,
    phase: Phase,
    bootstrap: Option<PhysicalInventoryCursor>,
    bootstrap_inventory: Option<PhysicalInventory>,
    attempts: ControlAttemptCursor,
    seals: Option<ControlSealCursor>,
    selected_seal: Option<ControlSeal>,
    selected_attempts: Option<Arc<super::super::attempts::ControlAttemptMetadata>>,
    inventories: Vec<Arc<PhysicalInventory>>,
    physical: Option<PhysicalInventoryCursor>,
    result: Option<ControlSelection>,
    #[cfg(not(feature = "transaction-gc-offset-moving"))]
    closure: Option<closure::SelectionClosure>,
    poisoned: bool,
}
impl SelectedControlCursor {
    /// Moving selected-C graph/rebind validation is still synchronous. Owners
    /// must time that operation separately rather than charge one ranged unit.
    pub(crate) fn next_step_is_synchronous(&self) -> bool {
        <SelectedGcFormat as GcRecordFormat>::GC_MOVING_EPOCH
            && matches!(self.phase, Phase::Selected)
    }

    pub(crate) fn new(reader: GcPageReader, publisher: u32) -> Result<Self> {
        let regions = reader.region_count()?;
        ensure!(
            publisher < regions,
            "control publisher outside mapped cohort"
        );
        // All other publishers are checked before the designated publisher,
        // matching control_activation::select_bundle's authority rule.
        let region = if publisher == 0 && regions > 1 { 1 } else { 0 };
        Ok(Self {
            reader,
            publisher,
            regions,
            region,
            phase: Phase::Bootstrap,
            bootstrap: Some(PhysicalInventoryCursor::log_only(region)),
            bootstrap_inventory: None,
            attempts: ControlAttemptCursor::default(),
            seals: None,
            selected_seal: None,
            selected_attempts: None,
            inventories: Vec::new(),
            physical: None,
            result: None,
            #[cfg(not(feature = "transaction-gc-offset-moving"))]
            closure: None,
            poisoned: false,
        })
    }

    pub(crate) fn step(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "control selection requires restart after error"
        );
        let result = self.advance(budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn advance(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        let mut progress = SourcePreparation::default();
        if matches!(self.phase, Phase::Done) {
            progress.done = true;
            return Ok(progress);
        }
        if budget.work == 0 {
            return Ok(progress);
        }
        match self.phase {
            Phase::Bootstrap => {
                let cursor = self
                    .bootstrap
                    .as_mut()
                    .context("bootstrap cursor missing")?;
                let p = self
                    .reader
                    .with_region_view(self.region, |view| cursor.step(view, budget))?;
                progress.bytes = p.bytes;
                progress.work = p.work;
                if p.complete {
                    self.bootstrap_inventory = Some(self.bootstrap.take().unwrap().finish()?);
                    self.phase = Phase::Attempts;
                }
            }
            Phase::Attempts => {
                let inventory = self
                    .bootstrap_inventory
                    .as_ref()
                    .context("attempt inventory missing")?;
                let more = self.reader.with_region_view(self.region, |view| {
                    self.attempts.step_ranged(view, inventory, budget)
                })?;
                progress.bytes = more.bytes;
                progress.work = more.work;
                if more.done {
                    let attempts = core::mem::take(&mut self.attempts).finish()?;
                    self.seals = Some(ControlSealCursor::from_attempts(attempts));
                    self.bootstrap_inventory = None;
                    self.phase = Phase::Seals;
                }
            }
            Phase::Seals => {
                let seals = self.seals.as_mut().context("seal cursor missing")?;
                let done = seals.step_authenticated(self.region, 1)?;
                progress.work = 1;
                if done {
                    self.selected_seal = seals.latest()?;
                    if self.region != self.publisher {
                        ensure!(
                            self.selected_seal.is_none(),
                            "committed GC control head in unexpected publisher region"
                        );
                    }
                    self.selected_attempts = Some(seals.attempt_metadata()?);
                    self.phase = Phase::SealCleanup;
                }
            }
            Phase::SealCleanup => {
                progress.work = 1;
                if !self
                    .seals
                    .as_mut()
                    .context("seal cleanup missing")?
                    .discard_one()?
                {
                    self.seals = None;
                    if self.region != self.publisher {
                        self.selected_attempts = None;
                        self.next_publisher();
                    } else if let Some(seal) = self.selected_seal.take() {
                        #[cfg(not(feature = "transaction-gc-offset-moving"))]
                        {
                            self.closure = Some(closure::SelectionClosure::new(
                                seal,
                                self.selected_attempts.take().unwrap(),
                            ));
                        }
                        self.phase = Phase::Selected;
                    } else {
                        self.selected_attempts = None;
                        self.region = 0;
                        self.physical = Some(PhysicalInventoryCursor::new(0));
                        self.phase = Phase::Physical;
                    }
                }
            }
            Phase::Selected => {
                #[cfg(not(feature = "transaction-gc-offset-moving"))]
                {
                    progress = self
                        .closure
                        .as_mut()
                        .context("selected closure missing")?
                        .step(&self.reader, budget)?;
                    if progress.done {
                        let (selected, inventories) = self.closure.take().unwrap().finish()?;
                        self.result = Some(ControlSelection {
                            selected: Some(Arc::new(selected)),
                            inventories,
                        });
                        self.phase = Phase::Done;
                    }
                }
                #[cfg(feature = "transaction-gc-offset-moving")]
                {
                    // Explicit qualification boundary: moving graph/rebind
                    // remains synchronous. This feature has no bounded
                    // selected-C claim until those readers are staged.
                    let selected = Arc::new(
                        ValidatedControlBundle::read_selected(&self.reader, self.publisher)?
                            .context("selected head disappeared during stable preparation")?,
                    );
                    let mut inventories = Vec::with_capacity(self.regions as usize);
                    for scope in &selected.contract.regions {
                        inventories.push(Arc::clone(
                            selected
                                .inventories
                                .get(scope)
                                .context("selected scope inventory missing")?,
                        ));
                    }
                    self.result = Some(ControlSelection {
                        selected: Some(selected),
                        inventories,
                    });
                    self.phase = Phase::Done;
                    progress.work = 1;
                }
            }
            Phase::Physical => {
                let cursor = self
                    .physical
                    .as_mut()
                    .context("physical inventory cursor missing")?;
                let p = self
                    .reader
                    .with_region_view(self.region, |view| cursor.step(view, budget))?;
                progress.bytes = p.bytes;
                progress.work = p.work;
                if p.complete {
                    self.inventories
                        .push(Arc::new(self.physical.take().unwrap().finish()?));
                    self.region += 1;
                    if self.region == self.regions {
                        self.result = Some(ControlSelection {
                            selected: None,
                            inventories: core::mem::take(&mut self.inventories),
                        });
                        self.phase = Phase::Done;
                    } else {
                        self.physical = Some(PhysicalInventoryCursor::new(self.region));
                    }
                }
            }
            Phase::Done => unreachable!(),
        }
        progress.done = matches!(self.phase, Phase::Done);
        Ok(progress)
    }

    fn next_publisher(&mut self) {
        let mut next = self.region + 1;
        if next == self.publisher {
            next += 1;
        }
        self.region = if next >= self.regions {
            self.publisher
        } else {
            next
        };
        self.bootstrap = Some(PhysicalInventoryCursor::log_only(self.region));
        self.seals = None;
        self.phase = Phase::Bootstrap;
    }

    pub(crate) fn finish(mut self) -> Result<ControlSelection> {
        ensure!(
            !self.poisoned && matches!(self.phase, Phase::Done),
            "control selection incomplete or failed"
        );
        self.result
            .take()
            .context("completed control selection result missing")
    }
}
