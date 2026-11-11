//! Owned final capture state. No native writer borrow crosses an invocation.
//! Failed reserve/verification/install keeps the corresponding opaque ticket;
//! it never releases admission through generic object-maintenance replay.

use super::metadata::{MetadataSnapshot, MetadataSnapshotCursor};
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::transaction::persist::{
    ControlPublicationProgress, ReconciledLinearCapture, gc_control_writer::ControlPublicationPlan,
};
use crate::runtime::vm::block_region::{
    CaptureReadObservation, ControlReservation, ControlSuccessorRequest,
    FinalCaptureObservationCursor, VerifiedControlPublication,
};

pub(in super::super) struct FinalControlCapture {
    copies: Vec<GcCopyCertificate>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moving: Vec<crate::runtime::transaction::persist::direct_move::DirectMoveRecord>,
    copy_floors: BTreeMap<GcCopyScope, u64>,
    epoch: u64,
    snapshot: Option<MetadataSnapshot>,
    reconciled: Option<ReconciledLinearCapture>,
    observation: Option<CaptureReadObservation>,
    observing: Option<FinalCaptureObservationCursor>,
    snapshot_cursor: Option<MetadataSnapshotCursor>,
    retired_preparation: Option<ControlPreparationOwners>,
    retired_initialization: Option<ControlInitializationOwners>,
    retired_reconciled: Option<ReconciledLinearCapture>,
    retired_snapshot: Option<MetadataSnapshot>,
    plan: Option<ControlPublicationPlan>,
    successors: BTreeMap<u32, Vec<ControlSuccessorRequest>>,
    barrier: Option<CaptureBarrier<'static>>,
    reservation: Option<ControlReservation<'static>>,
    pub(in super::super) verified: Option<VerifiedControlPublication<'static>>,
    publication_done: bool,
    uncertain_publication: bool,
}
impl core::fmt::Debug for FinalControlCapture {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FinalControlCapture")
            .field("epoch", &self.epoch)
            .field("copies", &self.copies.len())
            .field("reserved", &self.reservation.is_some())
            .field("verified", &self.verified.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
pub(in super::super) struct FinalCaptureProgress {
    pub(in super::super) encoded_records: u64,
    pub(in super::super) encoded_bytes: u64,
    pub(in super::super) rollback_bytes: u64,
    /// Actual ranged observation/assembler progress, not device I/O traffic.
    pub(in super::super) read_bytes: u64,
    pub(in super::super) work: u64,
    /// Wall time in synchronous metadata/reconciliation/encoding, including
    /// native reconciliation I/O. This is not bounded by the slice byte budget.
    pub(in super::super) synchronous_nanos: u64,
    pub(in super::super) install_ready: bool,
}

impl FinalControlCapture {
    #[cfg(test)]
    pub(in super::super) fn capture_barrier_for_test(
        &mut self,
    ) -> Result<&mut CaptureBarrier<'static>> {
        self.barrier
            .as_mut()
            .context("final capture barrier consumed")
    }

    #[cfg(test)]
    pub(in super::super) fn reconciled_for_test(&self) -> bool {
        self.reconciled.is_some()
    }

    pub(in super::super) fn from_prepared(
        prepared: &mut PreparedControlCapture,
        permit: &region_runtime::PersistentGcRegionPermit,
        reader: &GcPageReader,
    ) -> Result<Self> {
        // All fallible arithmetic precedes the no-gap transfer. A failed
        // transfer leaves the original preparation and its evidence intact.
        let mut copy_floors = BTreeMap::new();
        for region in 0..reader.region_count()? {
            reader.with_region_view(region, |view| {
                let inc = view.storage_incarnation()?;
                let scope = GcCopyScope {
                    incarnation_high: inc.high,
                    incarnation_low: inc.low,
                    region,
                };
                let committed = prepared.context_ref().max_serial(scope);
                // Proposed witnesses are not committed context until the seal.
                #[cfg(feature = "transaction-address-offset")]
                let committed =
                    committed.max(prepared.in_place_serials.get(&scope).copied().unwrap_or(0));
                copy_floors.insert(
                    scope,
                    committed
                        .checked_add(1)
                        .context("GC copy serial exhausted")?,
                );
                Ok(())
            })?;
        }
        let (barrier, copies) = prepared.into_captured_objects(permit)?;
        let retired_preparation = Some(prepared.take_retired_owners());
        #[cfg(feature = "transaction-gc-offset-moving")]
        let moving = core::mem::take(&mut prepared.moving);
        Ok(Self {
            copies,
            #[cfg(feature = "transaction-gc-offset-moving")]
            moving,
            copy_floors,
            epoch: prepared.epoch,
            snapshot: None,
            reconciled: None,
            observation: None,
            observing: None,
            snapshot_cursor: None,
            retired_preparation,
            retired_initialization: None,
            retired_reconciled: None,
            retired_snapshot: None,
            plan: None,
            successors: BTreeMap::new(),
            barrier: Some(barrier),
            reservation: None,
            verified: None,
            publication_done: false,
            uncertain_publication: false,
        })
    }

    /// Synchronous fixtures drain exactly the same ranged observation pipeline.
    #[cfg(test)]
    pub(in super::super) fn step(
        &mut self,
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
        config: &TransactionConfig,
        object_floor: u64,
        epoch_floor: u64,
    ) -> Result<FinalCaptureProgress> {
        self.step_budgeted(
            log,
            runtime,
            permit,
            config,
            object_floor,
            epoch_floor,
            ReadBudget {
                bytes: u64::MAX,
                work: u64::MAX,
            },
        )
    }

    /// One finalization unit. Reconciliation, metadata observation and encoding
    /// have separate read-only units under the same held capture barrier.
    /// Subsequent units initialize one reserved extent or publish one encoded
    /// record. There is no unreserved append fallback.
    pub(in super::super) fn step_budgeted(
        &mut self,
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
        config: &TransactionConfig,
        object_floor: u64,
        epoch_floor: u64,
        budget: ReadBudget,
    ) -> Result<FinalCaptureProgress> {
        let mut progress = FinalCaptureProgress::default();
        if self.verified.is_some() {
            progress.install_ready = true;
            return Ok(progress);
        }
        if let Some(owners) = &mut self.retired_preparation {
            let start = std::time::Instant::now();
            while progress.work < budget.work {
                progress.work += 1;
                if !owners.discard_one() {
                    self.retired_initialization = owners.initialization.take();
                    self.retired_preparation = None;
                    break;
                }
            }
            progress.synchronous_nanos =
                u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            return Ok(progress);
        }
        if self.retired_initialization.is_some() {
            // Immutable semantic/index Arc owners do not yet have a ranged
            // destructor. Release is a separate measured residual, never hidden
            // in ready handoff or charged as one cooperative work operation.
            let start = std::time::Instant::now();
            drop(self.retired_initialization.take());
            progress.synchronous_nanos =
                u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            return Ok(progress);
        }
        if self.retired_reconciled.is_some() || self.retired_snapshot.is_some() {
            // The reservation owns publication/retry authority now. Releasing
            // scan owners is an explicit timed phase, not a hidden reserve
            // destructor or a claimed ReadBudget-bounded metadata operation.
            let start = std::time::Instant::now();
            drop(self.retired_reconciled.take());
            drop(self.retired_snapshot.take());
            progress.synchronous_nanos =
                u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            return Ok(progress);
        }
        if self.reservation.is_none() {
            let barrier = self
                .barrier
                .as_ref()
                .context("final capture lost its exclusion")?;
            let reader = log.gc_page_reader()?;
            if self.plan.is_none() {
                let start = std::time::Instant::now();
                if self.reconciled.is_none() {
                    if self.observing.is_none() {
                        self.observation = Some(barrier.read_observation(&reader)?);
                        self.observing =
                            Some(FinalCaptureObservationCursor::new(reader.clone(), barrier)?);
                    }
                    let observation = self.observation.as_ref().unwrap();
                    let mut complete = false;
                    while progress.work < budget.work && progress.read_bytes < budget.bytes {
                        observation.validate(barrier, &reader)?;
                        let result = self.observing.as_mut().unwrap().step(
                            barrier,
                            ReadBudget {
                                bytes: budget.bytes - progress.read_bytes,
                                work: budget.work - progress.work,
                            },
                        );
                        // Validate even if a leaf rejected input. No partially
                        // assembled result can become reconciliation authority.
                        observation.validate(barrier, &reader)?;
                        let p = result?;
                        ensure!(
                            p.bytes <= budget.bytes - progress.read_bytes
                                && p.work <= budget.work - progress.work,
                            "final observation exceeded budget"
                        );
                        ensure!(
                            p.done || p.bytes > 0 || p.work > 0,
                            "final observation made no progress"
                        );
                        progress.read_bytes += p.bytes;
                        progress.work += p.work;
                        if p.done {
                            complete = true;
                            break;
                        }
                    }
                    if complete {
                        observation.validate(barrier, &reader)?;
                        let result = self.observing.take().unwrap().finish();
                        observation.validate(barrier, &reader)?;
                        let facts = result?;
                        let reconciled = log.reconcile_linear_from_observation(
                            runtime,
                            permit,
                            barrier,
                            config,
                            self.observation.take().unwrap(),
                            facts,
                        )?;
                        progress.rollback_bytes = reconciled.rollback_bytes();
                        self.reconciled = Some(reconciled);
                    }
                    progress.synchronous_nanos =
                        u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    return Ok(progress);
                }
                if self.snapshot.is_none() {
                    let cursor = self
                        .snapshot_cursor
                        .get_or_insert_with(MetadataSnapshotCursor::new);
                    let p = cursor.step(
                        barrier,
                        &reader,
                        runtime,
                        permit,
                        self.reconciled.as_ref().unwrap(),
                        budget,
                    )?;
                    progress.read_bytes = p.bytes;
                    progress.work = p.work;
                    if p.done {
                        let cursor = self.snapshot_cursor.take().unwrap();
                        let snapshot = self.reconciled.as_ref().unwrap().with_fresh(
                            barrier,
                            &reader,
                            |_| cursor.finish(),
                        )?;
                        snapshot.validate_allocator(runtime, permit)?;
                        self.snapshot = Some(snapshot);
                    }
                    progress.synchronous_nanos =
                        u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    return Ok(progress);
                }
                let reconciled = self.reconciled.as_ref().unwrap();
                let snapshot = self.snapshot.as_ref().unwrap();
                snapshot.validate_allocator(runtime, permit)?;
                let result = snapshot.publication(
                    barrier,
                    &reader,
                    reconciled,
                    &self.copy_floors,
                    &self.copies,
                    #[cfg(feature = "transaction-gc-offset-moving")]
                    &self.moving,
                    #[cfg(feature = "transaction-gc-offset-moving")]
                    None,
                    #[cfg(feature = "transaction-gc-offset-moving")]
                    None,
                    object_floor,
                    self.epoch,
                    epoch_floor,
                );
                snapshot.validate_allocator(runtime, permit)?;
                let (plan, successors) = result?;
                progress.encoded_records = u64::try_from(plan.records().len())?;
                progress.encoded_bytes = plan.total_data_bytes();
                progress.synchronous_nanos =
                    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
                self.successors = successors;
                self.plan = Some(plan);
                return Ok(progress);
            }
            // A space refusal consumes only the encoded plan. The native API
            // keeps Some(barrier) on failure, so retry reconstructs exact bytes
            // from unchanged metadata without re-copying any survivor.
            self.reconciled
                .as_ref()
                .context("final capture reconciliation missing")?
                .validate(barrier, &reader)?;
            self.snapshot
                .as_ref()
                .context("final capture metadata missing")?
                .validate_allocator(runtime, permit)?;
            self.reservation = Some(log.reserve_control_publication(
                &mut self.barrier,
                self.plan.take().unwrap(),
                &self.successors,
            )?);
            // Reservation consumes the read-only phase. Its owned native ticket
            // now supplies the publication/retry authority.
            self.retired_reconciled = self.reconciled.take();
            self.retired_snapshot = self.snapshot.take();
            return Ok(progress);
        }
        let reservation = self.reservation.as_mut().unwrap();
        if self.uncertain_publication {
            if reservation.next_extent().is_some() || reservation.next_record_scope().is_some() {
                // Redo only the exact private current claim/preimage. A
                // successful retry advances one unit, not the whole batch.
                log.retry_control_step(reservation)?;
                self.uncertain_publication = false;
                return Ok(progress);
            }
            log.stabilize_control_seal(reservation)?;
            self.publication_done = true;
            self.uncertain_publication = false;
        } else if !self.publication_done {
            self.uncertain_publication = true;
            let published = log.publish_control_step(reservation)?;
            self.uncertain_publication = false;
            self.publication_done = published == ControlPublicationProgress::Written;
            return Ok(progress);
        }
        self.verified = Some(ControlReservation::verify_finish(&mut self.reservation)?);
        progress.install_ready = true;
        Ok(progress)
    }
}
