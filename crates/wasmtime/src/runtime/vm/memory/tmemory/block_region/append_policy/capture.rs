//! Process-local cohort exclusion. No mutex guard is retained across I/O.
//! A borrowed real GC permit keeps runtime admission closed. Exact backing
//! identity, rather than incarnation alone, binds every participant and reader.
use super::*;
use crate::runtime::transaction::persist::{GcPageReader, shared_allocator_lock_for_storage};
use crate::runtime::transaction::{
    PersistentGcCaptureSession, PersistentGcRegionPermit, TransactionRegionRuntime,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

mod byte_access;
mod initialization;
pub(in super::super) use byte_access::ByteAccessStripes;
pub(crate) use initialization::{ControlInitializationExclusion, InitializationReadObservation};

#[derive(Default)]
pub(in super::super) struct CaptureIdentity {
    preparing: AtomicBool,
    pending: AtomicBool,
    writer_enabled: AtomicBool,
    releasing: AtomicBool,
    recovering: AtomicBool,
    live: AtomicU64,
    members: OnceLock<Vec<Arc<PendingBacking>>>,
    session: OnceLock<Arc<PersistentGcCaptureSession>>,
    registration: OnceLock<Arc<super::super::control_reservation::PendingControlRegistration>>,
}

#[derive(Debug, Default)]
pub(in super::super) struct NativeState {
    pub(super) active: u64,
    pub(super) append_leases: u64,
    capture: Option<Arc<CaptureIdentity>>,
}

/// Kept by every native handle, including during initialization before there
/// is an incarnation. Reinitializing an inode cannot escape a live capture.
#[derive(Debug)]
pub(crate) struct NativeExclusion {
    key: StorageCoordinationKey,
    // The two mutexes every commit takes sit on lines of their own, away from
    // the fields every mutation only reads (`fast_active`, `exclusive`, ...).
    state: super::super::arenas::CachePadded<Mutex<NativeState>>,
    operation: OnceLock<Arc<Mutex<()>>>,
    // Shared by independently opened mappings of the same actual backing,
    // including ownerless metadata readers and hard-link aliases.
    mapping_bytes: ByteAccessStripes,
    /// Lines stored to through any mapping of this backing and not yet written
    /// back (see `dirty_lines`).
    dirty: super::super::dirty_lines::ShardedDirtyLines,
    /// Stores through any mapping of this backing; see `ImageStoreStamp`.
    stores: super::super::arenas::StripedCounter,
    /// Allocator changes by trusted operations of every handle.
    journal: super::super::arenas::CachePadded<Mutex<super::super::AllocJournal>>,
    /// Per-arena metadata exclusion (see `block_region::arenas`).
    arenas: Arc<super::super::arenas::ArenaTable>,
    /// Linear-memory record versions per granule, shared by every TMemory
    /// instance over this backing (see `TMemory::prepare_tmemory_undo_record`).
    granule_versions: Arc<super::super::arenas::SharedCounters>,
    /// Per-stream change counters (see `arenas::StreamVersions`).
    stream_versions: super::super::arenas::StreamVersions,
    /// Commit admission against exclusive maintenance.
    commit_gate: Arc<super::super::arenas::CommitGate>,
    /// Mutation guards admitted without the state mutex (see
    /// `begin_mutation`); `NativeState::active` counts the others.
    fast_active: super::super::arenas::StripedCounter,
    /// Nonzero while a state guard is held or a capture is installed: new
    /// mutations then take the mutex path. Raised before any check of the
    /// active count, so either the check sees a fast mutation or the mutation
    /// sees the flag.
    // Written whenever the state mutex is taken: a line of its own, away from
    // `key`, which every policy-slot lookup reads.
    exclusive: super::super::arenas::CachePadded<AtomicU64>,
    capture_installed: AtomicBool,
}
struct NativeRegistration {
    live: Weak<NativeExclusion>,
    // Only unresolved preparations retain a strong registry reference. Closing
    // all handles is not authenticated recovery or a power-crash boundary.
    pending: Option<Arc<PendingBacking>>,
}
struct PendingBacking {
    _native: Arc<NativeExclusion>,
    // An actual open mapping/FD prevents inode reuse after unlink. This pin is
    // prepared before installing capture, then transferred on Drop without
    // allocation or I/O. Numeric identity alone is insufficient here.
    _source: Arc<dyn MappedRegionSource>,
}
type NativeRegistry = BTreeMap<StorageCoordinationKey, NativeRegistration>;
static NATIVE: OnceLock<Mutex<NativeRegistry>> = OnceLock::new();
impl NativeExclusion {
    pub(crate) fn shared(key: StorageCoordinationKey) -> Result<Arc<Self>> {
        let mut registry = NATIVE
            .get_or_init(|| Mutex::new(BTreeMap::new()))
            .lock()
            .map_err(|_| crate::format_err!("native exclusion registry poisoned"))?;
        if let Some(existing) = registry.get(&key).and_then(|entry| entry.live.upgrade()) {
            return Ok(existing);
        }
        let state = Arc::new(Self {
            key: key.clone(),
            state: super::super::arenas::CachePadded(Mutex::new(NativeState::default())),
            operation: OnceLock::new(),
            mapping_bytes: ByteAccessStripes::default(),
            dirty: Default::default(),
            stores: Default::default(),
            journal: super::super::arenas::CachePadded(Mutex::new(Default::default())),
            arenas: Arc::new(Default::default()),
            granule_versions: Arc::new(Default::default()),
            stream_versions: Default::default(),
            commit_gate: Default::default(),
            fast_active: Default::default(),
            exclusive: super::super::arenas::CachePadded(AtomicU64::new(0)),
            capture_installed: AtomicBool::new(false),
        });
        registry.insert(
            key,
            NativeRegistration {
                live: Arc::downgrade(&state),
                pending: None,
            },
        );
        Ok(state)
    }
    /// The end of the block-table area, which dirty-line tracking cuts finer.
    pub(in super::super) fn set_dirty_fine_limit(&self, limit: usize) -> Result<()> {
        self.dirty.set_fine_limit(limit)
    }
    pub(in super::super) fn mark_dirty(&self, offset: usize, len: usize) -> Result<()> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_dirty_mark");
        self.dirty.mark(offset, len)
    }

    /// A new store (not a re-mark after a failed flush): dirty and counted.
    /// Call after the bytes are in the mapping, so a concurrent flush that
    /// misses the record leaves it for the next flush.
    pub(in super::super) fn record_store(&self, offset: usize, len: usize) -> Result<()> {
        self.mark_dirty(offset, len)?;
        self.count_store();
        Ok(())
    }
    /// Count a store without marking it dirty: a store that never needs a
    /// write-back (`FileBackedMapping::record_rebuildable_store`).
    pub(in super::super) fn count_store(&self) {
        self.stores.increment(super::super::arenas::StripedCounter::stripe());
    }
    pub(in super::super) fn count_layout_change(&self) {
        self.stores.increment(super::super::arenas::StripedCounter::stripe());
    }
    pub(crate) fn granule_versions(&self) -> Arc<super::super::arenas::SharedCounters> {
        self.granule_versions.clone()
    }
    pub(crate) fn stream_versions(&self) -> &super::super::arenas::StreamVersions {
        &self.stream_versions
    }
    pub(crate) fn commit_gate(&self) -> &Arc<super::super::arenas::CommitGate> {
        &self.commit_gate
    }
    pub(in super::super) fn arenas(&self) -> Arc<super::super::arenas::ArenaTable> {
        self.arenas.clone()
    }
    pub(in super::super) fn journal(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, super::super::AllocJournal>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_journal");
        self.journal
            .lock()
            .map_err(|_| crate::format_err!("allocation journal poisoned"))
    }
    pub(in super::super) fn store_count(&self) -> u64 {
        self.stores.sum()
    }
    /// Remove and return the dirty lines of `offset..offset + len`.
    pub(in super::super) fn take_dirty(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<super::super::dirty_lines::TakenLines> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_dirty_take");
        self.dirty.take(offset, len)
    }
    /// The lines of `offset..offset + len` a DAX flush on this thread must
    /// write back itself: the dirty ones, removed and kept in flight until
    /// this thread's next fence, and the ones another thread took and has not
    /// fenced (`dirty_lines`, "Whose write-back a clean line may rely on").
    pub(in super::super) fn take_dirty_for_write_back(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<super::super::dirty_lines::TakenLines> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_dirty_take");
        self.dirty.take_for_write_back(offset, len)
    }
    /// Byte-access exclusion is separate from admission and operation locks.
    /// Acquire it before a mapping's pointer lock, and retain both for the
    /// complete slice callback or copy. No admission mutex is held while waiting.
    /// Striped by address (`ByteAccessStripes`): only accesses of a common
    /// stripe exclude each other, and reads, or cell accesses, share one.
    pub(in super::super) fn mapping_bytes(&self) -> &ByteAccessStripes {
        &self.mapping_bytes
    }
    /// Identity value only. This coordinator Arc is not a backing lifetime
    /// pin; the mapping caller must keep its actual private File alive.
    #[cfg(unix)]
    pub(in super::super) fn file_coordination_key(&self) -> &StorageCoordinationKey {
        &self.key
    }
    /// The state mutex with fast admission closed: required to read
    /// `active_total` or to change `capture`.
    fn lock(&self) -> Result<NativeStateGuard<'_>> {
        self.lock_with(true)
    }
    /// The state mutex alone, for bookkeeping that neither reads the active
    /// count nor changes capture (mutex-path mutations, append leases).
    /// Closing fast admission here would push every concurrent mutation onto
    /// the mutex, whose holders would close it again.
    fn lock_plain(&self) -> Result<NativeStateGuard<'_>> {
        self.lock_with(false)
    }
    fn lock_with(&self, exclusive: bool) -> Result<NativeStateGuard<'_>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new("w_native_state");
        // Raise the flag before taking the mutex: from here on, new
        // mutations take the mutex path, and `active_total` sees every fast
        // one that started before.
        if exclusive {
            self.exclusive.fetch_add(1, Ordering::SeqCst);
        }
        match self.state.lock() {
            Ok(state) => Ok(NativeStateGuard {
                native: self,
                state: Some(state),
                exclusive,
            }),
            Err(_) => {
                if exclusive {
                    self.exclusive.fetch_sub(1, Ordering::SeqCst);
                }
                Err(crate::format_err!("native exclusion poisoned"))
            }
        }
    }
    /// Execution-owner check, cached per thread while no claim publishes new
    /// owners (see `owner_epoch`). The uncached check takes the process-wide
    /// owner registry.
    fn check_owner_cached(
        self: &Arc<Self>,
        requested_owner: &Option<Arc<StorageExecutionOwner>>,
    ) -> Result<()> {
        type Entry = (Weak<NativeExclusion>, Option<Weak<StorageExecutionOwner>>, u64);
        std::thread_local! {
            static CHECKED: core::cell::RefCell<Vec<Entry>> = const { core::cell::RefCell::new(Vec::new()) };
        }
        let epoch = crate::runtime::vm::block_region::owner_epoch();
        let matches = |(native, owner, at): &Entry| {
            *at == epoch
                && core::ptr::eq(native.as_ptr(), Arc::as_ptr(self))
                && match (owner, requested_owner) {
                    (None, None) => true,
                    (Some(owner), Some(requested)) => core::ptr::eq(owner.as_ptr(), Arc::as_ptr(requested)),
                    _ => false,
                }
        };
        if CHECKED.with(|checked| checked.borrow().iter().any(matches)) {
            return Ok(());
        }
        check_storage_execution_owner(&self.key, requested_owner.as_ref())?;
        // Held weak references keep both addresses from being reused.
        CHECKED.with(|checked| {
            let mut checked = checked.borrow_mut();
            checked.retain(|(native, _, at)| *at == epoch && native.strong_count() > 0);
            if checked.len() >= 32 {
                checked.clear();
            }
            checked.push((
                Arc::downgrade(self),
                requested_owner.as_ref().map(Arc::downgrade),
                epoch,
            ));
        });
        Ok(())
    }
    pub(super) fn check_unclaimed(&self) -> Result<NativeStateGuard<'_>> {
        let state = self.lock_plain()?;
        ensure!(
            state.capture.is_none(),
            "native storage is excluded by a capture or pending preparation"
        );
        Ok(state)
    }
    /// `check_unclaimed` with fast admission closed, for callers that read
    /// `active_total`.
    pub(super) fn check_unclaimed_exclusive(&self) -> Result<NativeStateGuard<'_>> {
        let state = self.lock()?;
        ensure!(
            state.capture.is_none(),
            "native storage is excluded by a capture or pending preparation"
        );
        Ok(state)
    }
    pub(in super::super) fn begin_mutation(
        self: &Arc<Self>,
        requested_owner: &Option<Arc<StorageExecutionOwner>>,
    ) -> Result<NativeMutationGuard> {
        self.begin_mutation_inner(None, requested_owner)
    }
    /// `begin_mutation` for a handle holding its own `NativeHandleRef`: the
    /// fast guard then retains only that per-handle reference.
    pub(in super::super) fn begin_mutation_with_handle(
        self: &Arc<Self>,
        handle: &Arc<NativeHandleRef>,
        requested_owner: &Option<Arc<StorageExecutionOwner>>,
    ) -> Result<NativeMutationGuard> {
        debug_assert!(Arc::ptr_eq(&handle.0, self));
        self.begin_mutation_inner(Some(handle), requested_owner)
    }
    fn begin_mutation_inner(
        self: &Arc<Self>,
        handle: Option<&Arc<NativeHandleRef>>,
        requested_owner: &Option<Arc<StorageExecutionOwner>>,
    ) -> Result<NativeMutationGuard> {
        // Fast path: count on this thread's stripe, then look for exclusion.
        // The guard keeps the backing alive through the handle's own
        // reference when there is one, and does not retain the owner (the
        // handle does): shared reference counts bounce between workers.
        let stripe = super::super::arenas::StripedCounter::stripe();
        self.fast_active.increment(stripe);
        if self.exclusive.load(Ordering::SeqCst) == 0
            && !self.capture_installed.load(Ordering::SeqCst)
        {
            if let Err(error) = self.check_owner_cached(requested_owner) {
                self.fast_active.decrement(stripe);
                return Err(error);
            }
            return Ok(NativeMutationGuard {
                native: match handle {
                    Some(handle) => GuardNative::Handle(handle.clone()),
                    None => GuardNative::Shared(self.clone()),
                },
                _owner: None,
                preparation: None,
                fast_stripe: Some(stripe),
            });
        }
        self.fast_active.decrement(stripe);
        let mut state = self.check_unclaimed()?;
        check_storage_execution_owner(&self.key, requested_owner.as_ref())?;
        state.active = state
            .active
            .checked_add(1)
            .context("native mutation counter overflow")?;
        Ok(NativeMutationGuard {
            native: GuardNative::Shared(self.clone()),
            _owner: requested_owner.clone(),
            preparation: None,
            fast_stripe: None,
        })
    }
    /// Optional cache maintenance must not turn a captured read into an error.
    /// Ownership and poison remain errors even when a capture is active. The
    /// active count excludes capture until the callback and its byte locks end;
    /// the admission mutex is never held while running the callback.
    pub(in super::super) fn try_with_mutation<T>(
        self: &Arc<Self>,
        requested_owner: &Option<Arc<StorageExecutionOwner>>,
        callback: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        let mut state = self.lock()?;
        check_storage_execution_owner(&self.key, requested_owner.as_ref())?;
        if state.capture.is_some() {
            return Ok(None);
        }
        state.active = state
            .active
            .checked_add(1)
            .context("native mutation counter overflow")?;
        let _mutation = NativeMutationGuard {
            native: GuardNative::Shared(self.clone()),
            _owner: requested_owner.clone(),
            preparation: None,
            fast_stripe: None,
        };
        drop(state);
        callback().map(Some)
    }
    pub(in super::super) fn begin_preparation_mutation(
        self: &Arc<Self>,
        requested_owner: &Option<Arc<StorageExecutionOwner>>,
        grant: &Arc<CaptureIdentity>,
    ) -> Result<NativeMutationGuard> {
        grant
            .session
            .get()
            .context("preparation lacks runtime session")?
            .validate()?;
        let mut state = self.lock()?;
        ensure!(
            state
                .capture
                .as_ref()
                .is_some_and(|id| Arc::ptr_eq(id, grant))
                && grant.writer_enabled.load(Ordering::Acquire),
            "preparation writer grant revoked"
        );
        check_storage_execution_owner(&self.key, requested_owner.as_ref())?;
        let active = state
            .active
            .checked_add(1)
            .context("native mutation counter overflow")?;
        grant.retain_live()?;
        state.active = active;
        Ok(NativeMutationGuard {
            native: GuardNative::Shared(self.clone()),
            _owner: requested_owner.clone(),
            preparation: Some(grant.clone()),
            fast_stripe: None,
        })
    }
    pub(in super::super) fn begin_owner_claim(&self) -> Result<NativeOwnershipClaimGuard<'_>> {
        let state = self.check_unclaimed_exclusive()?;
        ensure!(
            state.active_total() == 0 && state.append_leases == 0,
            "native mutation or append lease is in flight during owner claim"
        );
        Ok(NativeOwnershipClaimGuard { _state: state })
    }
    pub(in super::super) fn operation_lock(&self) -> Result<Arc<Mutex<()>>> {
        let canonical = shared_allocator_lock_for_storage(self.key.clone(), None)?;
        let retained = self.operation.get_or_init(|| canonical.clone());
        ensure!(
            Arc::ptr_eq(retained, &canonical),
            "native operation lock identity changed"
        );
        Ok(retained.clone())
    }
    pub(super) fn release_append_lease(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.append_leases = state
            .append_leases
            .checked_sub(1)
            .expect("native append lease released twice");
    }
}

