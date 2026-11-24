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
/// Decides which control records a relocating collector's exclusive moving
/// epoch writes, and which survivor moves a control capture carries.
/// An addressing mode names one (`Addressing::MovingEpoch`); the build's is
/// [`SelectedMovingEpoch`]. Implementors: `!` (object table, and offsets
/// without `transaction-gc-offset-moving`) and `OffsetMovingEpoch`
/// (`moving_epoch/offset_moving.rs`). Shared GC code reaches the epoch's
/// control records (the control codec in `persist/gc_control.rs` and
/// `gc_control/ranged.rs`, through `MovingControl`) and the capture's
/// survivor moves (control initialization, capture and finalization, through
/// [`SelectedCaptureMoves`]) only through these associated types, so a build
/// without an epoch carries no value of either. The trait has no methods:
/// whether a cycle runs the epoch is `GcRecordFormat::GC_MOVING_EPOCH` with
/// `PersistentCollector::MOVING_EPOCH`. Manual M04 4.5.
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
    /// The control records only this epoch writes, behind the codec hooks of
    /// [`MovingControlRecords`] (aliased `gc_control::MovingControl` for the
    /// build). `!` uses `NoMovingControl` (an empty enum, no value);
    /// `OffsetMovingEpoch` uses `gc_control::moving::MovingControl` (wire
    /// classes 7..=10).
    type Control: MovingControlRecords;
    /// The survivor moves a control capture carries, behind the hooks of
    /// [`CaptureMoves`] (aliased [`SelectedCaptureMoves`]). `!` uses
    /// [`NoCaptureMoves`] (zero-sized, no moves: every survivor has its own
    /// copy certificate, a copy or an in-place witness);
    /// `OffsetMovingEpoch` uses `state::OffsetCaptureMoves`.
    type CaptureMoves: CaptureMoves;
}

/// The survivor moves of one control capture: loaded from the predecessor
/// control's selection during initialization, reused for proved resident
/// survivors while copies are prepared, and handed to finalization.
///
/// Decides which resident survivors a control capture keeps where the moving
/// epoch already placed them, instead of copying them again. Implementors:
/// [`NoCaptureMoves`] (no epoch: every survivor has its own copy
/// certificate) and
/// `OffsetCaptureMoves` (`state/control_capture/moving.rs`); the build's is
/// [`SelectedCaptureMoves`]. Callers, in cycle order: control
/// initialization (`persist/control_initialization.rs`, its `Moves` phase:
/// `load_next_source`), the copy preparation (`state/control_capture.rs`:
/// `new`, `reuse_validated`, `survivor_reference`, `moved`, `retire`) and
/// final capture (`state/control_capture/finalization.rs`: `take_captured`,
/// `discard_one`). All run on the Store thread inside a GC call. Contract: a
/// survivor is either reused (counted by `moved`) or copied (one copy
/// certificate), never both, so the final inventory check finds
/// `certificates.len() + moved()` survivors. The capture is the `Control`
/// step of post-mark maintenance, M03 3.4.7.
///
/// # Implementing
///
/// A moving epoch names one as `GcMovingEpoch::CaptureMoves`: `NoCaptureMoves`
/// (zero-sized, no moves) without one, or the epoch's own type in a module
/// compiled only for it (`state/control_capture/moving.rs`). Checklist:
/// `GcMovingEpoch`'s `# Implementing`, component manual M04 4.10 step 2.
pub(crate) trait CaptureMoves: Default + core::fmt::Debug + Send + 'static {
    /// The predecessor's moves keyed by replacement, while initialization
    /// loads them one per step. Held by control initialization
    /// (`control_initialization::MoveSources`) and handed to [`Self::new`].
    /// `()` for `NoCaptureMoves`; `OffsetMoveSources` (a map keyed by the
    /// replacement's object and version, plus a cursor) for offsets.
    type Sources: Default + core::fmt::Debug + Send;
    /// What a retired preparation still owns until it is discarded: the
    /// result of [`Self::retire`], kept in `ControlPreparationOwners` and
    /// released one entry per work unit by [`Self::discard_one`]. `()` for
    /// `NoCaptureMoves`; `RetiredMoves` (the sources and the survivor
    /// references) for offsets.
    type Retired: Default + core::fmt::Debug + Send;
    /// The moves a finalized capture publishes: the result of
    /// [`Self::take_captured`], stored in the finalization's
    /// `FinalControlCapture`. `()` for `NoCaptureMoves`; the reused
    /// `DirectMoveRecord`s for offsets.
    type Captured: Default + core::fmt::Debug + Send;

    /// Load the selection's next move into `sources`; `false` once all are
    /// loaded. Called once per step by control initialization's `Moves`
    /// phase over the predecessor control's `selection` (one move per call);
    /// the phase completes on `false`. `NoCaptureMoves`
    /// returns `false` at once.
    fn load_next_source(sources: &mut Self::Sources, selection: &ControlSelection) -> bool;
    /// The capture state for initialized sources: called once per copy
    /// preparation (`PreparedControlCapture::for_reclamation`), after
    /// control initialization has loaded every source.
    fn new(sources: Self::Sources) -> Self;
    /// Note a validated resident survivor. If it is a selected move, reuse
    /// the move for it and return `true`: the object needs no copy.
    ///
    /// Called by the preparation's `Validate` phase once per survivor whose
    /// resident record validated against `expected` (its directory entry).
    /// `false` sends the survivor down the copy path. The offset impl records
    /// every survivor's reference (for [`Self::survivor_reference`]), and
    /// for a selected move rechecks the resident source and the current
    /// directory entry, installs that entry into `objects`, and keeps the
    /// move with role `MOVE_CURRENT`; an `Err` (the move differs from the
    /// selected authority, or the source changed) fails the GC step.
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
    ///
    /// Called by the preparation's `Check` phase once per directory
    /// candidate, in directory order; the caller then requires
    /// `reference.object == object_index` and rechecks the resident source.
    /// `NoCaptureMoves` returns the `ordinal`th copy certificate's
    /// replacement (`Err` if there are fewer certificates than survivors);
    /// the offset impl looks `object_index` up in the references
    /// [`Self::reuse_validated`] recorded (`Err`: an unproved survivor). An
    /// `Err` fails the GC step.
    fn survivor_reference(
        &self,
        object_index: u64,
        certificates: &[GcCopyCertificate],
        ordinal: usize,
    ) -> Result<GcObjectRecordRef>;
    /// How many survivors this capture moved rather than copied (reused
    /// moves). Read once at the end of the `Check` phase, which requires the
    /// inventory count to equal the copy certificates plus this; `0` for
    /// `NoCaptureMoves`.
    fn moved(&self) -> usize;
    /// Give up the sources and proofs of a retired preparation.
    ///
    /// Called once by `take_retired_owners` when final capture consumes the
    /// preparation, after `into_captured_objects` and before
    /// [`Self::take_captured`] (which still takes the reused moves). The
    /// result is released later, a bounded amount per GC step, through
    /// [`Self::discard_one`], so dropping a large map costs no single step.
    fn retire(&mut self) -> Self::Retired;
    /// Discard one retired entry; `false` once none is left. Called by
    /// `ControlPreparationOwners::discard_one` from final capture's budgeted
    /// release loop (one call per work unit); `NoCaptureMoves` has nothing to
    /// discard.
    fn discard_one(retired: &mut Self::Retired) -> bool;
    /// The moves, for finalization: called once when the final control
    /// capture is built from the prepared one, leaving the capture without
    /// moves. Offset-moving builds pass the result, beside the copies, to
    /// the control publication (`finalization.rs`).
    fn take_captured(&mut self) -> Self::Captured;
}

