//! Bounded evacuation of sealed object-only chunks under exclusive admission.
//!
//! This deliberately uses the real durable-log copy/relocation primitives. A
//! copy is not a publication; only GCRL2 commits a same-version source redirect.
//! Any error poisons the controller, including uncertain commit outcomes. The
//! Store must recover committed redirects before constructing another instance.
//!
//! Source generations and CRC, copy bytes, and destination readback advance in
//! resumable ranges. Record lengths retain their checked u32 format limit.
//! Backend allocation/retirement metadata scans are synchronous and excluded
//! from any claim of bounded allocator latency. No original/copy body cache.

use super::super::copy_batch::{GcCopyBatch, PendingGcCopy, same_expected_source};
use super::super::object_table::MappedChunkScope;
use super::super::persist::{
    GcCopyCertificate, GcCopyContext, GcCopyScope, GcMixedRetirementCursor, GcObjectChunkRead,
    GcObjectChunkRef, GcObjectChunkScanCursor, GcObjectCopy, GcObjectRecordRef, GcObjectValidation,
    GcValidatedObject,
};
use super::super::{
    ObjectId, ObjectKind, ObjectTable, PersistentObjectDirectoryEntry,
    PersistentObjectRecordSource, TransactionRegionRuntime, TxDurableLog,
};
use crate::prelude::*;
use alloc::vec::Vec;

pub(crate) const COPY_INCREMENT: usize = 2048;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FaultPoint {
    AfterCopyIncrement,
    AfterDurableCommit,
}

#[cfg(test)]
std::thread_local! {
    static FAULT: core::cell::Cell<Option<FaultPoint>> = const { core::cell::Cell::new(None) };
}

/// Scoped to the synchronous test thread and reset even if setup fails or the
/// guard unwinds before reaching the requested boundary. No production hook.
#[cfg(test)]
pub(crate) struct CleanerFaultGuard;

#[cfg(test)]
impl Drop for CleanerFaultGuard {
    fn drop(&mut self) {
        FAULT.with(|fault| fault.set(None));
    }
}

#[cfg(test)]
fn arm_fault(point: FaultPoint) -> CleanerFaultGuard {
    FAULT.with(|fault| {
        assert!(fault.get().is_none(), "cleaner fault already armed");
        fault.set(Some(point));
    });
    CleanerFaultGuard
}

#[cfg(test)]
pub(crate) fn fail_after_next_relocation_commit_for_test() -> CleanerFaultGuard {
    arm_fault(FaultPoint::AfterDurableCommit)
}

#[cfg(test)]
pub(crate) fn fail_after_next_copy_increment_for_test() -> CleanerFaultGuard {
    arm_fault(FaultPoint::AfterCopyIncrement)
}

#[cfg(test)]
fn check_fault(point: FaultPoint) -> Result<()> {
    let fail = FAULT.with(|fault| {
        if fault.get() == Some(point) {
            fault.set(None);
            true
        } else {
            false
        }
    });
    ensure!(
        !fail,
        "injected cleaner failure at {point:?}; relocation replay required"
    );
    Ok(())
}

/// Per-call progress; copied objects count only after durable publication AND
/// resident source refresh. Staging, retries and rejected stale copies do not.
#[derive(Debug, Default)]
pub(crate) struct CleanerReport {
    pub(crate) work: usize,
    /// Bulk validation/copy/readback bytes; fixed scan headers are separate.
    pub(crate) bytes_processed: usize,
    pub(crate) copied_objects: u64,
    pub(crate) copied_bytes: u64,
    pub(crate) retained_oversize_chunks: u64,
    pub(crate) reclaimed_chunks: Vec<u32>,
    pub(crate) done: bool,
}

