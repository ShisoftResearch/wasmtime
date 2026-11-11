use super::*;
use crate::runtime::transaction::persist::GcSmallCopyBatch;
use alloc::collections::VecDeque;

const MAX_SMALL_RECORD: usize = 1024;

#[derive(Debug, Default)]
pub(super) struct SmallCopies {
    inputs: VecDeque<(PersistentObjectDirectoryEntry, GcValidatedObject)>,
    payload: Vec<u8>,
    raw: Option<GcSmallCopyBatch>,
    closed: VecDeque<(GcValidatedObject, PersistentObjectRecordSource)>,
    deferred: Option<CopyPhase>,
}

pub(super) enum SmallCopyStep {
    More,
    Verified {
        expected: PersistentObjectDirectoryEntry,
        source: GcValidatedObject,
        destination: GcValidatedObject,
        replacement: PersistentObjectRecordSource,
    },
    Resume(CopyPhase),
}

impl SmallCopies {
    pub(super) fn eligible(source: &GcValidatedObject, bytes: usize) -> bool {
        source.reference().len as usize <= bytes.min(MAX_SMALL_RECORD)
    }

    pub(super) fn before_phase(&mut self, phase: CopyPhase, bytes: usize) -> CopyPhase {
        let Some((_, first)) = self.inputs.front() else {
            return phase;
        };
        if self.is_draining() {
            return phase;
        }
        let drain = match &phase {
            CopyPhase::Allocate { source, .. } => {
                !Self::eligible(source, bytes)
                    || self.inputs.len() == GcSmallCopyBatch::MAX_RECORDS
                    || self.payload.len() + source.reference().len as usize > MAX_GC_COPY_INCREMENT
                    || GcCopyScope::of(first.reference()) != GcCopyScope::of(source.reference())
            }
            CopyPhase::Reuse { .. } | CopyPhase::Check { .. } => true,
            _ => false,
        };
        if drain {
            self.deferred = Some(phase);
            CopyPhase::SmallCopies
        } else {
            phase
        }
    }

    pub(super) fn buffer(
        &mut self,
        log: &TxDurableLog,
        expected: PersistentObjectDirectoryEntry,
        source: GcValidatedObject,
    ) -> Result<()> {
        log.buffer_small_gc_copy(&source, &mut self.payload)?;
        self.inputs.push_back((expected, source));
        Ok(())
    }

    pub(super) fn is_draining(&self) -> bool {
        self.deferred.is_some()
    }

    pub(super) fn needs_publication_before_reserve(&self, pending: &GcCopyBatch) -> bool {
        if self.raw.is_some() || !self.closed.is_empty() {
            return false;
        }
        self.inputs.front().is_some_and(|(_, source)| {
            !pending.can_stage_group(GcCopyScope::of(source.reference()), self.inputs.len())
        })
    }

    pub(super) fn step(
        &mut self,
        log: &mut TxDurableLog,
        bytes: usize,
        progress: &mut CopyPreparationProgress,
    ) -> Result<SmallCopyStep> {
        if let Some((destination, replacement)) = self.closed.pop_front() {
            let (expected, source) = self
                .inputs
                .pop_front()
                .context("raw copy batch input missing")?;
            return Ok(SmallCopyStep::Verified {
                expected,
                source,
                destination,
                replacement,
            });
        }
        if self.inputs.is_empty() {
            let phase = self
                .deferred
                .take()
                .context("raw copy batch continuation missing")?;
            return Ok(SmallCopyStep::Resume(phase));
        }
        if self.raw.is_none() {
            let sources = self
                .inputs
                .iter()
                .map(|(_, source)| source.reference())
                .collect();
            self.raw = Some(GcSmallCopyBatch::new(
                sources,
                core::mem::take(&mut self.payload),
            )?);
        }
        let copied = log.gc_small_copy_step(self.raw.as_mut().unwrap(), bytes)?;
        progress.bytes = copied.bytes;
        if let Some(completed) = copied.completed {
            ensure!(
                completed.len() == self.inputs.len(),
                "raw copy batch result count mismatch"
            );
            self.closed = completed.into();
            self.raw = None;
        }
        Ok(SmallCopyStep::More)
    }
}
