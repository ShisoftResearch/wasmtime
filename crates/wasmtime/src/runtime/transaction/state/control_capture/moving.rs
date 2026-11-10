//! Synchronous first-generation moving publication. Reserve and initialize the
//! entire main-control closure before the caller reaches its publication gate.
//! Any uncertain seal retains this owned exclusion for quarantine/reopen.
use super::metadata::MetadataSnapshot;
use super::*;
use crate::runtime::transaction::persist::direct_move::{MovingDataReady, PreparedMovingEpoch};
use crate::runtime::transaction::persist::gc_control_writer::ControlRecordKind;
use crate::runtime::vm::block_region::{
    ControlReservation, ValidatedControlBundle, VerifiedControlPublication,
};

pub(crate) struct MovingControlPublication {
    reservation: Option<ControlReservation<'static>>,
    verified: Option<VerifiedControlPublication<'static>>,
    proof: PreparedMovingEpoch,
    seal_attempted: bool,
}

impl core::fmt::Debug for MovingControlPublication {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MovingControlPublication")
            .field("epoch", &self.proof.epoch())
            .field("records", &self.proof.records().len())
            .field("seal_attempted", &self.seal_attempted)
            .field("verified", &self.verified.is_some())
            .finish_non_exhaustive()
    }
}

pub(crate) fn prepare_moving_control(
    log: &mut TxDurableLog,
    mut ready: MovingDataReady,
    proof: PreparedMovingEpoch,
    permit: &region_runtime::PersistentGcRegionPermit,
    config: &TransactionConfig,
    object_floor: u64,
    epoch_floor: u64,
) -> Result<MovingControlPublication> {
    ready.runtime.validate_capture_admission(permit)?;
    ready.preparation.validate()?;
    // Rebind exact native batch/source/closure under the same exclusion. The
    // opaque producer proof cannot be replaced by a decoded descriptor vector.
    let proof = ready.validate_epoch(
        log,
        proof.records().to_vec(),
        proof.roots().to_vec(),
        proof.epoch(),
    )?;
    let runtime = ready.runtime.clone();
    let barrier = ready.preparation.into_capture(permit)?;
    let mut barrier = Some(barrier);
    let reader = log.gc_page_reader()?;
    let reconciled =
        log.reconcile_linear_for_capture(&runtime, permit, barrier.as_ref().unwrap(), config)?;
    let snapshot = MetadataSnapshot::read(barrier.as_ref().unwrap(), &reader, &runtime, permit)?;
    ensure!(
        snapshot.selected_batch() == Some(proof.predecessor()),
        "moving control predecessor changed"
    );
    let mut floors = BTreeMap::new();
    for floor in snapshot
        .previous
        .as_ref()
        .context("moving control needs previous capture")?
        .floors()
    {
        floors.insert(
            GcCopyScope {
                incarnation_high: floor.scope.incarnation_high,
                incarnation_low: floor.scope.incarnation_low,
                region: floor.scope.region,
            },
            floor.next_copy_serial,
        );
    }
    let (plan, successors) = snapshot.publication(
        barrier.as_ref().unwrap(),
        &reader,
        &reconciled,
        &floors,
        &[],
        proof.records(),
        Some(proof.roots()),
        object_floor,
        proof.epoch(),
        epoch_floor,
    )?;
    let reservation = log.reserve_control_publication(&mut barrier, plan, &successors)?;
    Ok(MovingControlPublication {
        reservation: Some(reservation),
        verified: None,
        proof,
        seal_attempted: false,
    })
}
impl MovingControlPublication {
    pub(crate) fn proof(&self) -> &PreparedMovingEpoch {
        &self.proof
    }
    pub(crate) fn at_seal(&self) -> bool {
        self.reservation.as_ref().is_some_and(|r| {
            r.next_extent().is_none()
                && r.publication()
                    .records()
                    .get(r.records_written())
                    .is_some_and(|p| p.kind() == ControlRecordKind::Seal)
        })
    }
    /// One pre-seal initialization/carrier operation. True means all capacity,
    /// data and carriers are durable and the next operation is the sole seal.
    pub(crate) fn step_before_seal(&mut self, log: &mut TxDurableLog) -> Result<bool> {
        ensure!(!self.seal_attempted, "moving seal was already attempted");
        if self.at_seal() {
            return Ok(true);
        }
        let reservation = self
            .reservation
            .as_mut()
            .context("moving reservation missing")?;
        log.publish_control_step(reservation)?;
        Ok(self.at_seal())
    }
    /// Call only inside the stopped-root publication callback, after every RAM
    /// install/root plan is prevalidated. Failure keeps the owned reservation.
    pub(crate) fn publish_seal(&mut self, log: &mut TxDurableLog) -> Result<()> {
        ensure!(
            self.at_seal() && !self.seal_attempted,
            "moving control is not ready for its seal"
        );
        self.seal_attempted = true;
        log.publish_control_step(self.reservation.as_mut().unwrap())?;
        Ok(())
    }
    /// Semantic selected-head readback may allocate and fail after the LP.
    /// Never release quarantine or retire sources until this and RAM apply pass.
    pub(crate) fn verify(&mut self) -> Result<()> {
        ensure!(self.seal_attempted, "moving seal was not published");
        self.verified = Some(ControlReservation::verify_finish(&mut self.reservation)?);
        Ok(())
    }
    pub(crate) fn selected(&self) -> Result<&ValidatedControlBundle> {
        Ok(self
            .verified
            .as_ref()
            .context("moving control is not semantically verified")?
            .selected())
    }
    /// Uses native/runtime lock order. The local callback must only apply
    /// prevalidated assignments; it must not acquire GC admission or perform IO.
    pub(crate) fn install(
        &mut self,
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        install_local: impl FnOnce(),
    ) -> Result<()> {
        ensure!(self.verified.is_some(), "moving control not verified");
        log.install_control_publication(runtime, &mut self.verified, install_local)
    }
}