#[derive(Debug)]
enum Phase {
    Select,
    Preflight {
        chunk: GcObjectChunkRef,
        offset: u64,
    },
    Scan {
        chunk: GcObjectChunkRef,
        offset: u64,
    },
    ValidateSource {
        chunk: GcObjectChunkRef,
        next: u64,
        expected: PersistentObjectDirectoryEntry,
        validation: GcObjectValidation,
    },
    Allocate {
        chunk: GcObjectChunkRef,
        next: u64,
        expected: PersistentObjectDirectoryEntry,
        source: GcValidatedObject,
    },
    Copy {
        chunk: GcObjectChunkRef,
        next: u64,
        expected: PersistentObjectDirectoryEntry,
        copy: GcObjectCopy,
    },
    VerifyDestination {
        chunk: GcObjectChunkRef,
        next: u64,
        expected: PersistentObjectDirectoryEntry,
        copy: GcObjectCopy,
    },
    Finalize {
        chunk: GcObjectChunkRef,
        next: u64,
        expected: PersistentObjectDirectoryEntry,
        copy: GcObjectCopy,
    },
    Publish {
        chunk: GcObjectChunkRef,
        next: u64,
        expected: PersistentObjectDirectoryEntry,
        decision: GcCopyCertificate,
        source: GcValidatedObject,
        destination: GcValidatedObject,
        replacement: PersistentObjectRecordSource,
    },
    ReleaseCaches {
        chunk: GcObjectChunkRef,
        cursor: usize,
        referenced: bool,
    },
    Retire {
        chunk: GcObjectChunkRef,
        cursor: GcMixedRetirementCursor,
    },
    Done,
    Poisoned,
}

#[derive(Debug)]
pub(crate) struct MixedChunkCleaner {
    epoch: u64,
    chunks: GcObjectChunkScanCursor,
    phase: Phase,
    cleanup_scope: Option<MappedChunkScope>,
    pending: GcCopyBatch,
}

impl MixedChunkCleaner {
    /// A cleaner for a compacting cycle.
    #[cfg(test)]
    pub(crate) fn new(epoch: u64) -> Self {
        Self::for_reclamation(
            epoch,
            crate::runtime::transaction::TransactionGcReclamation::Compacting,
        )
    }

    /// A cleaner for a cycle of `reclamation`. It copies only when the cycle
    /// copies survivors (`addressing::survivor_proof`); otherwise it starts
    /// `Done`. Witnessed survivors keep their physical addresses: the
    /// whole-dead pass and control retirement reclaim chunks with no live
    /// record, and mixed survivors stay in place. In-place object homes
    /// (Undo/Redo logging) are never copied by this sliced cleaner: its
    /// certificates cover bytes that later in-place writes change. They move
    /// only in the single quiescent `PagedPostmark::InPlaceCompact` step.
    pub(crate) fn for_reclamation(
        epoch: u64,
        reclamation: crate::runtime::transaction::TransactionGcReclamation,
    ) -> Self {
        use crate::runtime::transaction::addressing::{SurvivorProof, survivor_proof};
        let copies = <super::super::SelectedLoggingScheme as super::super::LoggingScheme>::CERTIFIED_COPY_ALLOWED
            && matches!(
                survivor_proof::<super::super::SelectedAddressing>(reclamation),
                SurvivorProof::Copy
            );
        Self {
            epoch,
            chunks: GcObjectChunkScanCursor::default(),
            phase: if copies { Phase::Select } else { Phase::Done },
            cleanup_scope: None,
            pending: GcCopyBatch::default(),
        }
    }

    pub(crate) fn complete(&self) -> bool {
        matches!(self.phase, Phase::Done) && self.pending.is_empty()
    }
    pub(crate) fn requires_replay(&self) -> bool {
        matches!(self.phase, Phase::Poisoned)
    }

