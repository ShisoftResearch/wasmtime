use super::persist::gc_control::ControlScope;
use super::storage::PersistentStorageBackend;
use crate::prelude::*;
use crate::runtime::vm::block_region::{
    AppendPolicyRevision, AppendPolicySlot, SelectedStreamReplay, StorageExecutionOwner,
    StreamReplayKind, ValidatedControlBundle, is_application_log_stream,
};
mod allocator_capture;
mod atomic_read_witness;
mod control_authority;
mod home_store;
pub(crate) use home_store::RegionHomeVersions;
mod lock_authority;
use lock_authority::{GranuleGuard, LockAuthority, StatusGuard};
mod log_streams;
mod held_images;
pub(crate) use held_images::InstallBirthSlot;
mod undo_cleanup;
mod user_permits;
use user_permits::{GcStateGuard, UserPermitStripes};
pub(crate) use allocator_capture::DurableStreamAllocatorHeader;
mod source_leases;
pub(crate) use control_authority::PreparedControlRuntimeAuthority;
mod direct_chain_install;
mod direct_object_gates;
use direct_object_gates::DirectObjectGates;
mod recovered_install;
use source_leases::SourceLeaseRegistry;
pub(crate) use source_leases::{
    RegistryUsage as SourceLeaseUsage, RetirementToken as SourceRetirementToken, SourceKey,
    SourceLease,
};
#[cfg(test)]
pub(crate) use source_leases::{
    RetirementId as SourceRetirementId, RetirementOutcome as SourceRetirementOutcome,
};

use alloc::collections::{BTreeMap, BTreeSet};
use core::ops::Bound;
#[cfg(test)]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::TryLockError;
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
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
use super::visibility::{SelectedVisibility, Visibility};
/// Reads resolve through a per-transaction snapshot (`Visibility::MULTIVERSION`).
const MULTIVERSION: bool = <SelectedVisibility as Visibility>::MULTIVERSION;
use super::{
    ConcurrencyControlState, CurrentStatePersistentGc, GranuleId, ObjectId, ObjectKind,
    PersistentObjectDirectoryEntry, PersistentObjectRecordLocation, PersistentObjectRecordSource,
    PersistentRootKey, TMemoryFileBacking, TransactionConfig, TransactionId,
    TransactionPersistentGc, TxDurableLog, persistent_root_key_from_logical_id,
};

const FIRST_DURABLE_LOG_SEGMENT_STREAM_ID: u32 = 0x2000_0000;
const MAX_DURABLE_LOG_SEGMENT_STREAM_ID: u32 = 0x3fff_ffff;
const EXHAUSTED_DURABLE_LOG_SEGMENT_STREAM_ID: u32 = MAX_DURABLE_LOG_SEGMENT_STREAM_ID + 1;
// Process-local handle identity only; this is not a durable attempt nonce or a
// promise to burn an unused name across a crash before its next capture/header.
static NEXT_DURABLE_SEGMENT_LEASE_ID: AtomicU64 = AtomicU64::new(1);

/// Upper bound on one wait-die / wound-wait wait. Waits follow timestamp
/// order, so they cannot form a cycle in the lock table; this bound only
/// turns an unforeseen dependency (a holder blocked outside the lock table)
/// into a conflict abort instead of a hang.
const CONFLICT_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Values of `image_log_retirement_blocked` (0: not blocked).
const RETIREMENT_BLOCKED_AT_REOPEN: u8 = 1;
const RETIREMENT_BLOCKED_BY_FAILURE: u8 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DurableLogSegment {
    stream_id: u32,
    lease_id: u64,
}

impl DurableLogSegment {
    pub(crate) fn stream_id(self) -> u32 {
        self.stream_id
    }
}

/// One process-local high-water counter retained by every canonical physical
/// cohort slot. Lease ownership/cleanup remains in each runtime's registry;
/// numeric births are reserved here so independent runtime aliases cannot
/// issue the same fresh name. This is not cross-process coordination.
#[derive(Debug)]
pub(crate) struct DurableStreamIssuer {
    next: std::sync::atomic::AtomicU32,
}

impl DurableStreamIssuer {
    pub(crate) fn new(next: u32) -> Self {
        Self {
            next: std::sync::atomic::AtomicU32::new(next.max(FIRST_DURABLE_LOG_SEGMENT_STREAM_ID)),
        }
    }

    pub(crate) fn advance_floor(&self, floor: u32) -> Result<()> {
        ensure!(
            floor <= EXHAUSTED_DURABLE_LOG_SEGMENT_STREAM_ID,
            "shared durable stream floor exceeds namespace"
        );
        self.raise_to(floor);
        Ok(())
    }

    /// `advance_floor` for a floor already checked against the namespace.
    fn raise_to(&self, floor: u32) {
        self.next.fetch_max(
            floor.max(FIRST_DURABLE_LOG_SEGMENT_STREAM_ID),
            Ordering::AcqRel,
        );
    }

    pub(crate) fn next_stream_id(&self) -> Result<u32> {
        Ok(self.next.load(Ordering::Acquire))
    }

    fn issue_at_least(&self, floor: u32) -> Result<u32> {
        let mut next = self.next.load(Ordering::Acquire);
        loop {
            let stream = next.max(floor).max(FIRST_DURABLE_LOG_SEGMENT_STREAM_ID);
            ensure!(
                stream <= MAX_DURABLE_LOG_SEGMENT_STREAM_ID,
                "durable log segment stream id exhausted"
            );
            match self.next.compare_exchange_weak(
                next,
                stream + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(stream),
                Err(observed) => next = observed,
            }
        }
    }
}

/// RAM issuance state captured under the real GC admission barrier. The next
/// name includes every issued lease, including those without physical headers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DurableStreamAllocatorSnapshot {
    pub(crate) next_stream_id: u32,
    pub(crate) selected_birth_floor: Option<u32>,
    pub(crate) assigned: Vec<(DurableLogSegment, Option<ControlScope>)>,
}

/// Writer binding only: BornUntrimmed(None) reserves no reader/prefix authority.
/// Known always carries a borrowed receipt from the selected semantic bundle.
#[derive(Debug)]
pub(crate) enum DurableStreamBinding<'a> {
    Known {
        segment: DurableLogSegment,
        replay: &'a SelectedStreamReplay,
    },
    BornUntrimmed {
        segment: DurableLogSegment,
        replay: Option<&'a SelectedStreamReplay>,
    },
}