pub(in super::super) struct NativeOwnershipClaimGuard<'a> {
    _state: NativeStateGuard<'a>,
}

/// The state mutex held, with fast admission closed (see `NativeExclusion::lock`).
pub(in super::super) struct NativeStateGuard<'a> {
    native: &'a NativeExclusion,
    state: Option<std::sync::MutexGuard<'a, NativeState>>,
    exclusive: bool,
}
impl NativeStateGuard<'_> {
    /// Every admitted mutation: mutex-path ones plus fast ones.
    pub(in super::super) fn active_total(&self) -> u64 {
        debug_assert!(self.exclusive, "active count read without closing fast admission");
        self.active + self.native.fast_active.sum()
    }
}
impl core::ops::Deref for NativeStateGuard<'_> {
    type Target = NativeState;
    fn deref(&self) -> &NativeState {
        self.state.as_ref().unwrap()
    }
}
impl core::ops::DerefMut for NativeStateGuard<'_> {
    fn deref_mut(&mut self) -> &mut NativeState {
        self.state.as_mut().unwrap()
    }
}
impl Drop for NativeStateGuard<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            if self.exclusive {
                // Publish capture before reopening fast admission.
                self.native
                    .capture_installed
                    .store(state.capture.is_some(), Ordering::SeqCst);
            }
            drop(state);
        }
        if self.exclusive {
            self.native.exclusive.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Private construction; a whole native operation retains its count through
/// nested writes, flushes and fences. Drop performs no I/O or allocation.
#[derive(Debug)]
pub(crate) struct NativeMutationGuard {
    native: GuardNative,
    _owner: Option<Arc<StorageExecutionOwner>>,
    preparation: Option<Arc<CaptureIdentity>>,
    /// Admitted on this stripe without the mutex.
    fast_stripe: Option<usize>,
}
/// A handle's own strong reference to its backing's exclusion. Fast mutation
/// guards clone this per-handle Arc, whose count stays in that worker's
/// cache, instead of the backing's Arc shared by every worker.
#[derive(Debug)]
pub(crate) struct NativeHandleRef(Arc<NativeExclusion>);
impl NativeHandleRef {
    pub(crate) fn new(native: &Arc<NativeExclusion>) -> Self {
        Self(native.clone())
    }
}

#[derive(Debug)]
enum GuardNative {
    Shared(Arc<NativeExclusion>),
    Handle(Arc<NativeHandleRef>),
}
impl GuardNative {
    fn get(&self) -> &Arc<NativeExclusion> {
        match self {
            Self::Shared(native) => native,
            Self::Handle(handle) => &handle.0,
        }
    }
}

impl Drop for NativeMutationGuard {
    fn drop(&mut self) {
        if let Some(stripe) = self.fast_stripe {
            self.native.get().fast_active.decrement(stripe);
            return;
        }
        let mut state = self.native.get().state.lock().unwrap_or_else(|e| e.into_inner());
        state.active = state
            .active
            .checked_sub(1)
            .expect("native mutation guard released twice");
        drop(state);
        if let Some(identity) = &self.preparation {
            identity.release_live();
        }
    }
}

struct Participant {
    scope: ControlScope,
    revision: AppendPolicyRevision,
    slot: Arc<AppendPolicySlot>,
    operation: Arc<Mutex<()>>,
    block_size: usize,
    blocks: usize,
    // Keep the actual file/mapping alive even if the caller drops its reader
    // and native handles. An inode identity must not be recycled mid-capture.
    pending_pin: Arc<PendingBacking>,
    primary_bound: AtomicBool,
}

#[cfg(all(test, unix, feature = "transaction-address-offset"))]
mod forward_cell_admission_tests {
    use super::*;

    #[test]
    fn captured_cell_hint_skips_but_wrong_owner_still_errors() -> Result<()> {
        const CELL: usize = 8;
        let mapping = FileBackedMapping::new_temp(4096)?;
        let owner = Arc::new(StorageExecutionOwner::new());
        owner.claim(vec![mapping.backing_lifetime_pin()?])?;
        mapping.store_rebuildable_forward_cell_with_owner(CELL, 1, &owner)?;
        let native = &mapping.inner.native_exclusion;
        native.lock()?.capture = Some(Arc::new(CaptureIdentity::default()));
        assert!(!mapping.try_replace_rebuildable_forward_cell_with_owner(CELL, 1, 2, &owner)?);
        let foreign = Arc::new(StorageExecutionOwner::new());
        assert!(
            mapping
                .try_replace_rebuildable_forward_cell_with_owner(CELL, 1, 2, &foreign)
                .is_err()
        );
        // The callback must not run during capture, even without byte access.
        assert_eq!(
            native.try_with_mutation(&Some(owner.clone()), || -> Result<()> {
                panic!("captured optional mutation invoked its callback")
            })?,
            None
        );
        assert_eq!(mapping.read(CELL, 8)?, 1u64.to_le_bytes());
        assert_eq!(native.lock()?.active_total(), 0);
        native.lock()?.capture = None;
        assert!(mapping.try_replace_rebuildable_forward_cell_with_owner(CELL, 1, 2, &owner)?);
        Ok(())
    }

    #[test]
    fn optional_mutation_releases_admission_mutex_and_unwinds_active_count() -> Result<()> {
        let mapping = FileBackedMapping::new_temp(4096)?;
        let owner = Arc::new(StorageExecutionOwner::new());
        owner.claim(vec![mapping.backing_lifetime_pin()?])?;
        let native = &mapping.inner.native_exclusion;
        let result = native.try_with_mutation(&Some(owner.clone()), || -> Result<()> {
            assert_eq!(native.lock()?.active_total(), 1);
            assert!(native.begin_owner_claim().is_err());
            bail!("callback failure")
        });
        assert!(result.unwrap_err().to_string().contains("callback failure"));
        assert_eq!(native.lock()?.active_total(), 0);
        assert_eq!(native.try_with_mutation(&Some(owner), || Ok(7))?, Some(7));
        assert_eq!(native.lock()?.active_total(), 0);
        Ok(())
    }

    #[test]
    fn optional_mutation_propagates_admission_poison() -> Result<()> {
        let mapping = FileBackedMapping::new_temp(4096)?;
        let owner = Arc::new(StorageExecutionOwner::new());
        owner.claim(vec![mapping.backing_lifetime_pin()?])?;
        let native = mapping.inner.native_exclusion.clone();
        let _ = std::thread::spawn(move || {
            let _guard = native.state.lock().unwrap();
            panic!("poison optional native admission");
        })
        .join();
        let error = mapping
            .try_replace_rebuildable_forward_cell_with_owner(8, 1, 2, &owner)
            .unwrap_err();
        assert!(error.to_string().contains("native exclusion poisoned"));
        Ok(())
    }
}

/// Capturing is not permission to publish application records or trim storage.
/// Reservation code must additionally validate its exact planned extents and
/// offsets. After first preparation, dropping this object leaves all backing
/// exclusions pending until a separate authenticated recovery protocol resolves
/// them. Refresh, permit drop and a new alias never clear that state.
pub(crate) struct CaptureBarrier<'gc> {
    participants: Vec<Participant>,
    identity: Arc<CaptureIdentity>,
    runtime: TransactionRegionRuntime,
    _permit: Option<&'gc PersistentGcRegionPermit>,
    armed: bool,
    pending_recovery: Option<Arc<super::super::control_reservation::PendingControlRegistration>>,
}

