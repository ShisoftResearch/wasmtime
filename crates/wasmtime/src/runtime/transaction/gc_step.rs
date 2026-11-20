//! The steps of a persistent GC call, classified by what each does to state
//! an MVCC snapshot can read, and what each needs from the visibility before
//! it runs (step 7, `tests/transaction_gc_tla/mvcc_snapshot_gc`).
//!
//! A GC call is admitted in one of two ways. With no snapshot open and no
//! commit pending, it holds the full barrier of the visibility (MVCC: new
//! snapshots and commits are refused for the call, the history is rebased),
//! and every step may run. Otherwise an MVCC call takes a *trace admission*:
//! snapshots may begin and end during the call, a commit registered before it
//! may be published, and each step asks for what it needs:
//!
//! | Step | Runs while | Why |
//! |---|---|---|
//! | [`GcStep::Trace`]: marking slices, closing preparation, the F seal and handoff | always | the marker reads the retained E view (out-of-place records of E, the version store pinned at E); nothing is reclaimed |
//! | [`GcStep::Capture`]: the E cut, or a cycle recovered from its manifest | no commit is pending | E is the visible stamp; a commit past its durable commit point but not stamped would be in E's inventory but not at E: snapshots at E (which pass the reclamation rule) still reach what it unlinked, and in-place E reads miss it (model `bad_capture_pending_*`) |
//! | [`GcStep::Reclaim`]: forgetting dead objects, whole-dead retirement, copying, control retirement | no snapshot older than E | a snapshot older than E can reach objects that are garbage at E; a snapshot at or after E cannot (serializable certification, `bad_no_read_validation`); reclaimed objects take their MVCC history with them (`bad_keep_collected_history`); under delayed install their images are installed first (`bad_reclaim_uninstalled_redo`) |
//! | [`GcStep::Quiescent`]: in-place compaction that moves a home, maintenance replay | the call holds the full barrier | compaction moves homes the version store names and needs it drained, which needs the full rebase; replay is a rare error path |
//!
//! When snapshot reads resolve superseded records (offset addressing,
//! [`RECLAIM_NEEDS_QUIESCENCE`]), reclamation is a quiescent step too.

use super::visibility::{CommitTimestamp, SelectedVisibility, Visibility};

/// One step of a persistent GC call, by its effect on what a snapshot reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GcStep {
    /// Marking over the retained E view, closing preparation, F seal and
    /// handoff. Reads E; reclaims nothing.
    Trace,
    /// The E cut: capture, or recovering a cycle's E from its manifest.
    Capture,
    /// Makes dead objects unreadable: forgetting, retirement, copying.
    Reclaim,
    /// Needs the full barrier: in-place compaction, maintenance replay.
    Quiescent,
}

/// What a GC step needs from the visibility under a trace admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GcVisibilityNeed {
    Nothing,
    /// No commit between its registration and its stamp.
    NoPendingCommit,
    /// Every open snapshot is at or after this stamp (the cycle's E).
    NoSnapshotBefore(CommitTimestamp),
    /// No snapshot and no pending commit, held for the whole call: only the
    /// full barrier provides it.
    Quiescent,
}

const MULTIVERSION: bool = <SelectedVisibility as Visibility>::MULTIVERSION;

/// Derived fact (visibility x addressing x logging): a snapshot reads old
/// versions from superseded durable records, which reclamation retires, so
/// under MVCC a reclaiming step waits for no snapshot at all.
pub(crate) const RECLAIM_NEEDS_QUIESCENCE: bool =
    MULTIVERSION && super::components::derived::SNAPSHOT_HISTORY_IN_RECORDS;

const _: () = assert!(
    RECLAIM_NEEDS_QUIESCENCE
        == cfg!(all(
            feature = "transaction-mvcc",
            feature = "transaction-address-offset",
            not(any(
                feature = "transaction-logging-undo",
                feature = "transaction-logging-redo"
            ))
        ))
);

impl GcStep {
    /// What this step needs, for a cycle whose E cut is `e`.
    pub(crate) const fn need(self, e: CommitTimestamp) -> GcVisibilityNeed {
        match self {
            Self::Trace => GcVisibilityNeed::Nothing,
            Self::Capture => GcVisibilityNeed::NoPendingCommit,
            Self::Reclaim if RECLAIM_NEEDS_QUIESCENCE => GcVisibilityNeed::Quiescent,
            Self::Reclaim => GcVisibilityNeed::NoSnapshotBefore(e),
            Self::Quiescent => GcVisibilityNeed::Quiescent,
        }
    }
}
