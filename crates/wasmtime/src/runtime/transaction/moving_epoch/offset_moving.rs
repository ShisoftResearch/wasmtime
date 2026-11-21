//! The offset moving epoch (`transaction-gc-offset-moving`), selected as
//! `PersistentOffset::MovingEpoch`.
use super::GcMovingEpoch;

/// The moving epoch of offset addressing: the moving control records of
/// `persist/gc_control/moving.rs` and the capture moves of
/// `state/control_capture/moving.rs`.
#[derive(Debug)]
pub(crate) struct OffsetMovingEpoch;

impl GcMovingEpoch for OffsetMovingEpoch {
    type Control = super::super::persist::gc_control::moving::MovingControl;
    type CaptureMoves = super::super::state::OffsetCaptureMoves;
}