impl DurableStreamBinding<'_> {
    pub(crate) fn segment(&self) -> DurableLogSegment {
        match self {
            Self::Known { segment, .. } | Self::BornUntrimmed { segment, .. } => *segment,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AssignedDurableSegment {
    lease_id: u64,
    scope: Option<ControlScope>,
    // An allocation made before cohort attachment must never be retained as
    // an untrimmed birth after joining another runtime's namespace.
    shared_issuance: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct TransactionRegionRuntime(Arc<TransactionRegionRuntimeInner>);

#[derive(Debug)]
pub(crate) struct UserTransactionRegionPermit {
    runtime: TransactionRegionRuntime,
    stripe: usize,
}

#[derive(Debug)]
pub(crate) struct PersistentGcRegionPermit {
    runtime: TransactionRegionRuntime,
}

/// Freezes Store attachment while the caller resolves, publishes and rewrites
/// direct references. Existing transaction/safepoint admission remains required.
#[derive(Debug)]
#[must_use]
pub(crate) struct DirectReferenceRelocationGuard {
    runtime: TransactionRegionRuntime,
}

/// A direct-chain publication admission (`direct_object_gates`): the
/// region-wide gate held exclusively (`objects` is `None`), or held shared
/// with the gates of `objects` (ascending). Dropping it releases them.
#[derive(Debug)]
pub(crate) struct DirectChainPublicationGuard {
    runtime: TransactionRegionRuntime,
    objects: Option<Vec<ObjectId>>,
    _relocation: Option<DirectReferenceRelocationGuard>,
    _user: UserTransactionRegionPermit,
}

/// Owned identity for a resumable exclusive capture. This is not a GC permit:
/// each operation must still run inside a freshly admitted quiescent GC call.
/// Keeping the session alive prevents user admission between those calls.
#[derive(Debug)]
pub(crate) struct PersistentGcCaptureSession {
    runtime: TransactionRegionRuntime,
    identity: Arc<CaptureSessionIdentity>,
}

#[derive(Debug)]
struct CaptureSessionIdentity;

impl PersistentGcCaptureSession {
    pub(crate) fn capture_durable_stream_allocator(
        &self,
    ) -> Result<DurableStreamAllocatorSnapshot> {
        self.validate()?;
        let admission = self.runtime.lock_gc_state()?;
        if let Some(registry) = &admission.source_leases {
            let usage = registry.usage()?;
            ensure!(
                usage.live_leases == 0 && usage.live_intents == 0 && usage.quarantined_intents == 0,
                "stream forgetting requires no source leases or retirement intents"
            );
        }
        self.runtime.durable_stream_snapshot_inner()
    }
    pub(crate) fn runtime(&self) -> &TransactionRegionRuntime {
        &self.runtime
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let admission = self.runtime.lock_gc_state()?;
        ensure!(
            admission.gc_active
                && admission.durable_gc_pending
                && admission.attached_stores == 1
                && admission.user_commits() == 0
                && admission
                    .capture_session
                    .upgrade()
                    .is_some_and(|current| Arc::ptr_eq(&current, &self.identity)),
            "capture session requires its registered active quiescent GC admission"
        );
        Ok(())
    }
}

/// Borrowed capability: cannot outlive the actual GC permit or be fabricated
/// from a liveness predicate. Beginning each exclusion rechecks admission.
pub(crate) struct SourceRetirementAuthority<'a> {
    runtime: &'a TransactionRegionRuntime,
    permit: &'a PersistentGcRegionPermit,
}

impl SourceRetirementAuthority<'_> {
    pub(crate) fn try_begin(&self, key: SourceKey) -> Result<Option<SourceRetirementToken>> {
        self.runtime
            .lock_source_maintenance(self.permit)?
            .source_leases(&self.runtime.0.storage_execution_owner)?
            .try_begin_retirement(key)
    }
}

#[derive(Debug)]
pub(crate) struct RegionStoreAttachment {
    runtime: TransactionRegionRuntime,
}

impl RegionStoreAttachment {
    pub(super) fn is_for(&self, runtime: &TransactionRegionRuntime) -> bool {
        Arc::ptr_eq(&self.runtime.0, &runtime.0)
    }
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct TransactionTestGate {
    expected: usize,
    state: Mutex<TransactionTestGateState>,
    changed: std::sync::Condvar,
}

#[cfg(test)]
#[derive(Debug, Default)]
struct TransactionTestGateState {
    reached: usize,
    released: bool,
}

/// Liveness bound for test gates. Generous: it only turns a hang into a
/// failure. With 5 s, a gated tblock test timed out during heavy concurrent
/// builds and test suites although it passes in under 0.5 s per case.
#[cfg(test)]
pub(crate) const TRANSACTION_TEST_GATE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(60);

#[cfg(test)]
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
            .wait_timeout_while(state, TRANSACTION_TEST_GATE_TIMEOUT, |state| {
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
    pub(super) fn permit(&self) -> &PersistentGcRegionPermit {
        &self._permit
    }

    pub(super) fn policy(&self) -> &dyn TransactionPersistentGc {
        self.policy.as_ref()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SharedFileBackedStorageConfig {
    storage_backend: PersistentStorageBackend,
    tmemory_file_backing: TMemoryFileBacking,
    tx_log_path: PathBuf,
    tx_log_blocks: u32,
    tmemory_pages: Option<u64>,
    /// Granule version floor for tmemory opened on this storage; see
    /// `TMemory::granule_version_floor`.
    tmemory_version_floor: u64,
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
            storage_backend: PersistentStorageBackend::FileBacked,
            tmemory_file_backing,
            tx_log_path,
            tx_log_blocks,
            tmemory_pages: None,
            tmemory_version_floor: 0,
            durable_log_allocator_lock: Arc::new(Mutex::new(())),
            tmemory_commit_lock: Arc::new(RwLock::new(())),
        }
    }

    pub(crate) fn storage_backend(&self) -> PersistentStorageBackend {
        self.storage_backend
    }

    pub(crate) fn transaction_config(&self) -> Result<TransactionConfig> {
        if self.storage_backend != PersistentStorageBackend::FileBacked {
            // Checked native storage rejects tmemory modules. Keep the dormant
            // linear configuration native as well; never substitute file I/O.
            return match &self.tmemory_file_backing {
                TMemoryFileBacking::Path(path) => {
                    TransactionConfig::with_dax_pmem_fsdax_path(path.clone())
                }
                TMemoryFileBacking::ExistingPath(path) => {
                    TransactionConfig::with_dax_pmem_existing_fsdax_path(path.clone())
                }
                _ => bail!("native object storage has no supported linear-memory configuration"),
            };
        }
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

    pub(crate) fn tmemory_version_floor(&self) -> u64 {
        self.tmemory_version_floor
    }

    fn record_tmemory_version_floor(&mut self, floor: u64) {
        self.tmemory_version_floor = self.tmemory_version_floor.max(floor);
    }
}

#[derive(Debug)]
struct TransactionRegionRuntimeInner {
    // Identity/lifetime only: actual backing/cohort claims are authenticated by
    // the storage coordinator before execution, not inferred from this token.
    storage_execution_owner: Arc<StorageExecutionOwner>,
    next_transaction_id: AtomicU64,
    /// Last version given to an object undo/redo image (Undo/Redo logging).
    /// Images of one object must carry strictly increasing versions across
    /// processes, so the next one is above the recovered version floor:
    /// recording a floor raises this clock to it
    /// (`record_file_backed_tmemory_version_floor`), so issuing a version
    /// needs no lock.
    object_image_version: AtomicU64,
    #[cfg(test)]
    fail_allocate_transaction_id_once_for_test: std::sync::atomic::AtomicBool,
    visibility: SelectedVisibility,
    direct_chain: super::direct_chain::DirectChain,
    log_segments: Mutex<DurableLogSegmentRegistry>,
    log_streams: log_streams::LogStreams,
    deferred_linear_undo_cleanup: undo_cleanup::DeferredCleanupShards,
    /// RAM-only version store for in-place homes (`None` under Zero). Never
    /// persisted; see `home_store`.
    home_versions: Option<RegionHomeVersions>,
    lock_authority: LockAuthority,
    user_admission_open: std::sync::atomic::AtomicBool,
    /// User permits; see `user_permits`.
    user_permits: UserPermitStripes,
    /// `GcCoordinationState::attached_stores` as of the last `gc_state` release.
    attached_stores_hint: AtomicU64,
    /// Bumped (under `gc_state`) before every admission closure and every
    /// zero-permit storage authority change. Physical facts authenticated
    /// under one collective admission generation stay valid in a later
    /// segment only while this value is unchanged; see
    /// `collective_source_admission_generation`.
    collective_generation: AtomicU64,
    persistent_metadata: Mutex<PersistentMetadataState>,
    object_directory: Mutex<PersistentObjectDirectoryState>,
    file_backed_storage: Mutex<Option<SharedFileBackedStorageConfig>>,
    file_backed_storage_configured: std::sync::atomic::AtomicBool,
    /// Undo-based logging: nonzero once the region may hold an uncommitted
    /// undo image. Committed image logs are then kept, since their versions
    /// suppress that rollback. `RETIREMENT_BLOCKED_AT_REOPEN`: recovery found
    /// one, cleared by `reopen_leftovers_discharged`;
    /// `RETIREMENT_BLOCKED_BY_FAILURE`: a failed commit of this runtime left
    /// one, never cleared. The larger value wins.
    image_log_retirement_blocked: std::sync::atomic::AtomicU8,
    /// Set when reopen found a live undo or redo image chunk; cleared by
    /// `reopen_leftovers_discharged`.
    leftover_image_chunks: std::sync::atomic::AtomicBool,
    gc_state: Mutex<GcCoordinationState>,
    direct_reference_relocation_changed: std::sync::Condvar,
    direct_chain_publication_changed: std::sync::Condvar,
    direct_object_gates: DirectObjectGates,
    persistent_gc_policy: Mutex<Arc<dyn TransactionPersistentGc>>,
    /// Image chunks that Stores' held streams keep live across commits; see
    /// `held_images`. Last, after the fields every transaction reads, so
    /// their cache-line placement is as before.
    held_image_streams: held_images::HeldImageStreams,
    #[cfg(test)]
    optimistic_certification_gate_for_test: Mutex<Option<Arc<TransactionTestGate>>>,
    /// Whether a gate was ever set, so commits in test builds skip the
    /// runtime-wide gate mutex until a test uses it.
    #[cfg(test)]
    optimistic_certification_gate_used_for_test: std::sync::atomic::AtomicBool,
}

#[derive(Debug)]
struct DurableLogSegmentRegistry {
    /// Bumped by authority changes; see `LogSegmentsGuard::observation_epoch`.
    observation_epoch: u64,
    // The issuer, the high-water and every stream's state live in
    // `log_streams`. Keep the canonical namespace alive across closing the last Native handle.
    // Slots own the issuer, which has no back-reference to slots or runtimes.
    publication_slots: Vec<Arc<AppendPolicySlot>>,
    publication_authority: Option<Vec<(ControlScope, AppendPolicyRevision)>>,
    selected_birth_floor: Option<u32>,
    /// The authority as last published to per-stream readers.
    published: log_streams::StreamAuthority,
    #[cfg(test)]
    test_thread_log_segments: HashMap<ThreadId, DurableLogSegment>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LogSegmentRelease {
    Reusable,
    PendingCleanup,
    Uncommitted,
}

#[derive(Debug)]
struct DeferredLinearUndoCleanup {
    durable_log: DurableLogCleanupIdentity,
    chunks: BTreeSet<LinearUndoChunkId>,
    /// Its committing state is retiring these chunks itself right now; other
    /// states' sweeps leave the entry alone until the claim is released.
    claimed: bool,
}

/// Exact retained map counts for quiescent measurement, not slice accounting.
#[cfg(test)]
#[derive(Clone, Copy, Debug, serde_derive::Serialize)]
pub(crate) struct RuntimeMetadataCounts {
    pub(crate) object_versions: usize,
    pub(crate) object_granule_versions: usize,
    pub(crate) other_granule_versions: usize,
    pub(crate) directory_entries: usize,
    pub(crate) directory_reservations: usize,
    pub(crate) next_object_index: u64,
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
    /// Shared resident metadata for the current objects.
    entries: BTreeMap<ObjectId, PersistentObjectDirectoryEntry>,
    reservations: BTreeMap<ObjectId, PersistentObjectReservation>,
    next_directory_version: u64,
    type_layouts: TypeLayoutRegistry,
}

#[cfg(feature = "transaction-gc-offset-moving")]
#[derive(Debug)]
struct DirectMoveDirectoryEdit {
    object: ObjectId,
    expected: Option<PersistentObjectDirectoryEntry>,
    replacement: Option<PersistentObjectRecordSource>,
}

#[cfg(feature = "transaction-gc-offset-moving")]
#[derive(Debug)]
pub(crate) struct PreparedDirectMoveDirectory {
    runtime: TransactionRegionRuntime,
    edits: Vec<DirectMoveDirectoryEdit>,
}

#[cfg(feature = "transaction-gc-offset-moving")]
impl PreparedDirectMoveDirectory {
    pub(super) fn validate(&self, runtime: &TransactionRegionRuntime) -> Result<()> {
        ensure!(
            self.runtime.is_shared_with(runtime),
            "moving RAM plan belongs to another runtime"
        );
        let directory = runtime.lock_object_directory()?;
        for edit in &self.edits {
            let current = directory.entries.get(&edit.object);
            let matches = match (current, &edit.expected) {
                (None, None) => true,
                (Some(current), Some(expected)) => {
                    current.object_id == expected.object_id
                        && current.kind == expected.kind
                        && current.directory_version == expected.directory_version
                        && current.record_version == expected.record_version
                        && current.type_layout_id == expected.type_layout_id
                        && current.runtime_type_index == expected.runtime_type_index
                        && match (&current.record_source, &expected.record_source) {
                            (None, None) => true,
                            (Some(a), Some(b)) => super::direct_move_install::same_source(a, b),
                            _ => false,
                        }
                }
                _ => false,
            };
            ensure!(
                matches,
                "moving RAM directory source changed after preparation"
            );
        }
        Ok(())
    }

    /// Called only after control/runtime metadata locks, under the caller's
    /// continuously held exclusion. Poison cannot turn an accepted seal into
    /// a returned error. Missing prepared keys are fail-stop invariant bugs.
    /// Displaced sources stay in `self`; dropping them is the caller's job.
    pub(super) fn apply(&mut self, _runtime: &TransactionRegionRuntime) {
        let mut directory = self
            .runtime
            .0
            .object_directory
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for edit in &mut self.edits {
            if edit.replacement.is_some() {
                let entry = directory
                    .entries
                    .get_mut(&edit.object)
                    .expect("prepared moving RAM directory key");
                core::mem::swap(&mut entry.record_source, &mut edit.replacement);
            }
        }
    }
}

impl PersistentObjectDirectoryState {
    fn get(&self, object: ObjectId) -> Result<Option<PersistentObjectDirectoryEntry>> {
        Ok(self.entries.get(&object).cloned())
    }

    #[cfg(test)]
    fn remove(&mut self, object: ObjectId) {
        self.entries.remove(&object);
        self.reservations.remove(&object);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PersistentObjectReservation {
    kind: ObjectKind,
    type_layout_id: u32,
}

#[derive(Debug, Default)]
struct GcCoordinationState {
    attached_stores: u64,
    direct_reference_relocation_active: bool,
    /// The region-wide direct-chain gate is held exclusively.
    direct_chain_publication_active: bool,
    /// Per-object publication owners holding the region-wide gate shared.
    direct_chain_shared_holders: u64,
    /// Exclusive owners waiting; new shared holders wait behind them.
    direct_chain_exclusive_waiting: u64,
    direct_chain_recovery_required: bool,
    #[cfg(test)]
    direct_chain_gate_counts: direct_object_gates::DirectChainGateCounts,
    #[cfg(test)]
    direct_chain_waiting: Option<std::sync::mpsc::Sender<()>>,
    gc_active: bool,
    durable_gc_pending: bool,
    retained_phase: Option<RetainedGcAdmission>,
    persistent_gc_epoch: u64,
    capture_session: Weak<CaptureSessionIdentity>,
    // Initialized fallibly at first use; runtime construction need not allocate
    // a full pin table. Every acquire/retirement transition holds this mutex
    // before the registry mutex. Tokens never acquire gc_state on drop.
    source_leases: Option<SourceLeaseRegistry>,
    /// The GC E pin of the open interleaved cycle over in-place homes (see
    /// `home_store`). Set at the E cut, released at `Finalized`, when the
    /// cycle ends (`set_durable_gc_pending(false)`) and by recovery.
    home_gc_pin: Option<home_store::HomeGcPin>,
}

/// A retained graph can outlive one exclusive maintenance invocation.
/// Opening application admission never grants source retirement permission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RetainedGcAdmission {
    ExclusiveTrace,
    OpenTrace,
    Finalized,
}

impl GcCoordinationState {
    fn user_admission_open(&self) -> bool {
        #[cfg(feature = "transaction-address-offset")]
        if self.direct_chain_recovery_required {
            return false;
        }
        !self.durable_gc_pending || self.retained_phase == Some(RetainedGcAdmission::OpenTrace)
    }

    fn retains_graph(&self) -> bool {
        matches!(
            self.retained_phase,
            Some(RetainedGcAdmission::ExclusiveTrace | RetainedGcAdmission::OpenTrace)
        )
    }
    fn source_leases(
        &mut self,
        execution_owner: &Arc<StorageExecutionOwner>,
    ) -> Result<&SourceLeaseRegistry> {
        if self.source_leases.is_none() {
            self.source_leases = Some(SourceLeaseRegistry::new_with_execution_owner(
                source_leases::MAX_SOURCE_LEASES,
                source_leases::MAX_RETIREMENT_INTENTS,
                execution_owner.clone(),
            )?);
        }
        Ok(self.source_leases.as_ref().unwrap())
    }
}

impl Default for DurableLogSegmentRegistry {
    fn default() -> Self {
        Self {
            observation_epoch: 0,
            publication_slots: Vec::new(),
            publication_authority: None,
            selected_birth_floor: None,
            published: Default::default(),
            #[cfg(test)]
            test_thread_log_segments: HashMap::new(),
        }
    }
}

impl Default for TransactionRegionRuntimeInner {
    fn default() -> Self {
        let visibility = SelectedVisibility::default();
        let home_versions = RegionHomeVersions::for_selected_scheme(&visibility);
        Self {
            storage_execution_owner: Arc::new(StorageExecutionOwner::new()),
            next_transaction_id: AtomicU64::new(10_001),
            object_image_version: AtomicU64::new(0),
            #[cfg(test)]
            fail_allocate_transaction_id_once_for_test: std::sync::atomic::AtomicBool::new(false),
            visibility,
            direct_chain: super::direct_chain::DirectChain::default(),
            log_segments: Mutex::new(DurableLogSegmentRegistry::default()),
            log_streams: Default::default(),
            deferred_linear_undo_cleanup: Default::default(),
            held_image_streams: Default::default(),
            home_versions,
            lock_authority: LockAuthority::default(),
            user_admission_open: std::sync::atomic::AtomicBool::new(true),
            user_permits: UserPermitStripes::default(),
            attached_stores_hint: AtomicU64::new(0),
            collective_generation: AtomicU64::new(1),
            persistent_metadata: Mutex::new(PersistentMetadataState::default()),
            object_directory: Mutex::new(PersistentObjectDirectoryState::default()),
            file_backed_storage: Mutex::new(None),
            file_backed_storage_configured: std::sync::atomic::AtomicBool::new(false),
            image_log_retirement_blocked: std::sync::atomic::AtomicU8::new(0),
            leftover_image_chunks: std::sync::atomic::AtomicBool::new(false),
            gc_state: Mutex::new(GcCoordinationState::default()),
            direct_reference_relocation_changed: std::sync::Condvar::new(),
            direct_chain_publication_changed: std::sync::Condvar::new(),
            direct_object_gates: DirectObjectGates::default(),
            persistent_gc_policy: Mutex::new(Arc::new(CurrentStatePersistentGc)),
            #[cfg(test)]
            optimistic_certification_gate_for_test: Mutex::new(None),
            #[cfg(test)]
            optimistic_certification_gate_used_for_test: std::sync::atomic::AtomicBool::new(false),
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
    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// A User read scope cannot borrow admission from another runtime. Holding
    /// this token excludes topology replacement throughout the scoped read.
    pub(crate) fn validate_user_admission(
        &self,
        permit: &UserTransactionRegionPermit,
    ) -> Result<()> {
        ensure!(
            self.same_instance(&permit.runtime),
            "source admission belongs to another runtime"
        );
        if crate::runtime::transaction::UNCHECKED_DIRECT_ADMISSION {
            return Ok(());
        }
        let state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && state.user_admission_open() && state.user_commits_observed() > 0,
            "source access requires active user admission"
        );
        Ok(())
    }

    /// Establish the collective source proof once while actual user admission
    /// prevents any new source retirement intent from being installed.
    pub(crate) fn ensure_collective_source_admission(
        &self,
        permit: &UserTransactionRegionPermit,
    ) -> Result<bool> {
        Ok(self.collective_source_admission_generation(permit)?.is_some())
    }

    /// Same admission proof as `ensure_collective_source_admission`, plus the
    /// collective generation observed under the same `gc_state` lock.
    ///
    /// Source retirement, reuse, relocation, recovery and allocator authority
    /// replacement all require either GC admission (which first closes user
    /// admission) or zero user permits together with a bump. Every such
    /// transition increments the generation while holding `gc_state`. So two
    /// collective admissions that observe the same generation are separated
    /// by no transition that can invalidate an authenticated physical frame,
    /// even if no user permit was held in between.
    pub(crate) fn collective_source_admission_generation(
        &self,
        permit: &UserTransactionRegionPermit,
    ) -> Result<Option<u64>> {
        ensure!(
            self.same_instance(&permit.runtime),
            "source admission belongs to another runtime"
        );
        if crate::runtime::transaction::UNCHECKED_DIRECT_ADMISSION {
            return Ok(Some(self.0.collective_generation.load(Ordering::Acquire)));
        }
        let state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && state.user_admission_open() && state.user_commits_observed() > 0,
            "collective source access requires active user admission"
        );
        let clean = match &state.source_leases {
            Some(registry) => {
                let usage = registry.usage()?;
                usage.live_intents == 0 && usage.quarantined_intents == 0
            }
            None => true,
        };
        Ok(clean.then(|| self.0.collective_generation.load(Ordering::Acquire)))
    }

    /// Caller holds `gc_state`. Never wraps: it saturates at `u64::MAX`, and
    /// consumers must treat that value as "never reuse facts".
    pub(super) fn bump_collective_generation(&self) {
        let _ = self.0.collective_generation.try_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |g| Some(g.saturating_add(1)),
        );
    }

    pub(crate) fn direct_chain(&self) -> &super::direct_chain::DirectChain {
        &self.0.direct_chain
    }

    /// Clone the runtime's stable execution identity without I/O. Possessing
    /// this token alone is not a claim on any physical backing or permission to
    /// capture, materialize, mutate or reclaim that storage.
    pub(crate) fn storage_execution_owner(&self) -> Result<Arc<StorageExecutionOwner>> {
        Ok(self.0.storage_execution_owner.clone())
    }

    pub(crate) fn visibility(&self) -> SelectedVisibility {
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
            gc_state.user_commits() == 0,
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

    #[track_caller]
    fn lock_deferred_cleanup_stream(&self, stream_id: u32) -> Result<undo_cleanup::CleanupShard<'_>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new(
            crate::runtime::vm::block_region::wait_timer::site(
                "w_rt_undo_cleanup",
                core::panic::Location::caller(),
            ),
        );
        self.0.deferred_linear_undo_cleanup.stream(stream_id)
    }

    /// Every cleanup shard: excludes every cleanup operation.
    fn lock_all_deferred_cleanup(
        &self,
    ) -> Result<Vec<MutexGuard<'_, BTreeMap<u32, DeferredLinearUndoCleanup>>>> {
        self.0.deferred_linear_undo_cleanup.all()
    }

    pub(crate) fn ensure_deferred_cleanup_matches_durable_log(
        &self,
        durable_log: &DurableLogCleanupIdentity,
    ) -> Result<()> {
        ensure!(
            self.lock_all_deferred_cleanup()?
                .iter()
                .all(|shard| shard.values().all(|cleanup| &cleanup.durable_log == durable_log)),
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
        let deferred_cleanup = self.lock_all_deferred_cleanup()?;
        ensure!(
            deferred_cleanup.iter().all(|shard| shard.is_empty()),
            "cannot replace shared durable storage while cleanup for another backend is pending"
        );
        f()
    }

    /// Every authority shard: maintenance, and operations that may act on
    /// another transaction.
    fn lock_authority(&self) -> Result<lock_authority::AllGuard<'_>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_cc_authority");
        self.0.lock_authority.all()
    }

    fn lock_authority_shard(&self, shard: usize) -> Result<GranuleGuard<'_>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_cc_authority");
        self.0.lock_authority.granule(shard)
    }

    fn lock_granule_authority(&self, granule: GranuleId) -> Result<GranuleGuard<'_>> {
        self.lock_authority_shard(lock_authority::granule_shard(&granule))
    }

    fn lock_authority_status(&self, transaction: TransactionId) -> Result<StatusGuard<'_>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_cc_status");
        self.0
            .lock_authority
            .status(lock_authority::status_shard(transaction))
    }

    fn lock_persistent_metadata(&self) -> Result<MutexGuard<'_, PersistentMetadataState>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_rt_metadata");
        self.0
            .persistent_metadata
            .lock()
            .map_err(|_| crate::format_err!("transaction root metadata lock poisoned"))
    }

    fn lock_object_directory(&self) -> Result<MutexGuard<'_, PersistentObjectDirectoryState>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_rt_objdir");
        self.0
            .object_directory
            .lock()
            .map_err(|_| crate::format_err!("persistent object directory lock poisoned"))
    }

    #[track_caller]
    fn lock_file_backed_storage(
        &self,
    ) -> Result<MutexGuard<'_, Option<SharedFileBackedStorageConfig>>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new(
            crate::runtime::vm::block_region::wait_timer::site(
                "w_rt_storage_config",
                core::panic::Location::caller(),
            ),
        );
        self.0
            .file_backed_storage
            .lock()
            .map_err(|_| crate::format_err!("shared file-backed storage config lock poisoned"))
    }

    #[track_caller]
    fn lock_gc_state(&self) -> Result<GcStateGuard<'_>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new(
            crate::runtime::vm::block_region::wait_timer::site(
                "w_rt_gc_state",
                core::panic::Location::caller(),
            ),
        );
        self.0
            .gc_state
            .lock()
            .map(|guard| GcStateGuard::new(guard, &self.0))
            .map_err(|_| crate::format_err!("transaction GC coordination lock poisoned"))
    }

    pub(crate) fn allocate_transaction_id(&self) -> Result<TransactionId> {
        self.ensure_durable_gc_mutation_allowed()?;
        #[cfg(test)]
        if self
            .0
            .fail_allocate_transaction_id_once_for_test
            .load(Ordering::Relaxed)
            && self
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

    /// Observe committed versions before recovery filters dead objects. Absence
    /// from the resident live table must not reset a logical publication clock.
    pub(crate) fn observe_recovered_object_versions(
        &self,
        versions: impl IntoIterator<Item = (ObjectId, u32)>,
    ) -> Result<()> {
        let mut metadata = self.lock_persistent_metadata()?;
        for (object, observed) in versions {
            #[cfg(all(test, target_os = "linux"))]
            let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
            let version = metadata.object_versions.entry(object).or_insert(observed);
            *version = (*version).max(observed);
        }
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
        // Single-version granule versions count installs; MVCC versions are
        // commit timestamps and an install leaves them unchanged.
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
                {
                    #[cfg(all(test, target_os = "linux"))]
                    let _resident =
                        crate::runtime::transaction::allocation_measurement::resident_scope();
                    directory.entries.insert(object_id, entry.clone());
                    directory.reservations.remove(&object_id);
                    metadata
                        .object_versions
                        .entry(object_id)
                        .and_modify(|version| *version = (*version).max(entry.record_version))
                        .or_insert(entry.record_version);
                }
                installed.push(entry);
                bumped_epoch = true;
                if !MULTIVERSION && _bump_object_granule_versions {
                    changed_granules.insert(GranuleId::Object { object_id });
                }
            }
            installed
        };
        if !MULTIVERSION {
            self.bump_versioned_granules(changed_granules)?;
        }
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
        #[cfg(all(test, target_os = "linux"))]
        let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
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
    #[cfg(test)]
    pub(crate) fn persistent_object_directory_metadata(
        &self,
        object: ObjectId,
    ) -> Result<Option<super::PersistentObjectMetadata>> {
        Ok(self
            .lock_object_directory()?
            .entries
            .get(&object)
            .map(super::PersistentObjectMetadata::from_resident))
    }

    pub(crate) fn persistent_object_directory_entry(
        &self,
        object_id: ObjectId,
    ) -> Result<Option<PersistentObjectDirectoryEntry>> {
        self.lock_object_directory()?.get(object_id)
    }

    /// Return the next current resident entry in strict object-ID order.
    pub(crate) fn next_persistent_directory_candidate(
        &self,
        after: Option<ObjectId>,
    ) -> Result<Option<(ObjectId, Option<PersistentObjectDirectoryEntry>)>> {
        let directory = self.lock_object_directory()?;
        let bound = after.map_or(Bound::Unbounded, Bound::Excluded);
        Ok(directory
            .entries
            .range((bound, Bound::Unbounded))
            .next()
            .map(|(&id, entry)| (id, Some(entry.clone()))))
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
        Ok(Some(installed))
    }

    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(super) fn validate_direct_move_install_admission(&self) -> Result<()> {
        let admission = self.lock_gc_state()?;
        ensure!(
            admission.direct_reference_relocation_active
                && admission.gc_active
                && admission.durable_gc_pending
                && admission.attached_stores == 1
                && admission.user_commits() == 0,
            "moving RAM installation requires exclusive pending direct GC"
        );
        Ok(())
    }

    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(super) fn prepare_direct_move_directory(
        &self,
        mappings: &[super::direct_move_install::DirectMoveMapping],
    ) -> Result<PreparedDirectMoveDirectory> {
        let directory = self.lock_object_directory()?;
        let mut grouped = BTreeMap::<ObjectId, Vec<_>>::new();
        for mapping in mappings {
            grouped
                .entry(ObjectId {
                    object_index: mapping.expected.object,
                })
                .or_default()
                .push(mapping);
        }
        let mut edits = Vec::new();
        edits.try_reserve_exact(grouped.len())?;
        for (object, group) in grouped {
            let expected = directory.entries.get(&object).cloned();
            let mut replacement = None;
            if let Some(entry) = &expected {
                for mapping in group {
                    let matches = match &entry.record_source {
                        Some(source) => super::direct_move_install::same_physical_source(
                            source,
                            &mapping.expected_source,
                        )?,
                        None => false,
                    };
                    if !matches {
                        continue;
                    }
                    ensure!(
                        entry.kind == mapping.kind
                            && entry.record_version == mapping.expected.version
                            && entry.type_layout_id == mapping.expected.layout,
                        "moving RAM exact directory source has different logical metadata"
                    );
                    ensure!(
                        replacement.is_none(),
                        "moving RAM plan repeats an exact directory source"
                    );
                    replacement = Some(mapping.replacement_source.clone());
                }
                ensure!(
                    replacement.is_some(),
                    "moving RAM plan omits the exact current directory source"
                );
            }
            edits.push(DirectMoveDirectoryEdit {
                object,
                expected,
                replacement,
            });
        }
        Ok(PreparedDirectMoveDirectory {
            runtime: self.clone(),
            edits,
        })
    }

    /// Reconcile a winner already validated by recovery's committed-relocation
    /// prepass. This is deliberately distinct from generic equal-version
    /// publication: replay, not an arbitrary duplicate, authorizes the move.
    /// Call under exclusive admission after an uncertain cleaner outcome or
    /// while installing the already validated current-F survivor inventory.
    /// This changes RAM metadata only and grants no physical retirement.
    pub(crate) fn reconcile_recovered_persistent_object_winner(
        &self,
        winner: &crate::runtime::vm::RecoveredObjectWinner,
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<Option<PersistentObjectDirectoryEntry>> {
        {
            let state = self.lock_gc_state()?;
            ensure!(
                state.gc_active
                    && state.durable_gc_pending
                    && state.attached_stores == 1
                    && state.user_commits() == 0,
                "recovered source reconciliation requires exclusive pending GC"
            );
        }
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
            !state.gc_active && state.user_admission_open() && state.user_commits_observed() > 0,
            "source access requires active user admission"
        );
        state
            .source_leases(&self.0.storage_execution_owner)?
            .acquire(key)
    }

    /// Pin a direct source while holding real exclusive GC admission. Reading
    /// also applies to a retained graph; unlike retirement it does not require
    /// that graph's protection to have been released. The caller must validate
    /// the backing identity and revalidate generation/framing after pinning.
    pub(crate) fn acquire_direct_source_lease_for_gc(
        &self,
        key: SourceKey,
        admission: &PersistentGcRegionPermit,
    ) -> Result<SourceLease> {
        ensure!(
            Arc::ptr_eq(&self.0, &admission.runtime.0),
            "direct source admission belongs to another runtime"
        );
        let mut state = self.lock_gc_state()?;
        ensure!(
            state.gc_active && state.attached_stores == 1 && state.user_commits() == 0,
            "direct source access requires exclusive GC admission"
        );
        state
            .source_leases(&self.0.storage_execution_owner)?
            .acquire(key)
    }

    /// An intent excludes new overlapping guards before backend retirement or
    /// reuse begins. Uncertain completion quarantines the range, including when
    /// this token is dropped on an error path.
    #[cfg(test)]
    pub(crate) fn begin_source_retirement(
        &self,
        key: SourceKey,
        admission: &PersistentGcRegionPermit,
    ) -> Result<SourceRetirementToken> {
        self.lock_source_maintenance(admission)?
            .source_leases(&self.0.storage_execution_owner)?
            .begin_retirement(key)
    }

    pub(crate) fn source_retirement_authority<'a>(
        &'a self,
        permit: &'a PersistentGcRegionPermit,
    ) -> Result<SourceRetirementAuthority<'a>> {
        drop(self.lock_source_maintenance(permit)?);
        Ok(SourceRetirementAuthority {
            runtime: self,
            permit,
        })
    }

    fn lock_source_maintenance(
        &self,
        admission: &PersistentGcRegionPermit,
    ) -> Result<GcStateGuard<'_>> {
        ensure!(
            Arc::ptr_eq(&self.0, &admission.runtime.0),
            "retirement admission belongs to another runtime"
        );
        let state = self.lock_gc_state()?;
        ensure!(
            state.gc_active
                && state.durable_gc_pending
                && !state.retains_graph()
                && state.attached_stores == 1
                && state.user_commits() == 0,
            "source retirement requires pending exclusive GC admission"
        );
        Ok(state)
    }

    /// One bounded recovery probe. This does not certify a backend outcome.
    #[cfg(test)]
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
    #[cfg(test)]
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

    /// A cleanup retention decision only. Physical retirement still requires
    /// an exclusion token and its full authority/generation checks.
    pub(crate) fn source_span_is_pinned(&self, key: SourceKey) -> Result<bool> {
        key.validate()?;
        let state = self.lock_gc_state()?;
        ensure!(
            state.gc_active
                && state.durable_gc_pending
                && state.attached_stores == 1
                && state.user_commits() == 0,
            "source pin probe requires exclusive pending GC"
        );
        match &state.source_leases {
            Some(registry) => registry.span_is_pinned(key),
            None => Ok(false),
        }
    }

    pub(crate) fn begin_user_transaction_region(&self) -> Result<UserTransactionRegionPermit> {
        crate::runtime::transaction::read_cost_event!(UserAdmission);
        // Open stripes imply an open mirror: closing freezes them first.
        if self.0.user_admission_open.load(Ordering::Acquire) && !self.0.gc_state.is_poisoned() {
            if let Some(stripe) = self.0.user_permits.try_enter() {
                return Ok(UserTransactionRegionPermit {
                    runtime: self.clone(),
                    stripe,
                });
            }
        }
        let inner = self.lock_gc_state()?;
        ensure!(!inner.gc_active, "persistent GC is active");
        ensure!(
            inner.user_admission_open(),
            "durable persistent GC must be resumed before mutation"
        );
        let stripe = self.0.user_permits.enter_locked(&inner)?;
        Ok(UserTransactionRegionPermit {
            runtime: self.clone(),
            stripe,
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
            inner.user_commits() == 0,
            "user transaction commit is active"
        );
        self.close_user_admission_fast();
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

    pub(crate) fn begin_storage_recovery(&self) -> Result<PersistentGcRegionPermit> {
        Ok(self.begin_gc_with_policy(true)?._permit)
    }

    /// A durable cycle holds user admission closed (recovered as pending).
    #[cfg(test)]
    pub(crate) fn durable_gc_pending_for_test(&self) -> Result<bool> {
        Ok(self.lock_gc_state()?.durable_gc_pending)
    }

    pub(crate) fn set_durable_gc_pending(&self, pending: bool) -> Result<()> {
        let mut admission = self.lock_gc_state()?;
        ensure!(
            pending || admission.capture_session.upgrade().is_none(),
            "resumable capture must be resolved and released before user admission"
        );
        self.close_user_admission_fast();
        admission.durable_gc_pending = pending;
        if !pending {
            admission.retained_phase = None;
        }
        // The cycle is over (completed, abandoned or failed before any
        // publication): nothing reads an E version any more.
        let unpinned = !pending && self.release_gc_pin_locked(&mut admission);
        self.publish_user_admission_fast(&admission);
        drop(admission);
        self.drain_home_versions_after_unpin(unpinned);
        Ok(())
    }

    pub(crate) fn set_retained_gc_admission(&self, phase: RetainedGcAdmission) -> Result<()> {
        let mut state = self.lock_gc_state()?;
        ensure!(
            state.gc_active
                && state.durable_gc_pending
                && state.attached_stores == 1
                && state.user_commits() == 0,
            "retained view transition requires exclusive pending GC"
        );
        self.close_user_admission_fast();
        state.retained_phase = Some(phase);
        // `Finalized`: the marker is done and F is sealed, so the E pin ends
        // and the pre-images it held can be dropped.
        let unpinned = phase == RetainedGcAdmission::Finalized && self.release_gc_pin_locked(&mut state);
        self.publish_user_admission_fast(&state);
        drop(state);
        self.drain_home_versions_after_unpin(unpinned);
        Ok(())
    }

    /// Latch an increment before releasing exclusive admission on any error.
    pub(crate) fn close_retained_gc_admission(&self) -> Result<()> {
        let mut state = self.lock_gc_state()?;
        ensure!(
            state.gc_active && state.user_commits() == 0,
            "retained maintenance latch requires GC admission"
        );
        if state.retained_phase == Some(RetainedGcAdmission::OpenTrace) {
            self.close_user_admission_fast();
            state.retained_phase = Some(RetainedGcAdmission::ExclusiveTrace);
        }
        Ok(())
    }

    /// Mint exactly one process-local session under real exclusive admission.
    /// No persistent completion fact is inferred from the session or its drop.
    pub(crate) fn begin_capture_session(
        &self,
        permit: &PersistentGcRegionPermit,
    ) -> Result<PersistentGcCaptureSession> {
        ensure!(
            Arc::ptr_eq(&self.0, &permit.runtime.0),
            "foreign capture session permit"
        );
        let mut admission = self.lock_gc_state()?;
        ensure!(
            admission.gc_active
                && admission.durable_gc_pending
                && !admission.retains_graph()
                && admission.attached_stores == 1
                && admission.user_commits() == 0,
            "capture session requires exclusive pending GC with one attached Store"
        );
        ensure!(
            admission.capture_session.upgrade().is_none(),
            "resumable capture session already exists"
        );
        let identity = Arc::new(CaptureSessionIdentity);
        admission.capture_session = Arc::downgrade(&identity);
        Ok(PersistentGcCaptureSession {
            runtime: self.clone(),
            identity,
        })
    }

    pub(crate) fn has_attached_stores(&self) -> Result<bool> {
        // A snapshot either way; every change is published at lock release.
        ensure!(
            !self.0.gc_state.is_poisoned(),
            "transaction GC coordination lock poisoned"
        );
        Ok(self.0.attached_stores_hint.load(Ordering::Acquire) != 0)
    }

    /// Attach the actual new Store to a quarantined capture's original runtime.
    /// The registered session is an opaque identity, not a caller assertion
    /// that a pending attempt or its physical transports belong to this runtime.
    pub(crate) fn attach_store_for_pending_recovery(
        &self,
        session: &PersistentGcCaptureSession,
    ) -> Result<RegionStoreAttachment> {
        ensure!(
            Arc::ptr_eq(&self.0, &session.runtime.0),
            "foreign pending recovery session"
        );
        let mut admission = self.lock_gc_state()?;
        #[cfg(feature = "transaction-address-offset")]
        ensure!(
            !admission.direct_reference_relocation_active,
            "pending recovery cannot attach during direct reference relocation"
        );
        ensure!(
            admission.attached_stores == 0
                && !admission.gc_active
                && admission.user_commits() == 0
                && admission.durable_gc_pending
                && admission
                    .capture_session
                    .upgrade()
                    .is_some_and(|current| Arc::ptr_eq(&current, &session.identity)),
            "pending recovery requires its registered idle runtime with no attached Store"
        );
        admission.attached_stores = 1;
        Ok(RegionStoreAttachment {
            runtime: self.clone(),
        })
    }

    /// The returned guard owns admission, never the coordination mutex: callers
    /// must be able to acquire source leases and publish while holding it.
    pub(crate) fn begin_direct_reference_relocation(
        &self,
    ) -> Result<DirectReferenceRelocationGuard> {
        let mut state = self.lock_gc_state()?;
        ensure!(
            state.attached_stores == 1,
            "direct reference relocation requires exactly one attached Store"
        );
        ensure!(
            !state.direct_reference_relocation_active,
            "direct reference relocation is already active"
        );
        self.bump_collective_generation();
        state.direct_reference_relocation_active = true;
        Ok(DirectReferenceRelocationGuard {
            runtime: self.clone(),
        })
    }

    /// Hold the region-wide direct-chain gate exclusively: no other chain
    /// publication, per-object or exclusive, runs meanwhile. For commits that
    /// birth objects, relocate local handles or change roots (see
    /// `PreparedDirectCommit::acquire`); `begin_direct_object_publication`
    /// is the shared form.
    pub(crate) fn begin_direct_chain_publication(
        &self,
        rewrites_local_handles: bool,
    ) -> Result<DirectChainPublicationGuard> {
        let user = self.begin_user_transaction_region()?;
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark("dc.gate_permit");
        let _timed =
            crate::runtime::vm::block_region::wait_timer::Timed::new("w_direct_chain_gate");
        let mut state = self.lock_gc_state()?;
        // Excludes the other exclusive owner and every per-object holder.
        // Registered as waiting first, so new per-object holders queue
        // behind it instead of starving it.
        state.direct_chain_exclusive_waiting += 1;
        loop {
            if state.direct_chain_recovery_required {
                state.direct_chain_exclusive_waiting -= 1;
                self.0.direct_chain_publication_changed.notify_all();
                bail!("direct publication requires storage recovery");
            }
            if !state.direct_chain_publication_active && state.direct_chain_shared_holders == 0 {
                break;
            }
            #[cfg(test)]
            if let Some(waiting) = state.direct_chain_waiting.take() {
                let _ = waiting.send(());
            }
            state = match state.wait(&self.0.direct_chain_publication_changed) {
                Ok(state) => state,
                Err(error) => {
                    // The failed wait consumed the guard: leave the queue
                    // under the raw mutex, as the guard drops do.
                    if let Ok(mut state) = self.0.gc_state.lock() {
                        state.direct_chain_exclusive_waiting -= 1;
                        self.0.direct_chain_publication_changed.notify_all();
                    }
                    return Err(error).context("direct publication gate is poisoned");
                }
            };
        }
        state.direct_chain_exclusive_waiting -= 1;
        state.direct_chain_publication_active = true;
        #[cfg(test)]
        {
            state.direct_chain_gate_counts.exclusive += 1;
        }
        drop(state);
        drop(_timed);
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark("dc.gate_wait");
        let mut guard = DirectChainPublicationGuard {
            runtime: self.clone(),
            objects: None,
            _relocation: None,
            _user: user,
        };
        if rewrites_local_handles {
            guard._relocation = Some(self.begin_direct_reference_relocation()?);
        }
        Ok(guard)
    }

    /// Close the cohort before waking waiters. Keep the uncertain owner's
    /// permits and pending outcome; only validated recovery may reopen it.
    pub(crate) fn quarantine_direct_chain_publications(&self) -> Result<()> {
        {
            let mut state = self.lock_gc_state()?;
            self.close_user_admission_fast();
            state.direct_chain_recovery_required = true;
            self.0.direct_object_gates.set_recovery_required(true);
            self.0.direct_chain_publication_changed.notify_all();
        }
        #[cfg(feature = "transaction-mvcc")]
        let clock = self.0.visibility.quarantine_publication_waiters();
        #[cfg(feature = "transaction-mvcc")]
        let mvcc = self
            .mvcc_certification_authority()?
            .quarantine_for_recovery();
        let certification = if super::concurrency::SELECTED_POLICY_CERTIFIES_COMMITS {
            self.optimistic_certification_authority()?
                .quarantine_for_recovery()
        } else {
            Ok(())
        };
        #[cfg(feature = "transaction-mvcc")]
        {
            clock?;
            mvcc?;
        }
        certification?;
        Ok(())
    }

    pub(crate) fn ensure_direct_chain_publication_admitted(&self) -> Result<()> {
        ensure!(
            {
                let state = self.lock_gc_state()?;
                (state.direct_chain_publication_active || state.direct_chain_shared_holders > 0)
                    && !state.direct_chain_recovery_required
            },
            "direct publication requires its preparation gate and healthy storage"
        );
        Ok(())
    }

    /// Recheck caller-owned relocation admission without nesting its permit.
    /// The caller keeps that owned guard alive through the final root write.
    pub(crate) fn ensure_direct_reference_relocation_admitted(&self) -> Result<()> {
        let state = self.lock_gc_state()?;
        ensure!(
            state.direct_reference_relocation_active && state.attached_stores == 1,
            "direct reference relocation requires active admission and exactly one attached Store"
        );
        Ok(())
    }

    pub(super) fn attach_store(&self) -> RegionStoreAttachment {
        let mut state = self.lock_gc_state().unwrap();
        #[cfg(feature = "transaction-address-offset")]
        while state.direct_reference_relocation_active {
            state = state
                .wait(&self.0.direct_reference_relocation_changed)
                .unwrap();
        }
        state.attached_stores += 1;
        RegionStoreAttachment {
            runtime: self.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn attach_store_for_test(&self) -> RegionStoreAttachment {
        self.attach_store()
    }

    #[cfg(test)]
    pub(crate) fn begin_durable_gc_for_test(&self) -> Result<PersistentGcRegionPermit> {
        Ok(self.begin_durable_gc_with_policy()?._permit)
    }

    #[cfg(test)]
    pub(crate) fn replace_publication_authority_for_test(
        &self,
        authority: Option<Vec<(ControlScope, AppendPolicyRevision)>>,
    ) -> Result<Option<Vec<(ControlScope, AppendPolicyRevision)>>> {
        let mut registry = self.lock_log_segments()?;
        registry.invalidate_capture_observation();
        Ok(core::mem::replace(
            &mut registry.publication_authority,
            authority,
        ))
    }

    /// Hold the admission interlock through a metadata-only pressure sample.
    /// This excludes new users/attachments without granting retirement rights.
    pub(crate) fn with_gc_observation<T>(&self, observe: impl FnOnce() -> Result<T>) -> Result<T> {
        let state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && state.user_commits() == 0 && state.attached_stores == 1,
            "persistent GC observation requires one quiescent Store"
        );
        let result = observe();
        drop(state);
        result
    }

    pub(crate) fn ensure_durable_gc_mutation_allowed(&self) -> Result<()> {
        // The mirror closes before any canonical closure and reopens after it.
        if self.0.user_admission_open.load(Ordering::Acquire) && !self.0.gc_state.is_poisoned() {
            return Ok(());
        }
        let state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && state.user_admission_open(),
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
                && !state.retains_graph()
                && state.attached_stores == 1
                && state.user_commits() == 0,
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
            gc_state.user_commits() == 0,
            "user transaction commit is active"
        );
        let policy = self.lock_persistent_gc_policy()?.clone();
        self.close_user_admission_fast();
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

    /// Version for the next object undo/redo image: above every image version
    /// already in the log (the recovered floor) and every one issued since.
    ///
    /// Every object image of every Store takes one, so it is one atomic step
    /// on the clock. It used to read the floor under the region's shared
    /// storage-config mutex on each call, which put a region-wide lock on
    /// the image path of every commit. The clock already holds the floor:
    /// `record_file_backed_tmemory_version_floor` raises it under that mutex
    /// whenever it records one, and the floor changes nowhere else (a storage
    /// transition only resets the config's floor to 0, which the clock,
    /// being monotonic, never needed to follow).
    pub(crate) fn next_object_image_version(&self) -> Result<u32> {
        let issued = self
            .0
            .object_image_version
            .try_update(Ordering::AcqRel, Ordering::Acquire, |last| last.checked_add(1))
            .map_err(|_| crate::format_err!("object image version overflow"))?;
        u32::try_from(issued + 1).context("object image version does not fit the log")
    }

    pub(crate) fn shared_file_backed_tmemory_version_floor(&self) -> Result<u64> {
        Ok(self
            .lock_file_backed_storage()?
            .as_ref()
            .map_or(0, SharedFileBackedStorageConfig::tmemory_version_floor))
    }

    /// Record the recovered granule version floor for tmemory created later on
    /// this storage. Every reopen path must call this after recovery.
    pub(crate) fn record_file_backed_tmemory_version_floor(&self, floor: u64) -> Result<()> {
        let mut runtime = self.lock_file_backed_storage()?;
        if let Some(shared) = runtime.as_mut() {
            shared.record_tmemory_version_floor(floor);
            // The next object image is above the floor (see
            // `next_object_image_version`).
            self.0
                .object_image_version
                .fetch_max(shared.tmemory_version_floor(), Ordering::AcqRel);
        }
        Ok(())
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

    #[cfg(test)]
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
        self.transition_to_created_persistent_storage(
            PersistentStorageBackend::FileBacked,
            tmemory_path,
            tx_log_path,
            tx_log_blocks,
            transition,
        )
    }

    pub(crate) fn transition_to_created_persistent_storage<T>(
        &self,
        storage_backend: PersistentStorageBackend,
        tmemory_path: &Path,
        tx_log_path: &Path,
        tx_log_blocks: u32,
        transition: impl FnOnce(&SharedFileBackedStorageConfig) -> Result<T>,
    ) -> Result<T> {
        self.transition_file_backed_storage(
            storage_backend,
            TMemoryFileBacking::Path(tmemory_path.to_path_buf()),
            tx_log_path,
            tx_log_blocks,
            transition,
        )
    }

    #[cfg(test)]
    pub(crate) fn transition_to_opened_file_backed_storage<T>(
        &self,
        tmemory_path: &Path,
        tx_log_path: &Path,
        tx_log_blocks: u32,
        transition: impl FnOnce(&SharedFileBackedStorageConfig) -> Result<T>,
    ) -> Result<T> {
        self.transition_to_opened_persistent_storage(
            PersistentStorageBackend::FileBacked,
            tmemory_path,
            tx_log_path,
            tx_log_blocks,
            transition,
        )
    }

    #[cfg(test)]
    pub(crate) fn transition_to_opened_persistent_storage<T>(
        &self,
        storage_backend: PersistentStorageBackend,
        tmemory_path: &Path,
        tx_log_path: &Path,
        tx_log_blocks: u32,
        transition: impl FnOnce(&SharedFileBackedStorageConfig) -> Result<T>,
    ) -> Result<T> {
        self.transition_file_backed_storage(
            storage_backend,
            TMemoryFileBacking::ExistingPath(tmemory_path.to_path_buf()),
            tx_log_path,
            tx_log_blocks,
            transition,
        )
    }

    fn transition_file_backed_storage<T>(
        &self,
        storage_backend: PersistentStorageBackend,
        tmemory_file_backing: TMemoryFileBacking,
        tx_log_path: &Path,
        tx_log_blocks: u32,
        transition: impl FnOnce(&SharedFileBackedStorageConfig) -> Result<T>,
    ) -> Result<T> {
        self.with_no_deferred_cleanup_during_storage_creation(|| {
            let mut runtime = self.lock_file_backed_storage()?;
            storage_backend.validate_available()?;
            if let Some(existing) = runtime.as_ref() {
                ensure!(
                    existing.storage_backend == storage_backend,
                    "shared persistent storage backend changed"
                );
            }
            let mut shared = SharedFileBackedStorageConfig::new(
                tmemory_file_backing,
                tx_log_path.to_path_buf(),
                tx_log_blocks,
            )
            .with_reused_locks_from(runtime.as_ref());
            shared.storage_backend = storage_backend;
            let output = transition(&shared)?;
            *runtime = Some(shared);
            self.0
                .file_backed_storage_configured
                .store(true, Ordering::Release);
            Ok(output)
        })
    }

    pub(crate) fn transition_to_recovered_persistent_storage<T>(
        &self,
        storage_backend: PersistentStorageBackend,
        permit: &PersistentGcRegionPermit,
        tmemory_path: &Path,
        tx_log_path: &Path,
        tx_log_blocks: u32,
        transition: impl FnOnce(&SharedFileBackedStorageConfig) -> Result<(T, Option<u64>)>,
    ) -> Result<T> {
        storage_backend.validate_available()?;
        self.validate_capture_admission(permit)?;
        let cleanup = self.lock_all_deferred_cleanup()?;
        ensure!(
            cleanup.iter().all(|shard| shard.is_empty()),
            "cannot replace storage while deferred cleanup is pending"
        );
        self.reset_home_versions_for_recovery()?;
        {
            let mut current = self.lock_file_backed_storage()?;
            if let Some(existing) = current.as_ref() {
                ensure!(
                    existing.storage_backend == storage_backend,
                    "shared persistent storage backend changed"
                );
            }
            let mut shared = SharedFileBackedStorageConfig::new(
                TMemoryFileBacking::ExistingPath(tmemory_path.to_path_buf()),
                tx_log_path.to_path_buf(),
                tx_log_blocks,
            )
            .with_reused_locks_from(current.as_ref());
            shared.storage_backend = storage_backend;
            let (output, pages) = transition(&shared)?;
            if let Some(pages) = pages {
                shared.record_tmemory_pages(pages);
            }
            *current = Some(shared);
            self.0
                .file_backed_storage_configured
                .store(true, Ordering::Release);
            Ok(output)
        }
    }

    /// A failed commit of this runtime may have left an uncommitted undo
    /// image. See `image_log_retirement_blocked`. Never cleared in this
    /// runtime.
    pub(crate) fn block_image_log_retirement(&self) {
        self.0
            .image_log_retirement_blocked
            .store(RETIREMENT_BLOCKED_BY_FAILURE, Ordering::Release);
    }

    /// Recovery found a possible uncommitted undo image of an earlier
    /// process. Cleared by `reopen_leftovers_discharged`, unless a failure
    /// has blocked retirement too.
    pub(crate) fn block_image_log_retirement_at_reopen(&self) {
        self.0
            .image_log_retirement_blocked
            .fetch_max(RETIREMENT_BLOCKED_AT_REOPEN, Ordering::AcqRel);
    }

    pub(crate) fn image_log_retirement_blocked(&self) -> bool {
        self.0.image_log_retirement_blocked.load(Ordering::Acquire) != 0
    }

    /// Reopen found a live undo or redo image chunk (a retirement that a
    /// crash interrupted or that had failed). See `image_chunks_outstanding`.
    pub(crate) fn note_leftover_image_chunks(&self) {
        self.0
            .leftover_image_chunks
            .store(true, Ordering::Release);
    }

    /// The control retirement of a seal this runtime installed has completed.
    /// Every seal this runtime installs is captured over the reopened
    /// storage, so it captured each stream a leftover belongs to; a quiescent
    /// capture discharges every application stream it records, and recovery
    /// under that seal (or any later one, which captures the same streams
    /// while they hold anything) reads none of their entries. A leftover
    /// image can then neither be replayed (Redo) nor rolled back (Undo, Zero),
    /// whether or not its chunk was retired, so the reopen flags stop holding
    /// commit-time retirement back: `leftover_image_chunks`, and the reopen
    /// origin of the block (a failed commit's stays). Checked by the
    /// logging-retirement model's seal-cut mode (`--clear retire`).
    pub(crate) fn reopen_leftovers_discharged(&self) {
        self.0.leftover_image_chunks.store(false, Ordering::Release);
        let _ = self.0.image_log_retirement_blocked.compare_exchange(
            RETIREMENT_BLOCKED_AT_REOPEN,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Whether an image-chunk retirement is deferred in this runtime or was
    /// left by an earlier process: log retirement waits until none is.
    /// Install groups (Redo) are not in it: they hold back only the blocks
    /// that closed after they were born (`install_groups_born_before`).
    pub(crate) fn image_chunks_outstanding(&self) -> Result<bool> {
        Ok(self.0.leftover_image_chunks.load(Ordering::Acquire)
            || self.0.deferred_linear_undo_cleanup.may_have_entries())
    }

    /// Whether an image-chunk retirement of a commit in this runtime is
    /// still to run: a deferred linear undo cleanup, a Redo commit whose
    /// images wait for their install, or a held image stream. Unlike `image_chunks_outstanding` it
    /// leaves out the leftovers an earlier process left live (their entries
    /// predate every control seal this runtime publishes, so recovery under
    /// such a seal never replays them).
    pub(crate) fn image_retirements_outstanding(&self) -> bool {
        self.0.deferred_linear_undo_cleanup.may_have_entries()
            || self.redo_installs_outstanding()
            || self.0.held_image_streams.any()
    }

    /// A stamp of the held-image clock: the close stamp of an ended image
    /// stream (see `held_images`).
    pub(crate) fn image_stream_stamp(&self) -> u64 {
        self.0.held_image_streams.stamp()
    }

    /// Keep `chunks` of `stream` live across commits: register them (the
    /// first time with a birth stamp) and mark the stream idle. Called by the
    /// committing Store before its granules unlock.
    pub(crate) fn hold_image_stream(
        &self,
        stream: u32,
        durable_log: &DurableLogCleanupIdentity,
        chunks: &BTreeSet<LinearUndoChunkId>,
    ) -> Result<()> {
        self.0.held_image_streams.hold(stream, durable_log, chunks)
    }

    /// The owner's next transaction on `stream` begins: false if its held
    /// chunks were taken meanwhile (its images then open a fresh chunk).
    pub(crate) fn mark_held_image_stream_busy(&self, stream: u32) -> Result<bool> {
        self.0.held_image_streams.mark_busy(stream)
    }

    pub(crate) fn held_image_stream_chunks(&self, stream: u32) -> Result<BTreeSet<LinearUndoChunkId>> {
        self.0.held_image_streams.chunks(stream)
    }

    /// Drop `stream`'s registration. Callers have handed its chunks to
    /// another guard first (the deferred cleanup, a deferred Redo
    /// retirement), or need no guard for them (Undo after an abort).
    pub(crate) fn remove_held_image_stream(&self, stream: u32) -> Result<()> {
        self.0.held_image_streams.remove(stream)
    }

    /// Retire, with `retire`, the chunks of the idle held streams of
    /// `durable_log` (born before `close`, if given); see `held_images`.
    pub(crate) fn take_idle_held_image_streams(
        &self,
        durable_log: &DurableLogCleanupIdentity,
        close: Option<u64>,
        retire: &mut dyn FnMut(LinearUndoChunkId) -> bool,
    ) -> Result<usize> {
        self.0.held_image_streams.take_idle(durable_log, close, None, retire)
    }

    /// `take_idle_held_image_streams` for `stream` alone (its owner ends it).
    pub(crate) fn take_idle_held_image_stream(
        &self,
        durable_log: &DurableLogCleanupIdentity,
        stream: u32,
        retire: &mut dyn FnMut(LinearUndoChunkId) -> bool,
    ) -> Result<usize> {
        self.0.held_image_streams.take_idle(durable_log, None, Some(stream), retire)
    }

    /// Whether the log block of an image stream that closed at `close` must
    /// stay: a held stream born before it may hold an older image's live
    /// body, which recovery would replay without the block (Redo).
    pub(crate) fn held_image_streams_born_before(&self, close: u64) -> Result<bool> {
        self.0.held_image_streams.born_before(close)
    }

    /// Redo: a birth slot for one Store's install groups (see `held_images`).
    pub(crate) fn register_install_birth_slot(&self) -> Arc<held_images::InstallBirthSlot> {
        self.0.held_image_streams.register_install_birth_slot()
    }

    /// Whether the log block of an image stream that closed at `close` must
    /// stay because an install group born before it still has live chunks:
    /// they may hold an older image of one of the block's granules, which
    /// recovery would replay without the block (Redo).
    pub(crate) fn install_groups_born_before(&self, close: u64) -> bool {
        self.0.held_image_streams.install_groups_born_before(close)
    }

    /// The birth of `stream`'s held registration, if it has one.
    pub(crate) fn held_image_stream_birth(&self, stream: u32) -> Result<Option<u64>> {
        self.0.held_image_streams.birth(stream)
    }

    pub(crate) fn held_image_streams_any(&self) -> bool {
        self.0.held_image_streams.any()
    }

    #[cfg(test)]
    pub(crate) fn held_image_streams_for_test(&self) -> Result<Vec<(u32, u64, bool, usize)>> {
        self.0.held_image_streams.snapshot()
    }

    /// The stream floor below which log retirement must leave streams to
    /// persistent GC (they belong to the selected control seal), or None
    /// while a control capture is in progress.
    pub(crate) fn image_log_retirement_window(&self) -> Result<Option<u32>> {
        // Every admission closure bumps the generation before closing the
        // mirror, and a capture changes the floor only while closed. A floor
        // read between two equal generations with the mirror open is therefore
        // one no capture was changing.
        let generation = self.0.collective_generation.load(Ordering::Acquire);
        if self.0.user_admission_open.load(Ordering::Acquire) && !self.0.gc_state.is_poisoned() {
            let floor = self.stream_authority()?.selected_birth_floor;
            if self.0.user_admission_open.load(Ordering::Acquire)
                && self.0.collective_generation.load(Ordering::Acquire) == generation
            {
                return Ok(Some(floor.unwrap_or(0)));
            }
        }
        let admission = self.lock_gc_state()?;
        if admission.gc_active {
            return Ok(None);
        }
        let floor = self.stream_authority()?.selected_birth_floor;
        Ok(Some(floor.unwrap_or(0)))
    }

    pub(crate) fn record_file_backed_tmemory_pages(&self, tmemory_pages: u64) -> Result<()> {
        let mut runtime = self.lock_file_backed_storage()?;
        if let Some(shared) = runtime.as_mut() {
            shared.record_tmemory_pages(tmemory_pages);
        }
        Ok(())
    }

    /// Whether `permit` is this runtime's and the admission mirror is open.
    /// With a live permit GC cannot begin, so this equals the canonical check.
    fn user_admitted_fast(&self, permit: &UserTransactionRegionPermit) -> bool {
        self.same_instance(&permit.runtime)
            && self.0.user_admission_open.load(Ordering::Acquire)
            && !self.0.gc_state.is_poisoned()
    }

    /// `acquire_log_segment` for a caller that holds a user permit.
    pub(crate) fn acquire_log_segment_for_permit(
        &self,
        permit: &UserTransactionRegionPermit,
    ) -> Result<DurableLogSegment> {
        if !self.user_admitted_fast(permit) {
            return self.acquire_log_segment();
        }
        self.0.log_streams.issue_fresh()
    }

    pub(crate) fn acquire_log_segment(&self) -> Result<DurableLogSegment> {
        // Same ordering as capture: admission interlock, then issuance registry.
        let admission = self.lock_gc_state()?;
        ensure!(
            !admission.gc_active && admission.user_admission_open(),
            "durable stream issuance requires user admission"
        );
        self.0.log_streams.issue_fresh()
    }

    pub(crate) fn validate_capture_admission(
        &self,
        permit: &PersistentGcRegionPermit,
    ) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.0, &permit.runtime.0),
            "foreign stream capture permit"
        );
        let admission = self.lock_gc_state()?;
        ensure!(
            admission.gc_active && admission.user_commits() == 0,
            "stream capture requires active quiescent GC admission"
        );
        Ok(())
    }

    pub(crate) fn capture_durable_stream_allocator(
        &self,
        permit: &PersistentGcRegionPermit,
    ) -> Result<DurableStreamAllocatorSnapshot> {
        ensure!(
            Arc::ptr_eq(&self.0, &permit.runtime.0),
            "foreign stream capture permit"
        );
        let admission = self.lock_gc_state()?;
        ensure!(
            admission.gc_active && admission.user_commits() == 0,
            "stream capture requires active quiescent GC admission"
        );
        self.durable_stream_snapshot_inner()
    }

    fn durable_stream_snapshot_inner(&self) -> Result<DurableStreamAllocatorSnapshot> {
        let registry = self.lock_log_segments()?;
        Ok(DurableStreamAllocatorSnapshot {
            next_stream_id: registry.current_next()?,
            selected_birth_floor: registry.selected_birth_floor,
            assigned: registry
                .assigned_all()
                .into_iter()
                .map(|(stream_id, assigned)| {
                    (
                        DurableLogSegment {
                            stream_id,
                            lease_id: assigned.lease_id,
                        },
                        assigned.scope,
                    )
                })
                .collect(),
        })
    }

    pub(crate) fn durable_stream_allocator_floor(&self) -> Result<u32> {
        self.0.log_streams.current_next()
    }

    /// Whether the stream issuer is attached for exactly this cohort, this
    /// selected birth floor (`None`: no selected control authority) and this
    /// authority: the state a repeated publication bootstrap would only
    /// revalidate (`publication_bootstrap_is_current`).
    pub(crate) fn durable_stream_issuer_is_current(
        &self,
        slots: &[Arc<AppendPolicySlot>],
        selected_floor: Option<u32>,
        authority: &[(ControlScope, AppendPolicyRevision)],
    ) -> Result<bool> {
        let current = self.stream_authority()?;
        Ok(current.has_issuer
            && current.selected_birth_floor == selected_floor
            && current.publication_authority.as_deref() == Some(authority)
            && current.slots.len() == slots.len()
            && current
                .slots
                .iter()
                .zip(slots)
                .all(|(old, new)| *old == Arc::as_ptr(new) as usize))
    }

    /// Called after a complete stable cohort scan, before first user admission.
    /// Revalidation during an existing publication may confirm the exact same
    /// authority, but cannot install another revision or another issuer.
    pub(crate) fn attach_durable_stream_issuer(
        &self,
        issuer: Arc<DurableStreamIssuer>,
        slots: Vec<Arc<AppendPolicySlot>>,
        selected_floor: Option<u32>,
        authority: Vec<(ControlScope, AppendPolicyRevision)>,
    ) -> Result<()> {
        ensure!(!authority.is_empty(), "durable stream cohort is empty");
        ensure!(
            slots.len() == authority.len(),
            "durable stream cohort slot count mismatch"
        );
        ensure!(
            selected_floor.is_none_or(|f| f <= EXHAUSTED_DURABLE_LOG_SEGMENT_STREAM_ID),
            "selected stream birth floor exceeds namespace"
        );
        for (index, (scope, _)) in authority.iter().enumerate() {
            ensure!(
                scope.region as usize == index
                    && (scope.incarnation_high != 0 || scope.incarnation_low != 0),
                "durable stream cohort scope is invalid"
            );
        }
        let admission = self.lock_gc_state()?;
        let mut registry = self.lock_log_segments()?;
        if let Some(previous) = registry.shared_issuer() {
            ensure!(
                Arc::ptr_eq(previous, &issuer),
                "runtime cannot change its durable storage cohort"
            );
            ensure!(
                registry.publication_slots.len() == slots.len()
                    && registry
                        .publication_slots
                        .iter()
                        .zip(&slots)
                        .all(|(old, new)| Arc::ptr_eq(old, new)),
                "runtime durable storage coordinator identity changed"
            );
        }
        let unchanged = registry.publication_authority.as_ref() == Some(&authority)
            && registry.selected_birth_floor == selected_floor;
        ensure!(
            unchanged || admission.user_commits() == 0,
            "stream allocator authority must be restored before user admission"
        );
        if !unchanged {
            self.bump_collective_generation();
        }
        ensure!(
            registry
                .selected_birth_floor
                .is_none_or(|old| selected_floor.is_some_and(|new| new >= old)),
            "stream allocator selected authority regressed"
        );
        let required_floor = registry.local_next().max(selected_floor.unwrap_or(0));
        if !unchanged
            || registry.shared_issuer().is_none()
            || issuer.next_stream_id()? < required_floor
        {
            registry.invalidate_capture_observation();
        }
        issuer.advance_floor(required_floor)?;
        registry.set_shared_issuer(issuer);
        registry.publication_slots = slots;
        registry.publication_authority = Some(authority);
        registry.selected_birth_floor = selected_floor;
        Ok(())
    }

    pub(crate) fn validate_durable_stream_authority(
        &self,
        selected_floor: Option<u32>,
        authority: &[(ControlScope, AppendPolicyRevision)],
    ) -> Result<()> {
        let current = self.stream_authority()?;
        ensure!(
            current.has_issuer
                && current.selected_birth_floor == selected_floor
                && current.publication_authority.as_deref() == Some(authority),
            "publication allocator does not match the installed full authority revision"
        );
        Ok(())
    }

    pub(super) fn gc_preparation_authority(
        &self,
    ) -> Result<Option<Vec<(ControlScope, AppendPolicyRevision)>>> {
        let admission = self.lock_gc_state()?;
        ensure!(
            admission.gc_active
                && admission.durable_gc_pending
                && admission.retains_graph()
                && admission.attached_stores == 1
                && admission.user_commits() == 0,
            "GC preparation observation requires exclusive pending admission"
        );
        Ok(self.stream_authority()?.publication_authority.clone())
    }

    /// Caller supplies the maximum selected scoped floor and the normalized
    /// ordinary names from ALL authenticated region inventories, before admission.
    /// Scalars only advance allocation; they grant no captured/replay authority.
    /// No seal is represented by None. Validate the entire iterator before mutation.
    #[cfg(test)]
    pub(crate) fn restore_durable_stream_allocator(
        &self,
        selected_birth_floor: Option<u32>,
        observed: impl IntoIterator<Item = u32>,
    ) -> Result<u32> {
        if let Some(floor) = selected_birth_floor {
            ensure!(
                floor <= EXHAUSTED_DURABLE_LOG_SEGMENT_STREAM_ID,
                "selected stream birth floor exceeds namespace"
            );
        }
        let mut next = selected_birth_floor
            .unwrap_or(0)
            .max(FIRST_DURABLE_LOG_SEGMENT_STREAM_ID);
        for stream in observed {
            ensure!(
                is_application_log_stream(stream),
                "observed stream is not an ordinary application namespace"
            );
            next = next.max(
                stream
                    .checked_add(1)
                    .context("observed stream high-water overflow")?,
            );
        }
        let admission = self.lock_gc_state()?;
        ensure!(
            admission.user_commits() == 0,
            "stream restoration requires quiescent admission"
        );
        self.bump_collective_generation();
        let mut registry = self.lock_log_segments()?;
        let issuer_changes = registry
            .shared_issuer()
            .map(|issuer| issuer.next_stream_id().map(|floor| floor < next))
            .transpose()?
            .unwrap_or(false);
        if registry.local_next() < next
            || issuer_changes
            || selected_birth_floor
                .is_some_and(|floor| registry.selected_birth_floor.is_none_or(|old| floor > old))
        {
            registry.invalidate_capture_observation();
        }
        if let Some(issuer) = registry.shared_issuer() {
            issuer.advance_floor(next)?;
        }
        registry.raise_local_next(next);
        if let Some(floor) = selected_birth_floor {
            registry.selected_birth_floor =
                Some(registry.selected_birth_floor.unwrap_or(0).max(floor));
        }
        Ok(registry.local_next())
    }

    /// Fresh ordinary publication for maintenance under an actual borrowed GC
    /// permit. The backend authenticates the scope and installed policy first;
    /// this allocator never turns a released numeric name into a new birth.
    pub(crate) fn acquire_gc_log_segment(
        &self,
        permit: &PersistentGcRegionPermit,
        scope: ControlScope,
        selected: Option<&ValidatedControlBundle>,
    ) -> Result<DurableLogSegment> {
        ensure!(
            Arc::ptr_eq(&self.0, &permit.runtime.0),
            "maintenance admission belongs to another runtime"
        );
        ensure!(
            scope.incarnation_high != 0 || scope.incarnation_low != 0,
            "zero maintenance stream scope incarnation"
        );
        if let Some(selected) = selected {
            selected.inventory(scope)?;
        }
        let admission = self.lock_gc_state()?;
        ensure!(
            admission.gc_active && admission.user_commits() == 0,
            "maintenance stream issuance requires exclusive GC admission"
        );
        let mut registry = self.lock_log_segments()?;
        match selected {
            Some(selected) => {
                ensure!(
                    registry.selected_birth_floor == Some(selected.birth_floor()),
                    "selected stream birth floor is not installed"
                );
                ensure!(
                    registry.current_next()? >= selected.birth_floor(),
                    "maintenance stream issuance is below selected birth floor"
                );
            }
            None => ensure!(
                registry.selected_birth_floor.is_none(),
                "unsealed maintenance cannot bypass selected authority"
            ),
        }
        let segment = registry.issue_fresh()?;
        registry.set_assigned_scope(segment.stream_id, scope);
        Ok(segment)
    }

    /// Bind an admitted lease before any durable effect when the coordinator
    /// has explicitly selected unsealed storage. This is not selected replay
    /// authority and cannot be used after a birth floor has been installed.
    /// The caller authenticates `scope` against its actual backend mapping.
    pub(crate) fn bind_unsealed_log_segment_for_scope(
        &self,
        old: DurableLogSegment,
        scope: ControlScope,
    ) -> Result<DurableLogSegment> {
        ensure!(
            scope.incarnation_high != 0 || scope.incarnation_low != 0,
            "zero unsealed stream scope incarnation"
        );
        let admission = self.lock_gc_state()?;
        ensure!(
            !admission.gc_active
                && admission.user_admission_open()
                && admission.user_commits_observed() > 0,
            "unsealed stream binding requires current user admission"
        );
        self.bind_unsealed_log_segment_admitted(old, scope)
    }

    /// `bind_unsealed_log_segment_for_scope` for a caller that holds a user
    /// permit. The permit excludes GC entry, so an open mirror stands in for
    /// the canonical admission check.
    pub(crate) fn bind_unsealed_log_segment_for_permit(
        &self,
        old: DurableLogSegment,
        scope: ControlScope,
        permit: &UserTransactionRegionPermit,
    ) -> Result<DurableLogSegment> {
        if !self.user_admitted_fast(permit) {
            return self.bind_unsealed_log_segment_for_scope(old, scope);
        }
        ensure!(
            scope.incarnation_high != 0 || scope.incarnation_low != 0,
            "zero unsealed stream scope incarnation"
        );
        self.bind_unsealed_log_segment_admitted(old, scope)
    }

    fn bind_unsealed_log_segment_admitted(
        &self,
        old: DurableLogSegment,
        scope: ControlScope,
    ) -> Result<DurableLogSegment> {
        // Authority before shards; it changes only without user admission.
        ensure!(
            self.stream_authority()?.selected_birth_floor.is_none(),
            "unsealed stream binding cannot bypass selected authority"
        );
        let streams = &self.0.log_streams;
        let mut shard = self.lock_log_stream(old.stream_id)?;
        ensure!(shard.owns(old), "durable segment lease is stale or foreign");
        let assigned = *shard.assigned(old.stream_id).expect("owned stream");
        let shared = streams.issuer().is_none() || assigned.shared_issuance;
        if shared && assigned.scope.is_none_or(|bound| bound == scope) {
            shard.set_assigned_scope(old.stream_id, scope);
            return Ok(old);
        }
        drop(shard);
        streams.rebind_fresh(old, scope)
    }

    /// Rebind before the first data/undo publication or in-place effect. An old
    /// numeric name cannot become a birth merely because a free pool released it.
    /// Callers replace their stored lease with the returned segment atomically
    /// with their own publication setup; public storage wiring remains separate.
    pub(crate) fn bind_log_segment_for_scope<'a>(
        &self,
        old: DurableLogSegment,
        scope: ControlScope,
        selected: &'a ValidatedControlBundle,
    ) -> Result<DurableStreamBinding<'a>> {
        selected.inventory(scope)?; // Authenticate full incarnation + region first.
        let plan = selected.replay_stream(scope, old.stream_id)?;
        let admission = self.lock_gc_state()?;
        ensure!(
            !admission.gc_active && admission.user_admission_open(),
            "durable stream binding requires user admission"
        );
        self.bind_log_segment_admitted(old, scope, selected, plan)
    }

    /// `bind_log_segment_for_scope` for a caller that holds a user permit.
    pub(crate) fn bind_log_segment_for_permit<'a>(
        &self,
        old: DurableLogSegment,
        scope: ControlScope,
        selected: &'a ValidatedControlBundle,
        permit: &UserTransactionRegionPermit,
    ) -> Result<DurableStreamBinding<'a>> {
        if !self.user_admitted_fast(permit) {
            return self.bind_log_segment_for_scope(old, scope, selected);
        }
        selected.inventory(scope)?;
        let plan = selected.replay_stream(scope, old.stream_id)?;
        self.bind_log_segment_admitted(old, scope, selected, plan)
    }

    fn bind_log_segment_admitted<'a>(
        &self,
        old: DurableLogSegment,
        scope: ControlScope,
        selected: &'a ValidatedControlBundle,
        plan: Option<&'a SelectedStreamReplay>,
    ) -> Result<DurableStreamBinding<'a>> {
        // Authority before shards; it changes only without user admission.
        let installed_floor = self.stream_authority()?.selected_birth_floor;
        let streams = &self.0.log_streams;
        let mut shard = self.lock_log_stream(old.stream_id)?;
        ensure!(shard.owns(old), "durable segment lease is stale or foreign");
        let floor = selected.birth_floor();
        ensure!(
            installed_floor == Some(floor),
            "selected stream birth floor is not installed"
        );
        if let Some(replay) = plan.filter(|plan| plan.kind() == StreamReplayKind::Known) {
            shard.set_assigned_scope(old.stream_id, scope);
            return Ok(DurableStreamBinding::Known {
                segment: old,
                replay,
            });
        }
        let assigned = *shard.assigned(old.stream_id).expect("owned stream");
        let shared = streams.issuer().is_none() || assigned.shared_issuance;
        let keep = shared
            && old.stream_id >= floor
            && assigned.scope.is_none_or(|bound| bound == scope);
        if keep {
            shard.set_assigned_scope(old.stream_id, scope);
            return Ok(DurableStreamBinding::BornUntrimmed {
                segment: old,
                replay: plan,
            });
        }
        drop(shard);
        // A scoped rebind can leave old physical object/undo history. It
        // stays a cleanup candidate; stale old lease drops do not
        // acknowledge that cleanup or touch the replacement lease.
        let segment = streams.rebind_fresh(old, scope)?;
        Ok(DurableStreamBinding::BornUntrimmed {
            segment,
            replay: None,
        })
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
        self.lock_log_stream(segment.stream_id)?
            .release(segment, release);
        Ok(())
    }

    /// Cleanup of this still-leased stream already finished (`complete_cleanup`
    /// ran while it was assigned). Consumes that mark, so the lease can be
    /// kept as Reusable; false if cleanup is still deferred or the lease is
    /// stale. The mark is per stream and consumed here or at release, so it
    /// never makes a later transaction's pending cleanup look finished.
    pub(crate) fn take_completed_cleanup(&self, segment: DurableLogSegment) -> Result<bool> {
        let mut streams = self.lock_log_stream(segment.stream_id)?;
        Ok(streams.owns(segment) && streams.take_reclaim_on_release(segment.stream_id))
    }

    pub(crate) fn reclaim_retired_log_segment(&self, stream_id: u32) -> Result<()> {
        self.lock_log_stream(stream_id)?.complete_cleanup(stream_id);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn defer_linear_undo_cleanup(
        &self,
        stream_id: u32,
        durable_log: DurableLogCleanupIdentity,
        chunks: BTreeSet<LinearUndoChunkId>,
    ) -> Result<()> {
        self.defer_linear_undo_cleanup_with_claim(stream_id, durable_log, chunks, false)
    }

    /// `defer_linear_undo_cleanup` for the committing state, which retires
    /// the chunks itself next and then calls
    /// `release_linear_undo_cleanup_claim`. Until then other states' sweeps
    /// (`deferred_linear_undo_cleanup_streams`) skip the entry: with many
    /// workers they otherwise retire each other's fresh chunks, contending on
    /// each other's arenas on every commit.
    pub(crate) fn defer_claimed_linear_undo_cleanup(
        &self,
        stream_id: u32,
        durable_log: DurableLogCleanupIdentity,
        chunks: BTreeSet<LinearUndoChunkId>,
    ) -> Result<()> {
        self.defer_linear_undo_cleanup_with_claim(stream_id, durable_log, chunks, true)
    }

    /// Let other states' sweeps retry whatever the claimant left.
    pub(crate) fn release_linear_undo_cleanup_claim(&self, stream_id: u32) -> Result<()> {
        self.lock_deferred_cleanup_stream(stream_id)?
            .set_claimed(stream_id, false);
        Ok(())
    }

    fn defer_linear_undo_cleanup_with_claim(
        &self,
        stream_id: u32,
        durable_log: DurableLogCleanupIdentity,
        chunks: BTreeSet<LinearUndoChunkId>,
        claimed: bool,
    ) -> Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        let mut shard = self.lock_deferred_cleanup_stream(stream_id)?;
        match shard.get(stream_id) {
            None => shard.insert(
                stream_id,
                DeferredLinearUndoCleanup {
                    durable_log,
                    chunks,
                    claimed,
                },
            ),
            Some(existing) => {
                ensure!(
                    existing.durable_log == durable_log,
                    "deferred linear undo cleanup stream belongs to a different durable log"
                );
                shard.extend(stream_id, chunks);
                if claimed {
                    shard.set_claimed(stream_id, true);
                }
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
            .lock_deferred_cleanup_stream(stream_id)?
            .get(stream_id)
            .filter(|cleanup| &cleanup.durable_log == durable_log)
            .map(|cleanup| cleanup.chunks.clone()))
    }

    pub(crate) fn deferred_linear_undo_cleanup_streams(
        &self,
        durable_log: &DurableLogCleanupIdentity,
    ) -> Result<Vec<u32>> {
        self.0
            .deferred_linear_undo_cleanup
            .unclaimed_streams(durable_log)
    }

    pub(crate) fn acknowledge_linear_undo_cleanup_and_reclaim_stream(
        &self,
        stream_id: u32,
        durable_log: &DurableLogCleanupIdentity,
        chunk: LinearUndoChunkId,
    ) -> Result<()> {
        let mut cleanup = self.lock_deferred_cleanup_stream(stream_id)?;
        if cleanup
            .get(stream_id)
            .is_none_or(|stream_cleanup| &stream_cleanup.durable_log != durable_log)
            || !cleanup.remove_chunk(stream_id, &chunk)
        {
            return Ok(());
        }

        // Keep cleanup removal and retirement accounting one transition.
        // Completing cleanup never recycles the numeric name as a birth.
        self.lock_log_stream(stream_id)?.complete_cleanup(stream_id);
        Ok(())
    }

    /// Runs a granule acquisition in the granule's shard alone when no other
    /// transaction owns it. Otherwise it runs under every shard: the terminal
    /// check reads the owner's status, and a conflict may abort the owner,
    /// which releases its state in every shard.
    fn acquire_granule_with(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
        mut acquire: impl FnMut(&mut ConcurrencyControlState) -> Result<TransactionConflictAction>,
    ) -> Result<TransactionConflictAction> {
        let shard = lock_authority::granule_shard(&granule);
        {
            let mut held = self.lock_authority_shard(shard)?;
            if held
                .concurrency
                .conflicting_holders(transaction, granule, is_write)
                .is_empty()
            {
                self.0.lock_authority.note_touched(transaction, shard)?;
                let action = acquire(&mut held.concurrency)?;
                let Some(aborted) = action.aborted_transaction() else {
                    return Ok(action);
                };
                // No policy aborts without a foreign holder; if one did, finish
                // the abort everywhere rather than leave its other shards.
                drop(held);
                let mut all = self.lock_authority()?;
                all.release_policy_everywhere(aborted);
                all.status_mut(aborted)
                    .conflict_aborted_transactions
                    .insert(aborted);
                drop(all);
                self.0.lock_authority.release_signal.notify();
                return Ok(action);
            }
        }
        let mut all = self.lock_authority()?;
        if let Some(action) =
            self.check_terminal_owner_conflict(&all, transaction, granule, is_write)?
        {
            return Ok(action);
        }
        all.note_touched(transaction, granule);
        let action = acquire(&mut all.shard_mut(granule).concurrency)?;
        if let Some(aborted) = action.aborted_transaction() {
            all.release_policy_everywhere(aborted);
            all.status_mut(aborted)
                .conflict_aborted_transactions
                .insert(aborted);
            drop(all);
            // Wake the victim if it is waiting, and anyone waiting on it.
            self.0.lock_authority.release_signal.notify();
        }
        Ok(action)
    }

    pub(crate) fn acquire_granule_read(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        self.acquire_granule_with(transaction, granule, false, |concurrency| {
            concurrency.acquire_granule_read(transaction, granule, current_version)
        })
    }

    pub(crate) fn acquire_granule_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        self.acquire_granule_with(transaction, granule, true, |concurrency| {
            concurrency.acquire_granule_write(transaction, granule, current_version)
        })
    }

    /// The MVCC tests' name for `acquire_granule_write` (the same call).
    #[cfg(all(test, feature = "transaction-mvcc"))]
    pub(crate) fn acquire_mvcc_granule_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        self.acquire_granule_write(transaction, granule, current_version)
    }

    pub(crate) fn validate_granule_read(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        self.lock_granule_authority(granule)?
            .concurrency
            .validate_read(transaction, granule, current_version)
    }

    pub(crate) fn validate_granule_write(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        self.lock_granule_authority(granule)?
            .concurrency
            .validate_write(transaction, granule, current_version)
    }

    pub(crate) fn refresh_read_version(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        self.lock_granule_authority(granule)?
            .concurrency
            .refresh_read_version(transaction, granule, current_version);
        Ok(())
    }

    /// Releases every shard the transaction touched, atomically: the shards
    /// in ascending order, then its status shard.
    pub(crate) fn release_transaction(&self, transaction: TransactionId) -> Result<()> {
        let authority = &self.0.lock_authority;
        let mut shards = lock_authority::ShardGuards::new();
        let mut mask = authority.touched(transaction)?;
        let mut status = loop {
            {
                let _timed =
                    crate::runtime::vm::block_region::wait_timer::Timed::new("w_cc_authority");
                authority.granules(&mut shards, mask)?;
            }
            let status = self.lock_authority_status(transaction)?;
            let touched = status.touched_by(transaction);
            if touched & !mask != 0 {
                // Only this transaction adds to its mask; take the new shards.
                drop(status);
                shards.clear();
                mask |= touched;
                continue;
            }
            break status;
        };
        for shard in shards.iter_mut() {
            shard.concurrency.release_transaction(transaction);
        }
        status.conflict_aborted_transactions.remove(&transaction);
        if status.terminal_commits.remove(&transaction) {
            authority.terminal_ended();
        }
        status.forget_touched(transaction);
        drop(status);
        drop(shards);
        // Notify before unregistering: a waiter that finds the holder
        // unregistered then always sees a changed epoch. Only a waiting
        // policy registers timestamps (`begin`), so only it unregisters.
        authority.release_signal.notify();
        if super::concurrency::SELECTED_POLICY_WAITS {
            authority.timestamps.unregister(transaction);
        }
        #[cfg(test)]
        if authority.fail_release_transaction_once_for_test.load(Ordering::Acquire)
            && authority
                .fail_release_transaction_once_for_test
                .swap(false, Ordering::AcqRel)
        {
            bail!("injected release transaction failure");
        }
        Ok(())
    }

    pub(crate) fn commit_transaction_result(&self, transaction: TransactionId) -> Result<()> {
        let authority = &self.0.lock_authority;
        let mask = authority.touched(transaction)?;
        let mut shards = lock_authority::ShardGuards::new();
        {
            let _timed =
                crate::runtime::vm::block_region::wait_timer::Timed::new("w_cc_authority");
            authority.granules(&mut shards, mask)?;
        }
        #[cfg(test)]
        if authority.fail_commit_transaction_once_for_test.load(Ordering::Acquire)
            && authority
                .fail_commit_transaction_once_for_test
                .swap(false, Ordering::AcqRel)
        {
            bail!("injected commit transaction failure");
        }
        for shard in shards.iter_mut() {
            shard.concurrency.commit_transaction_result(transaction)?;
        }
        Ok(())
    }

    pub(crate) fn acquire_optimistic_certification(
        &self,
        transaction: TransactionId,
        reads: &BTreeSet<GranuleId>,
        writes: &BTreeSet<GranuleId>,
    ) -> Result<OptimisticCertificationPermit> {
        let permit = self
            .0
            .lock_authority
            .certification_ref()?
            .acquire(transaction, reads, writes)?;
        #[cfg(test)]
        self.wait_certification_gate_for_test()?;
        Ok(permit)
    }

    fn optimistic_certification_authority(&self) -> Result<Arc<OptimisticCertificationAuthority>> {
        self.0.lock_authority.certification()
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
        self.wait_certification_gate_for_test()?;
        for granule in reads.union(writes).copied() {
            let timestamp = visibility.latest_committed_timestamp(granule)?;
            #[cfg(feature = "transaction-address-offset")]
            let timestamp = match granule {
                GranuleId::Object { object_id } => timestamp.max(
                    self.direct_chain()
                        .latest_object_timestamp(object_id)?
                        .unwrap_or(0),
                ),
                _ => timestamp,
            };
            ensure!(
                timestamp <= snapshot,
                "transaction MVCC certification conflict on {granule:?}"
            );
        }
        Ok(permit)
    }

    #[cfg(feature = "transaction-mvcc")]
    fn mvcc_certification_authority(&self) -> Result<Arc<MvccCertificationAuthority>> {
        self.0.lock_authority.certification()
    }

    #[cfg(test)]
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
            .lock_authority_status(transaction)?
            .conflict_aborted_transactions
            .remove(&transaction))
    }

    pub(crate) fn begin_terminal_commit(&self, transaction: TransactionId) -> Result<()> {
        let mut status = self.lock_authority_status(transaction)?;
        ensure!(
            !status.conflict_aborted_transactions.remove(&transaction),
            "transaction was conflict-aborted by another transaction"
        );
        if status.terminal_commits.insert(transaction) {
            self.0.lock_authority.terminal_began();
        }
        Ok(())
    }

    pub(crate) fn end_terminal_commit(&self, transaction: TransactionId) -> Result<()> {
        let mut status = self.lock_authority_status(transaction)?;
        let ended = status.terminal_commits.remove(&transaction);
        if ended {
            self.0.lock_authority.terminal_ended();
        }
        drop(status);
        if ended {
            self.0.lock_authority.release_signal.notify();
        }
        Ok(())
    }

    /// Object granules other than `granule`, in the same authority shard and
    /// in another one. Since the authority is sharded (ac28da69da), only an
    /// access to the same shard advances the epoch a read witness carries.
    #[cfg(all(test, not(feature = "transaction-mvcc")))]
    pub(crate) fn object_granules_by_shard_for_test(granule: GranuleId) -> (GranuleId, GranuleId) {
        let shard = lock_authority::granule_shard(&granule);
        let object = |object_index| GranuleId::Object {
            object_id: ObjectId { object_index },
        };
        let mut same = None;
        let mut other = None;
        for candidate in (0u64..).map(object) {
            if candidate == granule {
                continue;
            }
            if lock_authority::granule_shard(&candidate) == shard {
                same.get_or_insert(candidate);
            } else {
                other.get_or_insert(candidate);
            }
            if let (Some(same), Some(other)) = (same, other) {
                return (same, other);
            }
        }
        unreachable!("unbounded candidate range")
    }

    pub(crate) fn versioned_granule_version(&self, granule: GranuleId) -> Result<u64> {
        Ok(self
            .lock_granule_authority(granule)?
            .granule_versions
            .get(&granule)
            .copied()
            .unwrap_or(0))
    }

    /// Bumps the granules' versions together, holding each of their shards.
    pub(crate) fn bump_versioned_granules<I>(&self, granules: I) -> Result<()>
    where
        I: IntoIterator<Item = GranuleId>,
    {
        // Under single-version certification, a policy that validates read
        // versions (or shared file-backed storage) reads every granule's
        // version from this counter, so every granule bumps it.
        let all_granules_use_shared_versions = super::concurrency::SINGLE_VERSION_CERTIFICATION
            && (super::concurrency::SELECTED_POLICY_VALIDATES_READ_VERSIONS
                || self.has_shared_file_backed_storage());
        let granules = granules
            .into_iter()
            .filter(|granule| {
                all_granules_use_shared_versions
                    || granule_uses_transaction_state_version(*granule)
                    || matches!(
                        granule,
                        GranuleId::Object { .. } | GranuleId::VolatileObject { .. }
                    )
            })
            .map(|granule| (lock_authority::granule_shard(&granule), granule))
            .collect::<Vec<_>>();
        let mask = granules
            .iter()
            .fold(0u64, |mask, (shard, _)| mask | (1 << shard));
        let mut shards = lock_authority::ShardGuards::new();
        {
            let _timed =
                crate::runtime::vm::block_region::wait_timer::Timed::new("w_cc_authority");
            self.0.lock_authority.granules(&mut shards, mask)?;
        }
        const HELD: &str = "every bumped granule's shard is held";
        let updates = granules
            .iter()
            .map(|(shard, granule)| {
                let version = shards
                    .shard_mut(*shard)
                    .expect(HELD)
                    .granule_versions
                    .get(granule)
                    .copied()
                    .unwrap_or(0)
                    .checked_add(1)
                    .context("transaction granule version overflow")?;
                Ok((*shard, *granule, version))
            })
            .collect::<Result<Vec<_>>>()?;
        for (shard, granule, version) in updates {
            shards
                .shard_mut(shard)
                .expect(HELD)
                .granule_versions
                .insert(granule, version);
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
            let version = {
                #[cfg(all(test, target_os = "linux"))]
                let _resident =
                    crate::runtime::transaction::allocation_measurement::resident_scope();
                runtime.persistent_root_versions.entry(key).or_insert(0)
            };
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
            let version = {
                #[cfg(all(test, target_os = "linux"))]
                let _resident =
                    crate::runtime::transaction::allocation_measurement::resident_scope();
                runtime.object_versions.entry(object_id).or_insert(observed)
            };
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
                        #[cfg(all(test, target_os = "linux"))]
                        let _resident =
                            crate::runtime::transaction::allocation_measurement::resident_scope();
                        runtime.persistent_root_versions.insert(key, version);
                    }
                }
                if roots.is_empty() {
                    runtime.persistent_roots.remove(&key);
                } else {
                    #[cfg(all(test, target_os = "linux"))]
                    let _resident =
                        crate::runtime::transaction::allocation_measurement::resident_scope();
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
    #[cfg(test)]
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
    #[cfg(test)]
    pub(crate) fn remove_collected_persistent_object(&self, object: ObjectId) -> Result<()> {
        let mut directory = self.lock_object_directory()?;
        directory.remove(object);
        Ok(())
    }

    /// Forget one exact ID proved dead by the completed persistent mark.
    ///
    /// The State caller must establish `!contains_live(object)` in that mark,
    /// including captured host/bridge roots, under the existing full MVCC rebase
    /// and exclusive pending-GC admission. Absence from the current directory
    /// alone is NOT a proof. This is separate from generic directory removal,
    /// which must keep reservation/version-floor semantics unchanged.
    ///
    /// Global IDs below the preserved allocation frontier are never allocated
    /// again. No physical source is retired and source leases are untouched.
    pub(crate) fn forget_gc_collected_persistent_object(
        &self,
        permit: &PersistentGcRegionPermit,
        object: ObjectId,
        birth_frontier: u64,
    ) -> Result<()> {
        let _admission = self.lock_source_maintenance(permit)?;
        ensure!(
            object.object_index < birth_frontier,
            "GC metadata forgetting requires an object below the captured birth frontier"
        );
        let mut authority = self.lock_authority()?;
        let mut metadata = self.lock_persistent_metadata()?;
        let mut directory = self.lock_object_directory()?;
        ensure!(
            !directory.reservations.contains_key(&object),
            "GC metadata forgetting cannot discard an active object reservation"
        );
        // All fallible checks precede the first removal. Preserve allocation,
        // root and unrelated (including burned reservation) version floors.
        directory.entries.remove(&object);
        metadata.object_versions.remove(&object);
        authority.remove_granule_version(GranuleId::Object { object_id: object });
        Ok(())
    }

    /// One coherent view of committed root authority for the direct publication
    /// draft. Reserved version keys are not roots: a failed reservation must
    /// never manufacture an empty/null publication. Explicit empty entries and
    /// incoming transaction tombstones are preserved by the caller's overlay.
    #[cfg(test)]
    #[cfg(feature = "transaction-address-offset")]
    pub(super) fn persistent_root_publication_snapshot(
        &self,
    ) -> Result<BTreeMap<PersistentRootKey, BTreeSet<ObjectId>>> {
        Ok(self.lock_persistent_metadata()?.persistent_roots.clone())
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

    #[cfg(test)]
    pub(super) fn persistent_root_version(&self, key: PersistentRootKey) -> Result<Option<u32>> {
        Ok(self
            .lock_persistent_metadata()?
            .persistent_root_versions
            .get(&key)
            .copied())
    }

    #[cfg(test)]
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
        #[cfg(all(test, target_os = "linux"))]
        let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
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

    pub(crate) fn install_recovered_persistent_root_state<I, J>(
        &self,
        roots: I,
        versions: J,
    ) -> Result<()>
    where
        I: IntoIterator<Item = ObjectId>,
        J: IntoIterator<Item = (u64, u32)>,
    {
        #[cfg(all(test, target_os = "linux"))]
        let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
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

    /// A holder that has begun its terminal commit can no longer be wounded.
    /// The waiting policies make an older requester wait for it (the commit
    /// ends and releases); the others abort that requester, as before.
    fn check_terminal_owner_conflict(
        &self,
        runtime: &lock_authority::AllGuard<'_>,
        transaction: TransactionId,
        granule: GranuleId,
        is_write: bool,
    ) -> Result<Option<TransactionConflictAction>> {
        if crate::runtime::transaction::concurrency::SELECTED_POLICY_WAITS {
            let timestamps = &self.0.lock_authority.timestamps;
            let holders = runtime
                .shard(granule)
                .concurrency
                .conflicting_holders(transaction, granule, is_write);
            return Ok(holders
                .into_iter()
                .find(|holder| {
                    runtime.is_terminal(*holder) && timestamps.is_older(transaction, *holder)
                })
                .map(TransactionConflictAction::WouldWait));
        }
        let Some(owner) = runtime.owner_for_granule(granule) else {
            return Ok(None);
        };
        if owner == transaction || transaction > owner || !runtime.is_terminal(owner) {
            return Ok(None);
        }
        if is_write {
            bail!("transaction write conflict: granule is owned by another transaction")
        } else {
            bail!("transaction read conflict: granule is owned by another transaction")
        }
    }

    /// Registers an attempt's priority timestamp (its own id for a first
    /// attempt, the original timestamp for a conflict restart) and thread.
    pub(crate) fn register_transaction_timestamp(
        &self,
        transaction: TransactionId,
        timestamp: TransactionId,
    ) {
        self.0
            .lock_authority
            .timestamps
            .register(transaction, timestamp);
    }

    pub(crate) fn transaction_timestamp(&self, transaction: TransactionId) -> TransactionId {
        self.0.lock_authority.timestamps.timestamp(transaction)
    }

    #[cfg(test)]
    pub(crate) fn registered_timestamps_for_test(&self) -> usize {
        self.0.lock_authority.timestamps.len_for_test()
    }

    /// The release epoch to read before an acquisition that may wait.
    pub(crate) fn conflict_wait_epoch(&self) -> u64 {
        self.0.lock_authority.release_signal.epoch()
    }

    /// Blocks `transaction` until a lock holder releases, after an
    /// acquisition returned `WouldWait(holder)`. `epoch` is
    /// `conflict_wait_epoch()` read before that acquisition, so a release
    /// between the acquisition and this call is not missed. The caller then
    /// retries the acquisition.
    ///
    /// Fails, as a concurrency-control conflict (the transaction aborts and
    /// restarts with its timestamp), when: another live transaction runs on
    /// this thread (blocking would stall it; see the TLA+ model
    /// `textbook_wait_die_wound_wait`); this transaction was wounded; or
    /// no release came within `CONFLICT_WAIT_TIMEOUT`, which the waits-for
    /// order rules out unless a dependency outside the lock table is involved.
    pub(crate) fn wait_for_conflict_holder(
        &self,
        transaction: TransactionId,
        holder: TransactionId,
        epoch: u64,
    ) -> Result<()> {
        let authority = &self.0.lock_authority;
        if authority.timestamps.thread(holder).is_none() {
            // Released since the acquisition (release notifies first): retry.
            // Otherwise its thread is unknown and waiting could hang.
            if authority.release_signal.epoch() != epoch {
                return Ok(());
            }
            bail!(
                "transaction conflict would wait for transaction {}, which has no registered thread",
                holder.as_raw()
            );
        }
        // Blocking stalls every other transaction on this thread (a
        // suspended workspace, another Store), including a holder here.
        ensure!(
            !authority.timestamps.shares_thread(transaction),
            "transaction conflict would wait for transaction {} on this thread, which runs other transactions",
            holder.as_raw()
        );
        let deadline = std::time::Instant::now() + CONFLICT_WAIT_TIMEOUT;
        let seen = epoch;
        loop {
            ensure!(
                !self
                    .lock_authority_status(transaction)?
                    .conflict_aborted_transactions
                    .contains(&transaction),
                "transaction was conflict-aborted by another transaction"
            );
            if authority.release_signal.epoch() != seen {
                return Ok(());
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                bail!(
                    "transaction conflict would wait for transaction {}: timed out after {} s",
                    holder.as_raw(),
                    CONFLICT_WAIT_TIMEOUT.as_secs()
                );
            }
            if authority.release_signal.wait_while(seen, deadline - now) {
                // Recheck the wound before the caller retries.
                ensure!(
                    !self
                        .lock_authority_status(transaction)?
                        .conflict_aborted_transactions
                        .contains(&transaction),
                    "transaction was conflict-aborted by another transaction"
                );
                return Ok(());
            }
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
        // Claim the backing before native refresh/repair and keep that same
        // execution-owned log through metadata recovery and materialization.
        let mut log = TxDurableLog::open_file_backed_for_execution(
            tx_log_path,
            runtime.storage_execution_owner()?,
        )?;
        log.bootstrap_publication_allocator(&runtime)?;
        let recovered = log
            .recover_region_snapshot()?
            .context("execution-owned file-backed recovery snapshot is missing")?;
        // Same order as the store reopen: homes before any body read.
        log.repair_object_homes(&recovered)?;
        let (allocation_frontier, versions) = recovered.committed_object_floors()?;
        let reachable_winners = recovered.materialize_reachable_objects()?;
        let mapped_source = recovered
            .cloned_mapped_region_source()
            .context("recovered file-backed region does not expose a mapped region source")?;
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
        runtime.record_file_backed_tmemory_version_floor(recovered.tmemory_version_floor())?;
        if recovered.has_pending_undo_images() {
            runtime.block_image_log_retirement_at_reopen();
        }
        if log.has_live_image_chunks() {
            runtime.note_leftover_image_chunks();
        }
        runtime.install_recovered_type_layouts(&recovered.type_layouts)?;
        runtime.install_recovered_persistent_object_directory_entries(
            &reachable_winners,
            mapped_source,
        )?;
        runtime.observe_persistent_object_allocation_frontier(allocation_frontier)?;
        runtime.observe_recovered_object_versions(
            versions
                .into_iter()
                .map(|(id, version)| (ObjectId { object_index: id }, version)),
        )?;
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
    pub(crate) fn visibility_for_test(&self) -> SelectedVisibility {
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
            .read_granules_for_transaction(transaction))
    }

    #[cfg(test)]
    pub(crate) fn selected_policy_write_granules_for_test(
        &self,
        transaction: TransactionId,
    ) -> Result<Vec<GranuleId>> {
        Ok(self
            .lock_authority()?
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
        Ok(self.lock_authority()?.is_terminal(transaction))
    }

    /// Observe at the same quiescent boundary as Store heap counters. This
    /// scans granule keys, holding authority -> metadata -> directory locks.
    #[cfg(test)]
    pub(crate) fn retained_metadata_counts_for_test(&self) -> Result<RuntimeMetadataCounts> {
        let authority = self.lock_authority()?;
        let metadata = self.lock_persistent_metadata()?;
        let directory = self.lock_object_directory()?;
        let object_granule_versions = authority
            .granule_version_keys()
            .filter(|key| matches!(key, GranuleId::Object { .. }))
            .count();
        let granule_versions = authority.granule_version_keys().count();
        Ok(RuntimeMetadataCounts {
            object_versions: metadata.object_versions.len(),
            object_granule_versions,
            other_granule_versions: granule_versions - object_granule_versions,
            directory_entries: directory.entries.len(),
            directory_reservations: directory.reservations.len(),
            next_object_index: metadata.next_object_index,
        })
    }

    #[cfg(all(test, not(feature = "transaction-cc-strict-2pl")))]
    pub(crate) fn terminal_commit_count_for_test(&self) -> Result<usize> {
        Ok(self.lock_authority()?.terminal_commit_count())
    }

    #[cfg(test)]
    fn wait_certification_gate_for_test(&self) -> Result<()> {
        if !self
            .0
            .optimistic_certification_gate_used_for_test
            .load(Ordering::Acquire)
        {
            return Ok(());
        }
        let gate = self
            .0
            .optimistic_certification_gate_for_test
            .lock()
            .map_err(|_| crate::format_err!("optimistic certification test gate is poisoned"))?
            .clone();
        if let Some(gate) = gate {
            gate.wait()?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_optimistic_certification_gate_for_test(
        &self,
        gate: Option<Arc<TransactionTestGate>>,
    ) -> Result<()> {
        self.0
            .optimistic_certification_gate_used_for_test
            .store(true, Ordering::Release);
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
        let existing = {
            let segments = self.lock_log_segments()?;
            segments.test_thread_log_segments.get(&thread_id).copied()
        };
        // Drop the registry mutex before acquire takes admission -> registry.
        if let Some(segment) = existing {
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
        Ok(self.lock_log_segments()?.assigned_len())
    }

    #[cfg(test)]
    pub(crate) fn next_durable_stream_id_for_test(&self) -> Result<u32> {
        self.lock_log_segments()?.current_next()
    }

    #[cfg(test)]
    pub(crate) fn retired_log_segment_stream_ids_for_test(&self) -> Result<Vec<u32>> {
        Ok(self
            .lock_log_segments()?
            .retired_all()
            .into_iter()
            .collect())
    }

    #[cfg(test)]
    pub(super) fn persistent_root_ids_for_test(&self) -> Result<BTreeSet<ObjectId>> {
        self.persistent_root_ids()
    }

    #[cfg(test)]
    pub(super) fn persistent_root_version_for_test(
        &self,
        key: PersistentRootKey,
    ) -> Result<Option<u32>> {
        self.persistent_root_version(key)
    }

    #[cfg(test)]
    pub(crate) fn fail_release_transaction_once_for_test(&self) {
        self.0
            .lock_authority
            .fail_release_transaction_once_for_test
            .store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn fail_commit_transaction_once_for_test(&self) {
        self.0
            .lock_authority
            .fail_commit_transaction_once_for_test
            .store(true, Ordering::Release);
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
        // The test holds no other authority shard; contention on the
        // granule's own shard is what this probe reports.
        let shard = lock_authority::granule_shard(&granule);
        drop(self.0.lock_authority.try_granule(shard)?);
        let mut runtime = self.lock_authority()?;
        if let Some(action) =
            self.check_terminal_owner_conflict(&runtime, transaction, granule, true)?
        {
            return Ok(action);
        }
        runtime.note_touched(transaction, granule);
        let action = runtime
            .shard_mut(granule)
            .concurrency
            .acquire_granule_write(transaction, granule, current_version)?;
        if let Some(aborted) = action.aborted_transaction() {
            runtime.release_policy_everywhere(aborted);
            runtime
                .status_mut(aborted)
                .conflict_aborted_transactions
                .insert(aborted);
        }
        Ok(action)
    }

    #[cfg(test)]
    pub(crate) fn poison_lock_authority_for_test(&self) {
        let runtime = self.clone();
        let _ = std::thread::spawn(move || {
            let _guard = runtime.lock_authority().unwrap();
            panic!("poison transaction lock authority");
        })
        .join();
    }
}

#[cfg(feature = "transaction-address-offset")]
impl UserTransactionRegionPermit {
    pub(crate) fn quarantine_publication_waiters(&self) -> Result<()> {
        self.runtime.quarantine_direct_chain_publications()
    }
}

impl Drop for UserTransactionRegionPermit {
    fn drop(&mut self) {
        self.runtime.0.user_permits.exit(self.stripe);
    }
}

#[cfg(feature = "transaction-address-offset")]
impl Drop for DirectChainPublicationGuard {
    fn drop(&mut self) {
        match self.objects.take() {
            Some(objects) => self.runtime.end_direct_object_publication(&objects),
            None => {
                if let Ok(mut state) = self.runtime.0.gc_state.lock() {
                    state.direct_chain_publication_active = false;
                    self.runtime.0.direct_chain_publication_changed.notify_all();
                }
            }
        }
    }
}

impl Drop for PersistentGcRegionPermit {
    fn drop(&mut self) {
        let Ok(mut inner) = self.runtime.lock_gc_state() else {
            return;
        };
        // GC entry closed the mirror before canonical mutation. Reopening is
        // derived under the same mutex, never inferred from permit drop alone.
        inner.gc_active = false;
        self.runtime.publish_user_admission_fast(&inner);
    }
}

#[cfg(feature = "transaction-address-offset")]
impl Drop for DirectReferenceRelocationGuard {
    fn drop(&mut self) {
        // Release attachment waiters even during unwinding/poison recovery.
        let mut state = self
            .runtime
            .0
            .gc_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.direct_reference_relocation_active = false;
        drop(state);
        self.runtime
            .0
            .direct_reference_relocation_changed
            .notify_all();
    }
}

impl Drop for RegionStoreAttachment {
    fn drop(&mut self) {
        if let Ok(mut state) = self.runtime.lock_gc_state() {
            state.attached_stores -= 1;
        }
    }
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod direct_reference_relocation_tests {
    use super::*;
    use std::sync::{Barrier, mpsc};
    use std::time::Duration;

    #[test]
    fn direct_reference_relocation_requires_one_store_and_excludes_another_guard() {
        let runtime = TransactionRegionRuntime::default();
        assert!(runtime.begin_direct_reference_relocation().is_err());
        let _first = runtime.attach_store();
        let second = runtime.attach_store();
        assert!(runtime.begin_direct_reference_relocation().is_err());
        drop(second);
        let guard = runtime.begin_direct_reference_relocation().unwrap();
        assert!(runtime.begin_direct_reference_relocation().is_err());
        // Resolver/publication operations can reacquire the coordination lock.
        assert!(runtime.0.gc_state.try_lock().is_ok());
        drop(guard);
        assert!(runtime.begin_direct_reference_relocation().is_ok());
    }

    #[test]
    fn direct_reference_relocation_racing_attachment_waits_until_guard_drop() {
        let runtime = TransactionRegionRuntime::default();
        let _first = runtime.attach_store();
        let guard = runtime.begin_direct_reference_relocation().unwrap();
        let ready = Arc::new(Barrier::new(2));
        let (attached, observed) = mpsc::channel();
        let other = runtime.clone();
        let start = ready.clone();
        let worker = std::thread::spawn(move || {
            start.wait();
            attached.send(other.attach_store()).unwrap();
        });
        ready.wait();
        assert!(matches!(
            observed.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert_eq!(runtime.lock_gc_state().unwrap().attached_stores, 1);
        drop(guard);
        let second = observed
            .recv_timeout(super::TRANSACTION_TEST_GATE_TIMEOUT)
            .unwrap();
        worker.join().unwrap();
        assert!(runtime.begin_direct_reference_relocation().is_err());
        drop(second);
        assert!(runtime.begin_direct_reference_relocation().is_ok());
    }

    #[test]
    fn direct_reference_relocation_error_releases_admission_and_pending_recovery_refuses() {
        let runtime = TransactionRegionRuntime::default();
        let store = runtime.attach_store();
        let result = (|| -> Result<()> {
            let _guard = runtime.begin_direct_reference_relocation()?;
            bail!("publication failed")
        })();
        assert!(result.is_err());
        let guard = runtime.begin_direct_reference_relocation().unwrap();
        // Form the existing registered recovery capability to exercise its
        // attachment check after the sole Store is detached.
        let gc = runtime.begin_durable_gc_for_test().unwrap();
        runtime.set_durable_gc_pending(true).unwrap();
        let session = runtime.begin_capture_session(&gc).unwrap();
        drop(gc);
        drop(store);
        let error = runtime
            .attach_store_for_pending_recovery(&session)
            .unwrap_err();
        assert!(error.to_string().contains("direct reference relocation"));
        drop(guard);
        assert!(runtime.attach_store_for_pending_recovery(&session).is_ok());
    }
}

#[cfg(test)]
mod gc_access_tests {
    mod retained_admission_tests {
        include!("region_runtime/retained_admission_tests.rs");
    }

    #[cfg(feature = "transaction-logging-undo")]
    mod gc_pin_tests {
        include!("region_runtime/gc_pin_tests.rs");
    }

    #[test]
    fn pending_capture_adoption_requires_original_idle_runtime_and_one_actual_attachment() {
        let runtime = super::TransactionRegionRuntime::default();
        let store = runtime.attach_store();
        let permit = runtime.begin_durable_gc_for_test().unwrap();
        runtime.set_durable_gc_pending(true).unwrap();
        let session = runtime.begin_capture_session(&permit).unwrap();
        assert!(runtime.attach_store_for_pending_recovery(&session).is_err());
        drop(permit);
        assert!(runtime.attach_store_for_pending_recovery(&session).is_err());
        drop(store);
        let foreign = super::TransactionRegionRuntime::default();
        assert!(foreign.attach_store_for_pending_recovery(&session).is_err());
        let adopted = runtime.attach_store_for_pending_recovery(&session).unwrap();
        assert!(runtime.attach_store_for_pending_recovery(&session).is_err());
        assert!(runtime.begin_user_transaction_region().is_err());
        let permit = runtime.begin_durable_gc_for_test().unwrap();
        session.validate().unwrap();
        drop(permit);
        drop(adopted);
        assert!(runtime.attach_store_for_pending_recovery(&session).is_ok());
    }

    #[test]
    fn capture_session_requires_fresh_admission_and_blocks_users_between_calls() {
        let runtime = super::TransactionRegionRuntime::default();
        let _store = runtime.attach_store();
        let admission = runtime.begin_durable_gc_with_policy().unwrap();
        runtime.set_durable_gc_pending(true).unwrap();
        let session = runtime.begin_capture_session(admission.permit()).unwrap();
        session.validate().unwrap();
        assert!(runtime.begin_capture_session(admission.permit()).is_err());
        assert!(runtime.set_durable_gc_pending(false).is_err());
        drop(admission);
        assert!(session.validate().is_err());
        assert!(runtime.begin_user_transaction_region().is_err());

        let resumed = runtime.begin_durable_gc_with_policy().unwrap();
        session.validate().unwrap();
        drop(session);
        runtime.set_durable_gc_pending(false).unwrap();
        drop(resumed);
        let _user = runtime.begin_user_transaction_region().unwrap();
    }

    #[test]
    fn capture_session_rejects_foreign_permit_and_multiple_store_owners() {
        let runtime = super::TransactionRegionRuntime::default();
        let foreign = super::TransactionRegionRuntime::default();
        let _store = runtime.attach_store();
        let _foreign_store = foreign.attach_store();
        let admission = runtime.begin_durable_gc_with_policy().unwrap();
        let foreign_admission = foreign.begin_durable_gc_with_policy().unwrap();
        runtime.set_durable_gc_pending(true).unwrap();
        assert!(
            runtime
                .begin_capture_session(foreign_admission.permit())
                .is_err()
        );
        let second_store = runtime.attach_store();
        assert!(runtime.begin_capture_session(admission.permit()).is_err());
        drop(second_store);
        let session = runtime.begin_capture_session(admission.permit()).unwrap();
        let second_store = runtime.attach_store();
        assert!(session.validate().is_err());
        drop(second_store);
        session.validate().unwrap();
    }

    #[test]
    fn preparation_observation_requires_the_same_retained_pin_that_blocks_retirement() {
        let runtime = super::TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store();
        assert!(runtime.gc_preparation_authority().is_err());
        let gc = runtime.begin_persistent_gc().unwrap();
        runtime.set_durable_gc_pending(true).unwrap();
        assert!(runtime.gc_preparation_authority().is_err());
        let key = super::SourceKey {
            incarnation_high: 1,
            incarnation_low: 2,
            region: 0,
            chunk: 10,
            span_blocks: 1,
            generation: 7,
        };
        for phase in [
            super::RetainedGcAdmission::ExclusiveTrace,
            super::RetainedGcAdmission::OpenTrace,
        ] {
            runtime.set_retained_gc_admission(phase).unwrap();
            assert!(runtime.gc_preparation_authority().is_ok());
            assert!(runtime.begin_source_retirement(key, &gc).is_err());
        }
        runtime
            .set_retained_gc_admission(super::RetainedGcAdmission::Finalized)
            .unwrap();
        assert!(runtime.gc_preparation_authority().is_err());
        runtime
            .begin_source_retirement(key, &gc)
            .unwrap()
            .finish_rejected()
            .unwrap();
        runtime.set_durable_gc_pending(false).unwrap();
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
    fn recovered_version_floors_survive_absence_and_do_not_regress() {
        let runtime = TransactionRegionRuntime::default();
        let dead = ObjectId { object_index: 41 };
        runtime
            .observe_recovered_object_versions([(dead, 19), (dead, 3)])
            .unwrap();
        assert!(
            runtime
                .persistent_object_directory_entry(dead)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            runtime
                .reserve_persistent_object_record_versions([dead])
                .unwrap()[&dead],
            20
        );
        runtime
            .observe_recovered_object_versions([(dead, 7)])
            .unwrap();
        assert_eq!(
            runtime
                .reserve_persistent_object_record_versions([dead])
                .unwrap()[&dead],
            21
        );
        runtime
            .observe_recovered_object_versions([(dead, u32::MAX)])
            .unwrap();
        assert!(
            runtime
                .reserve_persistent_object_record_versions([dead])
                .is_err()
        );
    }

    #[test]
    fn gc_collected_metadata_forgetting_requires_admission_and_preserves_other_floors() {
        let runtime = TransactionRegionRuntime::default();
        let _store = runtime.attach_store_for_test();
        let dead = ObjectId { object_index: 8 };
        let live = ObjectId { object_index: 9 };
        let burned = ObjectId { object_index: 50 };
        runtime
            .observe_persistent_object_allocation_frontier(100)
            .unwrap();
        runtime
            .install_persistent_object_directory_entries([entry(8, 7, 20), entry(9, 4, 30)])
            .unwrap();
        runtime
            .observe_recovered_object_versions([(burned, 19)])
            .unwrap();
        runtime
            .reserve_persistent_object_record_versions([live])
            .unwrap();
        {
            let mut authority = runtime.lock_authority().unwrap();
            authority.set_granule_version(GranuleId::Object { object_id: dead }, 3);
            authority.set_granule_version(GranuleId::Object { object_id: live }, 5);
            authority.set_granule_version(
                GranuleId::TMemorySize {
                    instance: None,
                    memory_index: 0,
                },
                2,
            );
        }
        let permit = runtime.begin_durable_gc_for_test().unwrap();
        assert!(
            runtime
                .forget_gc_collected_persistent_object(&permit, dead, 100)
                .is_err()
        );
        runtime.set_durable_gc_pending(true).unwrap();
        let foreign = TransactionRegionRuntime::default();
        let _foreign_store = foreign.attach_store_for_test();
        let foreign_permit = foreign.begin_durable_gc_for_test().unwrap();
        assert!(
            runtime
                .forget_gc_collected_persistent_object(&foreign_permit, dead, 100)
                .is_err()
        );
        assert!(
            runtime
                .forget_gc_collected_persistent_object(&permit, dead, 8)
                .is_err()
        );
        assert_eq!(
            runtime
                .retained_metadata_counts_for_test()
                .unwrap()
                .object_versions,
            3
        );
        runtime
            .forget_gc_collected_persistent_object(&permit, dead, 100)
            .unwrap();
        // Retrying an already-collected ID is harmless and never creates a key.
        runtime
            .forget_gc_collected_persistent_object(&permit, dead, 100)
            .unwrap();
        let counts = runtime.retained_metadata_counts_for_test().unwrap();
        assert_eq!(counts.directory_entries, 1);
        assert_eq!(counts.object_versions, 2);
        assert_eq!(counts.object_granule_versions, 1);
        assert_eq!(counts.other_granule_versions, 1);
        assert_eq!(counts.next_object_index, 100);
        assert_eq!(runtime.persistent_object_version(dead).unwrap(), None);
        assert_eq!(runtime.persistent_object_version(live).unwrap(), Some(5));
        assert_eq!(runtime.persistent_object_version(burned).unwrap(), Some(19));
        assert_eq!(
            runtime
                .versioned_granule_version(GranuleId::Object { object_id: live })
                .unwrap(),
            5
        );
        // A still-reserved ID cannot be mistaken for a collected one.
        runtime
            .lock_object_directory()
            .unwrap()
            .reservations
            .insert(
                burned,
                PersistentObjectReservation {
                    kind: ObjectKind::Struct,
                    type_layout_id: TypeLayoutId::DEFAULT_STRUCT.get(),
                },
            );
        assert!(
            runtime
                .forget_gc_collected_persistent_object(&permit, burned, 100)
                .is_err()
        );
        assert_eq!(runtime.persistent_object_version(burned).unwrap(), Some(19));
        assert_eq!(
            runtime
                .retained_metadata_counts_for_test()
                .unwrap()
                .directory_reservations,
            1
        );
    }

    #[test]
    fn retained_metadata_counts_distinguish_version_history_from_current_entries() {
        let runtime = TransactionRegionRuntime::default();
        let object = ObjectId { object_index: 8 };
        runtime
            .observe_persistent_object_allocation_frontier(100)
            .unwrap();
        runtime
            .install_persistent_object_directory_entries([entry(8, 7, 20)])
            .unwrap();
        runtime
            .reserve_persistent_object_record_versions([object])
            .unwrap();
        {
            let mut authority = runtime.lock_authority().unwrap();
            authority.set_granule_version(GranuleId::Object { object_id: object }, 3);
            authority.set_granule_version(
                GranuleId::TMemorySize {
                    instance: None,
                    memory_index: 0,
                },
                2,
            );
        }
        let before = runtime.retained_metadata_counts_for_test().unwrap();
        assert_eq!(before.directory_entries, 1);
        assert_eq!(before.directory_reservations, 0);
        assert_eq!(before.object_versions, 1);
        assert_eq!(before.object_granule_versions, 1);
        assert_eq!(before.other_granule_versions, 1);
        assert_eq!(before.next_object_index, 100);
        runtime.remove_collected_persistent_object(object).unwrap();
        let after = runtime.retained_metadata_counts_for_test().unwrap();
        assert_eq!(after.directory_entries, 0);
        assert_eq!(after.object_versions, 1);
        assert_eq!(after.object_granule_versions, 1);
        assert_eq!(after.other_granule_versions, 1);
        assert_eq!(after.next_object_index, 100);
        assert_eq!(
            runtime
                .reserve_persistent_object_record_versions([object])
                .unwrap()[&object],
            9
        );
    }

    #[test]
    fn gc_access_resident_candidates_skip_removed_objects_and_sparse_gaps() {
        let runtime = TransactionRegionRuntime::default();
        runtime
            .observe_persistent_object_allocation_frontier(1_000_000_001)
            .unwrap();
        runtime
            .install_persistent_object_directory_entries([
                entry(1_000_000_000, 9, 30),
                entry(2, 5, 10),
                entry(8, 7, 20),
            ])
            .unwrap();
        let removed = ObjectId { object_index: 8 };
        assert_eq!(
            runtime
                .reserve_persistent_object_record_versions([removed])
                .unwrap()[&removed],
            8
        );
        runtime.remove_collected_persistent_object(removed).unwrap();
        // Repeating removal creates neither a candidate nor a tombstone.
        runtime.remove_collected_persistent_object(removed).unwrap();
        assert!(
            runtime
                .persistent_object_directory_entry(removed)
                .unwrap()
                .is_none()
        );
        assert!(
            runtime
                .persistent_object_directory_metadata(removed)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            runtime
                .reserve_persistent_object_record_versions([removed])
                .unwrap()[&removed],
            9
        );
        let mut after = None;
        let mut found = Vec::new();
        while let Some((id, entry)) = runtime.next_persistent_directory_candidate(after).unwrap() {
            let entry = entry.expect("resident candidate has current metadata");
            let metadata = runtime
                .persistent_object_directory_metadata(id)
                .unwrap()
                .unwrap();
            assert_eq!(metadata.object_id, id);
            assert_eq!(metadata.record_version, entry.record_version);
            found.push((id.object_index, entry.record_version));
            after = Some(id);
        }
        assert_eq!(found, vec![(2, 5), (1_000_000_000, 9)]);
        // Removing current metadata does not rewind the allocation frontier.
        assert_eq!(
            runtime.persistent_object_allocation_frontier().unwrap(),
            1_000_000_001
        );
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
        let scope = super::super::object_table::MappedChunkScope::synthetic(
            original
                .record_source
                .as_ref()
                .unwrap()
                .mapped_source
                .clone(),
            1,
            1,
        );
        let mut cursor = 0;
        // Mere absence of guest activity is not sufficient: require admission.
        assert!(
            table
                .discard_obsolete_chunk_records_step(&mut cursor, 1, &scope)
                .is_err()
        );
        runtime.set_durable_gc_pending(true).unwrap();
        let _admission = runtime.begin_durable_gc_with_policy().unwrap();
        let before = table
            .discard_obsolete_chunk_records_step(&mut cursor, 2, &scope)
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
                .discard_obsolete_chunk_records_step(&mut cursor, 2, &scope)
                .unwrap()
                .referenced,
            1
        );
        table
            .refresh_persistent_object_from_shared_directory(object)
            .unwrap();
        cursor = 0;
        let after = table
            .discard_obsolete_chunk_records_step(&mut cursor, 3, &scope)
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
}

#[cfg(test)]
#[path = "region_runtime/stream_allocator_tests.rs"]
mod stream_allocator_tests;

#[cfg(test)]
impl TransactionRegionRuntime {
    /// Hold host-boundary admission during an observation, passing a probe
    /// which uses the already-held interlock (no nested gc_state lock).
    /// Unlike retirement authority, this creates no intent or token.
    pub(crate) fn with_protection_observation_for_test<T>(
        &self,
        observe: impl FnOnce(&dyn Fn(SourceKey) -> Result<bool>) -> Result<T>,
    ) -> Result<T> {
        let state = self.lock_gc_state()?;
        ensure!(
            !state.gc_active && state.user_commits() == 0 && state.attached_stores == 1,
            "protection observation requires one quiescent Store"
        );
        let probe = |key: SourceKey| {
            key.validate()?;
            match &state.source_leases {
                Some(registry) => registry.span_blocks_retirement_for_test(key),
                None => Ok(false),
            }
        };
        let result = observe(&probe);
        drop(state);
        result
    }
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod direct_chain_admission_tests;