/// Evidence for reusing observations only while this exact capture remains
/// read-only. This is neither a durable receipt nor permission to publish.
#[derive(Debug)]
pub(crate) struct CaptureReadObservation {
    identity: Arc<CaptureIdentity>,
}
impl CaptureReadObservation {
    /// Both owned observations must name this exact capture. The live reader,
    /// admission, and backing checks are shared only within this invocation;
    /// success is neither cached nor a capability that can escape the call.
    pub(crate) fn validate_pair(
        &self,
        other: &Self,
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
    ) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.identity, &barrier.identity)
                && Arc::ptr_eq(&other.identity, &barrier.identity),
            "read observation belongs to another capture"
        );
        barrier.validate_read_only(reader)
    }

    pub(crate) fn validate(
        &self,
        barrier: &CaptureBarrier<'_>,
        reader: &GcPageReader,
    ) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.identity, &barrier.identity),
            "read observation belongs to another capture"
        );
        barrier.validate_read_only(reader)
    }
}
impl core::fmt::Debug for CaptureBarrier<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CaptureBarrier")
            .field("regions", &self.participants.len())
            .finish_non_exhaustive()
    }
}
impl<'gc> CaptureBarrier<'gc> {
    pub(crate) fn acquire(
        runtime: &TransactionRegionRuntime,
        permit: &'gc PersistentGcRegionPermit,
        reader: &GcPageReader,
    ) -> Result<Self> {
        runtime.validate_capture_admission(permit)?;
        let requested_owner = runtime.storage_execution_owner()?;
        let count = reader.region_count()?;
        ensure!(count > 0, "capture requires a mapped storage cohort");
        let mut participants = Vec::with_capacity(count as usize);
        let mut backing_keys = BTreeSet::new();
        for region in 0..count {
            let (scope, key, block_size, blocks, source) =
                reader.with_region_view(region, |view| {
                    let inc = view.storage_incarnation()?;
                    let source = view
                        .mapped_region_source()
                        .context("capture requires authenticated mapped storage")?;
                    Ok((
                        ControlScope {
                            incarnation_high: inc.high,
                            incarnation_low: inc.low,
                            region,
                        },
                        source.storage_coordination_key()?,
                        view.block_size(),
                        view.num_blocks(),
                        source,
                    ))
                })?;
            ensure!(
                backing_keys.insert(key.clone()),
                "capture cohort repeats a physical backing"
            );
            let slot = AppendPolicySlot::shared(
                key,
                StorageIncarnation {
                    high: scope.incarnation_high,
                    low: scope.incarnation_low,
                },
            )?;
            let operation = slot.native.operation_lock()?;
            let pending_pin = Arc::new(PendingBacking {
                _native: slot.native.clone(),
                _source: source,
            });
            participants.push(Participant {
                scope,
                revision: AppendPolicyRevision::default(),
                slot,
                operation,
                block_size,
                blocks,
                pending_pin,
                primary_bound: AtomicBool::new(false),
            });
        }
        // Same canonical operation Arcs as existing publishers. Take all of
        // them in backing-key order, then only cell locks; no I/O below.
        let mut order: Vec<_> = (0..participants.len()).collect();
        let cohort: Vec<_> = participants
            .iter()
            .map(|p| (p.slot.backing.clone(), p.scope))
            .collect();
        order.sort_by(|a, b| {
            participants[*a]
                .slot
                .backing
                .cmp(&participants[*b].slot.backing)
        });
        let operations: Vec<_> = order
            .iter()
            .map(|i| participants[*i].operation.clone())
            .collect();
        for (i, operation) in operations.iter().enumerate() {
            ensure!(
                operations[..i]
                    .iter()
                    .all(|old| !Arc::ptr_eq(old, operation)),
                "capture cohort repeats an operation lock across distinct backings"
            );
        }
        let mut operation_guards = Vec::with_capacity(operations.len());
        for op in &operations {
            operation_guards.push(
                op.lock()
                    .map_err(|_| crate::format_err!("capture operation lock poisoned"))?,
            );
        }
        let mut slots = Vec::with_capacity(participants.len());
        for p in &participants {
            slots.push(p.slot.lock()?);
        }
        let mut natives = Vec::with_capacity(participants.len());
        for p in &participants {
            natives.push(p.slot.native.lock()?);
        }
        let selected = slots[0].policy.as_ref().map(|p| p.selected.id());
        for (i, (p, state)) in participants.iter().zip(&slots).enumerate() {
            ensure!(
                !state.recovery_required,
                "capture requires publication recovery first"
            );
            ensure!(
                state.active_writers == 0,
                "live append leases prevent capture"
            );
            ensure!(
                state.scope.is_none_or(|scope| scope == p.scope),
                "capture region binding mismatch"
            );
            ensure!(
                state.policy.as_ref().map(|p| p.selected.id()) == selected,
                "capture cohort selected authority mismatch"
            );
            if let Some(policy) = &state.policy {
                ensure!(
                    policy.selected.contract().regions.len() == participants.len()
                        && policy
                            .selected
                            .contract()
                            .regions
                            .iter()
                            .zip(&participants)
                            .all(|(scope, p)| *scope == p.scope),
                    "capture does not cover complete selected storage cohort"
                );
            }
            if let Some(issuer) = &state.issuer {
                ensure!(
                    issuer.cohort == cohort,
                    "capture does not cover complete shared issuance cohort"
                );
            }
            check_storage_execution_owner(&p.slot.backing, Some(&requested_owner))?;
            ensure!(
                natives[i].active_total() == 0
                    && natives[i].append_leases == 0
                    && natives[i].capture.is_none(),
                "native operation or existing preparation prevents capture"
            );
        }
        let identity = Arc::new(CaptureIdentity::default());
        for (i, state) in slots.iter_mut().enumerate() {
            // No fallible operation remains after the first exclusion install.
            state.scope = Some(participants[i].scope);
            natives[i].capture = Some(identity.clone());
        }
        let revisions: Vec<_> = slots.iter().map(|s| s.revision).collect();
        drop(natives);
        drop(slots);
        drop(operation_guards);
        for (p, revision) in participants.iter_mut().zip(revisions) {
            p.revision = revision;
        }
        let barrier = Self {
            participants,
            identity,
            runtime: runtime.clone(),
            _permit: Some(permit),
            armed: true,
            pending_recovery: None,
        };
        // Recheck mapped identities after exclusion is live. Failure cleanly
        // releases it; a racing native mutation could not cross installation.
        barrier.validate_reader(reader)?;
        Ok(barrier)
    }
    pub(in super::super) fn register_control_plan(
        &self,
        registration: Arc<super::super::control_reservation::PendingControlRegistration>,
    ) -> Result<()> {
        self.validate()?;
        ensure!(
            registration.regions.len() == self.participants.len()
                && registration
                    .regions
                    .iter()
                    .zip(&self.participants)
                    .all(|(r, p)| r.scope == p.scope
                        && r.backing == p.slot.backing
                        && r.revision == p.revision),
            "pending registration differs from capture cohort"
        );
        self.identity
            .registration
            .set(registration)
            .map_err(|_| crate::format_err!("capture already owns an immutable control plan"))
    }
    pub(in super::super) fn note_control_cursor(
        &self,
        hint: super::super::control_reservation::PendingCursorHint,
    ) {
        if let Some(registration) = self.identity.registration.get() {
            registration.note_cursor(hint);
        }
    }
    pub(in super::super) fn validate_control_plan(
        &self,
        plan: &Arc<super::super::control_reservation::ControlCohortPlan>,
    ) -> Result<()> {
        ensure!(
            self.identity
                .registration
                .get()
                .is_some_and(|registered| Arc::ptr_eq(&registered.cohort, plan)),
            "control plan differs from registered immutable attempt"
        );
        Ok(())
    }
    pub(crate) fn scopes(&self) -> impl ExactSizeIterator<Item = ControlScope> + '_ {
        self.participants.iter().map(|p| p.scope)
    }
    fn participant(&self, region: u32) -> Result<&Participant> {
        self.participants
            .get(region as usize)
            .filter(|p| p.scope.region == region)
            .context("capture region missing")
    }
    pub(crate) fn revision(&self, region: u32) -> Result<AppendPolicyRevision> {
        Ok(self.participant(region)?.revision)
    }
    pub(crate) fn validate(&self) -> Result<()> {
        if let Some(permit) = self._permit {
            self.runtime.validate_capture_admission(permit)?;
        } else {
            self.identity
                .session
                .get()
                .context("owned capture lacks runtime session")?
                .validate()?;
        }
        ensure!(
            !self.identity.pending.load(Ordering::Acquire)
                || self.pending_recovery.as_ref().is_some_and(|plan| self
                    .identity
                    .registration
                    .get()
                    .is_some_and(|registered| Arc::ptr_eq(plan, registered))),
            "capture preparation is quarantined"
        );
        for p in &self.participants {
            let state = p.slot.lock()?;
            ensure!(
                !state.recovery_required
                    && state.revision == p.revision
                    && state.scope == Some(p.scope),
                "capture coordinator revision changed"
            );
            let native = p.slot.native.lock()?;
            let owner = self.runtime.storage_execution_owner()?;
            check_storage_execution_owner(&p.slot.backing, Some(&owner))?;
            ensure!(
                native.active_total() == 0
                    && native
                        .capture
                        .as_ref()
                        .is_some_and(|id| Arc::ptr_eq(id, &self.identity)),
                "capture exclusion no longer owns backing"
            );
        }
        Ok(())
    }
    fn validate_view(&self, region: u32, view: &BlockRegionBackendView<'_>) -> Result<()> {
        self.validate()?;
        let p = self.participant(region)?;
        let source = view
            .mapped_region_source()
            .context("capture requires mapped source identity")?;
        let actual = source.storage_coordination_key()?;
        let inc = view.storage_incarnation()?;
        ensure!(
            actual == p.slot.backing
                && inc.high == p.scope.incarnation_high
                && inc.low == p.scope.incarnation_low
                && view.block_size() == p.block_size
                && view.num_blocks() == p.blocks,
            "capture reader backing, incarnation or geometry mismatch"
        );
        Ok(())
    }
    /// Typed optional forgetting deferral. Actual barrier admission is checked
    /// before consulting the same runtime's physical-source registry.
    pub(crate) fn forgetting_has_source_guards(&self) -> Result<bool> {
        self.validate()?;
        Ok(self.runtime.source_lease_usage()?.is_some_and(|usage| {
            usage.live_leases != 0 || usage.live_intents != 0 || usage.quarantined_intents != 0
        }))
    }

    /// Forgetting needs the actual barrier's runtime and an empty physical
    /// source registry; a caller-supplied runtime/snapshot is never authority.
    pub(crate) fn forgetting_runtime_snapshot(
        &self,
    ) -> Result<crate::runtime::transaction::DurableStreamAllocatorSnapshot> {
        self.validate()?;
        if let Some(session) = self.identity.session.get() {
            return session.capture_durable_stream_allocator();
        }
        if let Some(usage) = self.runtime.source_lease_usage()? {
            ensure!(
                usage.live_leases == 0 && usage.live_intents == 0 && usage.quarantined_intents == 0,
                "forgetting requires no source leases or retirement intents"
            );
        }
        self.runtime
            .capture_durable_stream_allocator(self._permit.context("capture lacks GC admission")?)
    }
    pub(crate) fn validate_reader(&self, reader: &GcPageReader) -> Result<()> {
        ensure!(
            reader.region_count()? as usize == self.participants.len(),
            "capture reader cohort size mismatch"
        );
        for p in &self.participants {
            reader.with_region_view(p.scope.region, |view| {
                self.validate_view(p.scope.region, view)
            })?;
        }
        Ok(())
    }
    fn validate_read_only(&self, reader: &GcPageReader) -> Result<()> {
        ensure!(
            !self.identity.preparing.load(Ordering::Acquire)
                && self.identity.registration.get().is_none(),
            "capture read observation invalidated by preparation or control registration"
        );
        self.validate_reader(reader)
    }
    pub(crate) fn read_observation(&self, reader: &GcPageReader) -> Result<CaptureReadObservation> {
        self.validate_read_only(reader)?;
        Ok(CaptureReadObservation {
            identity: self.identity.clone(),
        })
    }
    /// Sibling reservation code owns the exact plan and checks every write
    /// range/generation. This capability only authorizes that code to access
    /// one already-excluded physical scope, never an ordinary append fallback.
    pub(in super::super) fn access(&mut self, region: u32) -> Result<CaptureAccess<'_, 'gc>> {
        self.validate()?;
        self.participant(region)?;
        Ok(CaptureAccess {
            barrier: self,
            region,
        })
    }
}
impl Drop for CaptureBarrier<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.identity.preparing.load(Ordering::Acquire) {
            self.identity.pending.store(true, Ordering::Release);
            // Every entry was installed at handle creation and remains live
            // here. Retaining these Arcs allocates nothing and performs no I/O.
            let mut registry = NATIVE
                .get()
                .expect("capture native registry missing")
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for p in &self.participants {
                let entry = registry
                    .get_mut(&p.slot.backing)
                    .expect("capture native registration missing");
                entry.pending = Some(p.pending_pin.clone());
            }
            return;
        }
        for p in &self.participants {
            let mut native = p
                .slot
                .native
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if native
                .capture
                .as_ref()
                .is_some_and(|id| Arc::ptr_eq(id, &self.identity))
            {
                native.capture = None;
                p.slot.native.capture_installed.store(false, Ordering::SeqCst);
            }
        }
    }
}

