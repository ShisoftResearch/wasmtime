use super::config::BackendKind;
use crate::prelude::*;
use crate::runtime::transaction::direct_chain::DirectChainCountersSnapshot;
use crate::runtime::transaction::home_versions::HomeStoreCountersSnapshot;
use crate::runtime::transaction::{
    GcMvccMode, ObjectTable, PersistentGcBudget, TransactionRegionRuntime, TransactionState,
    combine_operation_and_cleanup_results,
};
use crate::runtime::vm::TMemory;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) const CONFLICT_MARKERS: &[&str] = &[
    "transaction read conflict",
    "transaction write conflict",
    "transaction conflict would wait",
    "transaction was conflict-aborted",
    "transaction MVCC certification conflict",
];

pub(super) struct BenchmarkStorage {
    backend: BackendKind,
    runtime: TransactionRegionRuntime,
    tmemory: Arc<Mutex<TMemory>>,
    /// Identifies this storage's per-worker TMemory instances (see
    /// `worker_tmemory`); they die with it.
    worker_token: Arc<()>,
    file_paths: Option<BenchmarkFilePaths>,
    object_table: Mutex<ObjectTable>,
    mvcc_versions_created: AtomicU64,
}

struct BenchmarkFilePaths {
    directory: tempfile::TempDir,
    tmemory: PathBuf,
    transaction_log: PathBuf,
}

#[derive(Debug)]
pub(super) struct CommitObservation {
    pub wrote: bool,
    pub mvcc_versions_created: u64,
}

pub(super) enum AttemptOutcome<T> {
    Committed(T),
    Conflict,
}

pub(super) struct GcBarrierObservation {
    pub elapsed: Duration,
    pub policy_mode: &'static str,
    pub resident_versions_before: u64,
    pub resident_versions_after: u64,
    pub barrier_removed_versions: u64,
    pub opportunistically_pruned_versions: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct VersionCounterSnapshot {
    pub created: u64,
    pub resident: u64,
    pub opportunistically_pruned: u64,
    /// The in-place home version store's counters, when the compiled logging
    /// scheme keeps one (`LoggingScheme::VersionStore`: Undo, Redo).
    pub home_store: Option<HomeStoreCountersSnapshot>,
    /// Rule B's counters, where it applies (`direct_chain::RULE_B`: offsets,
    /// every logging scheme).
    pub rule_b: Option<DirectChainCountersSnapshot>,
    /// How persistent GC calls met open snapshots (step 7).
    #[cfg(feature = "transaction-mvcc")]
    pub mvcc_gc: crate::runtime::transaction::mvcc::MvccGcSnapshotCounters,
}

/// Log blocks (512 KiB each) of a `file-backed` cell's transaction log.
const FILE_BACKED_LOG_BLOCKS: u32 = 4096;

impl BenchmarkStorage {
    pub(super) fn new(backend: BackendKind) -> Result<Arc<Self>> {
        Self::with_file_log_blocks(backend, FILE_BACKED_LOG_BLOCKS)
    }

    /// [`Self::new`] with a `file-backed` log of `file_log_blocks` blocks.
    fn with_file_log_blocks(backend: BackendKind, file_log_blocks: u32) -> Result<Arc<Self>> {
        let (runtime, tmemory, file_paths) = match backend {
            BackendKind::Vmemory => (
                TransactionRegionRuntime::new_for_test(),
                TMemory::new_vmemory(1)?,
                None,
            ),
            BackendKind::FileBacked => {
                let directory = tempfile::Builder::new()
                    .prefix("wasmtime-transaction-benchmark-")
                    .tempdir()?;
                let tmemory_path = directory.path().join("tmemory.bin");
                let transaction_log = directory.path().join("transaction-log.bin");
                let runtime = TransactionRegionRuntime::create_file_backed_for_test(
                    &tmemory_path,
                    &transaction_log,
                    file_log_blocks,
                )?;
                let shared = runtime
                    .shared_file_backed_storage()?
                    .context("benchmark file-backed runtime has no shared storage config")?;
                let tmemory = TMemory::new_with_execution_owner(
                    shared.transaction_config()?,
                    1,
                    Some(1),
                    runtime.storage_execution_owner()?,
                )?;
                runtime.record_file_backed_tmemory_pages(1)?;
                (
                    runtime,
                    tmemory,
                    Some(BenchmarkFilePaths {
                        directory,
                        tmemory: tmemory_path,
                        transaction_log,
                    }),
                )
            }
            BackendKind::OptanePmem => {
                let parent = std::env::var_os(super::config::PMEM_DIRECTORY_ENV).with_context(
                    || {
                        format!(
                            "optane-pmem backend requires {}",
                            super::config::PMEM_DIRECTORY_ENV
                        )
                    },
                )?;
                let directory = tempfile::Builder::new()
                    .prefix("wasmtime-transaction-benchmark-")
                    .tempdir_in(parent)?;
                let tmemory_path = directory.path().join("tmemory.bin");
                let transaction_log = directory.path().join("transaction-log.bin");
                let runtime = TransactionRegionRuntime::default();
                // A committed linear-memory transaction's 512 KiB log block
                // is retired at commit, but one that cannot be (for example
                // while a chunk retirement is outstanding) waits for
                // persistent GC, which the benchmark does not run.
                let log_blocks = match std::env::var(super::config::PMEM_LOG_BLOCKS_ENV) {
                    Ok(value) => value.parse::<u32>().with_context(|| {
                        format!("{} must be a block count", super::config::PMEM_LOG_BLOCKS_ENV)
                    })?,
                    Err(_) => 4096,
                };
                runtime.transition_to_created_persistent_storage(
                    crate::runtime::transaction::storage::PersistentStorageBackend::OptanePmem,
                    &tmemory_path,
                    &transaction_log,
                    log_blocks,
                    |shared| {
                        let mut state = TransactionState::default();
                        state.set_shared_region_runtime(Some(runtime.clone()));
                        state.create_shared_file_backed_durable_log_during_storage_transition(
                            shared,
                        )
                    },
                )?;
                let shared = runtime
                    .shared_file_backed_storage()?
                    .context("benchmark optane runtime has no shared storage config")?;
                let tmemory = TMemory::new_with_execution_owner(
                    shared.transaction_config()?,
                    1,
                    Some(1),
                    runtime.storage_execution_owner()?,
                )?;
                runtime.record_file_backed_tmemory_pages(1)?;
                (
                    runtime,
                    tmemory,
                    Some(BenchmarkFilePaths {
                        directory,
                        tmemory: tmemory_path,
                        transaction_log,
                    }),
                )
            }
        };
        let mut object_table = ObjectTable::default();
        object_table.set_shared_region_runtime(Some(runtime.clone()));
        Ok(Arc::new(Self {
            backend,
            runtime,
            tmemory: Arc::new(Mutex::new(tmemory)),
            worker_token: Arc::new(()),
            file_paths,
            object_table: Mutex::new(object_table),
            mvcc_versions_created: AtomicU64::new(0),
        }))
    }

    pub(super) fn new_transaction_state(&self) -> Result<TransactionState> {
        let mut state = TransactionState::default();
        if self.backend.is_durable() {
            let shared = self
                .runtime
                .shared_file_backed_storage()?
                .context("benchmark file-backed runtime has no shared storage config")?;
            state.set_shared_region_runtime(Some(self.runtime.clone()));
            state.open_shared_file_backed_durable_log(&shared)?;
        }
        Ok(state)
    }

    /// Open the file-backed log with cold writer restoration, which, unlike
    /// a worker state's join, requires an idle cohort.
    #[cfg(test)]
    pub(super) fn cold_open_durable_log_for_test(&self) -> Result<()> {
        ensure!(
            self.backend == BackendKind::FileBacked,
            "cold durable-log open is file-backed"
        );
        let shared = self
            .runtime
            .shared_file_backed_storage()?
            .context("benchmark file-backed runtime has no shared storage config")?;
        crate::runtime::transaction::TxDurableLog::open_file_backed_with_allocator_lock_for_execution(
            shared.tx_log_path(),
            shared.durable_log_allocator_lock(),
            self.runtime.storage_execution_owner()?,
        )
        .map(drop)
    }

    pub(super) fn begin(&self, state: &mut TransactionState) -> Result<()> {
        state.begin_with_region_runtime(&self.runtime).map(|_| ())
    }

