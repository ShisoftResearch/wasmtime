//! Whole, fresh initialization for the control-copy phase. No cleaner or copy
//! writer can observe a partial provenance join or a partial allocator floor.
//! Native exclusion stays read-only until the complete facts attach the actual
//! issuer and transfer to ordinary preparation without a gap.
use super::gc_copy::GcCopyContextCaptureCursor;
use super::publication_binding::PublicationBootstrapRegion;
use super::*;
use crate::runtime::transaction::SourcePreparation;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::transaction::region_runtime::{
    PersistentGcRegionPermit, TransactionRegionRuntime,
};
use crate::runtime::vm::block_region::{
    AppendPolicyRevision, ControlInitializationExclusion, ControlSelection,
    InitializationReadObservation, is_application_log_stream,
};
use core::ops::Bound::{Excluded, Unbounded};
use gc_control::ControlScope;

/// Sealed by this coordinator only after the WHOLE copy context and bootstrap
/// metadata have completed. The original observation is never rebound to a
/// later capture, and no bool supplied by a caller can manufacture these facts.
#[derive(Debug)]
pub(crate) struct CompleteControlInitializationFacts {
    context: GcCopyContext,
    selection: ControlSelection,
    observation: InitializationReadObservation,
    authority: Vec<(ControlScope, AppendPolicyRevision)>,
    next_stream_floor: u32,
    selected_birth_floor: Option<u32>,
}
impl CompleteControlInitializationFacts {
    pub(crate) fn observation(&self) -> &InitializationReadObservation {
        &self.observation
    }
    pub(crate) fn selection(&self) -> &ControlSelection {
        &self.selection
    }
    pub(crate) fn next_stream_floor(&self) -> u32 {
        self.next_stream_floor
    }
    pub(crate) fn selected_birth_floor(&self) -> Option<u32> {
        self.selected_birth_floor
    }
    pub(crate) fn authority(&self) -> &[(ControlScope, AppendPolicyRevision)] {
        &self.authority
    }
    pub(crate) fn validate(
        &self,
        guard: &ControlInitializationExclusion,
        reader: &GcPageReader,
    ) -> Result<()> {
        self.observation.validate(guard, reader)
    }
}

/// Potentially large immutable scan owners move through the successful handoff.
/// Their eventual release is explicit; it is not hidden in finish or replacement
/// of the Initializing/Preparing enum variants.
#[derive(Debug)]
pub(crate) struct ControlInitializationOwners {
    pub(crate) selection: ControlSelection,
    _regions: Vec<PublicationBootstrapRegion>,
}
#[derive(Debug)]
pub(crate) struct InitializedControlCapture {
    pub(crate) context: GcCopyContext,
    pub(crate) preparation: PreparationExclusion,
    pub(crate) owners: ControlInitializationOwners,
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) moving_sources: BTreeMap<(u64, u32), direct_move::DirectMoveRecord>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Context,
    Region,
    Streams,
    Moves,
    Complete,
}