pub(crate) struct CaptureAccess<'a, 'gc> {
    barrier: &'a mut CaptureBarrier<'gc>,
    region: u32,
}
impl CaptureAccess<'_, '_> {
    pub(in super::super) fn validate_view(&self, view: &BlockRegionBackendView<'_>) -> Result<()> {
        self.barrier.validate_view(self.region, view)
    }
    pub(in super::super) fn begin_preparation(&self) -> Result<()> {
        self.barrier.validate()?;
        self.barrier
            .identity
            .preparing
            .store(true, Ordering::Release);
        Ok(())
    }
}

impl FileBackedMemoryBlockRegion {
    pub(in super::super) fn write_for_capture(
        &mut self,
        access: &CaptureAccess<'_, '_>,
        offset: usize,
        bytes: &[u8],
    ) -> Result<()> {
        access.validate_view(&self.view())?;
        ensure!(
            offset
                .checked_add(bytes.len())
                .is_some_and(|end| end <= self.mapping.len()),
            "capture write range exceeds mapping"
        );
        access.begin_preparation()?;
        self.mapping.write_bytes(offset, bytes)
    }
    pub(in super::super) fn flush_for_capture(
        &self,
        access: &CaptureAccess<'_, '_>,
        offset: usize,
        len: usize,
    ) -> Result<()> {
        access.validate_view(&self.view())?;
        self.mapping.flush_bytes(offset, len)
    }
    pub(in super::super) fn fence_for_capture(&self, access: &CaptureAccess<'_, '_>) -> Result<()> {
        access.validate_view(&self.view())?;
        self.mapping.fence_data_bytes()
    }
}
impl DaxPmemBlockRegion {
    pub(in super::super) fn write_for_capture(
        &mut self,
        access: &CaptureAccess<'_, '_>,
        offset: usize,
        bytes: &[u8],
    ) -> Result<()> {
        access.validate_view(&self.view())?;
        ensure!(
            offset
                .checked_add(bytes.len())
                .is_some_and(|end| end <= self.mapping.mapping.len()),
            "capture write range exceeds mapping"
        );
        access.begin_preparation()?;
        self.mapping.mapping.write_bytes(offset, bytes)
    }
    pub(in super::super) fn flush_for_capture(
        &self,
        access: &CaptureAccess<'_, '_>,
        offset: usize,
        len: usize,
    ) -> Result<()> {
        access.validate_view(&self.view())?;
        ensure!(
            offset
                .checked_add(len)
                .is_some_and(|end| end <= self.mapping.mapping.len()),
            "capture flush range exceeds mapping"
        );
        // Only lines stored to since their last flush, or taken by another
        // thread that has not fenced, need write-back. A failure re-marks the
        // unflushed lines, as `DaxPmemMapping::flush`.
        let mapping_len = self.mapping.mapping.len();
        let native = &self.mapping.mapping.inner.native_exclusion;
        let dirty = native.take_dirty_for_write_back(offset, len)?;
        for (index, range) in dirty.iter().enumerate() {
            let range_len = range.end.min(mapping_len) - range.start;
            let written = self
                .mapping
                .with_mapped_slice(range.start, range_len, &mut |bytes| {
                    let ptr =
                        NonNull::new(bytes.as_ptr() as *mut u8).unwrap_or_else(NonNull::dangling);
                    self.mapping.persist.flush(ptr, range_len)
                });
            if let Err(error) = written {
                return Err(super::super::remark_unflushed_dirty(
                    native,
                    &dirty[index..],
                    error,
                ));
            }
        }
        Ok(())
    }
    pub(in super::super) fn fence_for_capture(&self, access: &CaptureAccess<'_, '_>) -> Result<()> {
        access.validate_view(&self.view())?;
        self.mapping.persist.fence()
    }
}

