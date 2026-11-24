#[cfg(test)]
use super::ObjectPayload;
use super::{
    BASELINE_TIMESTAMP, CommitTimestamp, GlobalSnapshot, GranuleId, ObjectId, ObjectRead,
    ObjectReadResult, TableGranuleSnapshot, Visibility, VisibilityState,
};
use crate::prelude::*;

/// Single-version visibility: every transactional read returns the live
/// value, by calling the `current` closure it is given. Implements
/// `Visibility` (and, in `vm/libcalls/single_version_commit.rs`,
/// `CommitDriver`).
///
/// **Selected by:** `SelectedVisibility` when the cargo feature
/// `transaction-mvcc` is off: the default. Run-time name:
/// `TransactionVisibilityMode::SingleVersion`. Unit-test builds with MVCC
/// also compile it, for its typed-read tests.
///
/// **Compared with siblings:** `MvccVisibility` keeps version chains and
/// answers reads at a snapshot timestamp; this keeps no history, so
/// isolation comes from concurrency control alone. Every first read of a
/// granule enters the policy (`acquire_granule_read`), reads outside the
/// granule lock carry epoch witnesses (`READ_WITNESSES`, hence the `bool`
/// back-off), and a commit validates reads and writes under the
/// certification permit (or strict 2PL's locks). It keeps every
/// home-version-store and GC hook at its default: no snapshot pin, a full GC
/// barrier always available, nothing to forget. The trade-off: no snapshot
/// bookkeeping or version memory, but readers conflict with writers.
///
/// **State:** stateless marker; its per-transaction state is the zero-sized
/// `SingleVersionState` and its `Snapshot` is `()`.
///
/// **Hot path:** on the default (Zero) path. Begin and finish are no-ops
/// that cannot fail; every read is one call of `current`, with no lock, map
/// lookup or allocation of its own.
///
/// Manual: M01 1.5 (Interface: `Visibility`, implementations compared).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SingleVersionVisibility;

/// The per-transaction state of single-version visibility
/// (`VisibilityState`): zero-sized, because no single-version commit
/// outlives the call that began it.
///
/// **Selected by:** `SingleVersionVisibility::State`, so the default build
/// (no `transaction-mvcc`); a const assert in `visibility.rs` checks it is
/// zero-sized there.
///
/// **Compared with siblings:** `MvccState` holds the MVCC terminal commit in
/// flight and so can refuse operations and keep a workspace through unwind;
/// this one never reports a pending commit and never refuses.
///
/// **State:** stateless marker.
///
/// **Hot path:** every hook is an inlined constant; the state field costs no
/// space.
///
/// Manual: M01 1.5 (Interface: `Visibility`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SingleVersionState;

impl VisibilityState for SingleVersionState {
    #[inline(always)]
    fn terminal_commit_pending(&self) -> bool {
        false
    }
    #[inline(always)]
    fn ensure_no_terminal_commit(&self) -> Result<()> {
        Ok(())
    }
    #[inline(always)]
    fn take_workspace(&mut self) -> Self {
        Self
    }
    #[inline(always)]
    fn install_workspace(&mut self, _workspace: Self) {}
}

impl Visibility for SingleVersionVisibility {
    const KIND: super::super::TransactionVisibilityMode =
        super::super::TransactionVisibilityMode::SingleVersion;

    type Snapshot = ();
    type State<A: crate::runtime::transaction::Addressing> = SingleVersionState;
    type ReadBackoff = bool;

    fn begin_snapshot(&self) -> Result<Self::Snapshot> {
        Ok(())
    }

    fn snapshot_timestamp(_snapshot: &Self::Snapshot) -> CommitTimestamp {
        BASELINE_TIMESTAMP
    }

    fn finish_snapshot(&self, _snapshot: Self::Snapshot) -> Result<()> {
        Ok(())
    }

    fn read_memory<F>(
        &self,
        _snapshot: CommitTimestamp,
        _granule: GranuleId,
        current: F,
    ) -> Result<Vec<u8>>
    where
        F: FnOnce() -> Result<Vec<u8>>,
    {
        current()
    }

    fn read_memory_size<F>(
        &self,
        _snapshot: CommitTimestamp,
        _granule: GranuleId,
        current: F,
    ) -> Result<u64>
    where
        F: FnOnce() -> Result<u64>,
    {
        current()
    }

    fn read_global<F>(
        &self,
        _snapshot: CommitTimestamp,
        _granule: GranuleId,
        current: F,
    ) -> Result<GlobalSnapshot>
    where
        F: FnOnce() -> Result<GlobalSnapshot>,
    {
        current()
    }

    fn read_table<F>(
        &self,
        _snapshot: CommitTimestamp,
        _granule: GranuleId,
        current: F,
    ) -> Result<TableGranuleSnapshot>
    where
        F: FnOnce() -> Result<TableGranuleSnapshot>,
    {
        current()
    }

    fn read_table_size<F>(
        &self,
        _snapshot: CommitTimestamp,
        _granule: GranuleId,
        current: F,
    ) -> Result<u64>
    where
        F: FnOnce() -> Result<u64>,
    {
        current()
    }

    #[cfg(test)]
    fn read_object<F>(
        &self,
        _snapshot: CommitTimestamp,
        _object: ObjectId,
        current: F,
    ) -> Result<Option<ObjectPayload>>
    where
        F: FnOnce() -> Result<Option<ObjectPayload>>,
    {
        current()
    }

    fn read_object_request<F>(
        &self,
        _snapshot: CommitTimestamp,
        _object: ObjectId,
        _request: ObjectRead,
        current: F,
    ) -> Result<Option<ObjectReadResult>>
    where
        F: FnOnce() -> Result<Option<ObjectReadResult>>,
    {
        current()
    }
}
