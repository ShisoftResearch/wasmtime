//! The offset moving epoch (`transaction-gc-offset-moving`), selected as
//! `PersistentOffset::MovingEpoch`.
use super::GcMovingEpoch;

/// The moving epoch of offset addressing (`GcMovingEpoch`): the moving
/// control records of `persist/gc_control/moving.rs` (`Control =
/// MovingControl`, wire classes 7-10) and the capture moves of
/// `state/control_capture/moving.rs` (`CaptureMoves = OffsetCaptureMoves`).
///
/// **Selected by:** the cargo feature `transaction-gc-offset-moving` (which
/// implies `transaction-address-offset` and `transaction-gc-retained`), as
/// `SelectedOffsetMovingEpoch`, which `PersistentOffset` names as its
/// `Addressing::MovingEpoch`; it is then `SelectedMovingEpoch`. The format
/// fact is `OffsetMovingGcFormat::GC_MOVING_EPOCH`.
///
/// **Compared with siblings:** `!` (no epoch) leaves offset survivors where
/// they lie, so a chunk stays as long as it holds a live version. With this
/// epoch, a completed cycle of a collector with offset relocation
/// (`RetainedGraph`, `ParallelSnapshot`) copies the whole live graph to
/// fresh records and rewrites every physical word, recording the moves,
/// rewritten roots, the epoch record and the trace rebind as control
/// records; the next control capture reuses those moves instead of
/// witnessing again. The cost is an exclusive epoch (no transaction runs),
/// control bootstrapped before marking, and, over in-place homes, an epoch
/// that waits (is skipped) until the home version store is drained.
///
/// **State:** stateless marker; the trait has only associated types.
///
/// **Hot path:** none on transactions; GC only.
///
/// Manual: M03 3.4.7 (Post-mark maintenance); M04 4.5 ("In-place homes on
/// offsets").
#[derive(Debug)]
pub(crate) struct OffsetMovingEpoch;

impl GcMovingEpoch for OffsetMovingEpoch {
    type Control = super::super::persist::gc_control::moving::MovingControl;
    type CaptureMoves = super::super::state::OffsetCaptureMoves;
}
