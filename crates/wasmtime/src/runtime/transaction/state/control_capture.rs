//! Exhaustive preparation of the flat committed copy evidence for a control
//! capture. This is not a serialized object lookup table, snapshot-completeness
//! authority for other record classes, or permission to trim application logs.
//!
//! Enumerate the authoritative resident table after completed liveness cleanup,
//! including host/bridge survivors and post-birth objects. Unlike the mixed
//! chunk cleaner, this includes writable tails, mixed chunks and prior copies.
//! A survivor still at its ordinary publication gets the proof
//! `addressing::survivor_proof` names for the cycle: a raw copy, readback and
//! committed GCRL2 record (object table, compacting cycles), or a GCIP1 witness
//! where it lies, committed by the main seal without moving bytes or
//! publishing a standalone copy LP (offsets; object table, NonMoving cycles).
//! An already certified current source is ranged-validated and carries
//! its exact committed certificate forward, without allocation or publication.
//! Copy writes scale with sources that still need certification; validation
//! reads and the complete flat proof batch still scale with live objects.
//! Initialization uses the shared cooperative provenance/bootstrap capture.
//! RAM grows with metadata; moving selected validation and native allocation
//! retain their explicit synchronous limitations.

use super::*;
use crate::runtime::transaction::copy_batch::{
    GcCopyBatch, PendingGcCopy, same_expected_source as same_source,
};
use crate::runtime::transaction::object_table::MappedChunkScope;
use crate::runtime::transaction::persist::{
    ControlInitializationCursor, ControlInitializationOwners, GcCopyCertificate, GcCopyContext,
    GcCopyScope, GcObjectChunkRef, GcObjectCopy, GcObjectRecordRef, GcObjectValidation,
    GcPageReader, GcValidatedObject, InitializedControlCapture, MAX_GC_COPY_INCREMENT,
};
use crate::runtime::transaction::{Addressing, SelectedAddressing};
use crate::runtime::vm::block_region::{CaptureBarrier, PreparationExclusion};

/// The seal carries each survivor's physical version-chain members (offsets).
const CHAIN_MEMBERS: bool = <SelectedAddressing as Addressing>::GC_CHAIN_MEMBERS;

mod finalization;
mod metadata;
#[cfg(feature = "transaction-gc-offset-moving")]
pub(crate) mod moving;
mod small_copy;
pub(super) use finalization::FinalControlCapture;

#[derive(Debug)]
pub(super) enum ControlCaptureCycle {
    Initializing(ControlInitializationCursor),
    Preparing(PreparedControlCapture),
    Finalizing(FinalControlCapture),
}
impl ControlCaptureCycle {
    pub(super) fn is_finalizing(&self) -> bool {
        matches!(self, Self::Finalizing(_))
    }
    pub(super) fn preparing_mut(&mut self) -> Result<&mut PreparedControlCapture> {
        match self {
            Self::Preparing(p) => Ok(p),
            _ => bail!("control preparation already finalized"),
        }
    }
}

#[derive(Debug)]
enum CopyPhase {
    Select,
    Validate {
        expected: PersistentObjectDirectoryEntry,
        validation: GcObjectValidation,
    },
    Reuse {
        expected: PersistentObjectDirectoryEntry,
        certificate: GcCopyCertificate,
    },
    Allocate {
        expected: PersistentObjectDirectoryEntry,
        source: GcValidatedObject,
    },
    Copy {
        expected: PersistentObjectDirectoryEntry,
        copy: GcObjectCopy,
    },
    Verify {
        expected: PersistentObjectDirectoryEntry,
        copy: GcObjectCopy,
    },
    Finish {
        expected: PersistentObjectDirectoryEntry,
        copy: GcObjectCopy,
    },
    SmallCopies,
    Publish {
        expected: PersistentObjectDirectoryEntry,
        certificate: GcCopyCertificate,
        source: GcValidatedObject,
        destination: GcValidatedObject,
        replacement: PersistentObjectRecordSource,
    },
    Check {
        after: Option<ObjectId>,
        ordinal: usize,
    },
    Ready,
    Poisoned,
}

