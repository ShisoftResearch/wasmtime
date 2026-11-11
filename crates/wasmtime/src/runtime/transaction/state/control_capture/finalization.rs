//! Owned final capture state. No native writer borrow crosses an invocation.
//! Failed reserve/verification/install keeps the corresponding opaque ticket;
//! it never releases admission through generic object-maintenance replay.

use super::metadata::MetadataSnapshot;
use super::*;
use crate::runtime::transaction::persist::{
    ControlPublicationProgress, ReconciledLinearCapture, gc_control_writer::ControlPublicationPlan,
};
use crate::runtime::vm::block_region::{
    ControlReservation, ControlSuccessorRequest, VerifiedControlPublication,
};

pub(in super::super) struct FinalControlCapture {
    copies: Vec<GcCopyCertificate>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    moving: Vec<crate::runtime::transaction::persist::direct_move::DirectMoveRecord>,
    copy_floors: BTreeMap<GcCopyScope, u64>,
    epoch: u64,
    snapshot: Option<MetadataSnapshot>,
    reconciled: Option<ReconciledLinearCapture>,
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
    /// Wall time in synchronous metadata/reconciliation/encoding, including
    /// native reconciliation I/O. This is not bounded by the slice byte budget.
    pub(in super::super) synchronous_nanos: u64,
    pub(in super::super) install_ready: bool,
}

impl FinalControlCapture {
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
                let committed = prepared.context.max_serial(scope);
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
            plan: None,
            successors: BTreeMap::new(),
            barrier: Some(barrier),
            reservation: None,
            verified: None,
            publication_done: false,
            uncertain_publication: false,
        })
    }

    /// One finalization unit. Reconciliation, metadata observation and encoding
    /// have separate read-only units under the same held capture barrier.
    /// Subsequent units initialize one reserved extent or publish one encoded
    /// record. There is no unreserved append fallback.
    pub(in super::super) fn step(
        &mut self,
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::PersistentGcRegionPermit,
        config: &TransactionConfig,
        object_floor: u64,
        epoch_floor: u64,
    ) -> Result<FinalCaptureProgress> {
        let mut progress = FinalCaptureProgress::default();
        if self.verified.is_some() {
            progress.install_ready = true;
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
                    let reconciled =
                        log.reconcile_linear_for_capture(runtime, permit, barrier, config)?;
                    progress.rollback_bytes = reconciled.rollback_bytes();
                    self.reconciled = Some(reconciled);
                    progress.synchronous_nanos =
                        u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    return Ok(progress);
                }
                if self.snapshot.is_none() {
                    self.snapshot =
                        Some(MetadataSnapshot::read(barrier, &reader, runtime, permit)?);
                    progress.synchronous_nanos =
                        u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    return Ok(progress);
                }
                let reconciled = self.reconciled.as_ref().unwrap();
                let (plan, successors) = self.snapshot.as_ref().unwrap().publication(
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
                )?;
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
            self.reservation = Some(log.reserve_control_publication(
                &mut self.barrier,
                self.plan.take().unwrap(),
                &self.successors,
            )?);
            // Reservation consumes the read-only phase. Its owned native ticket
            // now supplies the publication/retry authority.
            self.reconciled = None;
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