    /// The adapter invokes this only after completed liveness is DURABLE and
    /// local/global dead-directory cleanup has finished. `is_live` must read
    /// that authoritative protected view, returning errors for missing pages.
    ///
    /// Source records are immutable, sealed and scanned in full before any
    /// retirement. With actual exclusive admission and refreshed current slots,
    /// a second source scan can validate the same per-record retention proof
    /// without retaining a whole live/dead identity set.
    pub(crate) fn step(
        &mut self,
        log: &mut TxDurableLog,
        objects: &mut ObjectTable,
        runtime: &TransactionRegionRuntime,
        context: &mut GcCopyContext,
        work: usize,
        byte_budget: usize,
        is_live: &mut dyn FnMut(&mut TxDurableLog, u64) -> Result<bool>,
    ) -> Result<CleanerReport> {
        ensure!(
            !self.requires_replay(),
            "mixed cleaner requires relocation replay"
        );
        runtime.ensure_quiescent_cleaner_admission()?;
        let mut report = CleanerReport::default();
        // The fixed outer/inner prefix is 56 bytes. Small public slice budgets
        // still permit that constant-size header validation; bulk work uses
        // this explicit range limit instead of whole-record operations.
        let byte_budget = byte_budget.max(56);
        while report.work < work
            && byte_budget.saturating_sub(report.bytes_processed) >= 56
            && !self.complete()
        {
            // Leave Poisoned installed on EVERY error. In particular a failed
            // publish may already have reached durable commit, so it is unsafe
            // to reuse/delete its destination or continue source retirement.
            let phase = core::mem::replace(&mut self.phase, Phase::Poisoned);
            let remaining = work - report.work;
            let boundary = matches!(
                &phase,
                Phase::ReleaseCaches { .. } | Phase::Retire { .. } | Phase::Done
            );
            let other_scope = match &phase {
                Phase::Publish { decision, .. } => self
                    .pending
                    .needs_flush_for(GcCopyScope::of(decision.expected)),
                _ => false,
            };
            if !self.pending.is_empty() && (self.pending.is_full() || boundary || other_scope) {
                let committed = self.pending.publish(log, context, runtime, objects, || {
                    #[cfg(test)]
                    check_fault(FaultPoint::AfterDurableCommit)?;
                    Ok(())
                })?;
                report.copied_objects += u64::try_from(committed.len())?;
                report.copied_bytes += committed
                    .iter()
                    .map(|c| u64::from(c.replacement.len))
                    .sum::<u64>();
                report.work += 1;
                self.phase = phase;
                continue;
            }
            match phase {
                Phase::Select => {
                    let scan = log.next_gc_object_chunk(&mut self.chunks, remaining)?;
                    ensure!(
                        scan.work <= remaining,
                        "mixed chunk scan exceeded work budget"
                    );
                    report.work += scan.work;
                    self.phase = match scan.chunk {
                        Some(chunk) => {
                            ensure!(chunk.blocks > 0, "mixed cleaner requires a nonempty chunk");
                            self.cleanup_scope = Some(
                                log.gc_page_reader()?
                                    .with_region_view(chunk.region, |view| {
                                        MappedChunkScope::new(view, chunk)
                                    })?,
                            );
                            Phase::Preflight { chunk, offset: 0 }
                        }
                        None if scan.done => Phase::Done,
                        None => {
                            ensure!(scan.work > 0, "mixed chunk scan made no progress");
                            Phase::Select
                        }
                    };
                }
                Phase::Preflight { chunk, offset } => {
                    let record = log.gc_object_chunk_record(chunk, offset)?;
                    report.work += 1;
                    self.phase = match record {
                        GcObjectChunkRead::Record { next_offset, .. } => {
                            ensure!(next_offset > offset, "mixed chunk record cursor regressed");
                            Phase::Preflight {
                                chunk,
                                offset: next_offset,
                            }
                        }
                        GcObjectChunkRead::End => Phase::Scan { chunk, offset: 0 },
                        GcObjectChunkRead::RetainChunk { oversize } => {
                            report.retained_oversize_chunks += u64::from(oversize);
                            Phase::Select
                        }
                    };
                }
                Phase::Scan { chunk, offset } => {
                    let record = log.gc_object_chunk_record(chunk, offset)?;
                    report.work += 1;
                    self.phase = match record {
                        GcObjectChunkRead::Record {
                            extent,
                            next_offset,
                        } => {
                            let reference = extent.address();
                            ensure!(next_offset > offset, "mixed chunk record cursor regressed");
                            if is_live(log, reference.object)? {
                                let expected = runtime
                                    .persistent_object_directory_entry(ObjectId {
                                        object_index: reference.object,
                                    })?
                                    .context(
                                        "live cleaner object missing from authoritative directory",
                                    )?;
                                if entry_names_record(
                                    &expected,
                                    reference,
                                    self.cleanup_scope
                                        .as_ref()
                                        .context("cleaner chunk scope missing")?,
                                )? {
                                    Phase::ValidateSource {
                                        chunk,
                                        next: next_offset,
                                        expected,
                                        validation: GcObjectValidation::from_extent(extent)?,
                                    }
                                } else {
                                    // This immutable version is superseded by a
                                    // durable authoritative record elsewhere.
                                    Phase::Scan {
                                        chunk,
                                        offset: next_offset,
                                    }
                                }
                            } else {
                                Phase::Scan {
                                    chunk,
                                    offset: next_offset,
                                }
                            }
                        }
                        GcObjectChunkRead::End => Phase::ReleaseCaches {
                            chunk,
                            cursor: 0,
                            referenced: false,
                        },
                        GcObjectChunkRead::RetainChunk { oversize } => {
                            report.retained_oversize_chunks += u64::from(oversize);
                            Phase::Select
                        }
                    };
                }
                Phase::ValidateSource {
                    chunk,
                    next,
                    expected,
                    mut validation,
                } => {
                    let progress = log.validate_gc_object_step(
                        &mut validation,
                        (byte_budget - report.bytes_processed).min(COPY_INCREMENT),
                        1,
                    )?;
                    report.work += 1;
                    report.bytes_processed += progress.bytes;
                    self.phase = if progress.done {
                        let source = validation.finish()?;
                        let kind = match expected.kind {
                            ObjectKind::Struct => 6,
                            ObjectKind::Array => 7,
                            _ => bail!("cleaner selected nonpersistent kind"),
                        };
                        ensure!(
                            source.kind() == kind,
                            "cleaner source/resident kind mismatch"
                        );
                        context.prepare_source(source.reference(), kind)?;
                        Phase::Allocate {
                            chunk,
                            next,
                            expected,
                            source,
                        }
                    } else {
                        Phase::ValidateSource {
                            chunk,
                            next,
                            expected,
                            validation,
                        }
                    };
                }
                Phase::Allocate {
                    chunk,
                    next,
                    expected,
                    source,
                } => {
                    let copy = log.begin_gc_object_copy(source)?;
                    report.work += 1;
                    self.phase = Phase::Copy {
                        chunk,
                        next,
                        expected,
                        copy,
                    };
                }
                Phase::Copy {
                    chunk,
                    next,
                    expected,
                    mut copy,
                } => {
                    let before = copy.written;
                    let done = log.gc_copy_object_step(
                        &mut copy,
                        (byte_budget - report.bytes_processed).min(COPY_INCREMENT),
                    )?;
                    #[cfg(test)]
                    check_fault(FaultPoint::AfterCopyIncrement)?;
                    ensure!(
                        copy.written >= before && copy.written - before <= COPY_INCREMENT,
                        "mixed cleaner copy exceeded range bound"
                    );
                    ensure!(
                        done || copy.written > before,
                        "mixed cleaner copy made no progress"
                    );
                    report.work += 1;
                    report.bytes_processed += copy.written - before;
                    self.phase = if done {
                        Phase::VerifyDestination {
                            chunk,
                            next,
                            expected,
                            copy,
                        }
                    } else {
                        Phase::Copy {
                            chunk,
                            next,
                            expected,
                            copy,
                        }
                    };
                }
                Phase::VerifyDestination {
                    chunk,
                    next,
                    expected,
                    mut copy,
                } => {
                    let progress = log.verify_gc_copy_step(
                        &mut copy,
                        (byte_budget - report.bytes_processed).min(COPY_INCREMENT),
                        1,
                    )?;
                    report.work += 1;
                    report.bytes_processed += progress.bytes;
                    self.phase = if progress.done {
                        Phase::Finalize {
                            chunk,
                            next,
                            expected,
                            copy,
                        }
                    } else {
                        Phase::VerifyDestination {
                            chunk,
                            next,
                            expected,
                            copy,
                        }
                    };
                }
                Phase::Finalize {
                    chunk,
                    next,
                    expected,
                    mut copy,
                } => {
                    let (destination, replacement) = log.finish_gc_object_copy(&mut copy)?;
                    let reference = destination.reference();
                    let source = copy.source_proof().clone();
                    let kind = source.kind();
                    let provenance = context.prepare_source(copy.source, kind)?;
                    let serial = self
                        .pending
                        .next_serial(context, GcCopyScope::of(copy.source))?;
                    let decision = GcCopyCertificate {
                        serial,
                        epoch: self.epoch,
                        predecessor_serial: provenance.predecessor_serial,
                        kind,
                        origin: provenance.origin,
                        expected: copy.source,
                        replacement: reference,
                    };
                    decision.validate()?;
                    report.work += 1;
                    self.phase = Phase::Publish {
                        chunk,
                        next,
                        expected,
                        decision,
                        source,
                        destination,
                        replacement,
                    };
                }
                Phase::Publish {
                    chunk,
                    next,
                    expected,
                    decision,
                    source,
                    destination,
                    replacement,
                } => {
                    // Exclusive admission spans this check, durable publication,
                    // and map installation. There is no online CAS claim.
                    let current = runtime
                        .persistent_object_directory_entry(expected.object_id)?
                        .context("cleaner expected source disappeared before publication")?;
                    ensure!(
                        same_expected_source(&current, &expected),
                        "cleaner expected source changed before durable publication"
                    );
                    self.pending.stage(PendingGcCopy {
                        expected,
                        certificate: decision,
                        source,
                        destination,
                        replacement,
                    })?;
                    report.work += 1;
                    self.phase = Phase::Scan {
                        chunk,
                        offset: next,
                    };
                }
                Phase::ReleaseCaches {
                    chunk,
                    mut cursor,
                    referenced,
                } => {
                    let released = objects.discard_obsolete_chunk_records_step(
                        &mut cursor,
                        remaining,
                        self.cleanup_scope
                            .as_ref()
                            .context("cleaner chunk scope missing")?,
                    )?;
                    ensure!(
                        released.work <= remaining,
                        "cache release exceeded work budget"
                    );
                    report.work += released.work;
                    let referenced = referenced || released.referenced != 0;
                    self.phase = if released.done {
                        if referenced {
                            Phase::Select
                        } else {
                            Phase::Retire {
                                chunk,
                                cursor: GcMixedRetirementCursor::new(chunk),
                            }
                        }
                    } else {
                        ensure!(released.work > 0, "cache release made no progress");
                        Phase::ReleaseCaches {
                            chunk,
                            cursor,
                            referenced,
                        }
                    };
                }
                Phase::Retire { chunk, mut cursor } => {
                    let retired = log.retire_mixed_object_chunk_step(
                        &mut cursor,
                        remaining,
                        &mut |extent| {
                            let reference = extent.address();
                            // Errors retain/abort, never become "no pin".
                            // Each record already passed completed-live proof
                            // and conditional relocation (or supersession).
                            let current = runtime.persistent_object_directory_entry(ObjectId {
                                object_index: reference.object,
                            })?;
                            current.map_or(Ok(false), |entry| {
                                entry_names_record(
                                    &entry,
                                    reference,
                                    self.cleanup_scope
                                        .as_ref()
                                        .context("cleaner chunk scope missing")?,
                                )
                            })
                        },
                    )?;
                    ensure!(
                        retired.work <= remaining,
                        "mixed retirement exceeded work budget"
                    );
                    report.work += retired.work;
                    if retired.retired {
                        report.reclaimed_chunks.push(chunk.chunk);
                    }
                    self.phase = if retired.done {
                        Phase::Select
                    } else {
                        ensure!(retired.work > 0, "mixed retirement made no progress");
                        Phase::Retire { chunk, cursor }
                    };
                }
                Phase::Done => self.phase = Phase::Done,
                Phase::Poisoned => bail!("mixed cleaner requires relocation replay"),
            }
        }
        report.done = self.complete();
        Ok(report)
    }
}

fn entry_names_record(
    entry: &PersistentObjectDirectoryEntry,
    reference: GcObjectRecordRef,
    scope: &MappedChunkScope,
) -> Result<bool> {
    if entry.object_id.object_index != reference.object
        || entry.record_version != reference.version
        || entry.type_layout_id != reference.layout
    {
        return Ok(false);
    }
    let source = entry
        .record_source
        .as_ref()
        .context("authoritative cleaner object has no source")?;
    scope.names_record(source, reference)
}

#[cfg(all(test, target_os = "linux"))]
#[path = "cleaner/multi_region_tests.rs"]
mod multi_region_tests;