/// Construction requires a real runtime session and native exclusion. Field
/// order is intentional: all raw-copy reservations drop before exclusion and
/// its owned runtime session. An uncertain operation poisons this preparation;
/// the existing maintenance replay must reconcile durable copies before retry.
#[derive(Debug)]
pub(super) struct PreparedControlCapture {
    phase: CopyPhase,
    context: Option<GcCopyContext>,
    initialization_owners: Option<ControlInitializationOwners>,
    certificates: Vec<GcCopyCertificate>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moving_sources:
        BTreeMap<(u64, u32), crate::runtime::transaction::persist::direct_move::DirectMoveRecord>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moving: Vec<crate::runtime::transaction::persist::direct_move::DirectMoveRecord>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    survivor_refs: BTreeMap<u64, GcObjectRecordRef>,
    in_place_serials: BTreeMap<GcCopyScope, u64>,
    pending: GcCopyBatch,
    small: small_copy::SmallCopies,
    after: Option<ObjectId>,
    epoch: u64,
    /// This cycle witnesses survivors where they lie instead of copying them
    /// (`SurvivorProof::Witness`); it then never copies, and reuses a
    /// committed witness. A copying cycle copies a survivor whose current
    /// certificate is a witness: compaction moves every survivor.
    witness: bool,
    preparation: PreparationExclusion,
}

#[derive(Debug, Default)]
pub(super) struct CopyPreparationProgress {
    pub(super) bytes: usize,
    pub(super) copied_objects: u64,
    pub(super) copied_bytes: u64,
    pub(super) reused_certificates: u64,
    pub(super) witnessed_objects: u64,
    pub(super) metadata_entries: u64,
    pub(super) ready: bool,
}

impl PreparedControlCapture {
    pub(super) fn context_mut(&mut self) -> &mut GcCopyContext {
        self.context.as_mut().expect("active control copy context")
    }
    pub(super) fn context_ref(&self) -> &GcCopyContext {
        self.context.as_ref().expect("active control copy context")
    }
    /// Synchronous callers and fixtures drain the SAME complete initializer.
    pub(super) fn begin(
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
        epoch: u64,
    ) -> Result<Self> {
        ensure!(epoch > 0, "control copy preparation needs a GC epoch");
        let mut initializing = ControlInitializationCursor::begin(log, runtime, permit)?;
        while !initializing
            .step(
                permit,
                durable_gc::ReadBudget {
                    bytes: u64::MAX,
                    work: u64::MAX,
                },
            )?
            .done
        {}
        Ok(Self::from_initialized(
            initializing.finish(log, permit)?,
            epoch,
        ))
    }
    /// A preparation for a compacting cycle (the proof the addressing gives
    /// such a cycle: copies for the object table, witnesses for offsets).
    pub(super) fn from_initialized(initialized: InitializedControlCapture, epoch: u64) -> Self {
        Self::for_reclamation(
            initialized,
            epoch,
            crate::runtime::transaction::TransactionGcReclamation::Compacting,
        )
    }

    /// A preparation for a cycle of `reclamation`.
    pub(super) fn for_reclamation(
        initialized: InitializedControlCapture,
        epoch: u64,
        reclamation: crate::runtime::transaction::TransactionGcReclamation,
    ) -> Self {
        let witness = matches!(
            crate::runtime::transaction::addressing::survivor_proof::<SelectedAddressing>(
                reclamation
            ),
            crate::runtime::transaction::addressing::SurvivorProof::Witness
        );
        Self {
            phase: CopyPhase::Select,
            context: Some(initialized.context),
            initialization_owners: Some(initialized.owners),
            certificates: Vec::new(),
            #[cfg(feature = "transaction-gc-offset-moving")]
            moving_sources: initialized.moving_sources,
            #[cfg(feature = "transaction-gc-offset-moving")]
            moving: Vec::new(),
            #[cfg(feature = "transaction-gc-offset-moving")]
            survivor_refs: BTreeMap::new(),
            in_place_serials: BTreeMap::new(),
            pending: GcCopyBatch::default(),
            small: small_copy::SmallCopies::default(),
            after: None,
            epoch,
            witness,
            preparation: initialized.preparation,
        }
    }

