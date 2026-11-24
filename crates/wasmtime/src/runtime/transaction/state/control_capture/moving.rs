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
    let proof = ready.revalidate_epoch(log, proof)?;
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
        proof.trace().map(|t| t.payload()),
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

/// The survivor moves of an offset moving-epoch control capture
/// (`CaptureMoves`): the moves the predecessor control selected, reused for
/// the survivors the epoch already placed, and every validated survivor's
/// reference for the final inventory check.
///
/// **Selected by:** `OffsetMovingEpoch::CaptureMoves`, so it is
/// `SelectedCaptureMoves` with `transaction-gc-offset-moving`.
///
/// **Compared with siblings:** `NoCaptureMoves` reuses nothing and proves
/// each survivor by its own copy certificate, read back in order. Here a
/// survivor whose resident record is the replacement of a selected move
/// keeps that move (role reset to `MOVE_CURRENT`) and needs no new
/// certificate, and the inventory check looks each survivor up by object
/// instead of by certificate position. The cost is two `BTreeMap`s that
/// grow with the survivors and moves, released a bounded amount per GC step
/// after retirement.
///
/// **State:** the three fields below; a survivor is counted at most once
/// (reused here or certified, never both). `reuse_validated` fails the GC
/// step if a selected move disagrees with the survivor's kind or
/// reference, the resident source changed, or the move has only detached
/// (`MOVE_RETAINED_E`) authority.
///
/// **Hot path:** GC only: per survivor one `BTreeMap` insert and one
/// lookup, and for a reused move a resident-source check and a directory
/// lookup.
///
/// Manual: M03 3.4.7 (Post-mark maintenance).
#[derive(Debug, Default)]
pub(crate) struct OffsetCaptureMoves {
    /// The predecessor control's selected moves, keyed by the replacement's
    /// (object index, record version); filled by control initialization,
    /// emptied by `retire`.
    sources: BTreeMap<(u64, u32), persist::direct_move::DirectMoveRecord>,
    /// The moves reused for proved resident survivors, in validation order;
    /// `moved()` is its length and `take_captured` hands it to finalization.
    moving: Vec<persist::direct_move::DirectMoveRecord>,
    /// Every validated survivor's resident reference, by object index,
    /// written by `reuse_validated` whether or not a move is reused; read by
    /// `survivor_reference`.
    survivor_refs: BTreeMap<u64, GcObjectRecordRef>,
}

/// The predecessor's moves while control initialization loads them.
#[derive(Debug, Default)]
pub(crate) struct OffsetMoveSources {
    /// The moves loaded so far, keyed by the replacement's (object index,
    /// record version).
    sources: BTreeMap<(u64, u32), persist::direct_move::DirectMoveRecord>,
    /// Index of the next move in the selected control's move list.
    move_at: usize,
}

/// What a retired preparation still owns.
#[derive(Debug, Default)]
pub(crate) struct RetiredMoves {
    /// The retired capture's move sources, popped one per `discard_one`.
    sources: BTreeMap<(u64, u32), persist::direct_move::DirectMoveRecord>,
    /// The retired capture's survivor references, popped once `sources` is
    /// empty.
    survivor_refs: BTreeMap<u64, GcObjectRecordRef>,
}

impl CaptureMoves for OffsetCaptureMoves {
    type Sources = OffsetMoveSources;
    type Retired = RetiredMoves;
    type Captured = Vec<persist::direct_move::DirectMoveRecord>;

    fn load_next_source(
        sources: &mut OffsetMoveSources,
        selection: &crate::runtime::vm::block_region::ControlSelection,
    ) -> bool {
        let Some(witness) = selection
            .selected()
            .and_then(|s| s.move_at(sources.move_at))
        else {
            return false;
        };
        let record = *witness.record();
        sources.sources.insert(
            (record.replacement.object, record.replacement.version),
            record,
        );
        sources.move_at += 1;
        true
    }
    fn new(sources: OffsetMoveSources) -> Self {
        Self {
            sources: sources.sources,
            moving: Vec::new(),
            survivor_refs: BTreeMap::new(),
        }
    }
    fn reuse_validated(
        &mut self,
        source: &GcValidatedObject,
        expected: &PersistentObjectDirectoryEntry,
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        objects: &mut ObjectTable,
    ) -> Result<bool> {
        self.survivor_refs
            .insert(source.reference().object, source.reference());
        let Some(mut record) = self
            .sources
            .get(&(source.reference().object, source.reference().version))
            .copied()
        else {
            return Ok(false);
        };
        ensure!(
            record.replacement == source.reference() && record.kind == source.kind(),
            "moving survivor differs from selected authority"
        );
        check_resident_source(&log.gc_page_reader()?, expected, record.replacement)?;
        let current = runtime
            .persistent_object_directory_entry(expected.object_id)?
            .context("moving survivor disappeared")?;
        ensure!(
            same_source(&current, expected),
            "moving survivor changed before reuse"
        );
        objects.install_persistent_object_directory_entry(current)?;
        ensure!(
            record.roles & persist::direct_move::MOVE_CURRENT != 0,
            "online current source has only detached E authority"
        );
        // This normal capture follows finalized tracing. E membership is not
        // silently propagated into a new checkpoint without its exact rebind
        // context.
        record.roles = persist::direct_move::MOVE_CURRENT;
        self.moving.push(record);
        Ok(true)
    }
    /// Ignores the certificates and the ordinal: the reference recorded for
    /// `object_index` by `reuse_validated`.
    fn survivor_reference(
        &self,
        object_index: u64,
        _: &[GcCopyCertificate],
        _: usize,
    ) -> Result<GcObjectRecordRef> {
        Ok(*self
            .survivor_refs
            .get(&object_index)
            .context("control inventory has an unproved survivor")?)
    }
    fn moved(&self) -> usize {
        self.moving.len()
    }
    /// Moves `sources` and `survivor_refs` out; `moving` stays for
    /// `take_captured`.
    fn retire(&mut self) -> RetiredMoves {
        RetiredMoves {
            sources: core::mem::take(&mut self.sources),
            survivor_refs: core::mem::take(&mut self.survivor_refs),
        }
    }
    fn discard_one(retired: &mut RetiredMoves) -> bool {
        retired.sources.pop_first().is_some() || retired.survivor_refs.pop_first().is_some()
    }
    fn take_captured(&mut self) -> Vec<persist::direct_move::DirectMoveRecord> {
        core::mem::take(&mut self.moving)
    }
}
