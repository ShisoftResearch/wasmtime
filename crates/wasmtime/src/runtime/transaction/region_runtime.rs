use crate::prelude::*;
mod source_leases;
use source_leases::SourceLeaseRegistry;
pub(crate) use source_leases::{
    RegistryUsage as SourceLeaseUsage, RetirementId as SourceRetirementId,
    RetirementOutcome as SourceRetirementOutcome, RetirementToken as SourceRetirementToken,
    SourceKey, SourceLease,
};

use alloc::collections::{BTreeMap, BTreeSet};
use core::ops::Bound;
#[cfg(test)]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::TryLockError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
#[cfg(test)]
use std::thread::ThreadId;

#[cfg(test)]
use super::GcMvccMode;
#[cfg(test)]
use super::ObjectTable;
#[cfg(all(test, feature = "transaction-mvcc"))]
use super::concurrency::CertificationMode;
use super::concurrency::TransactionConflictAction;
#[cfg(feature = "transaction-mvcc")]
use super::concurrency::{MvccCertificationAuthority, MvccCertificationPermit};
#[cfg(not(feature = "transaction-cc-strict-2pl"))]
use super::concurrency::{OptimisticCertificationAuthority, OptimisticCertificationPermit};
use super::granule_uses_transaction_state_version;
#[cfg(feature = "transaction-mvcc")]
use super::mvcc::MvccRuntime;
use super::object_value::object_kind_from_u16;
use super::persist::{DurableLogCleanupIdentity, LinearUndoChunkId};
use super::state::PersistentRootDelta;
use super::type_layout::TypeLayoutRegistry;
#[cfg(feature = "transaction-mvcc")]
use super::visibility::CommitTimestamp;
use super::visibility::SelectedTransactionVisibility;
use super::{
    ConcurrencyControlState, CurrentStatePersistentGc, GranuleId, ObjectId, ObjectKind,
    PersistentObjectDirectoryEntry, PersistentObjectRecordLocation, PersistentObjectRecordSource,
    PersistentRootKey, TMemoryFileBacking, TransactionConfig, TransactionId,
    TransactionPersistentGc, TxDurableLog, persistent_root_key_from_logical_id,
};

const FIRST_DURABLE_LOG_SEGMENT_STREAM_ID: u32 = 0x2000_0000;
const MAX_DURABLE_LOG_SEGMENT_STREAM_ID: u32 = 0x3fff_ffff;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DurableLogSegment {
    stream_id: u32,
}

impl DurableLogSegment {
    pub(crate) fn stream_id(self) -> u32 {
        self.stream_id
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TransactionRegionRuntime(Arc<TransactionRegionRuntimeInner>);

#[derive(Debug)]
pub(crate) struct UserTransactionRegionPermit {
    runtime: TransactionRegionRuntime,
}

#[derive(Debug)]
pub(crate) struct PersistentGcRegionPermit {
    runtime: TransactionRegionRuntime,
}

#[derive(Debug)]
pub(super) struct RegionStoreAttachment {
    runtime: TransactionRegionRuntime,
}

impl RegionStoreAttachment {
    pub(super) fn is_for(&self, runtime: &TransactionRegionRuntime) -> bool {
        Arc::ptr_eq(&self.runtime.0, &runtime.0)
    }
}

#[cfg(all(
    test,
    any(
        not(feature = "transaction-cc-strict-2pl"),
        feature = "transaction-mvcc"
    )
))]
#[derive(Debug)]
pub(crate) struct TransactionTestGate {
    expected: usize,
    state: Mutex<TransactionTestGateState>,
    changed: std::sync::Condvar,
}

#[cfg(all(
    test,
    any(
        not(feature = "transaction-cc-strict-2pl"),
        feature = "transaction-mvcc"
    )
))]
#[derive(Debug, Default)]
struct TransactionTestGateState {
    reached: usize,
    released: bool,
}

#[cfg(all(
    test,
    any(
        not(feature = "transaction-cc-strict-2pl"),
        feature = "transaction-mvcc"
    )
))]
impl TransactionTestGate {
    pub(crate) fn new(expected: usize) -> Self {
        Self {
            expected,
            state: Mutex::new(TransactionTestGateState::default()),
            changed: std::sync::Condvar::new(),
        }
    }

    pub(crate) fn wait(&self) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("transaction test gate is poisoned"))?;
        state.reached += 1;
        self.changed.notify_all();
        let (state, _) = self
            .changed
            .wait_timeout_while(state, std::time::Duration::from_secs(5), |state| {
                !state.released
            })
            .map_err(|_| crate::format_err!("transaction test gate is poisoned"))?;
        ensure!(
            state.released,
            "timed out waiting for transaction test gate"
        );
        Ok(())
    }

    pub(crate) fn wait_until_reached(&self, timeout: std::time::Duration) -> Result<bool> {
        let state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("transaction test gate is poisoned"))?;
        let (state, _) = self
            .changed
            .wait_timeout_while(state, timeout, |state| state.reached < self.expected)
            .map_err(|_| crate::format_err!("transaction test gate is poisoned"))?;
        Ok(state.reached >= self.expected)
    }

    pub(crate) fn release(&self) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| crate::format_err!("transaction test gate is poisoned"))?;
        state.released = true;
        self.changed.notify_all();
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct PersistentGcRegionAdmission {
    _permit: PersistentGcRegionPermit,
    policy: Arc<dyn TransactionPersistentGc>,
}

impl PersistentGcRegionAdmission {
    pub(super) fn policy(&self) -> &dyn TransactionPersistentGc {
        self.policy.as_ref()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SharedFileBackedStorageConfig {
    tmemory_file_backing: TMemoryFileBacking,
    tx_log_path: PathBuf,
    tx_log_blocks: u32,
    tmemory_pages: Option<u64>,
    // Coordinates file-backed durable-log region allocator metadata across
    // independent mappings. Per-stream publication still runs store-local.
    durable_log_allocator_lock: Arc<Mutex<()>>,
    tmemory_commit_lock: Arc<RwLock<()>>,
}

impl SharedFileBackedStorageConfig {
    fn new(
        tmemory_file_backing: TMemoryFileBacking,
        tx_log_path: PathBuf,
        tx_log_blocks: u32,
    ) -> Self {
        Self {
            tmemory_file_backing,
            tx_log_path,
            tx_log_blocks,
            tmemory_pages: None,
            durable_log_allocator_lock: Arc::new(Mutex::new(())),
            tmemory_commit_lock: Arc::new(RwLock::new(())),
        }
    }

    pub(crate) fn transaction_config(&self) -> Result<TransactionConfig> {
        match &self.tmemory_file_backing {
            TMemoryFileBacking::Temp => TransactionConfig::with_file_backed_tmemory_temp(),
            TMemoryFileBacking::Path(path) => {
                TransactionConfig::with_file_backed_tmemory_path(path.clone())
            }
            TMemoryFileBacking::ExistingPath(path) => {
                TransactionConfig::with_file_backed_tmemory_existing_path(path.clone())
            }
            TMemoryFileBacking::Regions(regions) => {
                TransactionConfig::with_file_backed_tmemory_regions(regions.clone())
            }
            TMemoryFileBacking::ExistingRegions(regions) => {
                TransactionConfig::with_file_backed_tmemory_existing_regions(regions.clone())
            }
        }
    }

    pub(crate) fn tx_log_path(&self) -> &Path {
        &self.tx_log_path
    }

    pub(crate) fn tx_log_blocks(&self) -> u32 {
        self.tx_log_blocks
    }

    pub(crate) fn tmemory_pages(&self) -> Option<u64> {
        self.tmemory_pages
    }

    pub(crate) fn durable_log_allocator_lock(&self) -> Arc<Mutex<()>> {
        self.durable_log_allocator_lock.clone()
    }

    pub(crate) fn tmemory_commit_lock(&self) -> Arc<RwLock<()>> {
        self.tmemory_commit_lock.clone()
    }

    fn with_reused_locks_from(mut self, existing: Option<&SharedFileBackedStorageConfig>) -> Self {
        if let Some(existing) = existing {
            self.durable_log_allocator_lock = existing.durable_log_allocator_lock();
            self.tmemory_commit_lock = existing.tmemory_commit_lock();
        }
        self
    }

    fn reopen_tmemory_for_store_adoption(&mut self) {
        let TMemoryFileBacking::Path(path) = &self.tmemory_file_backing else {
            return;
        };
        if path.exists() {
            self.tmemory_file_backing = TMemoryFileBacking::ExistingPath(path.clone());
        }
    }

    fn record_tmemory_pages(&mut self, tmemory_pages: u64) {
        self.tmemory_pages = Some(self.tmemory_pages.unwrap_or(0).max(tmemory_pages));
    }
}

#[derive(Debug)]
struct TransactionRegionRuntimeInner {
    next_transaction_id: AtomicU64,
    #[cfg(test)]
    fail_allocate_transaction_id_once_for_test: std::sync::atomic::AtomicBool,
    visibility: SelectedTransactionVisibility,
    log_segments: Mutex<DurableLogSegmentRegistry>,
    deferred_linear_undo_cleanup: Mutex<BTreeMap<u32, DeferredLinearUndoCleanup>>,
    lock_authority: Mutex<LockAuthorityState>,
    persistent_metadata: Mutex<PersistentMetadataState>,
    object_directory: Mutex<PersistentObjectDirectoryState>,
    file_backed_storage: Mutex<Option<SharedFileBackedStorageConfig>>,
    file_backed_storage_configured: std::sync::atomic::AtomicBool,
    gc_state: Mutex<GcCoordinationState>,
    persistent_gc_policy: Mutex<Arc<dyn TransactionPersistentGc>>,
    #[cfg(all(
        test,
        any(
            not(feature = "transaction-cc-strict-2pl"),
            feature = "transaction-mvcc"
        )
    ))]
    optimistic_certification_gate_for_test: Mutex<Option<Arc<TransactionTestGate>>>,
}

#[derive(Debug)]
struct DurableLogSegmentRegistry {
    next_log_segment_stream_id: u32,
    assigned_log_segment_stream_ids: BTreeSet<u32>,
    #[cfg(test)]
    test_thread_log_segments: HashMap<ThreadId, DurableLogSegment>,
    free_log_segment_stream_ids: Vec<u32>,
    retired_log_segment_stream_ids: BTreeSet<u32>,
    reclaim_on_release_stream_ids: BTreeSet<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LogSegmentRelease {
    Reusable,
    PendingCleanup,
    Uncommitted,
}

#[derive(Debug)]
struct DeferredLinearUndoCleanup {
    durable_log: DurableLogCleanupIdentity,
    chunks: BTreeSet<LinearUndoChunkId>,
}

#[derive(Debug, Default)]
struct LockAuthorityState {
    concurrency: ConcurrencyControlState,
    conflict_aborted_transactions: BTreeSet<TransactionId>,
    terminal_commits: BTreeSet<TransactionId>,
    granule_versions: BTreeMap<GranuleId, u64>,
    #[cfg(test)]
    fail_release_transaction_once_for_test: bool,
    #[cfg(test)]
    fail_commit_transaction_once_for_test: bool,
}

#[derive(Debug, Default)]
struct PersistentMetadataState {
    next_object_index: u64,
    persistent_roots: BTreeMap<PersistentRootKey, BTreeSet<ObjectId>>,
    persistent_root_versions: BTreeMap<PersistentRootKey, u32>,
    unbound_recovered_globals: BTreeSet<PersistentRootKey>,
    object_versions: BTreeMap<ObjectId, u32>,
    #[cfg(test)]
    fail_apply_persistent_root_delta_once_for_test: bool,
}

#[derive(Debug, Default)]
struct PersistentObjectDirectoryState {
    /// Default resident backend / mutable overlay. Neither this map nor its
    /// deletion set is bounded; a production paged mutable backend is separate.
    entries: BTreeMap<ObjectId, PersistentObjectDirectoryEntry>,
    external: Option<Arc<dyn PersistentWinnerDirectory>>,
    removed: BTreeSet<ObjectId>,
    reservations: BTreeMap<ObjectId, PersistentObjectReservation>,
    next_directory_version: u64,
    type_layouts: TypeLayoutRegistry,
    rebase_drain: Option<DirectoryRebaseDrain>,
}

/// Old resident nodes are moved, never cleared/dropped as a whole at publication.
/// The base implementation must itself have bounded destruction (paged/file
/// handles, not a hidden resident winner map).
#[derive(Debug)]
struct DirectoryRebaseDrain {
    entries: BTreeMap<ObjectId, PersistentObjectDirectoryEntry>,
    removed: BTreeSet<ObjectId>,
    old_base: Option<Arc<dyn PersistentWinnerDirectory>>,
    version_after: Option<ObjectId>,
    versions_done: bool,
}

#[derive(Debug, Default)]
pub(crate) struct DirectoryDrainReport {
    pub(crate) inspected: usize,
    pub(crate) done: bool,
}

/// Read side of an externally built, authoritative immutable winner directory.
/// The implementation owns paging, retained sources, and bounded lookup memory.
/// Errors and missing entries are distinct. `next_after` returns one entry in
/// strict ID order; it must not construct a whole winner vector first. The
/// default runtime still uses a full resident BTreeMap until such a backend is
/// explicitly installed. This interface alone does not bound recovery RAM.
pub(crate) trait PersistentWinnerDirectory: core::fmt::Debug + Send + Sync {
    /// Select metadata before acquiring or validating object backing. Legacy
    /// implementations must opt in explicitly; a materializing fallback would
    /// read a possibly retired base source before overlay selection.
    fn get_metadata(&self, _object: ObjectId) -> Result<Option<super::PersistentObjectMetadata>> {
        bail!("winner directory does not support source-independent metadata")
    }
    fn next_metadata_after(
        &self,
        _after: Option<ObjectId>,
    ) -> Result<Option<super::PersistentObjectMetadata>> {
        bail!("winner directory does not support source-independent metadata iteration")
    }
    fn get(&self, object: ObjectId) -> Result<Option<PersistentObjectDirectoryEntry>>;
    fn next_after(&self, after: Option<ObjectId>)
    -> Result<Option<PersistentObjectDirectoryEntry>>;
    /// Return identity WITHOUT materializing its source. A newer overlay may
    /// supersede this entry and its old backing may already have been retired.
    /// Production immutable backends must override this with a raw-index seek.
    fn next_id_after(&self, after: Option<ObjectId>) -> Result<Option<ObjectId>> {
        Ok(self.next_after(after)?.map(|entry| entry.object_id))
    }
}

impl PersistentObjectDirectoryState {
    fn get(&self, object: ObjectId) -> Result<Option<PersistentObjectDirectoryEntry>> {
        if self.removed.contains(&object) {
            return Ok(None);
        }
        if let Some(entry) = self.entries.get(&object) {
            return Ok(Some(entry.clone()));
        }
        match &self.external {
            Some(index) => index
                .get(object)?
                .map(|entry| entry.ensure_matches_object(object))
                .transpose(),
            None => Ok(None),
        }
    }