    /// Exactly one preparation transition. Only bulk source/copy/readback bytes
    /// obey this byte budget; fixed headers and synchronous metadata operations
    /// are separate. No total working-buffer limit or spill protocol is assumed.
    pub(super) fn step(
        &mut self,
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        objects: &mut ObjectTable,
        byte_budget: usize,
    ) -> Result<CopyPreparationProgress> {
        self.preparation.validate()?;
        ensure!(
            byte_budget >= 56,
            "control copy needs fixed validation budget"
        );
        let bytes = byte_budget.min(MAX_GC_COPY_INCREMENT);
        let phase = core::mem::replace(&mut self.phase, CopyPhase::Poisoned);
        let mut progress = CopyPreparationProgress::default();
        let phase = if self.witness {
            phase
        } else {
            self.small.before_phase(phase, bytes)
        };
        let boundary = matches!(
            &phase,
            CopyPhase::Reuse { .. } | CopyPhase::Check { .. } | CopyPhase::Ready
        );
        let other_scope = match &phase {
            CopyPhase::Publish { certificate, .. } => self
                .pending
                .needs_flush_for(GcCopyScope::of(certificate.expected)),
            _ => false,
        };
        let reserve_batch = !self.witness
            && matches!(&phase, CopyPhase::SmallCopies)
            && self.small.needs_publication_before_reserve(&self.pending);
        if !self.pending.is_empty()
            && (self.pending.is_full() || boundary || other_scope || reserve_batch)
        {
            let committed = self.pending.publish(
                log,
                self.context.as_mut().unwrap(),
                runtime,
                objects,
                || Ok(()),
            )?;
            progress.copied_objects = u64::try_from(committed.len())?;
            progress.copied_bytes = committed.iter().map(|c| u64::from(c.replacement.len)).sum();
            self.certificates.extend(committed);
            self.phase = phase;
            self.preparation.validate()?;
            return Ok(progress);
        }
        self.phase = match phase {
            CopyPhase::Select => {
                if let Some((id, entry)) =
                    runtime.next_persistent_directory_candidate(self.after)?
                {
                    let expected = entry.context("control survivor has no resident metadata")?;
                    ensure!(expected.object_id == id, "control resident key mismatch");
                    let extent = log.describe_gc_resident_object_extent(&expected)?;
                    check_resident_source(&log.gc_page_reader()?, &expected, extent.address())?;
                    progress.metadata_entries = 1;
                    CopyPhase::Validate {
                        expected,
                        validation: GcObjectValidation::from_extent(extent)?,
                    }
                } else {
                    CopyPhase::Check {
                        after: None,
                        ordinal: 0,
                    }
                }
            }
            CopyPhase::Validate {
                expected,
                mut validation,
            } => {
                let p = log.validate_gc_object_step(&mut validation, bytes, 1)?;
                progress.bytes = p.bytes;
                if p.done {
                    let source = validation.finish()?;
                    ensure!(
                        source.kind() == object_kind(expected.kind)?,
                        "control source kind mismatch"
                    );
                    #[cfg(feature = "transaction-gc-offset-moving")]
                    {
                        self.survivor_refs
                            .insert(source.reference().object, source.reference());
                        if let Some(mut record) = self
                            .moving_sources
                            .get(&(source.reference().object, source.reference().version))
                            .copied()
                        {
                            ensure!(
                                record.replacement == source.reference()
                                    && record.kind == source.kind(),
                                "moving survivor differs from selected authority"
                            );
                            check_resident_source(
                                &log.gc_page_reader()?,
                                &expected,
                                record.replacement,
                            )?;
                            let current = runtime
                                .persistent_object_directory_entry(expected.object_id)?
                                .context("moving survivor disappeared")?;
                            ensure!(
                                same_source(&current, &expected),
                                "moving survivor changed before reuse"
                            );
                            objects.install_persistent_object_directory_entry(current)?;
                            ensure!(record.roles & crate::runtime::transaction::persist::direct_move::MOVE_CURRENT != 0,
                                "online current source has only detached E authority");
                            // This normal capture follows finalized tracing. E
                            // membership is not silently propagated into a new
                            // checkpoint without its exact rebind context.
                            record.roles =
                                crate::runtime::transaction::persist::direct_move::MOVE_CURRENT;
                            self.moving.push(record);
                            self.after = Some(expected.object_id);
                            progress.reused_certificates = 1;
                            progress.metadata_entries = 1;
                            self.phase = CopyPhase::Select;
                            self.preparation.validate()?;
                            return Ok(progress);
                        }
                    }
                    self.context
                        .as_mut()
                        .unwrap()
                        .prepare_source(source.reference(), source.kind())?;
                    // A copying cycle does not carry a witness forward: it
                    // copies that survivor, with the witness as predecessor.
                    if let Some(certificate) = self
                        .context
                        .as_ref()
                        .unwrap()
                        .committed_current_copy(source.reference(), source.kind())?
                        .filter(|certificate| self.witness || !certificate.is_witness())
                    {
                        CopyPhase::Reuse {
                            expected,
                            certificate,
                        }
                    } else {
                        CopyPhase::Allocate { expected, source }
                    }
                } else {
                    CopyPhase::Validate {
                        expected,
                        validation,
                    }
                }
            }
            CopyPhase::Reuse {
                expected,
                certificate,
            } => {
                let current = runtime
                    .persistent_object_directory_entry(expected.object_id)?
                    .context("control certified source disappeared before reuse")?;
                ensure!(
                    same_source(&current, &expected),
                    "control certified source changed before reuse"
                );
                // Preserve local aliases while refreshing any stale lazy slot.
                // No new serial, epoch, origin, destination, or LP is minted.
                objects.install_persistent_object_directory_entry(current)?;
                self.after = Some(expected.object_id);
                self.certificates.push(certificate);
                progress.reused_certificates = 1;
                progress.metadata_entries = 1;
                CopyPhase::Select
            }
            CopyPhase::Allocate { expected, source } => {
                if !self.witness {
                    if small_copy::SmallCopies::eligible(&source, bytes) {
                        self.after = Some(expected.object_id);
                        progress.bytes = source.reference().len as usize;
                        self.small.buffer(log, expected, source)?;
                        progress.metadata_entries = 1;
                        CopyPhase::Select
                    } else {
                        CopyPhase::Copy {
                            expected,
                            copy: log.begin_gc_object_copy(source)?,
                        }
                    }
                } else {
                    // The seal, not a synthetic GC LP, commits this proposed
                    // in-place witness. Do not admit it into committed context.
                    let scope = GcCopyScope::of(source.reference());
                    let serial = self
                        .in_place_serials
                        .get(&scope)
                        .copied()
                        .unwrap_or_else(|| self.context.as_ref().unwrap().max_serial(scope))
                        .checked_add(1)
                        .context("in-place witness serial exhausted")?;
                    let witness =
                        crate::runtime::transaction::direct_gc::InPlaceSurvivorWitness::prepare(
                            self.context.as_mut().unwrap(),
                            &source,
                            serial,
                            self.epoch,
                        )?;
                    check_resident_source(&log.gc_page_reader()?, &expected, source.reference())?;
                    self.in_place_serials.insert(scope, serial);
                    self.certificates.push(witness.into_control_carrier());
                    self.after = Some(expected.object_id);
                    progress.witnessed_objects = 1;
                    progress.metadata_entries = 1;
                    CopyPhase::Select
                }
            }
            CopyPhase::Copy { expected, mut copy } => {
                let before = copy.written;
                let done = log.gc_copy_object_step(&mut copy, bytes)?;
                progress.bytes = copy
                    .written
                    .checked_sub(before)
                    .context("control copy regressed")?;
                ensure!(
                    progress.bytes <= bytes && (done || progress.bytes > 0),
                    "control copy made invalid progress"
                );
                if done {
                    CopyPhase::Verify { expected, copy }
                } else {
                    CopyPhase::Copy { expected, copy }
                }
            }
            CopyPhase::Verify { expected, mut copy } => {
                let p = log.verify_gc_copy_step(&mut copy, bytes, 1)?;
                progress.bytes = p.bytes;
                if p.done {
                    CopyPhase::Finish { expected, copy }
                } else {
                    CopyPhase::Verify { expected, copy }
                }
            }
            CopyPhase::Finish { expected, mut copy } => {
                let (destination, replacement) = log.finish_gc_object_copy(&mut copy)?;
                let source = copy.source_proof().clone();
                self.prepare_copy_publication(expected, source, destination, replacement)?
            }
            CopyPhase::SmallCopies => match self.small.step(log, bytes, &mut progress)? {
                small_copy::SmallCopyStep::More => CopyPhase::SmallCopies,
                small_copy::SmallCopyStep::Verified {
                    expected,
                    source,
                    destination,
                    replacement,
                } => self.prepare_copy_publication(expected, source, destination, replacement)?,
                small_copy::SmallCopyStep::Resume(phase) => phase,
            },
            CopyPhase::Publish {
                expected,
                certificate,
                source,
                destination,
                replacement,
            } => {
                let current = runtime
                    .persistent_object_directory_entry(expected.object_id)?
                    .context("control source disappeared before publication")?;
                ensure!(
                    same_source(&current, &expected),
                    "control source changed before publication"
                );
                self.pending.stage(PendingGcCopy {
                    expected: expected.clone(),
                    certificate,
                    source,
                    destination,
                    replacement,
                })?;
                self.after = Some(expected.object_id);
                if !self.witness && self.small.is_draining() {
                    self.phase = CopyPhase::SmallCopies;
                    self.preparation.validate()?;
                    return Ok(progress);
                }
                CopyPhase::Select
            }
            CopyPhase::Check { after, ordinal } => {
                if let Some((id, entry)) = runtime.next_persistent_directory_candidate(after)? {
                    #[cfg(feature = "transaction-gc-offset-moving")]
                    let reference = *self
                        .survivor_refs
                        .get(&id.object_index)
                        .context("control inventory has an unproved survivor")?;
                    #[cfg(not(feature = "transaction-gc-offset-moving"))]
                    let certificate = self
                        .certificates
                        .get(ordinal)
                        .context("control final inventory has an uncopied survivor")?;
                    #[cfg(not(feature = "transaction-gc-offset-moving"))]
                    let reference = certificate.replacement;
                    ensure!(
                        id.object_index == reference.object,
                        "control survivor inventory changed"
                    );
                    check_resident_source(
                        &log.gc_page_reader()?,
                        &entry.context("control survivor disappeared")?,
                        reference,
                    )?;
                    progress.metadata_entries = 1;
                    CopyPhase::Check {
                        after: Some(id),
                        ordinal: ordinal
                            .checked_add(1)
                            .context("control survivor count overflow")?,
                    }
                } else {
                    ensure!(
                        ordinal
                            == self.certificates.len() + {
                                #[cfg(feature = "transaction-gc-offset-moving")]
                                {
                                    self.moving.len()
                                }
                                #[cfg(not(feature = "transaction-gc-offset-moving"))]
                                {
                                    0
                                }
                            },
                        "control copied survivor disappeared"
                    );
                    progress.ready = true;
                    CopyPhase::Ready
                }
            }
            CopyPhase::Ready => {
                progress.ready = true;
                CopyPhase::Ready
            }
            CopyPhase::Poisoned => bail!("control preparation requires maintenance replay"),
        };
        self.preparation.validate()?;
        Ok(progress)
    }