impl CaptureIdentity {
    pub(in super::super) fn retain_live(&self) -> Result<()> {
        self.live
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .map_err(|_| crate::format_err!("preparation live token count overflow"))?;
        Ok(())
    }
    fn release_live(&self) {
        assert!(self.live.fetch_sub(1, Ordering::AcqRel) > 0);
        self.release_if_idle();
    }
    fn release_if_idle(&self) {
        if !self.releasing.load(Ordering::Acquire) || self.live.load(Ordering::Acquire) != 0 {
            return;
        }
        if let Some(members) = self.members.get() {
            for member in members {
                let native = &member._native;
                let mut state = native.state.lock().unwrap_or_else(|e| e.into_inner());
                if state
                    .capture
                    .as_ref()
                    .is_some_and(|id| std::ptr::eq(id.as_ref(), self))
                {
                    state.capture = None;
                    native.capture_installed.store(false, Ordering::SeqCst);
                }
            }
        }
    }
}

/// A raw-copy reservation pins the exclusion even between native I/O calls.
#[derive(Debug)]
pub(in super::super) struct PreparationLiveGuard(pub(in super::super) Arc<CaptureIdentity>);
impl Drop for PreparationLiveGuard {
    fn drop(&mut self) {
        self.0.release_live();
    }
}