    fn remove(&mut self, object: ObjectId) {
        self.entries.remove(&object);
        self.reservations.remove(&object);
        if self.external.is_some() {
            self.removed.insert(object);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PersistentObjectReservation {
    kind: ObjectKind,
    type_layout_id: u32,
}

#[derive(Debug, Default)]
struct GcCoordinationState {
    active_user_commits: u32,
    attached_stores: u64,
    gc_active: bool,
    durable_gc_pending: bool,
    persistent_gc_epoch: u64,
    // Initialized fallibly at first use; runtime construction need not allocate
    // a full pin table. Every acquire/retirement transition holds this mutex
    // before the registry mutex. Tokens never acquire gc_state on drop.
    source_leases: Option<SourceLeaseRegistry>,
}

impl GcCoordinationState {
    fn source_leases(&mut self) -> Result<&SourceLeaseRegistry> {
        if self.source_leases.is_none() {
            self.source_leases = Some(SourceLeaseRegistry::new(
                source_leases::MAX_SOURCE_LEASES,
                source_leases::MAX_RETIREMENT_INTENTS,
            )?);
        }
        Ok(self.source_leases.as_ref().unwrap())
    }
}

impl Default for DurableLogSegmentRegistry {
    fn default() -> Self {
        Self {
            next_log_segment_stream_id: FIRST_DURABLE_LOG_SEGMENT_STREAM_ID,
            assigned_log_segment_stream_ids: BTreeSet::new(),
            #[cfg(test)]
            test_thread_log_segments: HashMap::new(),
            free_log_segment_stream_ids: Vec::new(),
            retired_log_segment_stream_ids: BTreeSet::new(),
            reclaim_on_release_stream_ids: BTreeSet::new(),
        }
    }
}

impl Default for TransactionRegionRuntimeInner {
    fn default() -> Self {
        Self {
            next_transaction_id: AtomicU64::new(10_001),
            #[cfg(test)]
            fail_allocate_transaction_id_once_for_test: std::sync::atomic::AtomicBool::new(false),
            visibility: SelectedTransactionVisibility::default(),
            log_segments: Mutex::new(DurableLogSegmentRegistry::default()),
            deferred_linear_undo_cleanup: Mutex::new(BTreeMap::new()),
            lock_authority: Mutex::new(LockAuthorityState::default()),
            persistent_metadata: Mutex::new(PersistentMetadataState::default()),
            object_directory: Mutex::new(PersistentObjectDirectoryState::default()),
            file_backed_storage: Mutex::new(None),
            file_backed_storage_configured: std::sync::atomic::AtomicBool::new(false),
            gc_state: Mutex::new(GcCoordinationState::default()),
            persistent_gc_policy: Mutex::new(Arc::new(CurrentStatePersistentGc)),
            #[cfg(all(
                test,
                any(
                    not(feature = "transaction-cc-strict-2pl"),
                    feature = "transaction-mvcc"
                )
            ))]
            optimistic_certification_gate_for_test: Mutex::new(None),
        }
    }
}

impl Default for TransactionRegionRuntime {
    fn default() -> Self {
        Self(Arc::new(TransactionRegionRuntimeInner::default()))
    }
}

fn ensure_matching_persistent_object_metadata(
    object_id: ObjectId,
    kind: ObjectKind,
    type_layout_id: u32,
    expected_kind: ObjectKind,
    expected_type_layout_id: u32,
    context: &str,
) -> Result<()> {
    ensure!(
        kind == expected_kind && type_layout_id == expected_type_layout_id,
        "{context}: object {object_id:?} expected kind {expected_kind:?} type_layout_id {expected_type_layout_id}, got kind {kind:?} type_layout_id {type_layout_id}",
    );
    Ok(())
}

impl TransactionRegionRuntime {
    pub(crate) fn visibility(&self) -> SelectedTransactionVisibility {
        self.0.visibility.clone()
    }

    fn lock_persistent_gc_policy(
        &self,
    ) -> Result<MutexGuard<'_, Arc<dyn TransactionPersistentGc>>> {
        self.0
            .persistent_gc_policy
            .lock()
            .map_err(|_| crate::format_err!("persistent GC policy lock poisoned"))
    }

    #[cfg(test)]
    pub(super) fn set_persistent_gc_policy_for_test(
        &self,
        policy: Arc<dyn TransactionPersistentGc>,
    ) -> Result<()> {
        let mut gc_state = self.lock_gc_state()?;
        ensure!(!gc_state.gc_active, "persistent GC is already active");
        ensure!(
            gc_state.active_user_commits == 0,
            "user transaction commit is active"
        );
        let next_epoch = gc_state
            .persistent_gc_epoch
            .checked_add(1)
            .context("persistent GC epoch overflow")?;
        let mut selected_policy = self.lock_persistent_gc_policy()?;
        *selected_policy = policy;
        gc_state.persistent_gc_epoch = next_epoch;
        Ok(())
    }