    fn prepare_copy_publication(
        &mut self,
        expected: PersistentObjectDirectoryEntry,
        source: GcValidatedObject,
        destination: GcValidatedObject,
        replacement: PersistentObjectRecordSource,
    ) -> Result<CopyPhase> {
        let provenance = self
            .context
            .as_mut()
            .unwrap()
            .prepare_source(source.reference(), source.kind())?;
        let certificate = GcCopyCertificate {
            serial: self.pending.next_serial(
                self.context.as_ref().unwrap(),
                GcCopyScope::of(source.reference()),
            )?,
            epoch: self.epoch,
            predecessor_serial: provenance.predecessor_serial,
            kind: source.kind(),
            origin: provenance.origin,
            expected: source.reference(),
            replacement: destination.reference(),
        };
        certificate.validate()?;
        Ok(CopyPhase::Publish {
            expected,
            certificate,
            source,
            destination,
            replacement,
        })
    }

    fn take_retired_owners(&mut self) -> ControlPreparationOwners {
        debug_assert!(matches!(self.phase, CopyPhase::Poisoned));
        ControlPreparationOwners {
            context: self.context.take(),
            initialization: self.initialization_owners.take(),
            #[cfg(feature = "transaction-gc-offset-moving")]
            moving_sources: core::mem::take(&mut self.moving_sources),
            #[cfg(feature = "transaction-gc-offset-moving")]
            survivor_refs: core::mem::take(&mut self.survivor_refs),
            in_place_serials: core::mem::take(&mut self.in_place_serials),
        }
    }