    /// The TMemory this worker thread commits through. Durable backends give
    /// every worker its own instance over the shared file, as separate Stores
    /// do: concurrency control lives in the shared region runtime, record
    /// versions in the file's shared counters, so workers never share a lock.
    /// That holds under MVCC too (snapshot versions live in the shared MVCC
    /// runtime, not in the instance); with one shared instance its mutex
    /// serialized the MVCC kernel's workers (cost model, section 6 item 3).
    /// Volatile memory has no shared file, so it keeps the one shared
    /// instance.
    fn worker_tmemory(&self) -> Result<Arc<Mutex<TMemory>>> {
        if !self.backend.is_durable() {
            return Ok(self.tmemory.clone());
        }
        std::thread_local! {
            static WORKER_TMEMORY: core::cell::RefCell<
                Vec<(std::sync::Weak<()>, Arc<Mutex<TMemory>>)>,
            > = const { core::cell::RefCell::new(Vec::new()) };
        }
        let token = Arc::downgrade(&self.worker_token);
        if let Some(found) = WORKER_TMEMORY.with(|workers| {
            let mut workers = workers.borrow_mut();
            workers.retain(|(owner, _)| owner.strong_count() > 0);
            workers
                .iter()
                .find(|(owner, _)| owner.ptr_eq(&token))
                .map(|(_, tmemory)| tmemory.clone())
        }) {
            return Ok(found);
        }
        let shared = self
            .runtime
            .shared_file_backed_storage_for_store_adoption()?
            .context("benchmark durable runtime has no shared storage config")?;
        let mut tmemory = TMemory::new_with_execution_owner(
            shared.transaction_config()?,
            1,
            Some(1),
            self.runtime.storage_execution_owner()?,
        )?;
        tmemory.seed_granule_version_floor(self.runtime.shared_file_backed_tmemory_version_floor()?)?;
        let tmemory = Arc::new(Mutex::new(tmemory));
        WORKER_TMEMORY.with(|workers| workers.borrow_mut().push((token, tmemory.clone())));
        Ok(tmemory)
    }

    /// Run a TMemory access with the worker's TMemory locked. A conflict wait
    /// (wait-die, wound-wait) must not happen with that lock held: workers on
    /// the volatile backend share one TMemory, and the lock holder may be the
    /// transaction being waited for. Such waits are deferred, done unlocked,
    /// and the access retried; the transaction keeps its locks meanwhile.
    fn with_tmemory<T>(
        &self,
        state: &mut TransactionState,
        mut access: impl FnMut(&mut TransactionState, &TMemory) -> Result<T>,
    ) -> Result<T> {
        let tmemory = self.worker_tmemory()?;
        loop {
            let result = {
                let tmemory = tmemory
                    .lock()
                    .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
                state.with_deferred_conflict_waits(|state| access(state, &tmemory))
            };
            match state.take_deferred_conflict_wait() {
                Some(wait) => state.complete_deferred_conflict_wait(wait)?,
                None => return result,
            }
        }
    }

    pub(super) fn read_u64(&self, state: &mut TransactionState, addr: u64) -> Result<u64> {
        let bytes = self.with_tmemory(state, |state, tmemory| {
            state.read_tmemory_owned(None, 0, addr, size_of::<u64>(), tmemory)
        })?;
        Ok(u64::from_le_bytes(bytes.try_into().map_err(|_| {
            crate::format_err!("benchmark u64 read returned the wrong byte count")
        })?))
    }

    pub(super) fn stage_u64(
        &self,
        state: &mut TransactionState,
        addr: u64,
        value: u64,
    ) -> Result<()> {
        self.with_tmemory(state, |state, tmemory| {
            state.stage_tmemory_write_owned(None, 0, addr, &value.to_le_bytes(), tmemory)
        })
    }

    pub(super) fn commit(&self, state: &mut TransactionState) -> Result<CommitObservation> {
        #[cfg(feature = "transaction-mvcc")]
        let staged_versions = state.benchmark_mvcc_version_count_for_commit()?;
        #[cfg(not(feature = "transaction-mvcc"))]
        let staged_versions = 0;

        let tmemory = self.worker_tmemory()?;
        let commit = state.commit_single_tmemory_for_benchmark(&tmemory);
        #[cfg(feature = "transaction-mvcc")]
        self.record_mvcc_versions_created(
            state.take_benchmark_committed_mvcc_versions_after_error(),
        )?;
        let wrote = commit?;
        let mvcc_versions_created = if wrote { staged_versions } else { 0 };
        self.record_mvcc_versions_created(mvcc_versions_created)?;
        Ok(CommitObservation {
            wrote,
            mvcc_versions_created,
        })
    }

    fn record_mvcc_versions_created(&self, count: u64) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        self.mvcc_versions_created
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(count)
            })
            .map_err(|_| crate::format_err!("benchmark MVCC created-version overflow"))?;
        Ok(())
    }

    pub(super) fn finish_attempt<T>(
        &self,
        state: &mut TransactionState,
        result: Result<T>,
    ) -> Result<AttemptOutcome<T>> {
        let result = result.and_then(|value| self.commit(state).map(|_| value));
        let internal_cleanup_failed = state.take_benchmark_cleanup_failure_for_test();
        match result {
            Ok(value) => {
                ensure!(
                    !internal_cleanup_failed,
                    "benchmark transaction cleanup failed before attempt completion"
                );
                Ok(AttemptOutcome::Committed(value))
            }
            Err(error) => {
                let is_conflict = {
                    let message = format!("{error:#}");
                    CONFLICT_MARKERS
                        .iter()
                        .any(|marker| message.contains(marker))
                };
                // A conflict restart keeps its age under wait-die and
                // wound-wait, as on the runtime's conflict exits (`func.rs`).
                if is_conflict {
                    state.note_conflict_restart();
                }
                let cleanup = self.abort_if_active(state);
                let outer_cleanup_failed = state.take_benchmark_cleanup_failure_for_test();
                let cleanup_failed =
                    internal_cleanup_failed || cleanup.is_err() || outer_cleanup_failed;
                if is_conflict && !cleanup_failed {
                    return Ok(AttemptOutcome::Conflict);
                }
                combine_operation_and_cleanup_results(
                    Err(error),
                    cleanup,
                    "failed to abort benchmark transaction attempt",
                )
            }
        }
    }

    pub(super) fn abort_if_active(&self, state: &mut TransactionState) -> Result<()> {
        if state.active_transaction().is_some() {
            state.abort()?;
        }
        Ok(())
    }

    pub(super) fn version_counter_snapshot(&self) -> Result<VersionCounterSnapshot> {
        runtime_version_counter_snapshot(
            &self.runtime,
            self.mvcc_versions_created.load(Ordering::Relaxed),
        )
    }

    pub(super) fn validate_lifecycle(&self) -> Result<()> {
        validate_runtime_lifecycle(&self.runtime)
    }

    pub(super) fn run_gc_barrier(&self) -> Result<GcBarrierObservation> {
        let mode = self.runtime.persistent_gc_mode_for_test()?;
        let policy_mode = match mode {
            GcMvccMode::CurrentStateOnly => "current-state-only",
            GcMvccMode::MvccCompliant => "mvcc-compliant",
        };
        #[cfg(feature = "transaction-mvcc")]
        let (resident_versions_before, opportunistic_before) = {
            let visibility = self.runtime.visibility_for_test();
            (
                u64::try_from(visibility.runtime().total_version_count_for_test()?)
                    .context("benchmark resident MVCC version count does not fit u64")?,
                visibility.opportunistically_pruned_version_count_for_test(),
            )
        };
        #[cfg(not(feature = "transaction-mvcc"))]
        let (resident_versions_before, opportunistic_before) = (0u64, 0u64);

        let mut state = TransactionState::default();
        state.set_shared_region_runtime(Some(self.runtime.clone()));
        let started = Instant::now();
        state.persistent_gc_maintenance_step(
            &mut *self.object_table.lock().unwrap(),
            PersistentGcBudget::objects(1),
        )?;
        let elapsed = started.elapsed();

        #[cfg(feature = "transaction-mvcc")]
        let (resident_versions_after, opportunistic_after) = {
            let visibility = self.runtime.visibility_for_test();
            (
                u64::try_from(visibility.runtime().total_version_count_for_test()?)
                    .context("benchmark resident MVCC version count does not fit u64")?,
                visibility.opportunistically_pruned_version_count_for_test(),
            )
        };
        #[cfg(not(feature = "transaction-mvcc"))]
        let (resident_versions_after, opportunistic_after) = (0u64, 0u64);

        Ok(GcBarrierObservation {
            elapsed,
            policy_mode,
            resident_versions_before,
            resident_versions_after,
            barrier_removed_versions: resident_versions_before
                .checked_sub(resident_versions_after)
                .context("benchmark GC barrier increased resident MVCC versions")?,
            opportunistically_pruned_versions: opportunistic_after
                .checked_sub(opportunistic_before)
                .context("benchmark opportunistic MVCC pruning counter regressed")?,
        })
    }
}