#[derive(Debug)]
pub(crate) struct ControlInitializationCursor {
    reader: GcPageReader,
    regions: Vec<PublicationBootstrapRegion>,
    capture: Option<ControlInitializationExclusion>,
    observation: Option<InitializationReadObservation>,
    context_cursor: Option<GcCopyContextCaptureCursor>,
    context: Option<GcCopyContext>,
    selection: Option<ControlSelection>,
    authority: Vec<(ControlScope, AppendPolicyRevision)>,
    region: usize,
    after_stream: Option<u32>,
    next_stream_floor: u32,
    selected_birth_floor: Option<u32>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moving_sources: BTreeMap<(u64, u32), direct_move::DirectMoveRecord>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    move_at: usize,
    phase: Phase,
    unbounded_selection_calls: u64,
    unbounded_selection_nanos: u64,
    poisoned: bool,
}
impl ControlInitializationCursor {
    pub(crate) fn begin(
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        permit: &PersistentGcRegionPermit,
    ) -> Result<Self> {
        runtime.validate_capture_admission(permit)?;
        let session = runtime.begin_capture_session(permit)?;
        // This helper claims/binds real ownership BEFORE installing capture,
        // using raw descriptors only. Ordinary cold bootstrap remains strict.
        let parts = log.begin_control_initialization_parts(permit, session)?;
        let observation = parts.exclusion.observation(&parts.reader)?;
        let context_cursor = GcCopyContextCaptureCursor::new(parts.reader.clone())?;
        let next_stream_floor = runtime.durable_stream_allocator_floor()?;
        Ok(Self {
            reader: parts.reader,
            regions: parts.regions,
            capture: Some(parts.exclusion),
            observation: Some(observation),
            context_cursor: Some(context_cursor),
            context: None,
            selection: None,
            authority: Vec::new(),
            region: 0,
            after_stream: None,
            next_stream_floor,
            selected_birth_floor: None,
            #[cfg(feature = "transaction-gc-offset-moving")]
            moving_sources: BTreeMap::new(),
            #[cfg(feature = "transaction-gc-offset-moving")]
            move_at: 0,
            phase: Phase::Context,
            unbounded_selection_calls: 0,
            unbounded_selection_nanos: 0,
            poisoned: false,
        })
    }

    /// Moving selected authority retains its existing synchronous validator.
    /// It is reported separately, never counted as one bounded work unit.
    pub(crate) fn take_unbounded_selection_progress(&mut self) -> (u64, u64) {
        (
            core::mem::take(&mut self.unbounded_selection_calls),
            core::mem::take(&mut self.unbounded_selection_nanos),
        )
    }

