//! Fresh, owned metadata for the final capture barrier. This uses the same
//! canonical/generic/object/GC/PGC validation coordinator as retained F, but
//! materializes real selected nonobjects and required pending undo bytes.
//! It does not mint rollback, publication, or retirement authority. The owner
//! checks its exact CaptureReadObservation before every slice and handoff.
use super::control::attempts::ControlAllocationFrontiers;
use super::control::inventory::{
    FinalCaptureEndpoints, FinalCaptureEndpointsCursor, ObservedCaptureEndpoint,
};
use super::control::semantic::ControlSelection;
use super::nonobject_metadata::ValidatedNonobjectFacts;
use super::retained::{FinalSnapshotMetadata, RetainedLayoutInputsCursor, RetainedSnapshotCursor};
use super::*;
use crate::runtime::transaction::persist::{GcPageReader, gc_control::ControlScope};
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use crate::runtime::vm::block_region::{CaptureBarrier, CaptureReadObservation};

/// Only the complete, unpoisoned cursor constructs these facts. No selected
/// bundle, caller-supplied boolean, or earlier F output can manufacture them.
#[derive(Debug)]
pub(crate) struct CompleteFinalCaptureFacts {
    native: FinalSnapshotMetadata,
    observation: Option<CaptureReadObservation>,
    endpoints: BTreeMap<(ControlScope, u32), ObservedCaptureEndpoint>,
    frontiers: BTreeMap<ControlScope, ControlAllocationFrontiers>,
    max_new_pages: Option<u64>,
}
impl CompleteFinalCaptureFacts {
    /// Join the reconciliation observation with these intrinsically bound
    /// facts before sharing one current live barrier/reader validation.
    pub(crate) fn validate_with_observation(
        &self,
        observation: &CaptureReadObservation,
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
    ) -> Result<()> {
        let facts_observation = self
            .observation
            .as_ref()
            .context("final facts lack capture authority")?;
        observation.validate_pair(facts_observation, barrier, reader)
    }

    pub(crate) fn validate(
        &self,
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
    ) -> Result<()> {
        self.observation
            .as_ref()
            .context("final facts lack capture authority")?
            .validate(barrier, reader)
    }
    pub(crate) fn selection(&self) -> &ControlSelection {
        &self.native.selection
    }
    pub(crate) fn endpoints(&self) -> &BTreeMap<(ControlScope, u32), ObservedCaptureEndpoint> {
        &self.endpoints
    }
    pub(crate) fn frontiers(&self) -> &BTreeMap<ControlScope, ControlAllocationFrontiers> {
        &self.frontiers
    }
    pub(crate) fn nonobjects(&self) -> &ValidatedNonobjectFacts {
        &self.native.nonobjects
    }
    pub(crate) fn rollbacks(&self) -> &[RecoveredTMemoryUndoRollback] {
        &self.native.undo
    }
    pub(crate) fn max_new_pages(&self) -> Option<u64> {
        self.max_new_pages
    }
}

#[derive(Debug)]
pub(crate) struct FinalCaptureObservationCursor {
    reader: GcPageReader,
    observation: Option<CaptureReadObservation>,
    layouts: Option<RetainedLayoutInputsCursor>,
    snapshot: Option<RetainedSnapshotCursor>,
    native: Option<FinalSnapshotMetadata>,
    endpoints: Option<FinalCaptureEndpointsCursor>,
    endpoint_facts: Option<FinalCaptureEndpoints>,
    size_at: usize,
    max_new_pages: Option<u64>,
    result: Option<CompleteFinalCaptureFacts>,
    poisoned: bool,
}
impl FinalCaptureObservationCursor {
    /// Reader ownership and cohort geometry only; no native scan is drained.
    pub(crate) fn new(reader: GcPageReader, barrier: &CaptureBarrier<'_>) -> Result<Self> {
        let observation = barrier.read_observation(&reader)?;
        Self::from_reader(reader, Some(observation))
    }

    // An unbound semantic differential fixture cannot mint runtime proof:
    // CompleteFinalCaptureFacts::validate refuses it even under a real barrier.
    #[cfg(test)]
    fn new_for_test(reader: GcPageReader) -> Result<Self> {
        Self::from_reader(reader, None)
    }