    /// Consume the preparation only after complete resident reconciliation.
    /// Transfer revokes ordinary writer grants without an exclusion gap. The
    /// returned flat proofs still need all other classes captured under barrier.
    pub(super) fn into_captured_objects(
        &mut self,
        permit: &region_runtime::PersistentGcRegionPermit,
    ) -> Result<(CaptureBarrier<'static>, Vec<GcCopyCertificate>)> {
        ensure!(
            matches!(self.phase, CopyPhase::Ready) && self.pending.is_empty(),
            "control objects not completely prepared"
        );
        // The transfer borrows preparation: a rejected transfer retains the
        // original exclusion and all evidence, rather than dropping it.
        let barrier = self.preparation.into_capture(permit)?;
        self.phase = CopyPhase::Poisoned;
        Ok((barrier, core::mem::take(&mut self.certificates)))
    }
}

/// Inactive provenance scratch. Every ordered-map removal is one work unit;
/// the opaque immutable selection owners transfer to an explicitly timed release.
#[derive(Debug)]
struct ControlPreparationOwners {
    context: Option<GcCopyContext>,
    initialization: Option<ControlInitializationOwners>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moving_sources: BTreeMap<(u64, u32), persist::direct_move::DirectMoveRecord>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    survivor_refs: BTreeMap<u64, GcObjectRecordRef>,
    in_place_serials: BTreeMap<GcCopyScope, u64>,
}
impl ControlPreparationOwners {
    fn discard_one(&mut self) -> bool {
        if let Some(context) = self.context.as_mut() {
            if context.discard_one() {
                return true;
            }
            self.context = None;
            return true;
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        if self.moving_sources.pop_first().is_some() || self.survivor_refs.pop_first().is_some() {
            return true;
        }
        if self.in_place_serials.pop_first().is_some() {
            return true;
        }
        false
    }
}

fn object_kind(kind: ObjectKind) -> Result<u32> {
    match kind {
        ObjectKind::Struct => Ok(6),
        ObjectKind::Array => Ok(7),
        _ => bail!("control capture selected nonpersistent object kind"),
    }
}

fn check_resident_source(
    reader: &GcPageReader,
    expected: &PersistentObjectDirectoryEntry,
    reference: GcObjectRecordRef,
) -> Result<()> {
    ensure!(
        expected.object_id.object_index == reference.object
            && expected.record_version == reference.version
            && expected.type_layout_id == reference.layout,
        "control source semantic identity mismatch"
    );
    let source = expected
        .record_source
        .as_ref()
        .context("control survivor source absent")?;
    reader.with_region_view(reference.region, |view| {
        let meta = view.block_meta(reference.chunk)?;
        let scope = MappedChunkScope::new(
            view,
            GcObjectChunkRef {
                incarnation_high: reference.incarnation_high,
                incarnation_low: reference.incarnation_low,
                region: reference.region,
                chunk: reference.chunk,
                generation: reference.generation,
                blocks: meta.chunk_blocks,
            },
        )?;
        ensure!(
            scope.names_record(source, reference)?,
            "control resident source belongs to another backing or extent"
        );
        Ok(())
    })
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(test)]
impl TransactionState {
    /// Native selected durable PGC root from the owned backend's read-only
    /// recovery scan, never the collector's potentially in-flight RAM root.
    pub(crate) fn protection_selected_manifest_for_test(&self) -> Result<Option<GcPageRef>> {
        let mut selected = None;
        ensure!(
            self.durable_log
                .with_recovered_region_snapshot(&mut |recovered, _| {
                    selected = recovered.gc_manifest;
                    Ok(())
                })?,
            "native selected-manifest snapshot unavailable"
        );
        Ok(selected)
    }