    fn lock_log_segments(&self) -> Result<MutexGuard<'_, DurableLogSegmentRegistry>> {
        self.0
            .log_segments
            .lock()
            .map_err(|_| crate::format_err!("transaction log segment registry lock poisoned"))
    }

    fn lock_deferred_linear_undo_cleanup(
        &self,
    ) -> Result<MutexGuard<'_, BTreeMap<u32, DeferredLinearUndoCleanup>>> {
        self.0
            .deferred_linear_undo_cleanup
            .lock()
            .map_err(|_| crate::format_err!("deferred linear undo cleanup lock poisoned"))
    }

    pub(crate) fn ensure_deferred_cleanup_matches_durable_log(
        &self,
        durable_log: &DurableLogCleanupIdentity,
    ) -> Result<()> {
        ensure!(
            self.lock_deferred_linear_undo_cleanup()?
                .values()
                .all(|cleanup| &cleanup.durable_log == durable_log),
            "cannot replace shared durable storage while cleanup for another backend is pending"
        );
        Ok(())
    }

    pub(crate) fn ensure_no_deferred_cleanup_before_storage_creation(&self) -> Result<()> {
        ensure!(
            self.lock_deferred_linear_undo_cleanup()?.is_empty(),
            "cannot replace shared durable storage while cleanup for another backend is pending"
        );
        Ok(())
    }

    pub(crate) fn with_no_deferred_cleanup_during_storage_creation<T>(
        &self,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        // Reuse the GC admission barrier: it excludes active/new commit
        // regions while the cleanup map lock excludes direct cleanup handoff.
        // Together they make check/create/install one atomic transition.
        let _storage_replacement_permit = self.begin_persistent_gc()?;
        let deferred_cleanup = self.lock_deferred_linear_undo_cleanup()?;
        ensure!(
            deferred_cleanup.is_empty(),
            "cannot replace shared durable storage while cleanup for another backend is pending"
        );
        f()
    }

    fn lock_authority(&self) -> Result<MutexGuard<'_, LockAuthorityState>> {
        self.0
            .lock_authority
            .lock()
            .map_err(|_| crate::format_err!("transaction lock authority lock poisoned"))
    }

    fn lock_persistent_metadata(&self) -> Result<MutexGuard<'_, PersistentMetadataState>> {
        self.0
            .persistent_metadata
            .lock()
            .map_err(|_| crate::format_err!("transaction root metadata lock poisoned"))
    }

    fn lock_object_directory(&self) -> Result<MutexGuard<'_, PersistentObjectDirectoryState>> {
        self.0
            .object_directory
            .lock()
            .map_err(|_| crate::format_err!("persistent object directory lock poisoned"))
    }

    fn lock_file_backed_storage(
        &self,
    ) -> Result<MutexGuard<'_, Option<SharedFileBackedStorageConfig>>> {
        self.0
            .file_backed_storage
            .lock()
            .map_err(|_| crate::format_err!("shared file-backed storage config lock poisoned"))
    }

    fn lock_gc_state(&self) -> Result<MutexGuard<'_, GcCoordinationState>> {
        self.0
            .gc_state
            .lock()
            .map_err(|_| crate::format_err!("transaction GC coordination lock poisoned"))
    }

    pub(crate) fn allocate_transaction_id(&self) -> Result<TransactionId> {
        self.ensure_durable_gc_mutation_allowed()?;
        #[cfg(test)]
        if self
            .0
            .fail_allocate_transaction_id_once_for_test
            .swap(false, Ordering::Relaxed)
        {
            bail!("injected transaction id allocation failure");
        }
        let id = self
            .0
            .next_transaction_id
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| crate::format_err!("transaction id overflow"))?;
        Ok(TransactionId::from_raw(id))
    }

    pub(super) fn persistent_object_allocation_frontier(&self) -> Result<u64> {
        Ok(self.lock_persistent_metadata()?.next_object_index)
    }

    pub(crate) fn observe_persistent_object_allocation_frontier(
        &self,
        frontier: u64,
    ) -> Result<()> {
        let mut metadata = self.lock_persistent_metadata()?;
        metadata.next_object_index = metadata.next_object_index.max(frontier);
        Ok(())
    }

    pub(crate) fn allocate_persistent_object_id_at_least(
        &self,
        min_object_index: u64,
    ) -> Result<ObjectId> {
        let mut runtime = self.lock_persistent_metadata()?;
        runtime.next_object_index = runtime.next_object_index.max(min_object_index);
        let object_id = ObjectId {
            object_index: runtime.next_object_index,
        };
        runtime.next_object_index = runtime
            .next_object_index
            .checked_add(1)
            .context("persistent object id overflow")?;
        Ok(object_id)
    }

    pub(crate) fn reserve_persistent_object_metadata(
        &self,
        object_id: ObjectId,
        kind: ObjectKind,
        type_layout_id: u32,
    ) -> Result<()> {
        let mut directory = self.lock_object_directory()?;
        if let Some(entry) = directory.get(object_id)? {
            ensure_matching_persistent_object_metadata(
                object_id,
                kind,
                type_layout_id,
                entry.kind,
                entry.type_layout_id,
                "persistent object reservation conflicts with committed directory entry",
            )?;
            return Ok(());
        }
        if let Some(reservation) = directory.reservations.get(&object_id).copied() {
            ensure_matching_persistent_object_metadata(
                object_id,
                kind,
                type_layout_id,
                reservation.kind,
                reservation.type_layout_id,
                "persistent object reservation conflicts with existing reservation",
            )?;
            return Ok(());
        }
        directory.reservations.insert(
            object_id,
            PersistentObjectReservation {
                kind,
                type_layout_id,
            },
        );
        Ok(())
    }

    pub(crate) fn install_persistent_object_directory_entries<I>(
        &self,
        entries: I,
    ) -> Result<Vec<PersistentObjectDirectoryEntry>>
    where
        I: IntoIterator<Item = PersistentObjectDirectoryEntry>,
    {
        self.install_persistent_object_directory_entries_with_version_policy(entries, true)
    }

    pub(crate) fn install_committed_transaction_object_directory_entries<I>(
        &self,
        entries: I,
    ) -> Result<Vec<PersistentObjectDirectoryEntry>>
    where
        I: IntoIterator<Item = PersistentObjectDirectoryEntry>,
    {
        // The owning transaction already advances every semantic object-write
        // granule before releasing its authority. Installing its durable
        // directory record is bookkeeping, not a second payload mutation.
        self.install_persistent_object_directory_entries_with_version_policy(entries, false)
    }

    fn install_persistent_object_directory_entries_with_version_policy<I>(
        &self,
        entries: I,
        _bump_object_granule_versions: bool,
    ) -> Result<Vec<PersistentObjectDirectoryEntry>>
    where
        I: IntoIterator<Item = PersistentObjectDirectoryEntry>,
    {
        let mut bumped_epoch = false;
        #[cfg(all(
            not(feature = "transaction-mvcc"),
            not(feature = "transaction-cc-strict-2pl")
        ))]
        let mut changed_granules = BTreeSet::new();
        let installed = {
            let mut metadata = self.lock_persistent_metadata()?;
            let mut directory = self.lock_object_directory()?;
            let mut installed = Vec::new();
            for mut entry in entries {
                let current = directory.get(entry.object_id)?;
                if let Some(current) = current.as_ref() {
                    ensure_matching_persistent_object_metadata(
                        entry.object_id,
                        entry.kind,
                        entry.type_layout_id,
                        current.kind,
                        current.type_layout_id,
                        "persistent object directory entry conflicts with committed directory metadata",
                    )?;
                }
                if let Some(reservation) = directory.reservations.get(&entry.object_id).copied() {
                    ensure_matching_persistent_object_metadata(
                        entry.object_id,
                        entry.kind,
                        entry.type_layout_id,
                        reservation.kind,
                        reservation.type_layout_id,
                        "persistent object directory entry conflicts with reserved metadata",
                    )?;
                }

                match current {
                    Some(current) if current.record_version > entry.record_version => {
                        metadata
                            .object_versions
                            .entry(current.object_id)
                            .and_modify(|version| *version = (*version).max(current.record_version))
                            .or_insert(current.record_version);
                        directory.reservations.remove(&current.object_id);
                        continue;
                    }
                    Some(current) if current.record_version == entry.record_version => {
                        metadata
                            .object_versions
                            .entry(current.object_id)
                            .and_modify(|version| *version = (*version).max(current.record_version))
                            .or_insert(current.record_version);
                        directory.reservations.remove(&current.object_id);
                        installed.push(current.clone());
                        continue;
                    }
                    _ => {}
                }

                let next_version = directory
                    .next_directory_version
                    .checked_add(1)
                    .context("persistent object directory version overflow")?;
                directory.next_directory_version = next_version;
                entry.directory_version = next_version;

                let object_id = entry.object_id;
                directory.entries.insert(object_id, entry.clone());
                directory.removed.remove(&object_id);
                directory.reservations.remove(&object_id);
                metadata
                    .object_versions
                    .entry(object_id)
                    .and_modify(|version| *version = (*version).max(entry.record_version))
                    .or_insert(entry.record_version);
                installed.push(entry);
                bumped_epoch = true;
                #[cfg(all(
                    not(feature = "transaction-mvcc"),
                    not(feature = "transaction-cc-strict-2pl")
                ))]
                if _bump_object_granule_versions {
                    changed_granules.insert(GranuleId::Object { object_id });
                }
            }
            installed
        };
        #[cfg(all(
            not(feature = "transaction-mvcc"),
            not(feature = "transaction-cc-strict-2pl")
        ))]
        self.bump_versioned_granules(changed_granules)?;
        if bumped_epoch {
            self.bump_persistent_gc_epoch()?;
        }
        Ok(installed)
    }

    pub(crate) fn install_recovered_persistent_object_directory_entries(
        &self,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<()> {
        self.install_recovered_persistent_object_directory_entries_selected(
            winners,
            mapped_source,
            |_| Ok(true),
        )
    }

    /// Avoids an additional full winner/selection vector. The default resident
    /// directory remains proportional to the selected population.
    pub(crate) fn install_recovered_persistent_object_directory_entries_selected(
        &self,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
        mut selected: impl FnMut(ObjectId) -> Result<bool>,
    ) -> Result<()> {
        for winner in winners {
            if !selected(ObjectId {
                object_index: winner.object_id,
            })? {
                continue;
            }
            let entry = PersistentObjectDirectoryEntry {
                object_id: ObjectId {
                    object_index: winner.object_id,
                },
                kind: object_kind_from_u16(winner.kind)?,
                directory_version: 0,
                record_version: winner.version,
                type_layout_id: winner.type_layout_id,
                runtime_type_index: None,
                record_source: Some(PersistentObjectRecordSource {
                    mapped_source: mapped_source.clone(),
                    location: PersistentObjectRecordLocation {
                        data_block: winner.data_block,
                        data_offset: winner.data_offset,
                        data_record_offset: u64::try_from(winner.data_record_offset)
                            .context("recovered object data record offset overflow")?,
                        record_len: winner.record_len,
                    },
                }),
            };
            self.install_persistent_object_directory_entries([entry])?;
        }
        Ok(())
    }

    pub(crate) fn install_recovered_type_layouts(
        &self,
        recovered_type_layouts: &TypeLayoutRegistry,
    ) -> Result<()> {
        let mut directory = self.lock_object_directory()?;
        for layout in recovered_type_layouts.iter().cloned() {
            directory.type_layouts.insert(layout)?;
        }
        Ok(())
    }

    pub(crate) fn recovered_type_layouts(&self) -> Result<TypeLayoutRegistry> {
        Ok(self.lock_object_directory()?.type_layouts.clone())
    }

    /// One schema, rather than cloning the complete recovered registry on every
    /// object refresh. Individual layout records have their own format bound.
    pub(crate) fn recovered_type_layout(
        &self,
        id: super::type_layout::TypeLayoutId,
    ) -> Result<Option<super::type_layout::PersistentTypeLayout>> {
        Ok(self.lock_object_directory()?.type_layouts.get(id).cloned())
    }

    /// Metadata-only authority selection. Errors remain distinct from a valid
    /// negative lookup; this neither installs a Store slot nor reads a record.
    pub(crate) fn persistent_object_directory_metadata(
        &self,
        object: ObjectId,
    ) -> Result<Option<super::PersistentObjectMetadata>> {
        // Capture the selection under the authority mutex, then release it
        // before the immutable backend may perform addressed/index I/O. This
        // is a descriptor snapshot, not an admission or reclamation certificate.
        let external = {
            let directory = self.lock_object_directory()?;
            if directory.removed.contains(&object) {
                return Ok(None);
            }
            if let Some(entry) = directory.entries.get(&object) {
                return Ok(Some(super::PersistentObjectMetadata::from_resident(entry)));
            }
            directory.external.clone()
        };
        match external {
            Some(index) => index
                .get_metadata(object)?
                .map(|metadata| metadata.ensure_matches_object(object))
                .transpose(),
            None => Ok(None),
        }
    }

    pub(crate) fn persistent_object_directory_entry(
        &self,
        object_id: ObjectId,
    ) -> Result<Option<PersistentObjectDirectoryEntry>> {
        self.lock_object_directory()?.get(object_id)
    }

    /// Install a validated external base without copying it into a full map.
    /// Recovery must do this before admitting stores/mutations, provide durable
    /// high-water marks covering ALL historical allocations/publications, and
    /// install the referenced type layouts separately. The base is immutable.
    pub(crate) fn install_external_persistent_winner_directory(
        &self,
        index: Arc<dyn PersistentWinnerDirectory>,
        allocation_frontier: u64,
        directory_frontier: u64,
    ) -> Result<()> {
        let mut metadata = self.lock_persistent_metadata()?;
        let mut directory = self.lock_object_directory()?;
        ensure!(
            directory.external.is_none()
                && directory.entries.is_empty()
                && directory.reservations.is_empty()
                && directory.removed.is_empty(),
            "external winner directory must be installed before materialization"
        );
        metadata.next_object_index = metadata.next_object_index.max(allocation_frontier);
        directory.next_directory_version = directory.next_directory_version.max(directory_frontier);
        directory.external = Some(index);
        Ok(())
    }

    /// One candidate from the base/overlay/deletion merge. A tombstone is
    /// returned as `(id, None)` so a budgeted caller charges work for it rather
    /// than scanning an arbitrary number of deleted entries in one callback.
    pub(crate) fn next_persistent_directory_candidate(
        &self,
        after: Option<ObjectId>,
    ) -> Result<Option<(ObjectId, Option<PersistentObjectDirectoryEntry>)>> {
        let directory = self.lock_object_directory()?;
        let bound = after.map_or(Bound::Unbounded, Bound::Excluded);
        let resident = directory
            .entries
            .range((bound, Bound::Unbounded))
            .next()
            .map(|(&id, _)| id);
        let removed = directory
            .removed
            .range((bound, Bound::Unbounded))
            .next()
            .copied();
        let external = match &directory.external {
            Some(index) => index.next_id_after(after)?,
            None => None,
        };
        if let Some(id) = external {
            ensure!(
                after.is_none_or(|after| id > after),
                "external winner cursor did not advance"
            );
        }
        let next = resident.into_iter().chain(removed).chain(external).min();
        next.map(|id| {
            let value = if directory.removed.contains(&id) {
                None
            } else if let Some(entry) = directory.entries.get(&id) {
                Some(entry.clone())
            } else {
                directory.get(id)?
            };
            Ok((id, value))
        })
        .transpose()
    }

    pub(crate) fn persistent_directory_frontier(&self) -> Result<u64> {
        Ok(self.lock_object_directory()?.next_directory_version)
    }

    /// Switch to a committed, fully replayed current-object base. The caller
    /// must resolve uncertain publication outcomes before calling. Lookup starts
    /// using the new base immediately; guest access remains excluded until the
    /// old resident nodes and loaded-slot reconciliation have been drained.
    pub(crate) fn rebase_committed_persistent_winner_directory(
        &self,
        index: Arc<dyn PersistentWinnerDirectory>,
        allocation_frontier: u64,
        directory_frontier: u64,
    ) -> Result<()> {
        self.ensure_quiescent_cleaner_admission()?;
        let mut metadata = self.lock_persistent_metadata()?;
        let mut directory = self.lock_object_directory()?;
        ensure!(
            directory.rebase_drain.is_none(),
            "previous directory rebase is not drained"
        );
        ensure!(
            directory.reservations.is_empty(),
            "directory rebase has outstanding reservations"
        );
        metadata.next_object_index = metadata.next_object_index.max(allocation_frontier);
        directory.next_directory_version = directory.next_directory_version.max(directory_frontier);
        let old_base = directory.external.replace(index);
        directory.rebase_drain = Some(DirectoryRebaseDrain {
            entries: core::mem::take(&mut directory.entries),
            removed: core::mem::take(&mut directory.removed),
            old_base,
            version_after: None,
            versions_done: false,
        });
        Ok(())
    }

    /// Each old entry, tombstone, version counter and base handle consumes one
    /// work unit. Burned version reservations newer than the committed base are
    /// retained; a checkpoint must not cause their reuse. This remains a mutable
    /// resident overlay, not a claim of bounded total runtime memory.
    pub(crate) fn drain_rebased_directory_step(
        &self,
        budget: usize,
    ) -> Result<DirectoryDrainReport> {
        self.ensure_quiescent_cleaner_admission()?;
        ensure!(budget > 0, "directory drain requires a positive budget");
        let mut metadata = self.lock_persistent_metadata()?;
        let mut directory = self.lock_object_directory()?;
        let mut result = DirectoryDrainReport::default();
        while result.inspected < budget {
            let Some(drain) = directory.rebase_drain.as_mut() else {
                result.done = true;
                break;
            };
            if drain.entries.pop_first().is_some() || drain.removed.pop_first().is_some() {
                result.inspected += 1;
                continue;
            }
            if drain.old_base.take().is_some() {
                result.inspected += 1;
                continue;
            }
            if !drain.versions_done {
                let after = drain.version_after;
                let next = metadata
                    .object_versions
                    .range((
                        after.map_or(Bound::Unbounded, Bound::Excluded),
                        Bound::Unbounded,
                    ))
                    .next()
                    .map(|(&id, &version)| (id, version));
                if let Some((id, version)) = next {
                    // Do not advance on an index error. Absent entries retain
                    // their counters conservatively, including burned new IDs.
                    let covered = directory
                        .get(id)?
                        .is_some_and(|entry| entry.record_version >= version);
                    if covered {
                        metadata.object_versions.remove(&id);
                    }
                    directory.rebase_drain.as_mut().unwrap().version_after = Some(id);
                    result.inspected += 1;
                    continue;
                }
                directory.rebase_drain.as_mut().unwrap().versions_done = true;
            }
            // Both collections are empty, so this drop is constant-sized.
            directory.rebase_drain = None;
            result.done = true;
            break;
        }
        Ok(result)
    }

    pub(super) fn remove_collected_persistent_objects(
        &self,
        dead: &BTreeSet<ObjectId>,
    ) -> Result<()> {
        let mut directory = self.lock_object_directory()?;
        for object in dead {
            directory.remove(*object);
        }
        Ok(())
    }

    pub(crate) fn persistent_object_directory_version(&self, object_id: ObjectId) -> Result<u64> {
        Ok(self
            .lock_object_directory()?
            .get(object_id)?
            .map(|entry| entry.directory_version)
            .unwrap_or(0))
    }

    /// Apply a separately committed conditional relocation, never a logical
    /// update. Ordinary equal-record-version publications remain idempotent and
    /// cannot use this path to overwrite their original source.
    ///
    /// The caller must serialize/validate the expected source at the DURABLE
    /// decision boundary, resolve uncertain commits before retry, and retain all
    /// old source consumers. This process-local CAS alone does not implement
    /// that log protocol. Locations currently lack durable incarnation fields;
    /// Arc identity prevents process-local aliasing but is not crash-safe ABA.
    pub(crate) fn apply_committed_persistent_relocation(
        &self,
        expected: &PersistentObjectDirectoryEntry,
        replacement: PersistentObjectRecordSource,
    ) -> Result<Option<PersistentObjectDirectoryEntry>> {
        let old_source = expected
            .record_source
            .as_ref()
            .context("relocation expected source is missing")?;
        // Validate complete framing and the unchanged logical object header.
        // Commit visibility and byte-for-byte copy correctness are the caller's
        // obligations; these headers alone cannot establish them.
        super::object_heap::ObjectHeap::validate_mapped_persistent_record_from_source(
            expected.object_id,
            expected.kind,
            expected.record_version,
            expected.type_layout_id,
            &replacement.mapped_source,
            &replacement.location,
        )?;
        let mut directory = self.lock_object_directory()?;
        let Some(current) = directory.get(expected.object_id)? else {
            return Ok(None);
        };
        let Some(current_source) = current.record_source.as_ref() else {
            return Ok(None);
        };
        if current.record_version != expected.record_version
            || current.directory_version != expected.directory_version
            || current.kind != expected.kind
            || current.type_layout_id != expected.type_layout_id
            || current.runtime_type_index != expected.runtime_type_index
            || current_source.location != old_source.location
            || !Arc::ptr_eq(&current_source.mapped_source, &old_source.mapped_source)
        {
            return Ok(None);
        }
        let mut installed = current.clone();
        installed.record_source = Some(replacement);
        directory
            .entries
            .insert(installed.object_id, installed.clone());
        directory.removed.remove(&installed.object_id);
        Ok(Some(installed))
    }

    /// Reconcile a winner already validated by recovery's committed-relocation
    /// prepass. This is deliberately distinct from generic equal-version
    /// publication: replay, not an arbitrary duplicate, authorizes the move.
    /// Call under exclusive admission after an uncertain cleaner outcome.
    pub(crate) fn reconcile_recovered_persistent_object_winner(
        &self,
        winner: &crate::runtime::vm::RecoveredObjectWinner,
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<Option<PersistentObjectDirectoryEntry>> {
        self.ensure_quiescent_cleaner_admission()?;
        let object = ObjectId {
            object_index: winner.object_id,
        };
        let source = PersistentObjectRecordSource {
            mapped_source,
            location: PersistentObjectRecordLocation {
                data_block: winner.data_block,
                data_offset: winner.data_offset,
                data_record_offset: u64::try_from(winner.data_record_offset)?,
                record_len: winner.record_len,
            },
        };
        let current = self.persistent_object_directory_entry(object)?;
        if let Some(current) = current {
            if current.record_version > winner.version {
                return Ok(Some(current));
            }
            if current.record_version == winner.version {
                ensure!(
                    current.kind == object_kind_from_u16(winner.kind)?
                        && current.type_layout_id == winner.type_layout_id,
                    "recovered relocation conflicts with logical object metadata"
                );
                return self.apply_committed_persistent_relocation(&current, source);
            }
        }
        let entry = PersistentObjectDirectoryEntry {
            object_id: object,
            kind: object_kind_from_u16(winner.kind)?,
            directory_version: 0,
            record_version: winner.version,
            type_layout_id: winner.type_layout_id,
            runtime_type_index: None,
            record_source: Some(source),
        };
        super::object_heap::ObjectHeap::validate_mapped_persistent_record_from_source(
            object,
            entry.kind,
            entry.record_version,
            entry.type_layout_id,
            &entry.record_source.as_ref().unwrap().mapped_source,
            &entry.record_source.as_ref().unwrap().location,
        )?;
        Ok(self
            .install_committed_transaction_object_directory_entries([entry])?
            .pop())
    }

    fn bump_persistent_gc_epoch(&self) -> Result<u64> {
        let mut runtime = self.lock_gc_state()?;
        runtime.persistent_gc_epoch = runtime
            .persistent_gc_epoch
            .checked_add(1)
            .context("persistent GC epoch overflow")?;
        Ok(runtime.persistent_gc_epoch)
    }

    pub(crate) fn persistent_gc_epoch(&self) -> Result<u64> {
        Ok(self.lock_gc_state()?.persistent_gc_epoch)
    }

    /// Reserve a provisional source guard under the same admission interlock
    /// used by physical maintenance. Backend generation/framing validation must
    /// follow before exposing bytes. The lease can outlive the admission permit;
    /// its physical protection remains until its own drop.
    pub(crate) fn acquire_source_lease(
        &self,
        key: SourceKey,
        admission: &UserTransactionRegionPermit,
    ) -> Result<SourceLease> {
        ensure!(
            Arc::ptr_eq(&self.0, &admission.runtime.0),
            "source admission belongs to another runtime"
        );
        let mut state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && !state.durable_gc_pending && state.active_user_commits > 0,
            "source access requires active user admission"
        );
        state.source_leases()?.acquire(key)
    }

    /// An intent excludes new overlapping guards before backend retirement or
    /// reuse begins. Uncertain completion quarantines the range, including when
    /// this token is dropped on an error path.
    pub(crate) fn begin_source_retirement(
        &self,
        key: SourceKey,
        admission: &PersistentGcRegionPermit,
    ) -> Result<SourceRetirementToken> {
        self.lock_source_maintenance(admission)?
            .source_leases()?
            .begin_retirement(key)
    }

    fn lock_source_maintenance(
        &self,
        admission: &PersistentGcRegionPermit,
    ) -> Result<MutexGuard<'_, GcCoordinationState>> {
        ensure!(
            Arc::ptr_eq(&self.0, &admission.runtime.0),
            "retirement admission belongs to another runtime"
        );
        let state = self.lock_gc_state()?;
        ensure!(
            state.gc_active
                && state.durable_gc_pending
                && state.attached_stores == 1
                && state.active_user_commits == 0,
            "source retirement requires pending exclusive GC admission"
        );
        Ok(state)
    }

    /// One bounded recovery probe. This does not certify a backend outcome.
    pub(crate) fn quarantined_source_retirement_at(
        &self,
        slot: usize,
        admission: &PersistentGcRegionPermit,
    ) -> Result<Option<(SourceRetirementId, SourceKey)>> {
        let state = self.lock_source_maintenance(admission)?;
        match &state.source_leases {
            Some(registry) => registry.quarantined_at(slot),
            None => Ok(None),
        }
    }

    /// The caller must rediscover the exact returned source's backend outcome
    /// before resolving its attempt. Unknown outcomes keep the quarantine. No
    /// backend I/O occurs while either admission or registry mutex is held.
    pub(crate) fn resolve_source_retirement(
        &self,
        id: SourceRetirementId,
        outcome: SourceRetirementOutcome,
        admission: &PersistentGcRegionPermit,
    ) -> Result<()> {
        let state = self.lock_source_maintenance(admission)?;
        state
            .source_leases
            .as_ref()
            .context("no source retirement registry")?
            .resolve_quarantined(id, outcome)
    }

    pub(crate) fn source_lease_usage(&self) -> Result<Option<SourceLeaseUsage>> {
        self.lock_gc_state()?
            .source_leases
            .as_ref()
            .map(SourceLeaseRegistry::usage)
            .transpose()
    }

    pub(crate) fn begin_user_transaction_region(&self) -> Result<UserTransactionRegionPermit> {
        let mut inner = self.lock_gc_state()?;
        ensure!(!inner.gc_active, "persistent GC is active");
        ensure!(
            !inner.durable_gc_pending,
            "durable persistent GC must be resumed before mutation"
        );
        inner.active_user_commits = inner
            .active_user_commits
            .checked_add(1)
            .context("active transaction commit count overflow")?;
        Ok(UserTransactionRegionPermit {
            runtime: self.clone(),
        })
    }

    pub(crate) fn begin_persistent_gc(&self) -> Result<PersistentGcRegionPermit> {
        let mut inner = self.lock_gc_state()?;
        ensure!(!inner.gc_active, "persistent GC is already active");
        ensure!(
            !inner.durable_gc_pending,
            "durable persistent GC must be resumed first"
        );
        ensure!(
            inner.active_user_commits == 0,
            "user transaction commit is active"
        );
        inner.gc_active = true;
        Ok(PersistentGcRegionPermit {
            runtime: self.clone(),
        })
    }

    pub(super) fn begin_persistent_gc_with_policy(&self) -> Result<PersistentGcRegionAdmission> {
        self.begin_gc_with_policy(false)
    }

    pub(super) fn begin_durable_gc_with_policy(&self) -> Result<PersistentGcRegionAdmission> {
        self.begin_gc_with_policy(true)
    }

    pub(crate) fn set_durable_gc_pending(&self, pending: bool) -> Result<()> {
        self.lock_gc_state()?.durable_gc_pending = pending;
        Ok(())
    }

    pub(super) fn attach_store(&self) -> RegionStoreAttachment {
        self.0.gc_state.lock().unwrap().attached_stores += 1;
        RegionStoreAttachment {
            runtime: self.clone(),
        }
    }

    pub(crate) fn ensure_durable_gc_mutation_allowed(&self) -> Result<()> {
        let state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && !state.durable_gc_pending,
            "durable persistent GC must finish before mutation"
        );
        Ok(())
    }

    /// Actual admission state, not a caller-supplied "no readers" flag. The
    /// Store adapter additionally excludes guest frames and active workspaces.
    /// Backend recovery/view/dependency pins require independent checks.
    pub(crate) fn ensure_quiescent_cleaner_admission(&self) -> Result<()> {
        let state = self.lock_gc_state()?;
        ensure!(
            state.gc_active
                && state.durable_gc_pending
                && state.attached_stores == 1
                && state.active_user_commits == 0,
            "mixed cleaner requires exclusive pending GC with one attached Store"
        );
        Ok(())
    }

    fn begin_gc_with_policy(&self, durable: bool) -> Result<PersistentGcRegionAdmission> {
        let mut gc_state = self.lock_gc_state()?;
        ensure!(!gc_state.gc_active, "persistent GC is already active");
        ensure!(
            durable || !gc_state.durable_gc_pending,
            "durable persistent GC must be resumed first"
        );
        ensure!(
            !durable || gc_state.attached_stores == 1,
            "durable persistent GC requires exactly one attached Store"
        );
        ensure!(
            gc_state.active_user_commits == 0,
            "user transaction commit is active"
        );
        let policy = self.lock_persistent_gc_policy()?.clone();
        gc_state.gc_active = true;
        Ok(PersistentGcRegionAdmission {
            _permit: PersistentGcRegionPermit {
                runtime: self.clone(),
            },
            policy,
        })
    }

    pub(crate) fn shared_file_backed_storage(
        &self,
    ) -> Result<Option<SharedFileBackedStorageConfig>> {
        Ok(self.lock_file_backed_storage()?.clone())
    }

    pub(crate) fn has_shared_file_backed_storage(&self) -> bool {
        self.0
            .file_backed_storage_configured
            .load(Ordering::Acquire)
    }

    pub(crate) fn shared_file_backed_storage_for_store_adoption(
        &self,
    ) -> Result<Option<SharedFileBackedStorageConfig>> {
        let mut runtime = self.lock_file_backed_storage()?;
        if let Some(shared) = runtime.as_mut() {
            // Fresh-create runtimes hand the first store a create/truncate path
            // until tmemory is materialized. Once the backing file exists, later
            // stores must reopen it as existing storage so size/capacity come
            // from disk rather than reusing fresh-create semantics.
            shared.reopen_tmemory_for_store_adoption();
        }
        Ok(runtime.clone())
    }

    pub(crate) fn shared_file_backed_tmemory_commit_lock(&self) -> Result<Option<Arc<RwLock<()>>>> {
        Ok(self
            .lock_file_backed_storage()?
            .as_ref()
            .map(SharedFileBackedStorageConfig::tmemory_commit_lock))
    }

    pub(crate) fn shared_file_backed_tmemory_pages(&self) -> Result<Option<u64>> {
        Ok(self
            .lock_file_backed_storage()?
            .as_ref()
            .and_then(SharedFileBackedStorageConfig::tmemory_pages))
    }

    pub(crate) fn with_shared_file_backed_tmemory_commit_read_lock<T>(
        &self,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if let Some(lock) = self.shared_file_backed_tmemory_commit_lock()? {
            let _guard = lock.read().map_err(|_| {
                crate::format_err!("shared file-backed tmemory commit lock poisoned")
            })?;
            return f();
        }
        f()
    }

    pub(crate) fn with_shared_file_backed_tmemory_commit_write_lock<T>(
        &self,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if let Some(lock) = self.shared_file_backed_tmemory_commit_lock()? {
            let _guard = lock.write().map_err(|_| {
                crate::format_err!("shared file-backed tmemory commit lock poisoned")
            })?;
            return f();
        }
        f()
    }

    pub(crate) fn record_created_file_backed_storage(
        &self,
        tmemory_path: &Path,
        tx_log_path: &Path,
        tx_log_blocks: u32,
    ) -> Result<()> {
        self.transition_to_created_file_backed_storage(
            tmemory_path,
            tx_log_path,
            tx_log_blocks,
            |_| Ok(()),
        )
    }

    pub(crate) fn record_opened_file_backed_storage(
        &self,
        tmemory_path: &Path,
        tx_log_path: &Path,
        tx_log_blocks: u32,
    ) -> Result<()> {
        self.transition_to_opened_file_backed_storage(
            tmemory_path,
            tx_log_path,
            tx_log_blocks,
            |_| Ok(()),
        )
    }

    pub(crate) fn transition_to_created_file_backed_storage<T>(
        &self,
        tmemory_path: &Path,
        tx_log_path: &Path,
        tx_log_blocks: u32,
        transition: impl FnOnce(&SharedFileBackedStorageConfig) -> Result<T>,
    ) -> Result<T> {
        self.transition_file_backed_storage(
            TMemoryFileBacking::Path(tmemory_path.to_path_buf()),
            tx_log_path,
            tx_log_blocks,
            transition,
        )
    }

    pub(crate) fn transition_to_opened_file_backed_storage<T>(
        &self,
        tmemory_path: &Path,
        tx_log_path: &Path,
        tx_log_blocks: u32,
        transition: impl FnOnce(&SharedFileBackedStorageConfig) -> Result<T>,
    ) -> Result<T> {
        self.transition_file_backed_storage(
            TMemoryFileBacking::ExistingPath(tmemory_path.to_path_buf()),
            tx_log_path,
            tx_log_blocks,
            transition,
        )
    }

    fn transition_file_backed_storage<T>(
        &self,
        tmemory_file_backing: TMemoryFileBacking,
        tx_log_path: &Path,
        tx_log_blocks: u32,
        transition: impl FnOnce(&SharedFileBackedStorageConfig) -> Result<T>,
    ) -> Result<T> {
        self.with_no_deferred_cleanup_during_storage_creation(|| {
            let mut runtime = self.lock_file_backed_storage()?;
            let shared = SharedFileBackedStorageConfig::new(
                tmemory_file_backing,
                tx_log_path.to_path_buf(),
                tx_log_blocks,
            )
            .with_reused_locks_from(runtime.as_ref());
            let output = transition(&shared)?;
            *runtime = Some(shared);
            self.0
                .file_backed_storage_configured
                .store(true, Ordering::Release);
            Ok(output)
        })
    }

    pub(crate) fn record_file_backed_tmemory_pages(&self, tmemory_pages: u64) -> Result<()> {
        let mut runtime = self.lock_file_backed_storage()?;
        if let Some(shared) = runtime.as_mut() {
            shared.record_tmemory_pages(tmemory_pages);
        }
        Ok(())
    }

    pub(crate) fn acquire_log_segment(&self) -> Result<DurableLogSegment> {
        let mut runtime = self.lock_log_segments()?;
        let stream_id = if let Some(stream_id) = runtime.free_log_segment_stream_ids.pop() {
            stream_id
        } else {
            ensure!(
                runtime.next_log_segment_stream_id <= MAX_DURABLE_LOG_SEGMENT_STREAM_ID,
                "durable log segment stream id overflow"
            );
            let stream_id = runtime.next_log_segment_stream_id;
            runtime.next_log_segment_stream_id = runtime
                .next_log_segment_stream_id
                .checked_add(1)
                .context("durable log segment stream id overflow")?;
            stream_id
        };
        let segment = DurableLogSegment { stream_id };
        ensure!(
            runtime.assigned_log_segment_stream_ids.insert(stream_id),
            "durable log segment stream id is already assigned"
        );
        Ok(segment)
    }

    pub(crate) fn release_log_segment_reusable(&self, segment: DurableLogSegment) -> Result<()> {
        self.release_log_segment(segment, LogSegmentRelease::Reusable)
    }

    pub(crate) fn retire_log_segment_pending_cleanup(
        &self,
        segment: DurableLogSegment,
    ) -> Result<()> {
        self.release_log_segment(segment, LogSegmentRelease::PendingCleanup)
    }

    pub(crate) fn retire_log_segment(&self, segment: DurableLogSegment) -> Result<()> {
        self.release_log_segment(segment, LogSegmentRelease::Uncommitted)
    }

    fn release_log_segment(
        &self,
        segment: DurableLogSegment,
        release: LogSegmentRelease,
    ) -> Result<()> {
        let mut runtime = self.lock_log_segments()?;
        if runtime
            .assigned_log_segment_stream_ids
            .remove(&segment.stream_id())
        {
            let reclaim_on_release = runtime
                .reclaim_on_release_stream_ids
                .remove(&segment.stream_id());
            if matches!(release, LogSegmentRelease::Reusable)
                || (matches!(release, LogSegmentRelease::PendingCleanup) && reclaim_on_release)
            {
                runtime
                    .free_log_segment_stream_ids
                    .push(segment.stream_id());
            } else {
                runtime
                    .retired_log_segment_stream_ids
                    .insert(segment.stream_id());
            }
        }
        Ok(())
    }

    pub(crate) fn reclaim_retired_log_segment(&self, stream_id: u32) -> Result<()> {
        let mut runtime = self.lock_log_segments()?;
        if runtime.retired_log_segment_stream_ids.remove(&stream_id) {
            runtime.free_log_segment_stream_ids.push(stream_id);
        } else if runtime.assigned_log_segment_stream_ids.contains(&stream_id) {
            // Cleanup can finish after clear_active decides to retire this
            // still-assigned stream but before the release itself. Preserve
            // the reclamation across that race so release cannot strand it.
            runtime.reclaim_on_release_stream_ids.insert(stream_id);
        }
        Ok(())
    }

    pub(crate) fn defer_linear_undo_cleanup(
        &self,
        stream_id: u32,
        durable_log: DurableLogCleanupIdentity,
        chunks: BTreeSet<LinearUndoChunkId>,
    ) -> Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        use alloc::collections::btree_map::Entry;
        match self.lock_deferred_linear_undo_cleanup()?.entry(stream_id) {
            Entry::Vacant(entry) => {
                entry.insert(DeferredLinearUndoCleanup {
                    durable_log,
                    chunks,
                });
            }
            Entry::Occupied(mut entry) => {
                ensure!(
                    entry.get().durable_log == durable_log,
                    "deferred linear undo cleanup stream belongs to a different durable log"
                );
                entry.get_mut().chunks.extend(chunks);
            }
        }
        Ok(())
    }

    pub(crate) fn deferred_linear_undo_cleanup_for_stream(
        &self,
        stream_id: u32,
        durable_log: &DurableLogCleanupIdentity,
    ) -> Result<Option<BTreeSet<LinearUndoChunkId>>> {
        Ok(self
            .lock_deferred_linear_undo_cleanup()?
            .get(&stream_id)
            .filter(|cleanup| &cleanup.durable_log == durable_log)
            .map(|cleanup| cleanup.chunks.clone()))
    }

    pub(crate) fn has_deferred_linear_undo_cleanup(&self, stream_id: u32) -> Result<bool> {
        Ok(self
            .lock_deferred_linear_undo_cleanup()?
            .contains_key(&stream_id))
    }

    pub(crate) fn deferred_linear_undo_cleanup_streams(
        &self,
        durable_log: &DurableLogCleanupIdentity,
    ) -> Result<Vec<u32>> {
        Ok(self
            .lock_deferred_linear_undo_cleanup()?
            .iter()
            .filter_map(|(stream_id, cleanup)| {
                (&cleanup.durable_log == durable_log).then_some(*stream_id)
            })
            .collect())
    }

    pub(crate) fn acknowledge_linear_undo_cleanup_and_reclaim_stream(
        &self,
        stream_id: u32,
        durable_log: &DurableLogCleanupIdentity,
        chunk: LinearUndoChunkId,
    ) -> Result<()> {
        let mut cleanup = self.lock_deferred_linear_undo_cleanup()?;
        let Some(stream_cleanup) = cleanup.get_mut(&stream_id) else {
            return Ok(());
        };
        if &stream_cleanup.durable_log != durable_log
            || !stream_cleanup.chunks.remove(&chunk)
            || !stream_cleanup.chunks.is_empty()
        {
            return Ok(());
        }
        cleanup.remove(&stream_id);

        // Keep the cleanup mutex held until the segment transition is
        // recorded. This prevents the stream ID from being released and
        // reassigned between last-item acknowledgement and reclamation.
        let mut segments = self.lock_log_segments()?;
        if segments.retired_log_segment_stream_ids.remove(&stream_id) {
            segments.free_log_segment_stream_ids.push(stream_id);
        } else if segments
            .assigned_log_segment_stream_ids
            .contains(&stream_id)
        {
            segments.reclaim_on_release_stream_ids.insert(stream_id);
        }
        Ok(())
    }

    pub(crate) fn acquire_granule_read(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        let mut runtime = self.lock_authority()?;
        Self::check_terminal_owner_conflict(&runtime, transaction, granule, false)?;
        let action =
            runtime
                .concurrency
                .acquire_granule_read(transaction, granule, current_version)?;
        if let Some(aborted) = action.aborted_transaction() {
            runtime.conflict_aborted_transactions.insert(aborted);
        }
        Ok(action)
    }

    pub(crate) fn acquire_granule_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        let mut runtime = self.lock_authority()?;
        Self::check_terminal_owner_conflict(&runtime, transaction, granule, true)?;
        let action =
            runtime
                .concurrency
                .acquire_granule_write(transaction, granule, current_version)?;
        if let Some(aborted) = action.aborted_transaction() {
            runtime.conflict_aborted_transactions.insert(aborted);
        }
        Ok(action)
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn acquire_mvcc_granule_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        let mut runtime = self.lock_authority()?;
        Self::check_terminal_owner_conflict(&runtime, transaction, granule, true)?;
        let action = runtime.concurrency.acquire_mvcc_granule_write(
            transaction,
            granule,
            current_version,
        )?;
        if let Some(aborted) = action.aborted_transaction() {
            runtime.conflict_aborted_transactions.insert(aborted);
        }
        Ok(action)
    }

    pub(crate) fn validate_granule_read(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        self.lock_authority()?
            .concurrency
            .validate_read(transaction, granule, current_version)
    }

    pub(crate) fn validate_granule_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        self.lock_authority()?
            .concurrency
            .validate_write(transaction, granule, current_version)
    }

    pub(crate) fn refresh_read_version(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        self.lock_authority()?.concurrency.refresh_read_version(
            transaction,
            granule,
            current_version,
        );
        Ok(())
    }

    pub(crate) fn release_transaction(&self, transaction: TransactionId) -> Result<()> {
        let mut runtime = self.lock_authority()?;
        runtime.concurrency.release_transaction(transaction);
        runtime.conflict_aborted_transactions.remove(&transaction);
        runtime.terminal_commits.remove(&transaction);
        #[cfg(test)]
        if core::mem::take(&mut runtime.fail_release_transaction_once_for_test) {
            bail!("injected release transaction failure");
        }
        Ok(())
    }

    pub(crate) fn commit_transaction_result(&self, transaction: TransactionId) -> Result<()> {
        let mut runtime = self.lock_authority()?;
        #[cfg(test)]
        if core::mem::take(&mut runtime.fail_commit_transaction_once_for_test) {
            bail!("injected commit transaction failure");
        }
        runtime.concurrency.commit_transaction_result(transaction)
    }

    #[cfg(not(feature = "transaction-cc-strict-2pl"))]
    pub(crate) fn acquire_optimistic_certification(
        &self,
        transaction: TransactionId,
        reads: &BTreeSet<GranuleId>,
        writes: &BTreeSet<GranuleId>,
    ) -> Result<OptimisticCertificationPermit> {
        let permit =
            self.optimistic_certification_authority()?
                .acquire(transaction, reads, writes)?;
        #[cfg(test)]
        let gate = self
            .0
            .optimistic_certification_gate_for_test
            .lock()
            .map_err(|_| crate::format_err!("optimistic certification test gate is poisoned"))?
            .clone();
        #[cfg(test)]
        if let Some(gate) = gate {
            gate.wait()?;
        }
        Ok(permit)
    }

    #[cfg(not(feature = "transaction-cc-strict-2pl"))]
    fn optimistic_certification_authority(&self) -> Result<Arc<OptimisticCertificationAuthority>> {
        Ok(self
            .lock_authority()?
            .concurrency
            .optimistic_certification_authority())
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn acquire_mvcc_certification(
        &self,
        transaction: TransactionId,
        reads: &BTreeSet<GranuleId>,
        writes: &BTreeSet<GranuleId>,
        snapshot: CommitTimestamp,
        visibility: &MvccRuntime,
    ) -> Result<MvccCertificationPermit> {
        let permit = self
            .mvcc_certification_authority()?
            .acquire(transaction, reads, writes)?;
        #[cfg(test)]
        let gate = self
            .0
            .optimistic_certification_gate_for_test
            .lock()
            .map_err(|_| crate::format_err!("optimistic certification test gate is poisoned"))?
            .clone();
        #[cfg(test)]
        if let Some(gate) = gate {
            gate.wait()?;
        }
        for granule in reads.union(writes).copied() {
            ensure!(
                visibility.latest_committed_timestamp(granule)? <= snapshot,
                "transaction MVCC certification conflict on {granule:?}"
            );
        }
        Ok(permit)
    }

    #[cfg(feature = "transaction-mvcc")]
    fn mvcc_certification_authority(&self) -> Result<Arc<MvccCertificationAuthority>> {
        Ok(self
            .lock_authority()?
            .concurrency
            .mvcc_certification_authority())
    }

    #[cfg(all(test, not(feature = "transaction-cc-strict-2pl")))]
    pub(crate) fn optimistic_certification_counts_for_test(&self) -> Result<(usize, usize)> {
        self.optimistic_certification_authority()?
            .lifecycle_counts_for_test()
    }

    #[cfg(all(test, feature = "transaction-mvcc"))]
    pub(crate) fn mvcc_certification_counts_for_test(&self) -> Result<(usize, usize)> {
        self.mvcc_certification_authority()?
            .lifecycle_counts_for_test()
    }

    #[cfg(all(test, feature = "transaction-mvcc"))]
    pub(crate) fn mvcc_last_certification_for_test(
        &self,
    ) -> Result<Vec<(GranuleId, CertificationMode)>> {
        self.mvcc_certification_authority()?
            .last_reservations_for_test()
    }

    pub(crate) fn take_conflict_aborted_transaction(
        &self,
        transaction: TransactionId,
    ) -> Result<bool> {
        Ok(self
            .lock_authority()?
            .conflict_aborted_transactions
            .remove(&transaction))
    }

    pub(crate) fn begin_terminal_commit(&self, transaction: TransactionId) -> Result<()> {
        let mut runtime = self.lock_authority()?;
        ensure!(
            !runtime.conflict_aborted_transactions.remove(&transaction),
            "transaction was conflict-aborted by another transaction"
        );
        runtime.terminal_commits.insert(transaction);
        Ok(())
    }

    pub(crate) fn end_terminal_commit(&self, transaction: TransactionId) -> Result<()> {
        self.lock_authority()?.terminal_commits.remove(&transaction);
        Ok(())
    }

    pub(crate) fn versioned_granule_version(&self, granule: GranuleId) -> Result<u64> {
        Ok(self
            .lock_authority()?
            .granule_versions
            .get(&granule)
            .copied()
            .unwrap_or(0))
    }

    pub(crate) fn bump_versioned_granules<I>(&self, granules: I) -> Result<()>
    where
        I: IntoIterator<Item = GranuleId>,
    {
        let mut runtime = self.lock_authority()?;
        #[cfg(all(
            not(feature = "transaction-mvcc"),
            not(feature = "transaction-cc-strict-2pl")
        ))]
        let all_granules_use_shared_versions = cfg!(any(
            feature = "transaction-cc-optimistic-validation",
            feature = "transaction-cc-timestamp-ordering"
        )) || self.has_shared_file_backed_storage();
        let updates = granules
            .into_iter()
            .filter(|granule| {
                #[cfg(all(
                    not(feature = "transaction-mvcc"),
                    not(feature = "transaction-cc-strict-2pl")
                ))]
                {
                    all_granules_use_shared_versions
                        || granule_uses_transaction_state_version(*granule)
                        || matches!(
                            granule,
                            GranuleId::Object { .. } | GranuleId::VolatileObject { .. }
                        )
                }
                #[cfg(not(all(
                    not(feature = "transaction-mvcc"),
                    not(feature = "transaction-cc-strict-2pl")
                )))]
                {
                    granule_uses_transaction_state_version(*granule)
                        || cfg!(feature = "transaction-mvcc")
                            && matches!(
                                granule,
                                GranuleId::Object { .. } | GranuleId::VolatileObject { .. }
                            )
                }
            })
            .map(|granule| {
                let version = runtime
                    .granule_versions
                    .get(&granule)
                    .copied()
                    .unwrap_or(0)
                    .checked_add(1)
                    .context("transaction granule version overflow")?;
                Ok((granule, version))
            })
            .collect::<Result<Vec<_>>>()?;
        for (granule, version) in updates {
            runtime.granule_versions.insert(granule, version);
        }
        Ok(())
    }

    pub(super) fn reserve_persistent_root_versions<I>(
        &self,
        keys: I,
    ) -> Result<BTreeMap<PersistentRootKey, u32>>
    where
        I: IntoIterator<Item = PersistentRootKey>,
    {
        let mut runtime = self.lock_persistent_metadata()?;
        let mut reserved = BTreeMap::new();
        for key in keys.into_iter().collect::<BTreeSet<_>>() {
            let version = runtime.persistent_root_versions.entry(key).or_insert(0);
            *version = (*version)
                .checked_add(1)
                .context("persistent root publication version overflow")?;
            reserved.insert(key, *version);
        }
        Ok(reserved)
    }

    pub(super) fn reserve_persistent_object_record_versions<I>(
        &self,
        object_ids: I,
    ) -> Result<BTreeMap<ObjectId, u32>>
    where
        I: IntoIterator<Item = ObjectId>,
    {
        let mut runtime = self.lock_persistent_metadata()?;
        let directory = self.lock_object_directory()?;
        let mut reserved = BTreeMap::new();
        for object_id in object_ids.into_iter().collect::<BTreeSet<_>>() {
            let observed = directory
                .get(object_id)?
                .map_or(0, |entry| entry.record_version);
            let version = runtime.object_versions.entry(object_id).or_insert(observed);
            *version = (*version).max(observed);
            *version = (*version)
                .checked_add(1)
                .context("persistent object publication version overflow")?;
            reserved.insert(object_id, *version);
        }
        Ok(reserved)
    }

    pub(super) fn apply_committed_persistent_root_delta(
        &self,
        delta: PersistentRootDelta,
        reserved_versions: BTreeMap<PersistentRootKey, u32>,
    ) -> Result<()> {
        if delta.is_empty() {
            return Ok(());
        }

        let applied = {
            let mut runtime = self.lock_persistent_metadata()?;
            #[cfg(test)]
            if core::mem::take(&mut runtime.fail_apply_persistent_root_delta_once_for_test) {
                bail!("injected shared persistent root apply failure");
            }
            let mut applied = false;
            for (key, roots) in delta.roots {
                let version = reserved_versions
                    .get(&key)
                    .copied()
                    .context("shared persistent root publication version was not reserved")?;
                match runtime.persistent_root_versions.get(&key).copied() {
                    Some(current) if current > version => {
                        continue;
                    }
                    Some(current) => ensure!(
                        current == version,
                        "shared persistent root publication version regressed"
                    ),
                    None => {
                        runtime.persistent_root_versions.insert(key, version);
                    }
                }
                if roots.is_empty() {
                    runtime.persistent_roots.remove(&key);
                } else {
                    runtime.persistent_roots.insert(key, roots);
                }
                applied = true;
            }
            applied
        };
        if applied {
            self.bump_persistent_gc_epoch()?;
        }
        Ok(())
    }

    pub(super) fn persistent_root_ids(&self) -> Result<BTreeSet<ObjectId>> {
        Ok(self
            .lock_persistent_metadata()?
            .persistent_roots
            .values()
            .flat_map(|roots| roots.iter().copied())
            .collect())
    }

    /// Convenience ordered cursor; empty keys may require unbounded filtering.
    /// Budgeted callers must use `next_persistent_root_step` instead.
    pub(crate) fn next_persistent_root(
        &self,
        after: Option<(PersistentRootKey, ObjectId)>,
    ) -> Result<Option<(PersistentRootKey, ObjectId)>> {
        let mut cursor = after.map(|(key, object)| (key, Some(object)));
        while let Some((key, object)) = self.next_persistent_root_step(cursor)? {
            if let Some(object) = object {
                return Ok(Some((key, object)));
            }
            cursor = Some((key, object));
        }
        Ok(None)
    }

    /// One ordered root candidate in the retained quiescent cut. Aliases are
    /// returned separately; an empty/null binding is `(key, None)` and consumes
    /// one work unit too. No full union set or empty-key scan is allocated.
    pub(crate) fn next_persistent_root_step(
        &self,
        after: Option<(PersistentRootKey, Option<ObjectId>)>,
    ) -> Result<Option<(PersistentRootKey, Option<ObjectId>)>> {
        let metadata = self.lock_persistent_metadata()?;
        let key_bound = if let Some((key, object)) = after {
            if let Some(object) = object {
                if let Some(roots) = metadata.persistent_roots.get(&key) {
                    if let Some(&next) = roots
                        .range((Bound::Excluded(object), Bound::Unbounded))
                        .next()
                    {
                        return Ok(Some((key, Some(next))));
                    }
                }
            }
            Bound::Excluded(key)
        } else {
            Bound::Unbounded
        };
        Ok(metadata
            .persistent_roots
            .range((key_bound, Bound::Unbounded))
            .next()
            .map(|(&key, roots)| (key, roots.first().copied())))
    }

    /// One directory deletion for budgeted cleanup; does not prove liveness.
    pub(crate) fn remove_collected_persistent_object(&self, object: ObjectId) -> Result<()> {
        let mut directory = self.lock_object_directory()?;
        directory.remove(object);
        Ok(())
    }

    pub(super) fn persistent_root_set(
        &self,
        key: PersistentRootKey,
    ) -> Result<Option<BTreeSet<ObjectId>>> {
        Ok(self
            .lock_persistent_metadata()?
            .persistent_roots
            .get(&key)
            .cloned())
    }

    pub(super) fn persistent_root_version(&self, key: PersistentRootKey) -> Result<Option<u32>> {
        Ok(self
            .lock_persistent_metadata()?
            .persistent_root_versions
            .get(&key)
            .copied())
    }

    pub(super) fn persistent_object_version(&self, object: ObjectId) -> Result<Option<u32>> {
        let metadata = self.lock_persistent_metadata()?;
        let local = metadata.object_versions.get(&object).copied();
        let indexed = self
            .lock_object_directory()?
            .get(object)?
            .map(|entry| entry.record_version);
        Ok(local.into_iter().chain(indexed).max())
    }

    pub(super) fn install_recovered_persistent_roots<I>(&self, roots: I) -> Result<()>
    where
        I: IntoIterator<Item = ObjectId>,
    {
        let roots = roots.into_iter().collect::<BTreeSet<_>>();
        let mut runtime = self.lock_persistent_metadata()?;
        if roots.is_empty() {
            runtime
                .persistent_roots
                .remove(&PersistentRootKey::Recovered);
        } else {
            runtime
                .persistent_roots
                .insert(PersistentRootKey::Recovered, roots);
        }
        Ok(())
    }

    pub(super) fn install_recovered_persistent_root_state<I, J>(
        &self,
        roots: I,
        versions: J,
    ) -> Result<()>
    where
        I: IntoIterator<Item = ObjectId>,
        J: IntoIterator<Item = (u64, u32)>,
    {
        let roots = roots.into_iter().collect::<BTreeSet<_>>();
        let mut runtime = self.lock_persistent_metadata()?;
        if roots.is_empty() {
            runtime
                .persistent_roots
                .remove(&PersistentRootKey::Recovered);
        } else {
            runtime
                .persistent_roots
                .insert(PersistentRootKey::Recovered, roots);
        }
        for (logical_id, version) in versions {
            let Some(key) = persistent_root_key_from_logical_id(logical_id)? else {
                continue;
            };
            if matches!(key, PersistentRootKey::Global { .. }) {
                runtime.unbound_recovered_globals.insert(key);
            }
            runtime
                .persistent_root_versions
                .entry(key)
                .and_modify(|current| *current = (*current).max(version))
                .or_insert(version);
        }
        Ok(())
    }

    pub(crate) fn observe_recovered_object_ids<I>(&self, object_ids: I) -> Result<()>
    where
        I: IntoIterator<Item = ObjectId>,
    {
        let mut runtime = self.lock_persistent_metadata()?;
        for object_id in object_ids {
            let next = object_id
                .object_index
                .checked_add(1)
                .context("persistent object id overflow")?;
            runtime.next_object_index = runtime.next_object_index.max(next);
        }
        Ok(())
    }

    pub(super) fn global_recovery_is_unbound(&self, key: PersistentRootKey) -> Result<bool> {
        Ok(self
            .lock_persistent_metadata()?
            .unbound_recovered_globals
            .contains(&key))
    }

    pub(super) fn complete_global_recovery_binding(
        &self,
        key: PersistentRootKey,
        root: Option<ObjectId>,
    ) -> Result<()> {
        let mut runtime = self.lock_persistent_metadata()?;
        runtime
            .persistent_roots
            .insert(key, root.into_iter().collect());
        runtime.unbound_recovered_globals.remove(&key);
        if runtime.unbound_recovered_globals.is_empty() {
            runtime
                .persistent_roots
                .remove(&PersistentRootKey::Recovered);
        }
        Ok(())
    }

    fn check_terminal_owner_conflict(
        runtime: &LockAuthorityState,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> Result<()> {
        let Some(owner) = runtime.concurrency.owner_for_granule(granule) else {
            return Ok(());
        };
        if owner == transaction || transaction > owner || !runtime.terminal_commits.contains(&owner)
        {
            return Ok(());
        }
        if is_write {
            bail!("transaction write conflict: granule is owned by another transaction")
        } else {
            bail!("transaction read conflict: granule is owned by another transaction")
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test() -> Self {
        Self::default()
    }

    pub(crate) fn create_file_backed_for_test(
        tmemory_path: &Path,
        tx_log_path: &Path,
        tx_log_blocks: u32,
    ) -> Result<Self> {
        let runtime = Self::default();
        TxDurableLog::create_file_backed(tx_log_path, tx_log_blocks)?;
        runtime.record_created_file_backed_storage(tmemory_path, tx_log_path, tx_log_blocks)?;
        Ok(runtime)
    }

    #[cfg(test)]
    pub(crate) fn open_file_backed_for_test(
        tmemory_path: &Path,
        tx_log_path: &Path,
    ) -> Result<Self> {
        let runtime = Self::default();
        TxDurableLog::open_file_backed(tx_log_path)?;
        let recovered =
            crate::runtime::vm::block_region::reopen_and_recover_file_backed_region_for_runtime(
                tx_log_path,
            )?;
        let object_winners = recovered.committed_object_winners()?;
        let mapped_source = recovered
            .cloned_mapped_region_source()
            .context("recovered file-backed region does not expose a mapped region source")?;
        let report = ObjectTable::persistent_recovery_gc_report_mapped(
            &recovered.type_layouts,
            &object_winners,
            &recovered.root_object_ids,
            mapped_source.clone(),
        )?;
        let reachable_winners = object_winners
            .iter()
            .filter(|winner| {
                report.mark.reachable.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        let tx_log_blocks = u32::try_from(
            std::fs::metadata(tx_log_path)
                .with_context(|| {
                    format!("failed to stat transaction log {}", tx_log_path.display())
                })?
                .len()
                / u64::try_from(crate::runtime::vm::block_region::BLOCK_SIZE).unwrap(),
        )
        .context("transaction log block count overflow")?;
        runtime.record_opened_file_backed_storage(tmemory_path, tx_log_path, tx_log_blocks)?;
        if let Some(tmemory_pages) = recovered.committed_file_backed_tmemory_pages()? {
            runtime.record_file_backed_tmemory_pages(tmemory_pages)?;
        }
        runtime.install_recovered_type_layouts(&recovered.type_layouts)?;
        runtime.install_recovered_persistent_object_directory_entries(
            &reachable_winners,
            mapped_source,
        )?;
        runtime.observe_recovered_object_ids(object_winners.iter().map(|winner| ObjectId {
            object_index: winner.object_id,
        }))?;
        Ok(runtime)
    }

    #[cfg(test)]
    pub(crate) fn allocate_transaction_id_for_test(&self) -> Result<TransactionId> {
        self.allocate_transaction_id()
    }

    #[cfg(test)]
    pub(crate) fn next_transaction_id_for_test(&self) -> u64 {
        self.0.next_transaction_id.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn fail_allocate_transaction_id_once_for_test(&self) {
        self.0
            .fail_allocate_transaction_id_once_for_test
            .store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn visibility_for_test(&self) -> SelectedTransactionVisibility {
        self.visibility()
    }

    #[cfg(test)]
    pub(super) fn persistent_gc_mode_for_test(&self) -> Result<GcMvccMode> {
        Ok(self.lock_persistent_gc_policy()?.mvcc_mode())
    }

    #[cfg(test)]
    pub(crate) fn begin_user_transaction_region_for_test(
        &self,
    ) -> Result<UserTransactionRegionPermit> {
        self.begin_user_transaction_region()
    }

    #[cfg(test)]
    pub(crate) fn begin_persistent_gc_for_test(&self) -> Result<PersistentGcRegionPermit> {
        self.begin_persistent_gc()
    }

    #[cfg(test)]
    pub(crate) fn acquire_granule_read_for_test(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        self.acquire_granule_read(transaction, granule, current_version)
    }

    #[cfg(test)]
    pub(crate) fn acquire_granule_write_for_test(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        self.acquire_granule_write(transaction, granule, current_version)
    }

    #[cfg(test)]
    pub(crate) fn selected_policy_read_granules_for_test(
        &self,
        transaction: TransactionId,
    ) -> Result<Vec<GranuleId>> {
        Ok(self
            .lock_authority()?
            .concurrency
            .read_granules_for_transaction(transaction))
    }

    #[cfg(test)]
    pub(crate) fn selected_policy_write_granules_for_test(
        &self,
        transaction: TransactionId,
    ) -> Result<Vec<GranuleId>> {
        Ok(self
            .lock_authority()?
            .concurrency
            .write_granules_for_transaction(transaction))
    }

    #[cfg(test)]
    pub(crate) fn release_transaction_for_test(&self, transaction: TransactionId) -> Result<()> {
        self.release_transaction(transaction)
    }

    #[cfg(test)]
    pub(crate) fn begin_terminal_commit_for_test(&self, transaction: TransactionId) -> Result<()> {
        self.begin_terminal_commit(transaction)
    }

    #[cfg(test)]
    pub(crate) fn end_terminal_commit_for_test(&self, transaction: TransactionId) -> Result<()> {
        self.end_terminal_commit(transaction)
    }

    #[cfg(test)]
    pub(crate) fn take_conflict_aborted_transaction_for_test(
        &self,
        transaction: TransactionId,
    ) -> Result<bool> {
        self.take_conflict_aborted_transaction(transaction)
    }

    #[cfg(test)]
    pub(crate) fn transaction_is_terminal_commit_for_test(
        &self,
        transaction: TransactionId,
    ) -> Result<bool> {
        Ok(self
            .lock_authority()?
            .terminal_commits
            .contains(&transaction))
    }

    #[cfg(all(test, not(feature = "transaction-cc-strict-2pl")))]
    pub(crate) fn terminal_commit_count_for_test(&self) -> Result<usize> {
        Ok(self.lock_authority()?.terminal_commits.len())
    }

    #[cfg(all(test, not(feature = "transaction-cc-strict-2pl")))]
    pub(crate) fn set_optimistic_certification_gate_for_test(
        &self,
        gate: Option<Arc<TransactionTestGate>>,
    ) -> Result<()> {
        *self
            .0
            .optimistic_certification_gate_for_test
            .lock()
            .map_err(|_| crate::format_err!("optimistic certification test gate is poisoned"))? =
            gate;
        Ok(())
    }

    pub(crate) fn is_shared_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    #[cfg(test)]
    pub(crate) fn ptr_eq_for_test(&self, other: &Self) -> bool {
        self.is_shared_with(other)
    }

    #[cfg(test)]
    pub(crate) fn current_thread_log_segment_for_test(&self) -> Result<DurableLogSegment> {
        let thread_id = std::thread::current().id();
        if let Some(segment) = self
            .lock_log_segments()?
            .test_thread_log_segments
            .get(&thread_id)
            .copied()
        {
            return Ok(segment);
        }
        let segment = self.acquire_log_segment()?;
        self.lock_log_segments()?
            .test_thread_log_segments
            .insert(thread_id, segment);
        Ok(segment)
    }

    #[cfg(test)]
    pub(crate) fn release_current_thread_log_segment_for_test(&self) -> Result<()> {
        let thread_id = std::thread::current().id();
        let segment = self
            .lock_log_segments()?
            .test_thread_log_segments
            .remove(&thread_id);
        if let Some(segment) = segment {
            self.release_log_segment_reusable(segment)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn retire_current_thread_log_segment(&self) -> Result<()> {
        let thread_id = std::thread::current().id();
        let segment = self
            .lock_log_segments()?
            .test_thread_log_segments
            .remove(&thread_id);
        if let Some(segment) = segment {
            self.retire_log_segment_pending_cleanup(segment)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn thread_log_segment_count_for_test(&self) -> Result<usize> {
        Ok(self
            .lock_log_segments()?
            .assigned_log_segment_stream_ids
            .len())
    }

    #[cfg(test)]
    pub(crate) fn free_log_segment_count_for_test(&self) -> Result<usize> {
        Ok(self.lock_log_segments()?.free_log_segment_stream_ids.len())
    }

    #[cfg(test)]
    pub(crate) fn retired_log_segment_stream_ids_for_test(&self) -> Result<Vec<u32>> {
        Ok(self
            .lock_log_segments()?
            .retired_log_segment_stream_ids
            .iter()
            .copied()
            .collect())
    }

    #[cfg(test)]
    pub(super) fn persistent_root_ids_for_test(&self) -> Result<BTreeSet<ObjectId>> {
        self.persistent_root_ids()
    }

    #[cfg(test)]
    pub(super) fn persistent_root_set_for_test(
        &self,
        key: PersistentRootKey,
    ) -> Result<Option<BTreeSet<ObjectId>>> {
        self.persistent_root_set(key)
    }

    #[cfg(test)]
    pub(super) fn persistent_root_version_for_test(
        &self,
        key: PersistentRootKey,
    ) -> Result<Option<u32>> {
        self.persistent_root_version(key)
    }

    #[cfg(test)]
    pub(super) fn persistent_object_version_for_test(
        &self,
        object: ObjectId,
    ) -> Result<Option<u32>> {
        self.persistent_object_version(object)
    }

    #[cfg(test)]
    pub(crate) fn fail_release_transaction_once_for_test(&self) {
        self.lock_authority()
            .unwrap()
            .fail_release_transaction_once_for_test = true;
    }

    #[cfg(test)]
    pub(crate) fn fail_commit_transaction_once_for_test(&self) {
        self.lock_authority()
            .unwrap()
            .fail_commit_transaction_once_for_test = true;
    }

    #[cfg(test)]
    pub(crate) fn fail_apply_persistent_root_delta_once_for_test(&self) {
        self.lock_persistent_metadata()
            .unwrap()
            .fail_apply_persistent_root_delta_once_for_test = true;
    }

    #[cfg(test)]
    pub(crate) fn with_root_object_metadata_lock_for_test<T>(
        &self,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let _guard = self.lock_persistent_metadata()?;
        f()
    }

    #[cfg(test)]
    pub(crate) fn try_acquire_granule_write_for_test(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        let mut runtime = match self.0.lock_authority.try_lock() {
            Ok(runtime) => runtime,
            Err(TryLockError::WouldBlock) => {
                bail!("transaction lock authority lock was unexpectedly held")
            }
            Err(TryLockError::Poisoned(_)) => {
                bail!("transaction lock authority lock poisoned")
            }
        };
        Self::check_terminal_owner_conflict(&runtime, transaction, granule, true)?;
        let action =
            runtime
                .concurrency
                .acquire_granule_write(transaction, granule, current_version)?;
        if let Some(aborted) = action.aborted_transaction() {
            runtime.conflict_aborted_transactions.insert(aborted);
        }
        Ok(action)
    }

    #[cfg(test)]
    pub(crate) fn poison_lock_authority_for_test(&self) {
        let runtime = self.clone();
        let _ = std::thread::spawn(move || {
            let _guard = runtime.0.lock_authority.lock().unwrap();
            panic!("poison transaction lock authority");
        })
        .join();
    }
}

impl Drop for UserTransactionRegionPermit {
    fn drop(&mut self) {
        let Ok(mut inner) = self.runtime.0.gc_state.lock() else {
            return;
        };
        if inner.active_user_commits > 0 {
            inner.active_user_commits -= 1;
        }
    }
}

impl Drop for PersistentGcRegionPermit {
    fn drop(&mut self) {
        let Ok(mut inner) = self.runtime.0.gc_state.lock() else {
            return;
        };
        inner.gc_active = false;
    }
}

impl Drop for RegionStoreAttachment {
    fn drop(&mut self) {
        if let Ok(mut state) = self.runtime.0.gc_state.lock() {
            state.attached_stores -= 1;
        }
    }
}

#[cfg(test)]
mod gc_access_tests {
    #[test]
    fn metadata_backend_io_releases_directory_authority_mutex() {
        #[derive(Debug)]
        struct Probe(std::sync::Weak<super::TransactionRegionRuntimeInner>);
        impl super::PersistentWinnerDirectory for Probe {
            fn get_metadata(
                &self,
                object: super::ObjectId,
            ) -> crate::Result<Option<super::super::PersistentObjectMetadata>> {
                let owner = self.0.upgrade().unwrap();
                crate::ensure!(
                    owner.object_directory.try_lock().is_ok(),
                    "directory mutex held during external metadata I/O"
                );
                if object.object_index != 1 {
                    return Ok(None);
                }
                super::super::PersistentObjectMetadata::from_source(
                    3,
                    super::super::persist::DirectorySourceRef {
                        incarnation_high: 1,
                        incarnation_low: 2,
                        region: 0,
                        chunk: 0,
                        block: 0,
                        generation: 1,
                        offset: 0,
                        record_len: 32,
                        object: 1,
                        version: 2,
                        layout: 101,
                        kind: 6,
                    },
                )
                .map(Some)
            }
            fn get(
                &self,
                _: super::ObjectId,
            ) -> crate::Result<Option<super::PersistentObjectDirectoryEntry>> {
                crate::bail!("metadata must not materialize the object")
            }
            fn next_after(
                &self,
                _: Option<super::ObjectId>,
            ) -> crate::Result<Option<super::PersistentObjectDirectoryEntry>> {
                crate::bail!("metadata must not materialize the object")
            }
        }
        let runtime = super::TransactionRegionRuntime::default();
        runtime
            .install_external_persistent_winner_directory(
                std::sync::Arc::new(Probe(std::sync::Arc::downgrade(&runtime.0))),
                2,
                3,
            )
            .unwrap();
        let object = super::ObjectId { object_index: 1 };
        let metadata = runtime
            .persistent_object_directory_metadata(object)
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                metadata.object_id,
                metadata.directory_version,
                metadata.record_version
            ),
            (object, 3, 2)
        );
        assert!(
            runtime
                .persistent_object_directory_metadata(super::ObjectId { object_index: 2 })
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn source_lease_outlives_user_admission_and_blocks_overlapping_gc_reuse() {
        let runtime = super::TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        let key = super::SourceKey {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: 10,
            span_blocks: 3,
            generation: 7,
        };
        assert!(runtime.source_lease_usage().unwrap().is_none());
        let user = runtime.begin_user_transaction_region().unwrap();
        let lease = runtime.acquire_source_lease(key, &user).unwrap();
        drop(user);
        let gc = runtime.begin_persistent_gc().unwrap();
        runtime.set_durable_gc_pending(true).unwrap();
        let reused_generation = super::SourceKey {
            generation: 8,
            ..key
        };
        assert!(
            runtime
                .begin_source_retirement(reused_generation, &gc)
                .is_err()
        );
        let different_region = super::SourceKey { region: 1, ..key };
        runtime
            .begin_source_retirement(different_region, &gc)
            .unwrap()
            .finish_rejected()
            .unwrap();
        assert_eq!(
            runtime.source_lease_usage().unwrap().unwrap().live_leases,
            1
        );
        drop(lease);
        runtime
            .begin_source_retirement(reused_generation, &gc)
            .unwrap()
            .finish_rejected()
            .unwrap();
        let usage = runtime.source_lease_usage().unwrap().unwrap();
        assert_eq!((usage.live_leases, usage.live_intents), (0, 0));
        // A backend error cannot silently release an exclusion. Here no
        // backend operation was attempted, so explicit rejection is proven.
        let uncertain = runtime.begin_source_retirement(key, &gc).unwrap();
        let id = uncertain.id();
        drop(uncertain);
        assert!(runtime.begin_source_retirement(key, &gc).is_err());
        assert_eq!(
            runtime.quarantined_source_retirement_at(0, &gc).unwrap(),
            Some((id, key))
        );
        runtime
            .resolve_source_retirement(id, super::SourceRetirementOutcome::Rejected, &gc)
            .unwrap();
        assert!(
            runtime
                .quarantined_source_retirement_at(0, &gc)
                .unwrap()
                .is_none()
        );
        runtime
            .begin_source_retirement(key, &gc)
            .unwrap()
            .finish_rejected()
            .unwrap();
        runtime.set_durable_gc_pending(false).unwrap();
    }

    #[test]
    fn source_lease_rejects_foreign_admission_without_allocating_registry() {
        let runtime = super::TransactionRegionRuntime::default();
        let foreign = super::TransactionRegionRuntime::default();
        let user = foreign.begin_user_transaction_region().unwrap();
        let key = super::SourceKey {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: 1,
            span_blocks: 1,
            generation: 1,
        };
        assert!(runtime.acquire_source_lease(key, &user).is_err());
        assert!(runtime.source_lease_usage().unwrap().is_none());
    }

    use super::*;
    use crate::runtime::transaction::type_layout::TypeLayoutId;
    use crate::runtime::transaction::{ObjectPayload, ObjectValue};
    use crate::runtime::vm::block_region::{BLOCK_SIZE, MappedRegionSource};
    use crate::runtime::vm::{PackedGranuleDomain, RecoveredObjectWinner, TxDataRecordHeader};

    #[derive(Debug)]
    struct Bytes(Vec<u8>);
    impl MappedRegionSource for Bytes {
        fn with_mapped_slice(
            &self,
            offset: usize,
            len: usize,
            f: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            let end = offset.checked_add(len).context("test range overflow")?;
            f(self.0.get(offset..end).context("truncated test source")?)
        }
    }

    fn entry(id: u64, version: u32, value: i32) -> PersistentObjectDirectoryEntry {
        let record = super::super::object_heap::encode_object_record(
            id,
            version,
            ObjectKind::Struct as u16,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            &ObjectPayload::Struct(vec![ObjectValue::I32(value)]),
        )
        .unwrap();
        let header = TxDataRecordHeader {
            logical_id: crate::runtime::vm::pack_object_granule_id(
                PackedGranuleDomain::TStruct,
                id,
            )
            .unwrap(),
            version,
            kind: PackedGranuleDomain::TStruct as u16,
            role: 0,
            payload_len: record.len() as u32,
            type_info: TypeLayoutId::DEFAULT_STRUCT.get(),
        };
        let mut bytes = vec![0; BLOCK_SIZE];
        bytes.extend_from_slice(&header.as_bytes());
        bytes.extend_from_slice(&record);
        PersistentObjectDirectoryEntry {
            object_id: ObjectId { object_index: id },
            kind: ObjectKind::Struct,
            directory_version: 0,
            record_version: version,
            type_layout_id: TypeLayoutId::DEFAULT_STRUCT.get(),
            runtime_type_index: None,
            record_source: Some(PersistentObjectRecordSource {
                mapped_source: Arc::new(Bytes(bytes)),
                location: PersistentObjectRecordLocation {
                    data_block: 1,
                    data_offset: 0,
                    data_record_offset: BLOCK_SIZE as u64,
                    record_len: record.len() as u64,
                },
            }),
        }
    }

    fn winner(entry: &PersistentObjectDirectoryEntry) -> RecoveredObjectWinner {
        let source = entry.record_source.as_ref().unwrap();
        RecoveredObjectWinner {
            object_id: entry.object_id.object_index,
            version: entry.record_version,
            kind: entry.kind as u16,
            type_layout_id: entry.type_layout_id,
            data_block: source.location.data_block,
            data_offset: source.location.data_offset,
            data_record_offset: source.location.data_record_offset as usize,
            record_len: source.location.record_len,
        }
    }

    #[test]
    fn gc_access_conditional_relocation_preserves_versions_aliases_and_duplicate_policy() {
        let runtime = TransactionRegionRuntime::default();
        let original = runtime
            .install_persistent_object_directory_entries([entry(0, 5, 7)])
            .unwrap()
            .remove(0);
        let mut table = ObjectTable::default();
        table.set_shared_region_runtime(Some(runtime.clone()));
        table
            .install_persistent_object_directory_entry(original.clone())
            .unwrap();
        let handle = table
            .transaction_ref_handle_for_object_id(original.object_id)
            .unwrap();
        let logical = table.version(original.object_id).unwrap();
        let replacement = entry(0, 5, 7);
        // Generic equal-version duplicates still keep the authoritative source.
        let duplicate = runtime
            .install_persistent_object_directory_entries([replacement.clone()])
            .unwrap()
            .remove(0);
        assert!(Arc::ptr_eq(
            &duplicate.record_source.unwrap().mapped_source,
            &original.record_source.as_ref().unwrap().mapped_source
        ));
        let relocated = runtime
            .apply_committed_persistent_relocation(
                &original,
                replacement.record_source.clone().unwrap(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(relocated.record_version, original.record_version);
        assert_eq!(relocated.directory_version, original.directory_version);
        assert!(
            table
                .refresh_persistent_object_from_shared_directory(original.object_id)
                .unwrap()
        );
        assert!(
            !table
                .refresh_persistent_object_from_shared_directory(original.object_id)
                .unwrap()
        );
        assert_eq!(table.version(original.object_id).unwrap(), logical);
        assert_eq!(
            table.object_id_for_transaction_ref_handle(handle).unwrap(),
            original.object_id
        );
        assert_eq!(
            table.payload(original.object_id).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
        // Same numeric address/version on another source is not the old source.
        assert!(
            runtime
                .apply_committed_persistent_relocation(
                    &original,
                    entry(0, 5, 7).record_source.unwrap(),
                )
                .unwrap()
                .is_none()
        );
        let newer = runtime
            .install_persistent_object_directory_entries([entry(0, 6, 9)])
            .unwrap()
            .remove(0);
        assert!(
            runtime
                .apply_committed_persistent_relocation(
                    &relocated,
                    entry(0, 5, 7).record_source.unwrap(),
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(
            runtime
                .persistent_object_directory_entry(original.object_id)
                .unwrap()
                .unwrap()
                .record_version,
            newer.record_version
        );
    }

    #[test]
    fn gc_access_relocation_rejects_incomplete_destination_without_changing_mapping() {
        let runtime = TransactionRegionRuntime::default();
        let original = runtime
            .install_persistent_object_directory_entries([entry(0, 1, 7)])
            .unwrap()
            .remove(0);
        let broken = PersistentObjectRecordSource {
            mapped_source: Arc::new(Bytes(vec![0; BLOCK_SIZE])),
            location: original.record_source.as_ref().unwrap().location.clone(),
        };
        assert!(
            runtime
                .apply_committed_persistent_relocation(&original, broken)
                .is_err()
        );
        let current = runtime
            .persistent_object_directory_entry(original.object_id)
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(
            &current.record_source.unwrap().mapped_source,
            &original.record_source.unwrap().mapped_source
        ));
    }

    #[test]
    fn gc_access_old_heap_handles_retire_only_after_mapping_refresh() {
        let runtime = TransactionRegionRuntime::default();
        let _store = runtime.attach_store();
        let original = runtime
            .install_persistent_object_directory_entries([entry(0, 1, 7)])
            .unwrap()
            .remove(0);
        let mut table = ObjectTable::default();
        table.set_shared_region_runtime(Some(runtime.clone()));
        table
            .install_persistent_object_directory_entry(original.clone())
            .unwrap();
        let object = original.object_id;
        let alias = table.transaction_ref_handle_for_object_id(object).unwrap();
        let old_handle = table.live_slot(object).unwrap().current_record;
        let mut cursor = 0;
        // Mere absence of guest activity is not sufficient: require admission.
        assert!(
            table
                .discard_obsolete_chunk_records_step(&mut cursor, 1, 1, 1)
                .is_err()
        );
        runtime.set_durable_gc_pending(true).unwrap();
        let _admission = runtime.begin_durable_gc_with_policy().unwrap();
        let before = table
            .discard_obsolete_chunk_records_step(&mut cursor, 2, 1, 1)
            .unwrap();
        assert_eq!(before.referenced, 1);
        assert_eq!(before.discarded, 0);
        // Same logical record in a different physical block.
        let mut replacement = entry(0, 1, 7).record_source.unwrap();
        let mut raw = Vec::new();
        replacement
            .mapped_source
            .with_mapped_slice(
                BLOCK_SIZE,
                core::mem::size_of::<TxDataRecordHeader>()
                    + replacement.location.record_len as usize,
                &mut |bytes| {
                    raw.extend_from_slice(bytes);
                    Ok(())
                },
            )
            .unwrap();
        let mut bytes = vec![0; 2 * BLOCK_SIZE];
        bytes.extend_from_slice(&raw);
        replacement.mapped_source = Arc::new(Bytes(bytes));
        replacement.location.data_block = 2;
        replacement.location.data_record_offset = (2 * BLOCK_SIZE) as u64;
        runtime
            .apply_committed_persistent_relocation(&original, replacement)
            .unwrap()
            .unwrap();
        // Publication alone cannot invalidate an unrefreshed current slot.
        cursor = 0;
        assert_eq!(
            table
                .discard_obsolete_chunk_records_step(&mut cursor, 2, 1, 1)
                .unwrap()
                .referenced,
            1
        );
        table
            .refresh_persistent_object_from_shared_directory(object)
            .unwrap();
        cursor = 0;
        let after = table
            .discard_obsolete_chunk_records_step(&mut cursor, 3, 1, 1)
            .unwrap();
        assert_eq!(
            (after.work, after.discarded, after.referenced, after.done),
            (2, 1, 0, true)
        );
        assert_eq!(
            table.object_id_for_transaction_ref_handle(alias).unwrap(),
            object
        );
        assert_eq!(
            table.payload(object).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
        assert!(table.heap.payload(old_handle).is_err());
        assert_eq!(table.heap.record_count(), 1);
        assert_eq!(table.heap.published_records().count(), 1);
        let mut rebuilt = ObjectTable::default();
        rebuilt.heap = table.heap;
        rebuilt.rebuild_volatile_index_from_heap().unwrap();
        assert_eq!(
            rebuilt.payload(object).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
    }

    #[test]
    fn gc_access_selected_rebuild_skips_records_without_losing_highwater() {
        let original = entry(0, 1, 7);
        let first = winner(&original);
        let mut skipped = first.clone();
        skipped.object_id = (usize::MAX as u64 / 4).min(1 << 40);
        // This unselected winner deliberately has no matching physical record.
        let winners = [first, skipped];
        let source = original
            .record_source
            .as_ref()
            .unwrap()
            .mapped_source
            .clone();
        let mut table = ObjectTable::default();
        let layouts = table.type_layouts.clone();
        let mut visited = 0;
        table
            .rebuild_from_mapped_recovered_object_winners_selected(
                &layouts,
                &winners,
                source.clone(),
                |id| {
                    visited += 1;
                    Ok(id.object_index == 0)
                },
            )
            .unwrap();
        assert_eq!(visited, 2);
        assert_eq!(table.slot_count(), winners[1].object_id as usize + 1);
        assert_eq!(table.live_count(), 1);
        assert_eq!(
            table.payload(original.object_id).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
        let runtime = TransactionRegionRuntime::default();
        runtime
            .install_recovered_persistent_object_directory_entries_selected(
                &winners,
                source.clone(),
                |id| Ok(id.object_index == 0),
            )
            .unwrap();
        assert_eq!(runtime.lock_object_directory().unwrap().entries.len(), 1);
        assert!(
            runtime
                .install_recovered_persistent_object_directory_entries_selected(
                    &winners,
                    source,
                    |_| bail!("missing authoritative live page"),
                )
                .is_err()
        );
    }

    #[test]
    fn gc_access_root_cursor_charges_empty_bindings_and_preserves_aliases() {
        let runtime = TransactionRegionRuntime::default();
        let a = ObjectId { object_index: 1 };
        let b = ObjectId {
            object_index: u64::MAX,
        };
        let key = |global_index| PersistentRootKey::Global {
            instance: None,
            global_index,
        };
        {
            let mut roots = runtime.lock_persistent_metadata().unwrap();
            roots
                .persistent_roots
                .insert(key(0), [a, b].into_iter().collect());
            roots
                .persistent_roots
                .insert(key(2), [a].into_iter().collect());
        }
        runtime
            .complete_global_recovery_binding(key(1), None)
            .unwrap();
        assert_eq!(
            runtime.persistent_root_set(key(1)).unwrap(),
            Some(BTreeSet::new())
        );
        let mut step_cursor = None;
        let mut steps = Vec::new();
        while let Some(step) = runtime.next_persistent_root_step(step_cursor).unwrap() {
            steps.push(step);
            step_cursor = Some(step);
        }
        assert_eq!(
            steps,
            vec![
                (key(0), Some(a)),
                (key(0), Some(b)),
                (key(1), None),
                (key(2), Some(a))
            ]
        );
        let mut after = None;
        let mut found = Vec::new();
        while let Some(next) = runtime.next_persistent_root(after).unwrap() {
            found.push(next);
            after = Some(next);
        }
        assert_eq!(found, vec![(key(0), a), (key(0), b), (key(2), a)]);
    }

    #[derive(Debug)]
    struct TestIndex(PersistentObjectDirectoryEntry);
    impl PersistentWinnerDirectory for TestIndex {
        fn get(&self, object: ObjectId) -> Result<Option<PersistentObjectDirectoryEntry>> {
            Ok((object == self.0.object_id).then(|| self.0.clone()))
        }
        fn next_after(
            &self,
            after: Option<ObjectId>,
        ) -> Result<Option<PersistentObjectDirectoryEntry>> {
            Ok(after
                .is_none_or(|id| id < self.0.object_id)
                .then(|| self.0.clone()))
        }
    }

    #[test]
    fn gc_access_external_directory_reads_lazily_and_honors_tombstones() {
        let runtime = TransactionRegionRuntime::default();
        let mut original = entry(7, 20, 7);
        original.directory_version = 30;
        runtime
            .install_external_persistent_winner_directory(
                Arc::new(TestIndex(original.clone())),
                100,
                30,
            )
            .unwrap();
        assert!(runtime.lock_object_directory().unwrap().entries.is_empty());
        assert_eq!(
            runtime
                .persistent_object_version(original.object_id)
                .unwrap(),
            Some(20)
        );
        assert_eq!(
            runtime
                .reserve_persistent_object_record_versions([original.object_id])
                .unwrap()[&original.object_id],
            21
        );
        assert_eq!(
            runtime
                .next_persistent_directory_candidate(None)
                .unwrap()
                .unwrap()
                .0,
            original.object_id
        );
        runtime
            .remove_collected_persistent_object(original.object_id)
            .unwrap();
        assert!(
            runtime
                .persistent_object_directory_entry(original.object_id)
                .unwrap()
                .is_none()
        );
        let tombstone = runtime
            .next_persistent_directory_candidate(None)
            .unwrap()
            .unwrap();
        assert_eq!(tombstone.0, original.object_id);
        assert!(tombstone.1.is_none());
        assert!(
            runtime
                .next_persistent_directory_candidate(Some(original.object_id))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            runtime
                .allocate_persistent_object_id_at_least(0)
                .unwrap()
                .object_index,
            100
        );
    }

    #[derive(Debug)]
    struct BrokenIndex;
    impl PersistentWinnerDirectory for BrokenIndex {
        fn get(&self, _: ObjectId) -> Result<Option<PersistentObjectDirectoryEntry>> {
            bail!("missing index page")
        }
        fn next_after(
            &self,
            _: Option<ObjectId>,
        ) -> Result<Option<PersistentObjectDirectoryEntry>> {
            bail!("missing index page")
        }
    }

    #[test]
    fn gc_access_missing_external_index_is_error_not_absence() {
        let runtime = TransactionRegionRuntime::default();
        runtime
            .install_external_persistent_winner_directory(Arc::new(BrokenIndex), 0, 0)
            .unwrap();
        assert!(
            runtime
                .persistent_object_directory_entry(ObjectId { object_index: 1 })
                .is_err()
        );
        assert!(runtime.next_persistent_directory_candidate(None).is_err());
        assert!(
            runtime
                .persistent_object_directory_metadata(ObjectId { object_index: 1 })
                .is_err()
        );
    }

    #[derive(Debug)]
    struct EntriesIndex(Vec<PersistentObjectDirectoryEntry>);
    impl PersistentWinnerDirectory for EntriesIndex {
        fn get(&self, id: ObjectId) -> Result<Option<PersistentObjectDirectoryEntry>> {
            Ok(self.0.iter().find(|entry| entry.object_id == id).cloned())
        }
        fn next_after(
            &self,
            after: Option<ObjectId>,
        ) -> Result<Option<PersistentObjectDirectoryEntry>> {
            Ok(self
                .0
                .iter()
                .find(|entry| after.is_none_or(|id| entry.object_id > id))
                .cloned())
        }
    }

    #[test]
    fn directory_rebase_drain_budget_preserves_burned_versions_and_frontiers() {
        let runtime = TransactionRegionRuntime::default();
        let _store = runtime.attach_store();
        runtime
            .install_external_persistent_winner_directory(
                Arc::new(TestIndex(entry(0, 1, 0))),
                100,
                30,
            )
            .unwrap();
        let installed = runtime
            .install_persistent_object_directory_entries([entry(1, 5, 1), entry(2, 7, 2)])
            .unwrap();
        let one = installed[0].object_id;
        let two = installed[1].object_id;
        runtime
            .remove_collected_persistent_object(ObjectId { object_index: 0 })
            .unwrap();
        assert_eq!(
            runtime
                .reserve_persistent_object_record_versions([one])
                .unwrap()[&one],
            6
        );
        let base = Arc::new(EntriesIndex(installed.clone()));
        assert!(
            runtime
                .rebase_committed_persistent_winner_directory(base.clone(), 1_000_000_001, 90)
                .is_err()
        );
        runtime.set_durable_gc_pending(true).unwrap();
        let _admission = runtime.begin_durable_gc_with_policy().unwrap();
        runtime
            .rebase_committed_persistent_winner_directory(base.clone(), 1_000_000_001, 90)
            .unwrap();
        assert!(
            runtime
                .rebase_committed_persistent_winner_directory(base, 0, 0)
                .is_err()
        );
        // New lookup is authoritative while old cache nodes are still retained.
        assert!(
            runtime
                .persistent_object_directory_entry(ObjectId { object_index: 0 })
                .unwrap()
                .is_none()
        );
        assert_eq!(runtime.persistent_object_version(one).unwrap(), Some(6));
        let first = runtime.drain_rebased_directory_step(1).unwrap();
        assert_eq!(first.inspected, 1);
        assert!(!first.done);
        assert_eq!(
            runtime
                .lock_object_directory()
                .unwrap()
                .rebase_drain
                .as_ref()
                .unwrap()
                .entries
                .len(),
            1
        );
        let mut steps = 1;
        loop {
            let report = runtime.drain_rebased_directory_step(1).unwrap();
            assert!(report.inspected <= 1);
            steps += 1;
            assert!(steps < 20);
            if report.done {
                break;
            }
        }
        assert!(
            runtime
                .lock_object_directory()
                .unwrap()
                .rebase_drain
                .is_none()
        );
        assert_eq!(
            runtime
                .lock_persistent_metadata()
                .unwrap()
                .object_versions
                .get(&one),
            Some(&6)
        );
        assert!(
            !runtime
                .lock_persistent_metadata()
                .unwrap()
                .object_versions
                .contains_key(&two)
        );
        assert_eq!(runtime.persistent_object_version(two).unwrap(), Some(7));
        assert_eq!(
            runtime.persistent_object_allocation_frontier().unwrap(),
            1_000_000_001
        );
        assert_eq!(runtime.persistent_directory_frontier().unwrap(), 90);
    }

    #[test]
    fn directory_rebase_slot_reconcile_alias_highwater_and_backing_release() {
        use super::super::object_table::ObjectSlotCursor;
        let runtime = TransactionRegionRuntime::default();
        let _store = runtime.attach_store();
        let id = 1_000_000_000;
        let old = runtime
            .install_persistent_object_directory_entries([entry(id, 5, 7)])
            .unwrap()
            .remove(0);
        let mut table = ObjectTable::default();
        table.set_shared_region_runtime(Some(runtime.clone()));
        table
            .install_persistent_object_directory_entry(old.clone())
            .unwrap();
        table.observe_object_allocation_frontier(id + 100).unwrap();
        let binding = wasmtime_environ::VMSharedTypeIndex::new(0x711);
        table
            .set_runtime_type_index(old.object_id, binding)
            .unwrap();
        let alias = table
            .transaction_ref_handle_for_object_id(old.object_id)
            .unwrap();
        let old_record = table.current_record_handle_for_test(old.object_id).unwrap();
        let mut moved = entry(id, 5, 7);
        moved.directory_version = old.directory_version;
        runtime.set_durable_gc_pending(true).unwrap();
        let _admission = runtime.begin_durable_gc_with_policy().unwrap();
        runtime
            .rebase_committed_persistent_winner_directory(
                Arc::new(TestIndex(moved)),
                id + 100,
                old.directory_version,
            )
            .unwrap();
        let mut cursor = ObjectSlotCursor::default();
        let report = table
            .reconcile_directory_slots_step(&mut cursor, 1, |_| {
                bail!("live object must not ask for death proof")
            })
            .unwrap();
        assert_eq!(report.inspected, 1);
        assert_eq!(report.refreshed, 1);
        assert_eq!(
            table.object_id_for_transaction_ref_handle(alias).unwrap(),
            old.object_id
        );
        assert_eq!(table.version(old.object_id).unwrap(), old.directory_version);
        assert_eq!(
            table.runtime_type_index(old.object_id).unwrap(),
            Some(binding)
        );
        assert_eq!(
            table.payload(old.object_id).unwrap(),
            ObjectPayload::Struct(vec![ObjectValue::I32(7)])
        );
        assert_eq!(table.slot_count(), (id + 100) as usize);
        assert_ne!(
            table.current_record_handle_for_test(old.object_id).unwrap(),
            old_record
        );
        assert!(
            table
                .reconcile_directory_slots_step(&mut cursor, 1, |_| Ok(false))
                .unwrap()
                .done
        );
        let mut heap_cursor = 0;
        let first = table
            .discard_obsolete_directory_records_step(&mut heap_cursor, 1)
            .unwrap();
        assert_eq!(first.work, 1);
        assert_eq!(first.discarded, 1);
        assert_eq!(
            table
                .discard_obsolete_directory_records_step(&mut heap_cursor, 1)
                .unwrap()
                .referenced,
            1
        );
        assert!(
            table
                .discard_obsolete_directory_records_step(&mut heap_cursor, 1)
                .unwrap()
                .done
        );
        assert_eq!(
            table.object_id_for_transaction_ref_handle(alias).unwrap(),
            old.object_id
        );
    }

    #[test]
    fn directory_rebase_missing_loaded_entry_requires_proof_and_retryable_cursor() {
        use super::super::object_table::ObjectSlotCursor;
        let runtime = TransactionRegionRuntime::default();
        let _store = runtime.attach_store();
        let old = runtime
            .install_persistent_object_directory_entries([entry(8, 2, 7)])
            .unwrap()
            .remove(0);
        let mut table = ObjectTable::default();
        table.set_shared_region_runtime(Some(runtime.clone()));
        table
            .install_persistent_object_directory_entry(old.clone())
            .unwrap();
        let alias = table
            .transaction_ref_handle_for_object_id(old.object_id)
            .unwrap();
        runtime.set_durable_gc_pending(true).unwrap();
        let _admission = runtime.begin_durable_gc_with_policy().unwrap();
        runtime
            .rebase_committed_persistent_winner_directory(Arc::new(EntriesIndex(vec![])), 100, 9)
            .unwrap();
        let mut cursor = ObjectSlotCursor::default();
        assert!(
            table
                .reconcile_directory_slots_step(&mut cursor, 1, |_| Ok(false))
                .is_err()
        );
        assert!(cursor.after.is_none());
        assert!(
            table
                .reconcile_directory_slots_step(&mut cursor, 1, |_| bail!("missing liveness page"))
                .is_err()
        );
        assert!(cursor.after.is_none());
        assert_eq!(
            table.object_id_for_transaction_ref_handle(alias).unwrap(),
            old.object_id
        );
        let report = table
            .reconcile_directory_slots_step(&mut cursor, 1, |_| Ok(true))
            .unwrap();
        assert_eq!(report.removed, 1);
        assert!(table.object_id_for_transaction_ref_handle(alias).is_err());
    }

    #[test]
    fn directory_rebase_streaming_startup_charges_candidates_without_winner_vector() {
        use super::super::object_table::ObjectSlotCursor;
        let runtime = TransactionRegionRuntime::default();
        let entries = vec![entry(0, 1, 7), entry(1_000_000_000, 2, 9)];
        runtime
            .install_external_persistent_winner_directory(
                Arc::new(EntriesIndex(entries)),
                1_000_000_100,
                90,
            )
            .unwrap();
        runtime
            .remove_collected_persistent_object(ObjectId { object_index: 0 })
            .unwrap();
        let mut table = ObjectTable::default();
        table
            .initialize_external_persistent_directory(
                &TypeLayoutRegistry::default(),
                &runtime,
                1_000_000_100,
            )
            .unwrap();
        let mut cursor = ObjectSlotCursor::default();
        let first = table.load_external_directory_step(&mut cursor, 1).unwrap();
        assert_eq!((first.inspected, first.refreshed), (1, 0));
        let next = table.load_external_directory_step(&mut cursor, 1).unwrap();
        assert_eq!((next.inspected, next.refreshed), (1, 1));
        assert!(
            table
                .load_external_directory_step(&mut cursor, 1)
                .unwrap()
                .done
        );
        assert_eq!(table.live_count(), 1);
        assert_eq!(table.slot_count(), 1_000_000_100);
    }

    #[derive(Debug)]
    struct RetirableIndex {
        entry: PersistentObjectDirectoryEntry,
        retired: Arc<core::sync::atomic::AtomicBool>,
    }
    impl PersistentWinnerDirectory for RetirableIndex {
        fn get(&self, object: ObjectId) -> Result<Option<PersistentObjectDirectoryEntry>> {
            if object != self.entry.object_id {
                return Ok(None);
            }
            ensure!(
                !self.retired.load(Ordering::SeqCst),
                "old source was materialized after retirement"
            );
            Ok(Some(self.entry.clone()))
        }
        fn next_after(
            &self,
            after: Option<ObjectId>,
        ) -> Result<Option<PersistentObjectDirectoryEntry>> {
            self.next_id_after(after)?
                .map(|id| self.get(id))
                .transpose()
                .map(Option::flatten)
        }
        fn next_id_after(&self, after: Option<ObjectId>) -> Result<Option<ObjectId>> {
            Ok(after
                .is_none_or(|id| id < self.entry.object_id)
                .then_some(self.entry.object_id))
        }
    }

    #[test]
    fn directory_rebase_cursor_selects_overlay_before_retired_base_materialization() {
        use super::super::object_table::ObjectSlotCursor;
        let runtime = TransactionRegionRuntime::default();
        let retired = Arc::new(core::sync::atomic::AtomicBool::new(false));
        let base = Arc::new(RetirableIndex {
            entry: entry(5, 1, 7),
            retired: retired.clone(),
        });
        runtime
            .install_external_persistent_winner_directory(base.clone(), 20, 10)
            .unwrap();
        let replacement = runtime
            .install_persistent_object_directory_entries([entry(5, 2, 9)])
            .unwrap()
            .remove(0);
        retired.store(true, Ordering::SeqCst);
        let metadata = runtime
            .persistent_object_directory_metadata(replacement.object_id)
            .unwrap()
            .unwrap();
        assert_eq!(metadata.record_version, 2);
        assert_eq!(metadata.directory_version, replacement.directory_version);
        assert!(base.next_after(None).is_err());
        assert_eq!(
            base.next_id_after(None).unwrap(),
            Some(replacement.object_id)
        );
        let (id, candidate) = runtime
            .next_persistent_directory_candidate(None)
            .unwrap()
            .unwrap();
        assert_eq!(id, replacement.object_id);
        assert_eq!(candidate.unwrap().record_version, 2);
        // A deletion also wins without ever touching the obsolete source. It
        // still consumes exactly one candidate in a budgeted loader.
        runtime.remove_collected_persistent_object(id).unwrap();
        assert!(
            runtime
                .persistent_object_directory_metadata(id)
                .unwrap()
                .is_none()
        );
        let (candidate_id, candidate) = runtime
            .next_persistent_directory_candidate(None)
            .unwrap()
            .unwrap();
        assert_eq!(candidate_id, id);
        assert!(candidate.is_none());
        let mut table = ObjectTable::default();
        table
            .initialize_external_persistent_directory(&TypeLayoutRegistry::default(), &runtime, 20)
            .unwrap();
        let mut cursor = ObjectSlotCursor::default();
        let report = table.load_external_directory_step(&mut cursor, 1).unwrap();
        assert_eq!((report.inspected, report.refreshed), (1, 0));
        assert_eq!(cursor.after, Some(id));
        assert!(
            table
                .load_external_directory_step(&mut cursor, 1)
                .unwrap()
                .done
        );
    }
}
