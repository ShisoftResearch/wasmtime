//! Recovery assertions at quiescent checkpoints in single-threaded fixtures.
use std::path::Path;
use wasmtime::_internal::transaction_persistence::TransactionPersistenceRecoveredRegion;

/// Recover an independent copy instead of opening a second mutable execution
/// runtime over storage still owned by the fixture's live Store. Call only
/// between completed synchronous guest calls, without a concurrent writer.
/// Actual Store close/reopen checks continue to use the original storage.
pub fn inspect_quiescent_log_snapshot(
    path: &Path,
) -> wasmtime::Result<TransactionPersistenceRecoveredRegion> {
    let snapshot = tempfile::tempdir()?;
    let image = snapshot.path().join("committed-log");
    std::fs::copy(path, &image)?;
    wasmtime::_internal::transaction_persistence::reopen_and_recover_file_backed_region(&image)
}