/// No moving epoch: `!` is the epoch of a mode or build without one. Its
/// records are [`NoMovingControl`], which has no value, and its capture
/// [`NoCaptureMoves`], which carries no moves.
///
/// Selected always by `ObjectTableAddressing` (`type MovingEpoch = !`), and by
/// `PersistentOffset` through `SelectedOffsetMovingEpoch` when
/// `transaction-gc-offset-moving` is off; it is then [`SelectedMovingEpoch`].
/// Instead of an epoch, the shared control codec accepts no moving wire class
/// and every control capture certifies each survivor with its own copy
/// certificate (a copy or an in-place witness).
impl GcMovingEpoch for ! {
    type Control = NoMovingControl;
    type CaptureMoves = NoCaptureMoves;
}

/// A capture without moves ([`CaptureMoves`]): no survivor is reused from a
/// moving epoch, so each one has its own copy certificate (a physical copy,
/// or an in-place witness whose replacement is its own record), and the
/// final inventory check reads the certificates in order.
///
/// **Selected by:** `GcMovingEpoch::CaptureMoves` of `!`, so it is
/// [`SelectedCaptureMoves`] in every build without
/// `transaction-gc-offset-moving` (the object table always; offsets without
/// the moving epoch).
///
/// **Compared with siblings:** `OffsetCaptureMoves` (offset moving epoch)
/// loads the predecessor control's moves and reuses them for survivors the
/// epoch already placed, recording every survivor's reference by object.
/// `NoCaptureMoves` has nothing to load or reuse: `load_next_source`
/// reports done at once, `reuse_validated` always answers `false` (take the
/// copy or witness path), and `survivor_reference` returns the `ordinal`th
/// certificate's replacement.
///
/// **State:** stateless marker (zero-sized); `Sources`, `Retired` and
/// `Captured` are `()`.
///
/// **Hot path:** GC only (control initialization, capture and
/// finalization); every hook is a constant or a slice index.
///
/// Manual: M03 3.4.7 (Post-mark maintenance); M04 4.10 step 2.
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

/// The selected addressing's moving epoch (`Addressing::MovingEpoch` of
/// `SelectedAddressing`): `OffsetMovingEpoch` with
/// `transaction-gc-offset-moving`, otherwise `!` (the object table, and
/// offsets without the feature).
pub(crate) type SelectedMovingEpoch = <SelectedAddressing as Addressing>::MovingEpoch;
/// The survivor moves of the selected moving epoch's control capture:
/// `OffsetCaptureMoves` with `transaction-gc-offset-moving`, otherwise
/// [`NoCaptureMoves`]. Used by control initialization, capture and
/// finalization.
pub(crate) type SelectedCaptureMoves = <SelectedMovingEpoch as GcMovingEpoch>::CaptureMoves;

// The offsets' moving epoch, selected in one place like the offsets' GC
// record format (`SelectedOffsetGcFormat`): `OffsetMovingEpoch` with
// `transaction-gc-offset-moving`, whose module its arm declares, else none.
cfg_select! {
    feature = "transaction-gc-offset-moving" => {
        pub(crate) mod offset_moving;
        /// The offsets' GC moving epoch in this build: `OffsetMovingEpoch`,
        /// selected by `transaction-gc-offset-moving`; the other arm is `!`.
        /// `PersistentOffset` names it as its `Addressing::MovingEpoch`.
        pub(crate) type SelectedOffsetMovingEpoch = offset_moving::OffsetMovingEpoch;
    }
    _ => {
        /// The offsets' GC moving epoch in this build: none, `!`
        /// (`transaction-gc-offset-moving` is off); the other arm is
        /// `OffsetMovingEpoch`. Defined in every build, named only by
        /// `PersistentOffset`.
        pub(crate) type SelectedOffsetMovingEpoch = !;
    }
}