    pub(crate) fn protection_e_winners_for_test(
        &self,
    ) -> Result<Vec<crate::runtime::vm::RecoveredObjectWinner>> {
        let retained = self
            .gc_capture
            .as_ref()
            .and_then(|c| c.retained_view.as_ref())
            .or_else(|| {
                self.paged_gc.as_ref().and_then(|c| {
                    // E bodies cease to be protected after F, or after
                    // exclusive trace/resident cleanup has completed.
                    if !c.finalized
                        || !c.collector.complete()
                        || !c.cleanup.done
                        || !c.resident_done
                    {
                        c.retained_view.as_ref()
                    } else {
                        None
                    }
                })
            });
        match retained {
            Some(view) => view.protection_winners_for_test(),
            None => Ok(Vec::new()),
        }
    }

    /// Same authority used by WholeDead: no false result before completed mark
    /// and resident cleanup. `None` is unknown, never proof of obsolescence.
    pub(crate) fn protection_retain_object_for_test(
        &self,
        reader: &mut GcPageReader,
        id: u64,
    ) -> Result<Option<bool>> {
        let Some(cycle) = &self.paged_gc else {
            return Ok(None);
        };
        if !cycle.finalized
            || !cycle.collector.complete()
            || !cycle.cleanup.done
            || !cycle.resident_done
        {
            return Ok(None);
        }
        Ok(Some(
            id >= cycle.collector.view().birth_frontier
                || cycle.collector.contains_live(reader, id)?,
        ))
    }
}