/// Owned ordinary-GC exclusion. This grants no control publication authority.
#[derive(Debug)]
pub(crate) struct PreparationExclusion {
    barrier: Option<CaptureBarrier<'static>>,
}
impl PreparationExclusion {
    pub(crate) fn acquire(
        ticket: PersistentGcCaptureSession,
        permit: &PersistentGcRegionPermit,
        reader: &GcPageReader,
    ) -> Result<Self> {
        ticket.validate()?;
        let runtime = ticket.runtime().clone();
        let mut borrowed = CaptureBarrier::acquire(&runtime, permit, reader)?;
        borrowed
            .identity
            .members
            .set(
                borrowed
                    .participants
                    .iter()
                    .map(|p| p.pending_pin.clone())
                    .collect(),
            )
            .map_err(|_| crate::format_err!("preparation members already initialized"))?;
        borrowed
            .identity
            .session
            .set(Arc::new(ticket))
            .map_err(|_| crate::format_err!("preparation session already initialized"))?;
        let barrier = CaptureBarrier {
            participants: std::mem::take(&mut borrowed.participants),
            identity: borrowed.identity.clone(),
            runtime,
            _permit: None,
            armed: true,
            pending_recovery: None,
        };
        borrowed.armed = false;
        barrier
            .identity
            .writer_enabled
            .store(true, Ordering::Release);
        Ok(Self {
            barrier: Some(barrier),
        })
    }
    pub(crate) fn validate(&self) -> Result<()> {
        self.barrier
            .as_ref()
            .context("preparation consumed")?
            .validate()
    }
    /// Replace this exact primary writer's active-operation count with an
    /// owned reservation pin. The capture stays continuously installed; only
    /// this guard may be released, and foreign/overlapping mutations refuse.
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(in super::super) fn release_batch_mutation(
        &self,
        mutation: &mut Option<NativeMutationGuard>,
    ) -> Result<PreparationLiveGuard> {
        let barrier = self.barrier.as_ref().context("preparation consumed")?;
        let guard = mutation
            .as_ref()
            .context("direct batch mutation already released")?;
        let grant = guard
            .preparation
            .as_ref()
            .context("direct batch is not a preparation writer")?;
        ensure!(
            Arc::ptr_eq(grant, &barrier.identity)
                && barrier
                    .participants
                    .iter()
                    .any(|p| Arc::ptr_eq(&p.slot.native, guard.native.get())),
            "direct batch belongs to another preparation"
        );
        grant
            .session
            .get()
            .context("preparation lacks runtime session")?
            .validate()?;
        {
            let native = guard.native.get().lock()?;
            ensure!(
                native.active_total() == 1
                    && native
                        .capture
                        .as_ref()
                        .is_some_and(|id| Arc::ptr_eq(id, grant))
                    && grant.writer_enabled.load(Ordering::Acquire)
                    && !grant.releasing.load(Ordering::Acquire),
                "direct batch does not own the sole preparation mutation"
            );
            grant.retain_live()?;
        }
        let pin = PreparationLiveGuard(grant.clone());
        drop(mutation.take());
        // Keep the general zero-active invariant. The owned pin prevents both
        // native-alias admission and premature transfer while the batch lives.
        barrier.validate()?;
        Ok(pin)
    }
    fn bind_mapping(&self, mapping: &FileBackedMapping) -> Result<()> {
        let barrier = self.barrier.as_ref().context("preparation consumed")?;
        barrier.validate()?;
        let key = mapping.storage_coordination_key()?;
        let participant = barrier
            .participants
            .iter()
            .find(|p| p.slot.backing == key)
            .context("preparation writer outside cohort")?;
        let native = participant.slot.native.lock()?;
        ensure!(
            native
                .capture
                .as_ref()
                .is_some_and(|id| Arc::ptr_eq(id, &barrier.identity))
                && barrier.identity.writer_enabled.load(Ordering::Acquire),
            "preparation writer grant revoked"
        );
        ensure!(
            !participant.primary_bound.load(Ordering::Acquire),
            "preparation backing already has a primary writer binding"
        );
        let mut context = mapping
            .preparation_writer
            .lock()
            .map_err(|_| crate::format_err!("preparation writer context poisoned"))?;
        // The native cell serializes duplicate binds and capture transfer.
        // No fallible operation remains after marking this backing as bound.
        participant.primary_bound.store(true, Ordering::Release);
        *context = Some(Arc::downgrade(&barrier.identity));
        Ok(())
    }
    pub(crate) fn bind_primary_file(&self, native: &mut FileBackedMemoryBlockRegion) -> Result<()> {
        self.bind_mapping(&native.mapping)
    }
    pub(crate) fn bind_primary_dax(&self, native: &mut DaxPmemBlockRegion) -> Result<()> {
        self.bind_mapping(&native.mapping.mapping)
    }
    pub(crate) fn into_capture(
        &mut self,
        permit: &PersistentGcRegionPermit,
    ) -> Result<CaptureBarrier<'static>> {
        let barrier = self.barrier.as_ref().context("preparation consumed")?;
        barrier.runtime.validate_capture_admission(permit)?;
        barrier.validate()?;
        let mut slots = Vec::with_capacity(barrier.participants.len());
        for p in &barrier.participants {
            slots.push(p.slot.lock()?);
        }
        let mut natives = Vec::with_capacity(barrier.participants.len());
        for p in &barrier.participants {
            natives.push(p.slot.native.lock()?);
        }
        ensure!(
            barrier.identity.live.load(Ordering::Acquire) == 0,
            "live preparation mutations or copy reservations prevent capture transfer"
        );
        for (p, (slot, native)) in barrier.participants.iter().zip(slots.iter().zip(&natives)) {
            ensure!(
                slot.revision == p.revision
                    && slot.active_writers == 0
                    && !slot.recovery_required
                    && native.active_total() == 0
                    && native
                        .capture
                        .as_ref()
                        .is_some_and(|id| Arc::ptr_eq(id, &barrier.identity)),
                "preparation changed before transfer"
            );
        }
        barrier
            .identity
            .writer_enabled
            .store(false, Ordering::Release);
        drop(natives);
        drop(slots);
        Ok(self.barrier.take().unwrap())
    }
}
impl Drop for PreparationExclusion {
    fn drop(&mut self) {
        if let Some(mut barrier) = self.barrier.take() {
            barrier
                .identity
                .writer_enabled
                .store(false, Ordering::Release);
            barrier.identity.releasing.store(true, Ordering::Release);
            barrier.armed = false;
            barrier.identity.release_if_idle();
        }
    }
}

impl core::fmt::Debug for CaptureIdentity {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CaptureIdentity")
            .field("preparing", &self.preparing)
            .field("pending", &self.pending)
            .field("live", &self.live)
            .finish_non_exhaustive()
    }
}

mod installation;
pub(crate) use installation::PreparedControlInstall;

#[cfg(test)]
mod preparation_tests;

#[cfg(all(test, unix))]
mod read_observation_tests;

mod pending;
pub(crate) use pending::lookup_pending_control_cohort;