    fn from_reader(
        reader: GcPageReader,
        observation: Option<CaptureReadObservation>,
    ) -> Result<Self> {
        Ok(Self {
            layouts: Some(RetainedLayoutInputsCursor::new(reader.clone())?),
            reader,
            observation,
            snapshot: None,
            native: None,
            endpoints: None,
            endpoint_facts: None,
            size_at: 0,
            max_new_pages: None,
            result: None,
            poisoned: false,
        })
    }

    pub(crate) fn step(
        &mut self,
        barrier: &CaptureBarrier<'_>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let result = (|| {
            self.validate_barrier(barrier)?;
            let result = self.step_inner(budget);
            self.validate_barrier(barrier)?;
            result
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn validate_barrier(&self, barrier: &CaptureBarrier<'_>) -> Result<()> {
        if let Some(facts) = &self.result {
            facts.validate(barrier, &self.reader)
        } else {
            self.observation
                .as_ref()
                .context("final observation lacks capture authority")?
                .validate(barrier, &self.reader)
        }
    }

    #[cfg(test)]
    fn step_for_test(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        self.step_inner(budget)
    }

    fn step_inner(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "final observation requires restart after error"
        );
        let result = self.advance(budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn advance(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        if self.result.is_some() {
            return Ok(SourcePreparation {
                done: true,
                ..Default::default()
            });
        }
        if budget.work == 0 || budget.bytes == 0 {
            return Ok(SourcePreparation::default());
        }
        // One subcursor per call. Complete owners move, never clone whole maps.
        if let Some(layouts) = &mut self.layouts {
            let progress = layouts.step(budget)?;
            if progress.done {
                let inputs = self.layouts.take().unwrap().finish()?;
                self.snapshot = Some(RetainedSnapshotCursor::begin_final_capture(
                    self.reader.clone(),
                    inputs,
                )?);
            }
            return Ok(SourcePreparation {
                done: false,
                ..progress
            });
        }
        if let Some(snapshot) = &mut self.snapshot {
            let progress = snapshot.step(budget)?;
            if progress.done {
                let native = self.snapshot.take().unwrap().finish_final()?;
                self.endpoints = Some(FinalCaptureEndpointsCursor::new(&native.selection)?);
                self.native = Some(native);
            }
            return Ok(SourcePreparation {
                done: false,
                ..progress
            });
        }
        if let Some(endpoints) = &mut self.endpoints {
            let progress = endpoints.step(&self.reader, budget)?;
            if progress.done {
                self.endpoint_facts = Some(self.endpoints.take().unwrap().finish()?);
            }
            return Ok(SourcePreparation {
                done: false,
                ..progress
            });
        }
        // Linear-size reduction is metadata work too. Do not hide a full
        // winner-vector walk in reconciliation after the ranged scan finishes.
        let mut progress = SourcePreparation::default();
        let sizes = &self
            .native
            .as_ref()
            .context("final observation native facts missing")?
            .nonobjects
            .facts()
            .sizes;
        while progress.work < budget.work {
            if let Some(size) = sizes.get(self.size_at) {
                self.max_new_pages = Some(
                    self.max_new_pages
                        .map_or(size.new_pages, |pages| pages.max(size.new_pages)),
                );
                self.size_at += 1;
                progress.work += 1;
            } else {
                let endpoints = self
                    .endpoint_facts
                    .take()
                    .context("final observation endpoints incomplete")?;
                self.result = Some(CompleteFinalCaptureFacts {
                    observation: self.observation.take(),
                    native: self.native.take().unwrap(),
                    endpoints: endpoints.endpoints,
                    frontiers: endpoints.frontiers,
                    max_new_pages: self.max_new_pages,
                });
                progress.work += 1;
                progress.done = true;
                break;
            }
        }
        Ok(progress)
    }

    pub(crate) fn finish(mut self) -> Result<CompleteFinalCaptureFacts> {
        ensure!(
            !self.poisoned,
            "final observation requires restart after error"
        );
        self.result.take().context("final observation incomplete")
    }
}

#[cfg(test)]
mod tests;