/// The version and in-place store counters of `runtime`; `created` is the
/// caller's count of MVCC versions its commits created.
pub(super) fn runtime_version_counter_snapshot(
runtime: &TransactionRegionRuntime,
created: u64,
) -> Result<VersionCounterSnapshot> {
    #[cfg(feature = "transaction-mvcc")]
    let (resident, opportunistically_pruned) = {
        let visibility = runtime.visibility_for_test();
        (
            u64::try_from(visibility.runtime().total_version_count_for_test()?)
                .context("benchmark resident MVCC version count does not fit u64")?,
            visibility.opportunistically_pruned_version_count_for_test(),
        )
    };
    #[cfg(not(feature = "transaction-mvcc"))]
    let (resident, opportunistically_pruned) = (0, 0);

    Ok(VersionCounterSnapshot {
        created,
        resident,
        opportunistically_pruned,
        home_store: runtime.home_store_counters(),
        rule_b: runtime.direct_chain().counters(),
        #[cfg(feature = "transaction-mvcc")]
        mvcc_gc: runtime.visibility_for_test().gc_snapshot_counters()?,
    })
}

/// Fail if `runtime` holds a certification permit or snapshot that a
/// finished cell should have released.
pub(super) fn validate_runtime_lifecycle(runtime: &TransactionRegionRuntime) -> Result<()> {
    #[cfg(any(
        not(feature = "transaction-cc-strict-2pl"),
        feature = "transaction-mvcc"
    ))]
    {
        #[cfg(feature = "transaction-mvcc")]
        let (acquired, active_permits) = runtime.mvcc_certification_counts_for_test()?;
        #[cfg(not(feature = "transaction-mvcc"))]
        let (acquired, active_permits) =
            runtime.optimistic_certification_counts_for_test()?;
        ensure!(
            active_permits == 0,
            "benchmark leaked lifecycle resources (active certification permits: {active_permits}; acquired certification permits: {acquired})"
        );
    }
    #[cfg(feature = "transaction-mvcc")]
    {
        let (active, begun, finished, dropped) = runtime
            .visibility_for_test()
            .snapshot_lifecycle_counts_for_test()?;
        ensure!(
            finished
                .checked_add(dropped)
                .and_then(|completed| completed.checked_add(active))
                == Some(begun),
            "benchmark snapshot lifecycle is inconsistent (active: {active}, begun: {begun}, finished: {finished}, dropped: {dropped})"
        );
        ensure!(
            active == 0,
            "benchmark leaked lifecycle resources (active snapshots: {active}; begun: {begun}; finished: {finished}; dropped: {dropped})"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::clear_current_thread_transaction_on_drop_for_test;
    use std::sync::{Arc, Barrier};

    fn committed_u64(storage: &BenchmarkStorage, addr: u64) -> u64 {
        let mut state = storage.new_transaction_state().unwrap();
        storage.begin(&mut state).unwrap();
        let value = storage.read_u64(&mut state, addr).unwrap();
        assert!(matches!(
            storage.finish_attempt(&mut state, Ok(())).unwrap(),
            AttemptOutcome::Committed(())
        ));
        value
    }

    #[test]
    fn vmemory_rmw_commits() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();
        let mut state = storage.new_transaction_state().unwrap();

        storage.begin(&mut state).unwrap();
        let value = storage.read_u64(&mut state, 0).unwrap();
        storage.stage_u64(&mut state, 0, value + 1).unwrap();
        let observation = storage.commit(&mut state).unwrap();

        assert!(observation.wrote);
        assert_eq!(committed_u64(&storage, 0), 1);
    }

    /// A committed linear-memory transaction's log block is retired once the
    /// next one commits, so the log stays bounded, in every logging scheme.
    #[test]
    fn file_backed_commits_retire_committed_image_logs() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::FileBacked).unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        let mut live = Vec::new();
        for _ in 0..20 {
            storage.begin(&mut state).unwrap();
            let value = storage.read_u64(&mut state, 0).unwrap();
            storage.stage_u64(&mut state, 0, value + 1).unwrap();
            assert!(storage.commit(&mut state).unwrap().wrote);
            live.push(state.live_log_blocks_for_test());
        }
        assert_eq!(committed_u64(&storage, 0), 20);
        assert!(
            live[5..].windows(2).all(|w| w[0] == w[1]),
            "log blocks kept growing: {live:?}"
        );
    }

    /// Steady-state commits never refresh the allocator image: they allocate
    /// inside arenas (see `block_region::arenas`).
    #[test]
    fn file_backed_commits_skip_allocator_rebuilds() {
        use crate::runtime::vm::block_region::image_refresh_counter;
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::FileBacked).unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        let commit = |state: &mut _| {
            storage.begin(state).unwrap();
            let value = storage.read_u64(state, 0).unwrap();
            storage.stage_u64(state, 0, value + 1).unwrap();
            assert!(storage.commit(state).unwrap().wrote);
        };
        commit(&mut state);
        let _ = image_refresh_counter::take();
        for _ in 0..16 {
            commit(&mut state);
        }
        // Commits allocate inside arenas and never refresh the whole image.
        let (skipped, rebuilt) = image_refresh_counter::take();
        assert_eq!(rebuilt, 0, "{rebuilt} rebuilds in 16 steady-state commits");
        assert_eq!(skipped, 0, "{skipped} refreshes on the commit path");
        assert_eq!(committed_u64(&storage, 0), 17);
    }

    #[test]
    fn file_backed_rmw_flushes_and_removes_temporary_directory() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::FileBacked).unwrap();
        let paths = storage.file_paths.as_ref().unwrap();
        let directory = paths.directory.path().to_path_buf();
        let tmemory_path = paths.tmemory.clone();
        let mut state = storage.new_transaction_state().unwrap();

        storage.begin(&mut state).unwrap();
        let value = storage.read_u64(&mut state, 0).unwrap();
        storage.stage_u64(&mut state, 0, value + 1).unwrap();
        assert!(storage.commit(&mut state).unwrap().wrote);

        let bytes = std::fs::read(&tmemory_path).unwrap();
        assert_eq!(&bytes[..8], &1u64.to_le_bytes());
        drop(state);
        drop(storage);
        assert!(!directory.exists());
    }

    /// Runs only where `WASMTIME_TRANSACTION_BENCH_PMEM_DIR` names a fsdax
    /// directory, e.g. on the Optane server.
    #[cfg(feature = "transaction-storage-optane")]
    #[test]
    fn optane_pmem_rmw_commits_through_fsdax() {
        if std::env::var_os(super::super::config::PMEM_DIRECTORY_ENV).is_none() {
            eprintln!("skipping: no fsdax benchmark directory");
            return;
        }
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::OptanePmem).unwrap();
        let paths = storage.file_paths.as_ref().unwrap();
        let directory = paths.directory.path().to_path_buf();
        let tmemory_path = paths.tmemory.clone();
        let mut state = storage.new_transaction_state().unwrap();

        use crate::runtime::vm::block_region::pmem_flush_counters_for_test as flushes;
        for expected in 1..=3u64 {
            let (calls, bytes) = flushes::snapshot();
            let started = std::time::Instant::now();
            storage.begin(&mut state).unwrap();
            let value = storage.read_u64(&mut state, 0).unwrap();
            storage.stage_u64(&mut state, 0, value + 1).unwrap();
            assert!(storage.commit(&mut state).unwrap().wrote);
            let elapsed = started.elapsed();
            let (after_calls, after_bytes) = flushes::snapshot();
            eprintln!(
                "optane-commit {expected}: {:?}, {} flush calls, {} KiB flushed",
                elapsed,
                after_calls - calls,
                (after_bytes - bytes) / 1024
            );
            assert_eq!(committed_u64(&storage, 0), expected);
        }
        // The DAX tmemory file begins with a region header, so its bytes are
        // checked through the committed read above rather than at offset 0.
        assert!(tmemory_path.exists());
        drop(state);
        drop(storage);
        assert!(!directory.exists());
    }

    /// Profiling aid: 500 one-granule commits on fsdax; prints the mean.
    #[cfg(feature = "transaction-storage-optane")]
    #[test]
    #[ignore = "profiling aid; needs WASMTIME_TRANSACTION_BENCH_PMEM_DIR on fsdax"]
    fn optane_pmem_commit_profile() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        // Commit phases are timed only with the wait timers on.
        if std::env::var_os("WASMTIME_TX_PROFILE_WAITS").is_some() {
            crate::runtime::vm::block_region::wait_timer::enable();
        }
        let storage = BenchmarkStorage::new(BackendKind::OptanePmem).unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        let commits = std::env::var("WASMTIME_TX_PROFILE_COMMITS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(500);
        use crate::runtime::vm::block_region::image_refresh_counter;
        let check = std::env::var_os("WASMTIME_TX_CHECK_REFRESH_SKIPS").is_some();
        if !check {
            image_refresh_counter::measure_without_checks();
        }
        let _ = image_refresh_counter::take();
        let started = std::time::Instant::now();
        let faults = || {
            // SAFETY: getrusage only writes the zero-initialized struct.
            let mut usage: libc::rusage = unsafe { core::mem::zeroed() };
            unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut usage) };
            (usage.ru_minflt as u64, usage.ru_majflt as u64)
        };
        let faults_before = faults();
        let window = commits.min(1000);
        let mut window_started = started;
        for i in 0..commits {
            storage.begin(&mut state).unwrap();
            let value = storage.read_u64(&mut state, 0).unwrap();
            storage.stage_u64(&mut state, 0, value + 1).unwrap();
            assert!(storage.commit(&mut state).unwrap().wrote);
            if (i + 1) % window == 0 && (i + 1 == window || i + 1 == commits) {
                eprintln!(
                    "  commits {}..{}: mean {:?}",
                    i + 1 - window,
                    i + 1,
                    window_started.elapsed() / u32::try_from(window).unwrap()
                );
            }
            if (i + 1) % window == 0 {
                window_started = std::time::Instant::now();
            }
        }
        eprintln!(
            "optane-commit-profile: {commits} commits, mean {:?}",
            started.elapsed() / u32::try_from(commits).unwrap()
        );
        let faults_after = faults();
        eprintln!(
            "  page faults per commit: minor {:.2}, major {:.2}",
            (faults_after.0 - faults_before.0) as f64 / commits as f64,
            (faults_after.1 - faults_before.1) as f64 / commits as f64
        );
        let (skipped, rebuilt) = image_refresh_counter::take();
        eprintln!("  allocator refreshes: {skipped} skipped, {rebuilt} rebuilt (checked: {check})");
        for (phase, calls, nanos) in crate::runtime::transaction::state::commit_phase_timer::take() {
            eprintln!(
                "  phase {phase}: {calls} calls, mean {} ns",
                nanos / calls.max(1)
            );
        }
    }

    /// Profiling aid: like `optane_pmem_commit_profile`, with
    /// WASMTIME_TX_PROFILE_WORKERS threads committing disjoint granules on
    /// one storage. Prints per-thread commit time, allocator refreshes and
    /// commit phases.
    #[cfg(feature = "transaction-storage-optane")]
    #[test]
    #[ignore = "profiling aid; needs WASMTIME_TRANSACTION_BENCH_PMEM_DIR on fsdax"]
    fn optane_pmem_multi_worker_commit_profile() {
        use crate::runtime::vm::block_region::image_refresh_counter;
        image_refresh_counter::measure_without_checks();
        let workers = std::env::var("WASMTIME_TX_PROFILE_WORKERS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(2);
        let commits = std::env::var("WASMTIME_TX_PROFILE_COMMITS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(500);
        if std::env::var_os("WASMTIME_TX_PROFILE_WAITS").is_some() {
            crate::runtime::vm::block_region::wait_timer::enable();
        }
        // `WASMTIME_TX_PROFILE_TRACE=<dir>` writes each worker's DAX writes,
        // flushed ranges and fences during its commits to `<dir>/trace-<n>.txt`.
        let trace_dir = std::env::var_os("WASMTIME_TX_PROFILE_TRACE").map(std::path::PathBuf::from);
        if trace_dir.is_some() {
            crate::runtime::vm::block_region::io_trace::enable();
        }
        // `WASMTIME_TX_PROFILE_BACKEND=file` profiles the file-backed backend
        // (page cache, msync) to separate Optane effects from software ones.
        let backend = match std::env::var("WASMTIME_TX_PROFILE_BACKEND").as_deref() {
            Ok("file") => BackendKind::FileBacked,
            _ => BackendKind::OptanePmem,
        };
        let storage = BenchmarkStorage::new(backend).unwrap();
        let trace_dir = std::sync::Arc::new(trace_dir);
        // Every worker opens its durable log handle before any commits:
        // restoring control-writer authority requires an idle cohort.
        let opened = Arc::new(Barrier::new(usize::try_from(workers).unwrap()));
        let handles = (0..workers)
            .map(|worker| {
                let storage = storage.clone();
                let opened = opened.clone();
                let trace_dir = trace_dir.clone();
                std::thread::spawn(move || {
                    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                    let mut state = storage.new_transaction_state().unwrap();
                    opened.wait();
                    let _ = image_refresh_counter::take();
                    let _ = crate::runtime::transaction::state::commit_phase_timer::take();
                    let _ = crate::runtime::vm::block_region::wait_timer::take();
                    let _ = crate::runtime::vm::block_region::io_trace::take();
                    let started = std::time::Instant::now();
                    let mut committed = 0u64;
                    while committed < commits {
                        storage.begin(&mut state).unwrap();
                        let offset = worker * 4096;
                        let value = storage.read_u64(&mut state, offset).unwrap();
                        storage.stage_u64(&mut state, offset, value + 1).unwrap();
                        match storage.commit(&mut state) {
                            Ok(outcome) if outcome.wrote => committed += 1,
                            Ok(_) => {}
                            Err(error) => panic!("worker {worker}: {error:?}"),
                        }
                    }
                    let elapsed = started.elapsed();
                    let trace = crate::runtime::vm::block_region::io_trace::take();
                    if let Some(dir) = trace_dir.as_ref() {
                        use std::io::Write;
                        let mut out = std::io::BufWriter::new(
                            std::fs::File::create(dir.join(format!("trace-{worker}.txt"))).unwrap(),
                        );
                        for (op, mapping, offset, len) in trace {
                            writeln!(out, "{} {mapping:x} {offset} {len}", op as char).unwrap();
                        }
                    }
                    let (skipped, rebuilt) = image_refresh_counter::take();
                    let costs = image_refresh_counter::take_costs();
                    let mut phases = crate::runtime::transaction::state::commit_phase_timer::take();
                    phases.extend(crate::runtime::vm::block_region::wait_timer::take());
                    (worker, elapsed / u32::try_from(commits).unwrap(), skipped, rebuilt, costs, phases)
                })
            })
            .collect::<Vec<_>>();
        let joined = handles.into_iter().map(|h| h.join().unwrap()).collect::<Vec<_>>();
        if std::env::var_os("WASMTIME_TX_PROFILE_WAITS").is_some() {
            eprintln!(
                "contended arenas (arena, times found held): {:?}",
                crate::runtime::vm::block_region::arenas::contention::take_top(12)
            );
            eprintln!(
                "arena acquisitions over 1us/10us/100us/1ms: {:?}",
                crate::runtime::vm::block_region::arenas::contention::take_long()
            );
        }
        for joined in joined {
            let (worker, mean, skipped, rebuilt, (rebuild_ns, scans, scan_ns), phases) = joined;
            eprintln!(
                "worker {worker}: {commits} commits, mean {mean:?}; refreshes {skipped} skipped, \
                 {rebuilt} rebuilt (mean {} µs); unsealed full scans {scans} (mean {} µs)",
                rebuild_ns / rebuilt.max(1) / 1000,
                scan_ns / scans.max(1) / 1000
            );
            for (phase, calls, nanos) in phases {
                eprintln!(
                    "  phase {phase}: {calls} calls, mean {} ns, {} ns per commit",
                    nanos / calls.max(1),
                    nanos / commits.max(1)
                );
            }
        }
    }

    /// Measurement-only (logging cost model, 2026-11-27): like
    /// `optane_pmem_multi_worker_commit_profile` (disjoint one-granule
    /// read-modify-write commits per worker on one fsdax storage), with a
    /// warmup, per-commit latencies and, with `WASMTIME_TX_COST_PROBE=1`, the
    /// `cost_probe` step breakdown. `WASMTIME_TX_COST_GRANULES` granules per
    /// commit (default 1), `WASMTIME_TX_COST_WARMUP` (default 200). One
    /// `COSTJSON {...}` line per worker.
    #[cfg(feature = "transaction-storage-optane")]
    #[test]
    #[ignore = "profiling aid; needs WASMTIME_TRANSACTION_BENCH_PMEM_DIR on fsdax"]
    fn logging_cost_tmemory_commit_profile() {
        use crate::runtime::transaction::cost_probe;
        use crate::runtime::vm::block_region::image_refresh_counter;
        image_refresh_counter::measure_without_checks();
        let env = |name: &str, default: u64| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(default)
        };
        let workers = env("WASMTIME_TX_PROFILE_WORKERS", 1);
        let commits = env("WASMTIME_TX_PROFILE_COMMITS", 2000);
        let warmup = env("WASMTIME_TX_COST_WARMUP", 200);
        let granules = env("WASMTIME_TX_COST_GRANULES", 1);
        assert!(granules >= 1 && granules <= 32);
        let probe = std::env::var_os("WASMTIME_TX_COST_PROBE").is_some();
        // `WASMTIME_TX_PROFILE_WAITS=1`: also time shared locks and
        // persistence calls (`block_region::wait_timer`).
        if std::env::var_os("WASMTIME_TX_PROFILE_WAITS").is_some() {
            crate::runtime::vm::block_region::wait_timer::enable();
        }
        let storage = BenchmarkStorage::new(BackendKind::OptanePmem).unwrap();
        let opened = Arc::new(Barrier::new(usize::try_from(workers).unwrap()));
        if probe {
            cost_probe::enable();
        }
        let label = cost_probe::build_label();
        let handles = (0..workers)
            .map(|worker| {
                let storage = storage.clone();
                let opened = opened.clone();
                let label = label.clone();
                std::thread::spawn(move || {
                    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                    let mut state = storage.new_transaction_state().unwrap();
                    opened.wait();
                    let mut latencies = Vec::with_capacity(usize::try_from(commits).unwrap());
                    let mut run = |state: &mut TransactionState, latencies: Option<&mut Vec<u64>>| loop {
                        storage.begin(state).unwrap();
                        for granule in 0..granules {
                            // One 64-byte granule each, 4 KiB apart per worker.
                            let offset = worker * 4096 + granule * 64;
                            let value = storage.read_u64(state, offset).unwrap();
                            storage.stage_u64(state, offset, value + 1).unwrap();
                        }
                        let started = std::time::Instant::now();
                        cost_probe::begin();
                        let outcome = storage.commit(state);
                        cost_probe::end("tm.epilogue");
                        let elapsed = started.elapsed();
                        match outcome {
                            Ok(outcome) if outcome.wrote => {
                                if let Some(latencies) = latencies {
                                    latencies.push(u64::try_from(elapsed.as_nanos()).unwrap());
                                }
                                break;
                            }
                            Ok(_) => {}
                            Err(error) => panic!("worker {worker}: {error:?}"),
                        }
                    };
                    for _ in 0..warmup {
                        run(&mut state, None);
                    }
                    let _ = cost_probe::take();
                    let _ = crate::runtime::vm::block_region::wait_timer::take();
                    let started = std::time::Instant::now();
                    for _ in 0..commits {
                        run(&mut state, Some(&mut latencies));
                    }
                    let wall = started.elapsed();
                    let (begun, steps, events) = cost_probe::take();
                    let waits = crate::runtime::vm::block_region::wait_timer::take()
                        .into_iter()
                        .map(|(what, calls, nanos)| format!("\"{what}\":[{calls},{nanos}]"))
                        .collect::<Vec<_>>()
                        .join(",");
                    format!(
                        "COSTJSON {{\"kind\":\"tmemory\",{label},\"workers\":{workers},\"worker\":{worker},\"granules_per_commit\":{granules},\"commits\":{commits},\"wall_ns_per_commit\":{},{},\"waits\":{{{waits}}},\"probe\":{}}}",
                        wall.as_nanos() / u128::from(commits.max(1)),
                        cost_probe::latency_json(&mut latencies),
                        if probe {
                            cost_probe::json_steps(begun, &steps, &events)
                        } else {
                            "null".to_string()
                        }
                    )
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            println!("{}", handle.join().unwrap());
        }
    }

    #[cfg(not(feature = "transaction-mvcc"))]
    #[test]
    fn single_version_counter_snapshot_uses_zero_mvcc_counts() {
        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();
        let snapshot = storage.version_counter_snapshot().unwrap();
        assert_eq!(snapshot.created, 0);
        assert_eq!(snapshot.opportunistically_pruned, 0);
        assert_eq!(snapshot.resident, 0);
    }

    #[test]
    fn concurrent_rmw_conflicts_without_losing_a_committed_update() {
        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();
        let ready = Arc::new(Barrier::new(2));

        let workers = (0..2)
            .map(|_| {
                let storage = storage.clone();
                let ready = ready.clone();
                std::thread::spawn(move || {
                    let _cleanup = clear_current_thread_transaction_on_drop_for_test();
                    let mut state = storage.new_transaction_state()?;
                    storage.begin(&mut state)?;
                    let value = storage.read_u64(&mut state, 0)?;
                    ready.wait();
                    let result = storage
                        .stage_u64(&mut state, 0, value + 1)
                        .map(|()| value + 1);
                    storage.finish_attempt(&mut state, result)
                })
            })
            .collect::<Vec<_>>();
        let outcomes = workers
            .into_iter()
            .map(|worker| worker.join().unwrap().unwrap())
            .collect::<Vec<_>>();

        assert!(
            outcomes
                .iter()
                .any(|outcome| matches!(outcome, AttemptOutcome::Conflict))
        );
        let committed = outcomes
            .iter()
            .filter(|outcome| matches!(outcome, AttemptOutcome::Committed(_)))
            .count();
        assert_eq!(committed_u64(&storage, 0), committed as u64);
    }

    #[cfg(all(
        feature = "transaction-cc-timestamp-ordering",
        not(feature = "transaction-mvcc")
    ))]
    #[test]
    fn timestamp_commit_serializes_write_skew_validation_with_install() {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        use std::time::Duration;

        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();
        let (a_staged_tx, a_staged_rx) = channel();
        let (start_a_tx, start_a_rx) = channel();
        let (a_validated_tx, a_validated_rx) = channel();
        let (release_a_tx, release_a_rx) = channel();
        let a_storage = storage.clone();
        let a = std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut state = a_storage.new_transaction_state().unwrap();
            a_storage.begin(&mut state).unwrap();
            let value = a_storage.read_u64(&mut state, 0).unwrap();
            a_storage.stage_u64(&mut state, 0, value + 1).unwrap();
            a_staged_tx.send(()).unwrap();
            start_a_rx.recv().unwrap();
            state
                .commit_single_tmemory_for_benchmark_with_validation_hook(
                    &a_storage.tmemory,
                    || {
                        a_validated_tx.send(()).unwrap();
                        release_a_rx.recv().unwrap();
                        Ok(())
                    },
                )
                .map(|_| ())
                .map_err(|error| format!("{error:#}"))
        });
        a_staged_rx
            .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
            .unwrap();

        let (b_staged_tx, b_staged_rx) = channel();
        let (b_outcome_tx, b_outcome_rx) = channel();
        let b_storage = storage.clone();
        let b = std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut state = b_storage.new_transaction_state().unwrap();
            b_storage.begin(&mut state).unwrap();
            let value = b_storage.read_u64(&mut state, 0).unwrap();
            b_storage.stage_u64(&mut state, 0, value + 1).unwrap();
            b_staged_tx.send(()).unwrap();
            a_validated_rx.recv().unwrap();
            let outcome = b_storage
                .commit(&mut state)
                .map(|_| ())
                .map_err(|error| format!("{error:#}"));
            b_outcome_tx.send(outcome).unwrap();
        });
        b_staged_rx
            .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
            .unwrap();
        start_a_tx.send(()).unwrap();

        let b_while_a_is_paused = match b_outcome_rx.recv_timeout(Duration::from_millis(250)) {
            Ok(outcome) => Some(outcome),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => panic!("single-version writer disconnected"),
        };
        let b_completed_while_a_was_paused = b_while_a_is_paused.is_some();
        release_a_tx.send(()).unwrap();
        let a_outcome = a.join().unwrap();
        let b_outcome = match b_while_a_is_paused {
            Some(outcome) => outcome,
            None => b_outcome_rx
                .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
                .unwrap(),
        };
        b.join().unwrap();

        assert!(
            !b_completed_while_a_was_paused,
            "second commit completed inside the first commit's validation/install window"
        );
        assert!(a_outcome.is_ok(), "first commit failed: {a_outcome:?}");
        let conflict = b_outcome.expect_err("second stale write-skew writer committed");
        assert!(conflict.contains("transaction read conflict"), "{conflict}");
        assert_eq!(committed_u64(&storage, 0), 1);
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn conflict_cleanup_failure_is_an_unexpected_attempt_error() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();
        let mut stale = storage.new_transaction_state().unwrap();
        storage.begin(&mut stale).unwrap();
        assert_eq!(storage.read_u64(&mut stale, 0).unwrap(), 0);

        let committing_storage = storage.clone();
        std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut state = committing_storage.new_transaction_state()?;
            committing_storage.begin(&mut state)?;
            committing_storage.stage_u64(&mut state, 0, 1)?;
            committing_storage.commit(&mut state)
        })
        .join()
        .unwrap()
        .unwrap();

        let staging = storage.stage_u64(&mut stale, 0, 2);
        storage
            .runtime
            .visibility_for_test()
            .fail_finish_snapshot_once_for_test()
            .unwrap();

        let result = storage.finish_attempt(&mut stale, staging);

        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("a conflict with failed snapshot cleanup was classified as Conflict"),
        };
        assert_eq!(stale.active_transaction(), None);
        assert!(format!("{error:#}").contains("injected snapshot finish failure"));
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn real_gc_barrier_removes_mvcc_versions_and_leaves_no_snapshots() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();

        for expected in 1..=4 {
            let mut state = storage.new_transaction_state().unwrap();
            storage.begin(&mut state).unwrap();
            let value = storage.read_u64(&mut state, 0).unwrap();
            storage.stage_u64(&mut state, 0, value + 1).unwrap();
            let observation = storage.commit(&mut state).unwrap();
            assert_eq!(observation.mvcc_versions_created, 1);
            assert_eq!(committed_u64(&storage, 0), expected);
        }

        let observation = storage.run_gc_barrier().unwrap();
        assert!(observation.barrier_removed_versions > 0);
        assert_eq!(observation.resident_versions_after, 0);
        assert_eq!(
            storage
                .runtime
                .visibility_for_test()
                .snapshot_lifecycle_counts_for_test()
                .unwrap()
                .0,
            0
        );
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn lifecycle_validator_reports_active_snapshot_then_accepts_cleanup() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        storage.begin(&mut state).unwrap();

        let error = storage.validate_lifecycle().unwrap_err().to_string();
        assert!(error.contains("active snapshots: 1"), "{error}");

        storage.abort_if_active(&mut state).unwrap();
        storage.validate_lifecycle().unwrap();
    }

    #[cfg(all(
        feature = "transaction-cc-optimistic-validation",
        not(feature = "transaction-mvcc")
    ))]
    #[test]
    fn lifecycle_validator_reports_single_version_certification_permit_then_accepts_cleanup() {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        storage.begin(&mut state).unwrap();
        storage.read_u64(&mut state, 0).unwrap();
        let certification = state.acquire_active_optimistic_certification().unwrap();
        assert_eq!(
            storage
                .runtime
                .optimistic_certification_counts_for_test()
                .unwrap(),
            (1, 1)
        );

        let error = storage.validate_lifecycle().unwrap_err().to_string();
        assert!(error.contains("active certification permits: 1"), "{error}");

        drop(certification);
        storage.abort_if_active(&mut state).unwrap();
        storage.validate_lifecycle().unwrap();
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn lifecycle_validator_reports_active_certification_permit_then_accepts_cleanup() {
        use crate::runtime::transaction::mvcc::MvccCommitTestHook;

        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();
        let certification = Arc::new(MvccCommitTestHook::new(1));
        storage
            .runtime
            .visibility_for_test()
            .runtime()
            .set_predecessor_collected_hook_for_test(Some(certification.clone()))
            .unwrap();
        let committing_storage = storage.clone();
        let committing = std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut state = committing_storage.new_transaction_state()?;
            committing_storage.begin(&mut state)?;
            committing_storage.stage_u64(&mut state, 0, 1)?;
            committing_storage.commit(&mut state)
        });
        assert!(certification.wait_until_reached(Duration::from_secs(120)));

        let error = storage.validate_lifecycle().unwrap_err().to_string();
        assert!(error.contains("active certification permits: 1"), "{error}");

        certification.release();
        committing.join().unwrap().unwrap();
        storage
            .runtime
            .visibility_for_test()
            .runtime()
            .set_predecessor_collected_hook_for_test(None)
            .unwrap();
        storage.validate_lifecycle().unwrap();
    }

    fn helper_rmw_result(backend: BackendKind) -> u64 {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(backend).unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        storage.begin(&mut state).unwrap();
        let value = storage.read_u64(&mut state, 0).unwrap();
        storage.stage_u64(&mut state, 0, value + 1).unwrap();
        storage.commit(&mut state).unwrap();
        committed_u64(&storage, 0)
    }

    fn tfunc_rmw_result(backend: BackendKind) -> u64 {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let engine = crate::Engine::default();
        let module = crate::Module::new(
            &engine,
            wat::parse_str(
                r#"
                    (module
                      (tmemory 1)
                      (tfunc (export "increment")
                        (i32.tstore
                          (i32.const 0)
                          (i32.add (i32.tload (i32.const 0)) (i32.const 1))))
                      (tfunc (export "read") (result i32)
                        (i32.tload (i32.const 0))))
                "#,
            )
            .unwrap(),
        )
        .unwrap();
        let mut store = crate::Store::new(&engine, ());
        let _directory = if backend == BackendKind::FileBacked {
            let directory = tempfile::tempdir().unwrap();
            store
                .transaction_create_file_backed_storage_for_test(
                    directory.path().join("tmemory.bin"),
                    directory.path().join("transaction-log.bin"),
                    4096,
                )
                .unwrap();
            Some(directory)
        } else {
            None
        };
        let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
        let increment = instance
            .get_typed_func::<(), ()>(&mut store, "increment")
            .unwrap();
        let read = instance
            .get_typed_func::<(), i32>(&mut store, "read")
            .unwrap();

        increment.call(&mut store, ()).unwrap();
        u64::try_from(read.call(&mut store, ()).unwrap()).unwrap()
    }

    #[test]
    fn benchmark_helper_matches_real_tfunc_for_both_backends() {
        for backend in [BackendKind::Vmemory, BackendKind::FileBacked] {
            assert_eq!(helper_rmw_result(backend), tfunc_rmw_result(backend));
        }
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn mvcc_certification_does_not_hold_tmemory_mutex() {
        use crate::runtime::transaction::mvcc::MvccCommitTestHook;
        use std::sync::mpsc;
        use std::time::Duration;

        let storage = BenchmarkStorage::new(BackendKind::Vmemory).unwrap();
        let certification = Arc::new(MvccCommitTestHook::new(1));
        storage
            .runtime
            .visibility_for_test()
            .runtime()
            .set_predecessor_collected_hook_for_test(Some(certification.clone()))
            .unwrap();

        let committing_storage = storage.clone();
        let committing = std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut state = committing_storage.new_transaction_state()?;
            committing_storage.begin(&mut state)?;
            let value = committing_storage.read_u64(&mut state, 0)?;
            committing_storage.stage_u64(&mut state, 0, value + 1)?;
            committing_storage.commit(&mut state)
        });

        assert!(certification.wait_until_reached(Duration::from_secs(120)));
        let probing_storage = storage.clone();
        let (probe_tx, probe_rx) = mpsc::channel();
        let probing = std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let acquired = probing_storage.tmemory.try_lock().is_ok();
            probe_tx.send(acquired).unwrap();
        });
        let acquired = probe_rx
            .recv_timeout(crate::runtime::transaction::TRANSACTION_TEST_GATE_TIMEOUT)
            .unwrap();
        certification.release();
        probing.join().unwrap();
        committing.join().unwrap().unwrap();
        storage
            .runtime
            .visibility_for_test()
            .runtime()
            .set_predecessor_collected_hook_for_test(None)
            .unwrap();

        assert!(acquired, "tmemory mutex was held across MVCC certification");
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn shared_file_backed_write_lock_excludes_mvcc_install_and_rollback() {
        use crate::runtime::transaction::MvccCommitFaultPoint;
        use crate::runtime::transaction::mvcc::MvccCommitTestHook;
        use std::sync::mpsc::{RecvTimeoutError, channel};
        use std::time::Duration;

        let install_storage = BenchmarkStorage::new(BackendKind::FileBacked).unwrap();
        let install_hook = Arc::new(MvccCommitTestHook::new(1));
        install_storage
            .runtime
            .visibility_for_test()
            .runtime()
            .set_commit_hooks_for_test(None, None, Some(install_hook.clone()))
            .unwrap();
        let committing_storage = install_storage.clone();
        let committing = std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut state = committing_storage.new_transaction_state()?;
            committing_storage.begin(&mut state)?;
            committing_storage.stage_u64(&mut state, 0, 1)?;
            committing_storage.commit(&mut state)
        });
        // Hang guard: a loaded machine can take well over 5 s to get there.
        assert!(install_hook.wait_until_reached(Duration::from_secs(120)));

        let (writer_ready_tx, writer_ready_rx) = channel();
        let (writer_done_tx, writer_done_rx) = channel();
        let writer_runtime = install_storage.runtime.clone();
        let writer = std::thread::spawn(move || -> Result<()> {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            writer_ready_tx.send(()).unwrap();
            writer_runtime.with_shared_file_backed_tmemory_commit_write_lock(|| Ok(()))?;
            writer_done_tx.send(()).unwrap();
            Ok(())
        });
        writer_ready_rx.recv().unwrap();
        assert_eq!(
            writer_done_rx.recv_timeout(Duration::from_millis(50)),
            Err(RecvTimeoutError::Timeout)
        );
        install_hook.release();
        assert!(committing.join().unwrap().unwrap().wrote);
        writer_done_rx.recv().unwrap();
        writer.join().unwrap().unwrap();
        install_storage
            .runtime
            .visibility_for_test()
            .runtime()
            .set_commit_hooks_for_test(None, None, None)
            .unwrap();

        // Homes written after the commit point (Redo) are never rolled back:
        // a failure before it leaves the home untouched.
        if <crate::runtime::transaction::SelectedLoggingScheme as crate::runtime::transaction::LoggingScheme>::HOMES_AFTER_COMMIT {
            let storage = BenchmarkStorage::new(BackendKind::FileBacked).unwrap();
            let rollback_hook = Arc::new(MvccCommitTestHook::new(1));
            let runtime = storage.runtime.visibility_for_test();
            let runtime = runtime.runtime();
            runtime
                .set_benchmark_rollback_hook_for_test(Some(rollback_hook.clone()))
                .unwrap();
            runtime
                .fail_commit_once_for_test(MvccCommitFaultPoint::AfterMemoryInstall)
                .unwrap();
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut state = storage.new_transaction_state().unwrap();
            storage.begin(&mut state).unwrap();
            storage.stage_u64(&mut state, 0, 1).unwrap();
            let error = storage.commit(&mut state).unwrap_err();
            assert!(format!("{error:#}").contains("AfterMemoryInstall"));
            assert!(!rollback_hook.wait_until_reached(Duration::ZERO));
            runtime.set_benchmark_rollback_hook_for_test(None).unwrap();
            assert_eq!(committed_u64(&storage, 0), 0);
            return;
        }

        let rollback_storage = BenchmarkStorage::new(BackendKind::FileBacked).unwrap();
        let rollback_hook = Arc::new(MvccCommitTestHook::new(1));
        rollback_storage
            .runtime
            .visibility_for_test()
            .runtime()
            .set_benchmark_rollback_hook_for_test(Some(rollback_hook.clone()))
            .unwrap();
        rollback_storage
            .runtime
            .visibility_for_test()
            .runtime()
            .fail_commit_once_for_test(MvccCommitFaultPoint::AfterMemoryInstall)
            .unwrap();
        let committing_storage = rollback_storage.clone();
        let committing = std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            let mut state = committing_storage.new_transaction_state()?;
            committing_storage.begin(&mut state)?;
            committing_storage.stage_u64(&mut state, 0, 1)?;
            committing_storage.commit(&mut state)
        });
        // Hang guard: a loaded machine can take well over 5 s to get there.
        assert!(rollback_hook.wait_until_reached(Duration::from_secs(120)));

        let (writer_ready_tx, writer_ready_rx) = channel();
        let (writer_done_tx, writer_done_rx) = channel();
        let writer_runtime = rollback_storage.runtime.clone();
        let writer = std::thread::spawn(move || -> Result<()> {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            writer_ready_tx.send(()).unwrap();
            writer_runtime.with_shared_file_backed_tmemory_commit_write_lock(|| Ok(()))?;
            writer_done_tx.send(()).unwrap();
            Ok(())
        });
        writer_ready_rx.recv().unwrap();
        assert_eq!(
            writer_done_rx.recv_timeout(Duration::from_millis(50)),
            Err(RecvTimeoutError::Timeout)
        );
        rollback_hook.release();
        let error = committing.join().unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("AfterMemoryInstall"));
        writer_done_rx.recv().unwrap();
        writer.join().unwrap().unwrap();
        rollback_storage
            .runtime
            .visibility_for_test()
            .runtime()
            .set_benchmark_rollback_hook_for_test(None)
            .unwrap();
        assert_eq!(committed_u64(&rollback_storage, 0), 0);
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn mvcc_pre_lp_install_failure_rolls_back_current_value_for_both_backends() {
        use crate::runtime::transaction::MvccCommitFaultPoint;

        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        for backend in [BackendKind::Vmemory, BackendKind::FileBacked] {
            let storage = BenchmarkStorage::new(backend).unwrap();
            storage
                .runtime
                .visibility_for_test()
                .runtime()
                .fail_commit_once_for_test(MvccCommitFaultPoint::AfterMemoryInstall)
                .unwrap();
            let mut state = storage.new_transaction_state().unwrap();
            storage.begin(&mut state).unwrap();
            storage.stage_u64(&mut state, 0, 1).unwrap();

            let error = storage.commit(&mut state).unwrap_err();

            assert!(
                format!("{error:#}").contains("AfterMemoryInstall"),
                "{error:#}"
            );
            assert_eq!(state.active_transaction(), None);
            assert_eq!(committed_u64(&storage, 0), 0);
        }
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn mvcc_post_lp_failure_retains_retryable_force_completion() {
        use crate::runtime::transaction::MvccCommitFaultPoint;

        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::FileBacked).unwrap();
        let visibility = storage.runtime.visibility_for_test();
        visibility
            .runtime()
            .fail_commit_once_for_test(MvccCommitFaultPoint::AfterDurableLp)
            .unwrap();
        visibility
            .runtime()
            .fail_commit_once_for_test(MvccCommitFaultPoint::BeforeRecordPublication)
            .unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        storage.begin(&mut state).unwrap();
        storage.stage_u64(&mut state, 0, 1).unwrap();

        let error = storage.commit(&mut state).unwrap_err();
        assert!(format!("{error:#}").contains("committed durably"));
        assert!(state.has_benchmark_mvcc_terminal_for_test());
        assert_eq!(storage.mvcc_versions_created.load(Ordering::Relaxed), 0);

        let observation = storage.commit(&mut state).unwrap();
        assert!(observation.wrote);
        assert_eq!(observation.mvcc_versions_created, 1);
        assert_eq!(storage.mvcc_versions_created.load(Ordering::Relaxed), 1);
        assert!(!state.has_benchmark_mvcc_terminal_for_test());
        assert_eq!(state.active_transaction(), None);
        assert_eq!(committed_u64(&storage, 0), 1);
    }

    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn mvcc_synchronous_post_lp_force_completion_counts_versions_once() {
        use crate::runtime::transaction::MvccCommitFaultPoint;

        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::new(BackendKind::FileBacked).unwrap();
        storage
            .runtime
            .visibility_for_test()
            .runtime()
            .fail_commit_once_for_test(MvccCommitFaultPoint::AfterDurableLp)
            .unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        storage.begin(&mut state).unwrap();
        storage.stage_u64(&mut state, 0, 1).unwrap();

        let error = storage.commit(&mut state).unwrap_err();

        assert!(format!("{error:#}").contains("committed durably"));
        assert_eq!(state.active_transaction(), None);
        assert!(!state.has_benchmark_mvcc_terminal_for_test());
        assert_eq!(storage.mvcc_versions_created.load(Ordering::Relaxed), 1);
        assert_eq!(committed_u64(&storage, 0), 1);
        assert_eq!(storage.mvcc_versions_created.load(Ordering::Relaxed), 1);
    }
    /// The home's first word in the file-backed TMemory file: what a crash at
    /// this instant leaves in the home.
    #[cfg(feature = "transaction-mvcc")]
    fn file_home_u64(path: &std::path::Path, addr: usize) -> u64 {
        let bytes = std::fs::read(path).unwrap();
        u64::from_le_bytes(bytes[addr..addr + 8].try_into().unwrap())
    }

    /// Reopen a crash image (a copy of the TMemory file and the log) and read
    /// the recovered committed word at `addr`.
    #[cfg(feature = "transaction-mvcc")]
    fn recovered_u64(directory: &std::path::Path, addr: usize) -> u64 {
        let runtime = TransactionRegionRuntime::open_file_backed_for_test(
            &directory.join("tmemory.bin"),
            &directory.join("transaction-log.bin"),
        )
        .unwrap();
        let engine = crate::Engine::default();
        let mut store = crate::Store::new(&engine, ());
        store.set_transaction_region_runtime_for_test(runtime);
        let tmemory = store
            .transaction_recover_file_backed_tmemory_for_test(1, Some(1))
            .unwrap();
        u64::from_le_bytes(tmemory.read_committed(addr..addr + 8).unwrap().try_into().unwrap())
    }

    /// The MVCC terminal commit follows the build's logging scheme
    /// (`LoggingScheme::HOMES_AFTER_COMMIT`), observed at every fault point
    /// it passes. With homes before the commit point (Zero, Undo) the home
    /// holds the new value from the first home write on; with homes after it
    /// (Redo) the home is untouched until the commit point and installed
    /// after it, before the record is stamped. A crash image taken at each
    /// point recovers the old value before the commit point and the new one
    /// from it on.
    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn mvcc_terminal_commit_orders_homes_by_scheme_and_recovers_at_every_fault_point() {
        use crate::runtime::transaction::MvccCommitFaultPoint as Point;
        use crate::runtime::transaction::{LoggingScheme, SelectedLoggingScheme};
        let homes_after_commit = <SelectedLoggingScheme as LoggingScheme>::HOMES_AFTER_COMMIT;

        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::with_file_log_blocks(BackendKind::FileBacked, 64).unwrap();
        let paths = storage.file_paths.as_ref().unwrap();
        let (tmemory_path, log_path) = (paths.tmemory.clone(), paths.transaction_log.clone());
        let crashes = tempfile::tempdir().unwrap();
        let observed = Arc::new(Mutex::new(Vec::<(Point, u64, PathBuf)>::new()));
        let observer = {
            let observed = observed.clone();
            let root = crashes.path().to_path_buf();
            Arc::new(move |point: Point| {
                let mut observed = observed.lock().unwrap();
                let directory = root.join(observed.len().to_string());
                std::fs::create_dir(&directory).unwrap();
                std::fs::copy(&tmemory_path, directory.join("tmemory.bin")).unwrap();
                std::fs::copy(&log_path, directory.join("transaction-log.bin")).unwrap();
                let home = file_home_u64(&tmemory_path, 0);
                observed.push((point, home, directory));
            })
        };
        let visibility = storage.runtime.visibility_for_test();
        visibility
            .runtime()
            .set_commit_fault_observer_for_test(Some(observer))
            .unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        storage.begin(&mut state).unwrap();
        storage.stage_u64(&mut state, 0, 1).unwrap();
        assert!(storage.commit(&mut state).unwrap().wrote);
        visibility
            .runtime()
            .set_commit_fault_observer_for_test(None)
            .unwrap();

        // (point, home at that instant, recovered value of a crash there)
        let home_before_lp = if homes_after_commit { 0 } else { 1 };
        let mut expected = vec![
            (Point::AfterPreparation, 0, 0),
            (Point::AfterMemoryInstall, home_before_lp, 0),
            (Point::AfterDurableLp, home_before_lp, 1),
        ];
        if homes_after_commit {
            expected.push((Point::AfterCommittedMemoryInstall, 1, 1));
        }
        expected.extend([
            (Point::BeforeRecordPublication, 1, 1),
            (Point::AfterRecordTransition, 1, 1),
            (Point::DuringCleanup, 1, 1),
        ]);
        let observed = observed.lock().unwrap();
        let actual = observed
            .iter()
            .map(|(point, home, directory)| (*point, *home, recovered_u64(directory, 0)))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
        assert_eq!(committed_u64(&storage, 0), 1);
    }

    /// The commit logs the scheme's linear-memory image (`LoggingScheme::
    /// prepare_tmemory_image`): an undo before-image (Zero, Undo) or a redo
    /// after-image (Redo), and the commit point sits on the last of them.
    /// A failure after the commit point keeps the terminal commit for a
    /// forward retry.
    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn mvcc_terminal_commit_logs_the_scheme_image() {
        use crate::runtime::transaction::MvccCommitFaultPoint;
        use crate::runtime::transaction::{LoggingScheme, SelectedLoggingScheme};
        use crate::runtime::vm::TxLogEntryRole;
        let expected_role = if <SelectedLoggingScheme as LoggingScheme>::HOMES_AFTER_COMMIT {
            TxLogEntryRole::RedoImage
        } else {
            TxLogEntryRole::TMemoryUndo
        };

        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::with_file_log_blocks(BackendKind::FileBacked, 64).unwrap();
        let visibility = storage.runtime.visibility_for_test();
        visibility
            .runtime()
            .fail_commit_once_for_test(MvccCommitFaultPoint::AfterDurableLp)
            .unwrap();
        visibility
            .runtime()
            .fail_commit_once_for_test(MvccCommitFaultPoint::BeforeRecordPublication)
            .unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        storage.begin(&mut state).unwrap();
        storage.stage_u64(&mut state, 0, 1).unwrap();
        storage
            .stage_u64(&mut state, crate::runtime::transaction::TMEMORY_GRANULE_SIZE as u64, 2)
            .unwrap();

        let error = storage.commit(&mut state).unwrap_err();
        assert!(format!("{error:#}").contains("committed durably"), "{error:#}");
        let (stream_id, _) = state.benchmark_mvcc_terminal_publication_for_test().unwrap();
        let entries = state.durable_log_entries_for_test(stream_id);
        let roles = entries
            .iter()
            .map(|entry| entry.role().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(roles, [expected_role, expected_role]);
        assert_eq!(entries.last().unwrap().tx_meta & 1, 1, "{entries:?}");

        assert!(storage.commit(&mut state).unwrap().wrote);
        assert!(!state.has_benchmark_mvcc_terminal_for_test());
        assert_eq!(committed_u64(&storage, 0), 1);
        assert_eq!(
            committed_u64(&storage, crate::runtime::transaction::TMEMORY_GRANULE_SIZE as u64),
            2
        );
    }

    /// Homes after the commit point (Redo): a failure after the first of two
    /// home installs is retried forward, installing only the second; a crash
    /// at that instant recovers both values (replay). Homes before the commit
    /// point never reach this point and complete synchronously.
    #[cfg(feature = "transaction-mvcc")]
    #[test]
    fn mvcc_post_lp_home_install_failure_resumes_forward() {
        use crate::runtime::transaction::MvccCommitFaultPoint;
        use crate::runtime::transaction::{LoggingScheme, SelectedLoggingScheme};
        use crate::runtime::transaction::TMEMORY_GRANULE_SIZE;
        let homes_after_commit = <SelectedLoggingScheme as LoggingScheme>::HOMES_AFTER_COMMIT;

        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let storage = BenchmarkStorage::with_file_log_blocks(BackendKind::FileBacked, 64).unwrap();
        let paths = storage.file_paths.as_ref().unwrap();
        let (tmemory_path, log_path) = (paths.tmemory.clone(), paths.transaction_log.clone());
        let visibility = storage.runtime.visibility_for_test();
        visibility
            .runtime()
            .fail_commit_once_for_test(MvccCommitFaultPoint::AfterDurableLp)
            .unwrap();
        visibility
            .runtime()
            .fail_commit_once_for_test(MvccCommitFaultPoint::AfterCommittedMemoryInstall)
            .unwrap();
        let mut state = storage.new_transaction_state().unwrap();
        storage.begin(&mut state).unwrap();
        storage.stage_u64(&mut state, 0, 1).unwrap();
        storage
            .stage_u64(&mut state, TMEMORY_GRANULE_SIZE as u64, 2)
            .unwrap();

        let error = storage.commit(&mut state).unwrap_err();
        assert!(format!("{error:#}").contains("committed durably"), "{error:#}");
        assert_eq!(state.has_benchmark_mvcc_terminal_for_test(), homes_after_commit);
        if homes_after_commit {
            assert_eq!(state.active_transaction().is_some(), true);
            assert_eq!(file_home_u64(&tmemory_path, 0), 1);
            assert_eq!(file_home_u64(&tmemory_path, TMEMORY_GRANULE_SIZE), 0);
            let crash = tempfile::tempdir().unwrap();
            std::fs::copy(&tmemory_path, crash.path().join("tmemory.bin")).unwrap();
            std::fs::copy(&log_path, crash.path().join("transaction-log.bin")).unwrap();
            assert_eq!(recovered_u64(crash.path(), 0), 1);
            assert_eq!(recovered_u64(crash.path(), TMEMORY_GRANULE_SIZE), 2);

            let observation = storage.commit(&mut state).unwrap();
            assert!(observation.wrote);
            assert_eq!(observation.mvcc_versions_created, 2);
            assert!(!state.has_benchmark_mvcc_terminal_for_test());
        }
        assert_eq!(state.active_transaction(), None);
        assert_eq!(storage.mvcc_versions_created.load(Ordering::Relaxed), 2);
        assert_eq!(file_home_u64(&tmemory_path, TMEMORY_GRANULE_SIZE), 2);
        assert_eq!(committed_u64(&storage, 0), 1);
        assert_eq!(committed_u64(&storage, TMEMORY_GRANULE_SIZE as u64), 2);
    }
}
