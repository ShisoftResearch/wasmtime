//! Reserved, explicitly routed control publication. Preparation and publication
//! remain under the same capture barrier until semantic readback and cohort
//! installation succeed. A progress result is not trim authority.

use super::*;
use crate::runtime::vm::block_region::{
    CaptureBarrier, ControlReservation, ControlSuccessorRequest,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ControlPublicationProgress {
    ExtentInitialized,
    RecordPublished(NativeLogAppendReceipt),
    Written,
}

impl TxDurableLog {
    pub(crate) fn restore_control_writer_authority(&mut self) -> Result<()> {
        let reader = self.gc_page_reader()?;
        crate::runtime::vm::block_region::restore_control_cohort(
            &reader,
            self.storage.control_writers()?,
        )?;
        Ok(())
    }
    /// Join the writer authority this process already holds for the log's
    /// cohort, as a handle attaching to a shared runtime does while other
    /// handles may be committing; restore it cold only when none is held.
    pub(crate) fn join_control_writer_authority(&mut self) -> Result<()> {
        let reader = self.gc_page_reader()?;
        crate::runtime::vm::block_region::join_control_cohort(
            &reader,
            self.storage.control_writers()?,
        )?;
        Ok(())
    }
    /// Keep all native aliases excluded while the primary backend prepares
    /// replacement copies over several admitted calls. The owned session keeps
    /// user mutation blocked between calls without extending a borrowed permit.
    pub(crate) fn begin_control_preparation(
        &mut self,
        permit: &super::super::region_runtime::PersistentGcRegionPermit,
        session: super::super::region_runtime::PersistentGcCaptureSession,
    ) -> Result<PreparationExclusion> {
        self.bootstrap_publication_allocator(session.runtime())?;
        let reader = self.gc_page_reader()?;
        let preparation = PreparationExclusion::acquire(session, permit, &reader)?;
        self.storage.bind_control_preparation(&preparation)?;
        Ok(preparation)
    }

    /// Reserve all physical capacity before the first persistent preparation.
    /// The publication's semantic completeness comes from its producer; the
    /// reservation independently checks actual attempt/head and space facts.
    pub(crate) fn reserve_control_publication<'gc>(
        &self,
        barrier: &mut Option<CaptureBarrier<'gc>>,
        publication: gc_control_writer::ControlPublicationPlan,
        successors: &BTreeMap<u32, Vec<ControlSuccessorRequest>>,
    ) -> Result<ControlReservation<'gc>> {
        let reader = self.gc_page_reader()?;
        let participants = self.storage.control_participants(successors)?;
        ControlReservation::reserve(barrier, reader, publication, &participants)
    }

    /// Perform one reserved extent initialization or one encoded record append.
    /// Routing uses the reservation's exact scope (its region), not the region
    /// set's selected append region. Failure retains the reservation's
    /// quarantine.
    pub(crate) fn publish_control_step(
        &mut self,
        reservation: &mut ControlReservation<'_>,
    ) -> Result<ControlPublicationProgress> {
        if let Some((scope, _)) = reservation.next_extent() {
            let writer = self.storage.control_writer(scope.region)?;
            reservation.initialize_next_extent(writer)?;
            return Ok(ControlPublicationProgress::ExtentInitialized);
        }
        if let Some(scope) = reservation.next_record_scope() {
            let writer = self.storage.control_writer(scope.region)?;
            return reservation
                .append_next_record(writer)
                .map(ControlPublicationProgress::RecordPublished);
        }
        Ok(ControlPublicationProgress::Written)
    }

    pub(crate) fn stabilize_control_seal(
        &mut self,
        reservation: &mut ControlReservation<'_>,
    ) -> Result<()> {
        let publisher = reservation.publication().id().scope.region;
        reservation.stabilize_final_seal(self.storage.control_writer(publisher)?)
    }

    pub(crate) fn retry_control_step(
        &mut self,
        reservation: &mut ControlReservation<'_>,
    ) -> Result<ControlPublicationProgress> {
        use crate::runtime::vm::block_region::ControlRetryOutcome;
        let scope = reservation
            .next_extent()
            .map(|(scope, _)| scope)
            .or_else(|| reservation.next_record_scope())
            .context("failed control reservation has no retained step")?;
        match reservation.retry_current_step(self.storage.control_writer(scope.region)?)? {
            ControlRetryOutcome::ExtentInitialized => {
                Ok(ControlPublicationProgress::ExtentInitialized)
            }
            ControlRetryOutcome::RecordPublished(receipt) => {
                Ok(ControlPublicationProgress::RecordPublished(receipt))
            }
        }
    }

    /// Writer borrows exist only during this call. On any pre-commit error,
    /// return the complete verified reservation to the caller so another
    /// admitted call can rebuild preparation without losing its exclusion.
    pub(crate) fn install_control_publication(
        &mut self,
        runtime: &super::super::region_runtime::TransactionRegionRuntime,
        verified: &mut Option<
            crate::runtime::vm::block_region::VerifiedControlPublication<'static>,
        >,
        install_local: impl FnOnce(),
    ) -> Result<()> {
        use crate::runtime::vm::block_region::{
            PreparedControlInstall, VerifiedControlPublication,
        };
        let mut prepared = Some(VerifiedControlPublication::prepare_install(
            verified,
            self.storage.control_writers()?,
        )?);
        let outcome = (|| {
            let native = prepared.as_ref().unwrap();
            let authority = runtime.prepare_control_runtime_authority(
                native.session()?,
                native.selected(),
                native.projected_revisions().to_vec(),
            )?;
            PreparedControlInstall::commit_with_runtime(&mut prepared, authority, install_local)
        })();
        if outcome.is_err() {
            if let Some(prepared) = prepared.take() {
                *verified = Some(prepared.into_verified());
            }
        }
        outcome
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