    pub(crate) fn step(
        &mut self,
        permit: &PersistentGcRegionPermit,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "control initialization requires restart after error"
        );
        let result = (|| {
            let capture = self
                .capture
                .as_ref()
                .context("control initialization capture missing")?;
            capture.validate(permit, &self.reader)?;
            self.observation
                .as_ref()
                .unwrap()
                .validate(capture, &self.reader)?;
            let result = self.advance(budget);
            let capture = self.capture.as_ref().unwrap();
            self.observation
                .as_ref()
                .unwrap()
                .validate(capture, &self.reader)?;
            capture.validate(permit, &self.reader)?;
            result
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn advance(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        if self.phase == Phase::Complete {
            return Ok(SourcePreparation {
                done: true,
                ..Default::default()
            });
        }
        if budget.bytes == 0 || budget.work == 0 {
            return Ok(SourcePreparation::default());
        }
        if self.phase == Phase::Context {
            let cursor = self.context_cursor.as_mut().unwrap();
            let result = cursor.step(budget);
            let (calls, nanos) = cursor.take_unbounded_selection_progress();
            self.unbounded_selection_calls = self.unbounded_selection_calls.saturating_add(calls);
            self.unbounded_selection_nanos = self.unbounded_selection_nanos.saturating_add(nanos);
            let p = result?;
            if p.done {
                let completed = self.context_cursor.take().unwrap().finish()?;
                let (context, selection) = completed.into_parts();
                ensure!(
                    selection.inventories().len() == self.regions.len(),
                    "bootstrap inventory does not cover native cohort"
                );
                self.selected_birth_floor = selection.selected().map(|b| b.birth_floor());
                self.next_stream_floor = self
                    .next_stream_floor
                    .max(self.selected_birth_floor.unwrap_or(0));
                self.context = Some(context);
                self.selection = Some(selection);
                self.phase = Phase::Region;
            }
            return Ok(SourcePreparation { done: false, ..p });
        }
        let mut p = SourcePreparation::default();
        while p.work < budget.work && self.phase != Phase::Complete {
            self.metadata_unit()?;
            p.work += 1;
        }
        p.done = self.phase == Phase::Complete;
        Ok(p)
    }

    fn metadata_unit(&mut self) -> Result<()> {
        let selection = self.selection.as_ref().unwrap();
        match self.phase {
            Phase::Region => {
                if self.region == self.regions.len() {
                    self.phase = Phase::Moves;
                    return Ok(());
                }
                let region = &self.regions[self.region];
                let inventory = &selection.inventories()[self.region];
                let scope = inventory.scope;
                ensure!(
                    scope == region.scope() && scope.region as usize == self.region,
                    "bootstrap storage scope changed"
                );
                let slot = region.coordinator_slot();
                let revision = slot.revision()?;
                if let Some(selected) = selection.selected() {
                    ensure!(
                        selected.contract().regions.get(self.region) == Some(&scope),
                        "publication bootstrap must include the full selected cohort"
                    );
                }
                // Installed-head and unsealed refusal/latch checks run inside
                // exact-capture issuer attachment, before ANY issuer mutation.
                // Rejecting here would bypass verify_unsealed's old monotonic
                // error latch when a raw control header has appeared.
                self.authority.push((scope, revision));
                self.after_stream = None;
                self.phase = Phase::Streams;
            }
            Phase::Streams => {
                let inventory = &selection.inventories()[self.region];
                let lower = self.after_stream.map_or(Unbounded, Excluded);
                if let Some((&stream, _)) = inventory.streams.range((lower, Unbounded)).next() {
                    if is_application_log_stream(stream) {
                        self.next_stream_floor = self.next_stream_floor.max(
                            stream
                                .checked_add(1)
                                .context("observed ordinary stream high-water overflow")?,
                        );
                    }
                    self.after_stream = Some(stream);
                } else {
                    self.region += 1;
                    self.phase = Phase::Region;
                }
            }
            Phase::Moves => {
                #[cfg(feature = "transaction-gc-offset-moving")]
                if let Some(witness) = selection.selected().and_then(|s| s.move_at(self.move_at)) {
                    let record = *witness.record();
                    self.moving_sources.insert(
                        (record.replacement.object, record.replacement.version),
                        record,
                    );
                    self.move_at += 1;
                    return Ok(());
                }
                self.phase = Phase::Complete;
            }
            _ => bail!("control initialization metadata phase is invalid"),
        }
        Ok(())
    }

    pub(crate) fn finish(
        self,
        log: &mut TxDurableLog,
        permit: &PersistentGcRegionPermit,
    ) -> Result<InitializedControlCapture> {
        self.finish_with_binder(log, permit, |log, preparation| {
            log.storage.bind_control_preparation(preparation)
        })
    }

    // Keep the ordinary production binder as the sole public path. A child
    // test supplies an actual duplicate native bind to verify partial-binding
    // unwind; no fake completed facts or persistent-write fault is required.
    fn finish_with_binder(
        mut self,
        log: &mut TxDurableLog,
        permit: &PersistentGcRegionPermit,
        bind: impl FnOnce(&mut TxDurableLog, &PreparationExclusion) -> Result<()>,
    ) -> Result<InitializedControlCapture> {
        ensure!(
            !self.poisoned && self.phase == Phase::Complete,
            "control initialization is incomplete"
        );
        let mut capture = self.capture.take().unwrap();
        capture.validate(permit, &self.reader)?;
        let facts = CompleteControlInitializationFacts {
            context: self.context.take().unwrap(),
            selection: self.selection.take().unwrap(),
            observation: self.observation.take().unwrap(),
            authority: core::mem::take(&mut self.authority),
            next_stream_floor: self.next_stream_floor,
            selected_birth_floor: self.selected_birth_floor,
        };
        facts.validate(&capture, &self.reader)?;
        let result = capture.attach_issuer(&facts, &self.reader);
        // Preserve after-error freshness validation. No error can enable a
        // writer or hand out a partially initialized context.
        facts.validate(&capture, &self.reader)?;
        result?;
        let preparation = capture.into_preparation(&facts, permit, &self.reader)?;
        bind(log, &preparation)?;
        let CompleteControlInitializationFacts {
            context, selection, ..
        } = facts;
        Ok(InitializedControlCapture {
            context,
            preparation,
            owners: ControlInitializationOwners {
                selection,
                _regions: core::mem::take(&mut self.regions),
            },
            #[cfg(feature = "transaction-gc-offset-moving")]
            moving_sources: core::mem::take(&mut self.moving_sources),
        })
    }
}

#[cfg(all(test, unix))]
mod tests;
