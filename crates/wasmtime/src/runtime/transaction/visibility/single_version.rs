use super::{
    BASELINE_TIMESTAMP, CommitTimestamp, GlobalSnapshot, GranuleId, ObjectId, ObjectPayload,
    ObjectRead, ObjectReadResult, TableGranuleSnapshot, Visibility, VisibilityState,
};
use crate::prelude::*;

/// Single-version visibility passes through to the current transaction state.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SingleVersionVisibility;

impl SingleVersionVisibility {
    /// Test-only.
    #[cfg(test)]
    pub(crate) const fn is_multiversion(&self) -> bool {
        false
    }
}

/// Single-version visibility keeps nothing beyond the shared transaction
/// state: no commit outlives the call that began it.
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
