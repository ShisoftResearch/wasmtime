//! The GC moving epoch of an addressing mode (`Addressing::MovingEpoch`).
//!
//! A relocating collector over offsets ends with an exclusive epoch that
//! moves the live graph (`GcRecordFormat::GC_MOVING_EPOCH`, compiled with
//! `transaction-gc-offset-moving`). The epoch writes its own control records
//! and carries the survivor moves a control capture reuses. Shared GC code
//! reaches both through this component; every other build selects `!` (no
//! epoch), whose records have no value and whose capture carries no moves, so
//! its code is the non-moving path.
use super::persist::gc_control::{MovingControlRecords, NoMovingControl};
use super::persist::{GcCopyCertificate, GcObjectRecordRef, GcValidatedObject, TxDurableLog};
use super::region_runtime::TransactionRegionRuntime;
use super::{Addressing, ObjectTable, PersistentObjectDirectoryEntry, SelectedAddressing};
use crate::prelude::*;
use crate::runtime::vm::block_region::ControlSelection;

/// The moving epoch's records and capture state.
///
/// An addressing mode names one (`Addressing::MovingEpoch`). Shared GC code
/// reaches the epoch's control records and the capture's survivor moves only
/// through these associated types, so a build without an epoch carries no
/// value of either.
///
/// # Implementing
///
/// A mode without a moving epoch names `!` (and states
/// `GC_MOVING_EPOCH = false`). A mode with one declares its records and
/// capture state in a module compiled only for that epoch's builds (today
/// `transaction-gc-offset-moving`: `moving_epoch/offset_moving.rs`,
/// `persist/gc_control/moving.rs`), with wire classes that no other control
/// record uses, and states `GC_MOVING_EPOCH = true`.
pub(crate) trait GcMovingEpoch: 'static {
    /// The control records only this epoch writes.
    type Control: MovingControlRecords;
    /// The survivor moves a control capture carries.
    type CaptureMoves: CaptureMoves;
}

/// The survivor moves of one control capture: loaded from the predecessor
/// control's selection during initialization, reused for proved resident
/// survivors while copies are prepared, and handed to finalization.
///
/// # Implementing
///
/// A moving epoch names one as `GcMovingEpoch::CaptureMoves`: `NoCaptureMoves`
/// (zero-sized, no moves) without one, or the epoch's own type in a module
/// compiled only for it (`state/control_capture/moving.rs`). Checklist:
/// `GcMovingEpoch`'s `# Implementing`, component manual M04 4.10 step 2.
pub(crate) trait CaptureMoves: Default + core::fmt::Debug + Send + 'static {
    /// The predecessor's moves keyed by replacement, while initialization
    /// loads them one per step.
    type Sources: Default + core::fmt::Debug + Send;
    /// What a retired preparation still owns until it is discarded.
    type Retired: Default + core::fmt::Debug + Send;
    /// The moves a finalized capture publishes.
    type Captured: Default + core::fmt::Debug + Send;

    /// Load the selection's next move into `sources`; `false` once all are
    /// loaded.
    fn load_next_source(sources: &mut Self::Sources, selection: &ControlSelection) -> bool;
    /// The capture state for initialized sources.
    fn new(sources: Self::Sources) -> Self;
    /// Note a validated resident survivor. If it is a selected move, reuse
    /// the move for it and return `true`: the object needs no copy.
    fn reuse_validated(
        &mut self,
        source: &GcValidatedObject,
        expected: &PersistentObjectDirectoryEntry,
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        objects: &mut ObjectTable,
    ) -> Result<bool>;
    /// The proved reference of the `ordinal`th survivor of the final
    /// inventory check, whose directory entry is `object_index`.
    fn survivor_reference(
        &self,
        object_index: u64,
        certificates: &[GcCopyCertificate],
        ordinal: usize,
    ) -> Result<GcObjectRecordRef>;
    /// How many survivors this capture moved rather than copied.
    fn moved(&self) -> usize;
    /// Give up the sources and proofs of a retired preparation.
    fn retire(&mut self) -> Self::Retired;
    /// Discard one retired entry; `false` once none is left.
    fn discard_one(retired: &mut Self::Retired) -> bool;
    /// The moves, for finalization.
    fn take_captured(&mut self) -> Self::Captured;
}

/// No moving epoch: `!` is the epoch of a mode or build without one. Its
/// records are [`NoMovingControl`], which has no value, and its capture
/// [`NoCaptureMoves`], which carries no moves.
impl GcMovingEpoch for ! {
    type Control = NoMovingControl;
    type CaptureMoves = NoCaptureMoves;
}

/// A capture without moves: every survivor is copied, and the final
/// inventory check reads the copy certificates in order.
#[derive(Debug, Default)]
pub(crate) struct NoCaptureMoves;

impl CaptureMoves for NoCaptureMoves {
    type Sources = ();
    type Retired = ();
    type Captured = ();

    #[inline]
    fn load_next_source(_: &mut (), _: &ControlSelection) -> bool {
        false
    }
    #[inline]
    fn new(_: ()) -> Self {
        Self
    }
    #[inline]
    fn reuse_validated(
        &mut self,
        _: &GcValidatedObject,
        _: &PersistentObjectDirectoryEntry,
        _: &mut TxDurableLog,
        _: &TransactionRegionRuntime,
        _: &mut ObjectTable,
    ) -> Result<bool> {
        Ok(false)
    }
    fn survivor_reference(
        &self,
        _: u64,
        certificates: &[GcCopyCertificate],
        ordinal: usize,
    ) -> Result<GcObjectRecordRef> {
        let certificate = certificates
            .get(ordinal)
            .context("control final inventory has an uncopied survivor")?;
        Ok(certificate.replacement)
    }
    #[inline]
    fn moved(&self) -> usize {
        0
    }
    #[inline]
    fn retire(&mut self) {}
    #[inline]
    fn discard_one(_: &mut ()) -> bool {
        false
    }
    #[inline]
    fn take_captured(&mut self) {}
}

/// The selected addressing's moving epoch.
pub(crate) type SelectedMovingEpoch = <SelectedAddressing as Addressing>::MovingEpoch;
/// The survivor moves of the selected moving epoch's control capture.
pub(crate) type SelectedCaptureMoves = <SelectedMovingEpoch as GcMovingEpoch>::CaptureMoves;

// The offsets' moving epoch, selected in one place like the offsets' GC
// record format (`SelectedOffsetGcFormat`): `OffsetMovingEpoch` with
// `transaction-gc-offset-moving`, whose module its arm declares, else none.
cfg_select! {
    feature = "transaction-gc-offset-moving" => {
        pub(crate) mod offset_moving;
        /// The offsets' GC moving epoch in this build: the moving one,
        /// selected by `transaction-gc-offset-moving`.
        pub(crate) type SelectedOffsetMovingEpoch = offset_moving::OffsetMovingEpoch;
    }
    _ => {
        /// The offsets' GC moving epoch in this build: none
        /// (`transaction-gc-offset-moving` is off).
        pub(crate) type SelectedOffsetMovingEpoch = !;
    }
}
