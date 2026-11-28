use super::object_value::{ObjectRead, ObjectReadResult};
#[cfg(test)]
use super::ObjectPayload;
use super::{GlobalSnapshot, GranuleId, ObjectId, TableGranuleSnapshot};
use super::gc_step::GcVisibilityNeed;
use super::home_versions::{SelectedHomeStore, SnapshotPinSource};
use crate::prelude::*;
use alloc::sync::Arc;

// Unit tests also compile the single-version policy to exercise its typed reads
// when MVCC is selected; normal MVCC libraries compile only the MVCC policy.
#[cfg(any(not(feature = "transaction-mvcc"), test))]
mod single_version;

#[cfg(feature = "transaction-mvcc")]
use super::mvcc::visibility as mvcc;

// The public enum mirrors `MULTIVERSION`; the selected type agrees.
const _: () = assert!(
    <SelectedVisibility as Visibility>::MULTIVERSION
        == <SelectedVisibility as Visibility>::KIND.multiversion()
);
// `READ_WITNESSES` replaced the single-version gates of the lock authority.
const _: () = assert!(
    <SelectedVisibility as Visibility>::READ_WITNESSES == !cfg!(feature = "transaction-mvcc")
);

// Variant-only state is zero-sized where the variant is not selected: a
// single-version build keeps no visibility state and no read back-off outside
// the read witnesses.
const _: () = assert!(
    <SelectedVisibility as Visibility>::MULTIVERSION
        || core::mem::size_of::<
            <SelectedVisibility as Visibility>::State<super::SelectedAddressing>,
        >() == 0
);
const _: () = assert!(
    <SelectedVisibility as Visibility>::READ_WITNESSES
        == (core::mem::size_of::<<SelectedVisibility as Visibility>::ReadBackoff>() != 0)
);

/// What only one visibility keeps in the transaction state
/// (`Visibility::State`): a per-variant struct, zero-sized for a visibility
/// that keeps nothing (`SingleVersionState`). The active transaction's lives
/// in the state; a suspended transaction's moves into its workspace.
///
/// Implemented by `SingleVersionState` (`visibility/single_version.rs`) and
/// `MvccState<A>` (`state/mvcc_commit.rs`, the terminal commit in flight);
/// the state's field has type `VisibilityStateOf<K>`. Called by
/// `TransactionState` only: `ensure_active` (every transaction operation),
/// `take_workspace` / `install_workspace` (suspend and resume) and the unwind
/// boundary (`state/unwind.rs`). M01 1.5.
///
/// # Implementing
///
/// Provide a `Default + Debug` struct (zero-sized if the visibility keeps
/// nothing) and name it as the visibility's `State<A>`; implement the four
/// hooks (the terminal-commit check and the workspace move). A zero-sized
/// state is const-asserted below for the visibility that is not selected.
/// Checklist: component manual M01 1.9.2 step 1.
pub(crate) trait VisibilityState: Default + core::fmt::Debug {
    /// A terminal commit that outlives the call that began it is in flight;
    /// the unwind boundary keeps its workspace. Only an MVCC commit does.
    /// Read by `unwind_workspace_is_protected` (`state/unwind.rs`) for the
    /// active state and for each suspended workspace's copy; a `true` answer
    /// keeps that workspace through unwind cleanup so the next commit call can
    /// finish it. `SingleVersionState` returns `false`.
    fn terminal_commit_pending(&self) -> bool;
    /// Refuse a transaction operation while a terminal commit retry is
    /// pending: the last check of `TransactionState::ensure_active`, which
    /// the state's transactional operations run first. MVCC fails with
    /// "MVCC terminal commit retry is pending"; single-version returns `Ok`.
    /// The libcall entry points finish a pending commit before they reach the
    /// state (`CommitDriver::finish_terminal_commit`, from
    /// `ensure_active_transaction`, `transaction_begin` and
    /// `transaction_enter_tfunc`).
    fn ensure_no_terminal_commit(&self) -> Result<()>;
    /// The part a suspended workspace takes with it; Store-level parts stay.
    /// Called by `TransactionState::take_workspace` when the active
    /// transaction is suspended; it leaves `self` as a fresh state for the
    /// next workspace. MVCC moves the terminal commit out (test builds also
    /// the benchmark's); its Store-level counter stays.
    fn take_workspace(&mut self) -> Self;
    /// Install the part a resumed workspace carried, the inverse of
    /// `take_workspace`. Called by `TransactionState::install_workspace` on
    /// resume and when a fresh workspace (`TransactionWorkspace::default`) is
    /// installed; MVCC overwrites its terminal commit slot with the
    /// workspace's.
    fn install_workspace(&mut self, workspace: Self);
}

/// The flag a failed read witness sets on the object table's mutator
/// (`Visibility::READ_WITNESSES`): while set, the record cache is not used
/// until the workspace is reset. `bool` where reads carry witnesses, the
/// zero-sized `NoReadBackoff` (`mvcc/visibility.rs`) where they never do.
///
/// # Implementing
///
/// A visibility whose reads carry witnesses names `bool`; one whose reads
/// never fail a witness names a zero-sized type whose `set` does nothing and
/// whose `is_set` is `false` (`NoReadBackoff`). Checklist: component manual
/// M01 1.9.2 step 1.
///
/// The flag lives in `TableMutatorState` (`state/table_mutator.rs`); the
/// object table's mutator hooks move it into and out of a suspended
/// workspace (`MutatorAddressing::take_read_backoff`,
/// `restore_read_backoff`), and a workspace reset restores `Default`. The
/// offset mode keeps no such cache and never reads it.
pub(crate) trait ReadBackoff: Copy + Default + core::fmt::Debug + Send {
    /// Whether the table mutator's record cache backed off in this
    /// workspace. Read by `TableMutatorState::eligible` before every borrowed
    /// cache read: while `true` the read takes the canonical path. Always
    /// `false` for `NoReadBackoff`.
    fn is_set(self) -> bool;
    /// Back off: called by `TableMutatorState::back_off` when a borrowed
    /// read's witness is missing or fails revalidation
    /// (`validate_object_read_witness`), after the cache entries are cleared.
    /// A no-op for `NoReadBackoff`.
    fn set(&mut self);
}

/// The read back-off of single-version visibility, whose table-mutator
/// reads carry witnesses: `false` until a witness fails, then `true` for the
/// rest of the workspace. Selected as `SingleVersionVisibility::ReadBackoff`
/// (no `transaction-mvcc`); MVCC names the zero-sized `NoReadBackoff`
/// instead. One byte in `TableMutatorState` and each suspended workspace;
/// both hooks are inlined loads and stores.
impl ReadBackoff for bool {
    #[inline(always)]
    fn is_set(self) -> bool {
        self
    }
    #[inline(always)]
    fn set(&mut self) {
        *self = true;
    }
}

/// Compile-selected transaction visibility policy: which version of a granule
/// or object a transactional read returns.
///
/// Single-version visibility returns the current value; MVCC returns the
/// newest version committed at or before the transaction's snapshot. A value
/// of this type is a cheap, cloneable handle to the visibility's shared
/// runtime (one per region runtime, or one per local state): every
/// transaction begins a snapshot from it, every read goes through it, and the
/// home version store and persistent GC ask it about snapshots. The commit
/// side (prepare, certification, publication) is the build's `CommitDriver`
/// (`vm/libcalls.rs`), not a hook of this trait.
///
/// Implemented by `SingleVersionVisibility` (`visibility/single_version.rs`,
/// a unit struct whose reads all call `current`) and `MvccVisibility`
/// (`mvcc/visibility.rs`, an `Arc<MvccRuntime>`); [`SelectedVisibility`]
/// names the build's (`transaction-mvcc`). Callers: `TransactionState` at
/// begin and end (`begin_snapshot`, `finish_snapshot`); the read paths
/// through `VisibilityReadContext` (`state.rs`) and the libcalls' typed
/// reads (`vm/libcalls.rs`, `state/direct_chain_read.rs`); the region's home
/// version store setup (`region_runtime/home_store.rs`); and the persistent
/// GC call (`gc_step.rs` admission, resident cleanup, moving-GC deferral).
/// Contract: a snapshot's reads are repeatable for its lifetime, and a
/// version a registered snapshot can read is not pruned. M01 1.5 to 1.7.
///
/// # Implementing
///
/// Provide the runtime type and its `TransactionVisibilityMode` variant
/// (`KIND`, with the `multiversion` mirror in `components.rs`); the
/// `Snapshot` registration type; the per-transaction `State` (a
/// [`VisibilityState`], zero-sized if the visibility keeps nothing) and the
/// `ReadBackoff` flag type; and, in its own module under `vm/libcalls/`, a
/// `CommitDriver` impl for the type. `MULTIVERSION` and `READ_WITNESSES` are
/// derived from `KIND`; the const asserts in this file pin them and the
/// zero-sized state. Every `read_*` must either call `current` (the live
/// value) or answer from the visibility's own history, and must never call
/// `current` while holding a lock `current` may take. The home-version-store
/// and GC hooks have single-version defaults (no snapshots, full GC barrier);
/// a visibility with snapshots overrides them. Checklist: component manual
/// M01 1.9.2.
pub(crate) trait Visibility: Clone + core::fmt::Debug + Default {
    /// The public `TransactionVisibilityMode` variant this type stands for.
    /// Read by `TransactionBuildComponents::compiled` (`components.rs`), which
    /// reports it and which `validate` compares a requested mode with, and by
    /// the const assert above that pins `MULTIVERSION` to the variant's
    /// `multiversion()` mirror.
    const KIND: super::TransactionVisibilityMode;
    /// Reads resolve through a per-transaction snapshot of retained versions.
    /// Derived from `KIND`; do not override. The build's derived facts read
    /// it: the certification constants (`concurrency/mod.rs`), the version
    /// store facts (`SNAPSHOT_PINS_VERSION_STORE`, `VALIDATED_HOME_READS`,
    /// `version_store.rs`), `RECLAIM_NEEDS_QUIESCENCE` (`gc_step.rs`) and
    /// compatibility rules 1 and 3 (through the mirror). When true, reads of
    /// snapshot-served granules take no read admission from the policy
    /// (`TransactionState::acquire_granule_read`), and the libcalls commit a
    /// published write outside a transaction as its own commit.
    const MULTIVERSION: bool = matches!(Self::KIND, super::TransactionVisibilityMode::Mvcc);
    /// A read outside the granule lock carries an epoch witness of the
    /// shard it read under, which the lock authority revalidates (the
    /// table mutator's borrowed reads). Single-version only: an MVCC read is
    /// served by its snapshot and needs none.
    const READ_WITNESSES: bool = !Self::MULTIVERSION;
    /// One transaction's registration with the visibility, held from begin
    /// to commit or abort (in the state, or in a suspended workspace). `()`
    /// for single-version; MVCC's `SnapshotRegistration` counts the snapshot
    /// in the coordinator so its versions are not pruned. It is consumed by
    /// `finish_snapshot`, never dropped silently.
    type Snapshot: core::fmt::Debug;
    /// What only this visibility keeps for a transaction, in the state and
    /// in each suspended workspace. MVCC keeps the terminal commit that
    /// outlives the call that began it (`MvccState`); single-version keeps
    /// nothing (`SingleVersionState`, zero-sized), so the field costs nothing
    /// there.
    type State<A: super::Addressing>: VisibilityState;
    /// The object table mutator's read back-off (`READ_WITNESSES`): `bool`
    /// for single-version reads, zero-sized `NoReadBackoff` under MVCC. Held
    /// by `TableMutatorState` and by each suspended workspace
    /// (`ReadBackoffOf<K>`); a const assert above checks that it is
    /// non-zero-sized exactly when `READ_WITNESSES` holds.
    type ReadBackoff: ReadBackoff;

    /// Begin a transaction's snapshot: fix what its reads will see.
    ///
    /// Called at transaction begin (`TransactionState::begin`,
    /// `begin_with_region_runtime`), before the transaction id is allocated,
    /// and when a new workspace is entered; if the id allocation fails, the
    /// caller finishes the snapshot. An `Err` refuses the
    /// transaction: MVCC refuses while persistent GC holds its full barrier
    /// (`"persistent GC is active"`) or, on offsets, while recovery is
    /// required. Single-version never fails.
    fn begin_snapshot(&self) -> Result<Self::Snapshot>;
    /// The commit timestamp `snapshot` reads at, copied into the read context
    /// (`VisibilityReadContext`) and passed to every `read_*`. Single-version
    /// returns `BASELINE_TIMESTAMP` (and ignores it in reads); MVCC returns
    /// the visible timestamp captured at begin. Must be stable for the
    /// snapshot's lifetime.
    fn snapshot_timestamp(snapshot: &Self::Snapshot) -> CommitTimestamp;
    /// End `snapshot`, exactly once, when its transaction commits or aborts
    /// (or a failed begin is unwound). MVCC unregisters it, then prunes a few
    /// chains and advances the home version store, ignoring their errors; an
    /// `Err` here is the unregistration's and is combined with the caller's
    /// result. After it returns the visibility may release versions only this
    /// snapshot needed.
    fn finish_snapshot(&self, snapshot: Self::Snapshot) -> Result<()>;

    /// The bytes of the linear-memory granule `granule` (a `GranuleId::TMemory`)
    /// visible at `snapshot`.
    ///
    /// `current` reads the live granule. Single-version always calls it. MVCC
    /// calls it only when the granule has no version chain, and fails with
    /// `"MVCC chain has no visible value"` when a chain exists but holds no
    /// version at `snapshot`. MVCC calls `current` under its domains mutex, so
    /// `current` must not take the MVCC domains lock. The same contract holds
    /// for every `read_*` below. Called through
    /// `VisibilityReadContext::read_memory` (`state.rs`), which passes the
    /// workspace's snapshot timestamp, from the tmemory read path
    /// (`collect_tmemory_snapshot`, `vm/libcalls.rs`) for unstaged granules.
    fn read_memory<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<Vec<u8>>
    where
        F: FnOnce() -> Result<Vec<u8>>;

    /// The size (in pages) of the linear memory `granule` (a
    /// `GranuleId::TMemorySize`) visible at `snapshot`; `current` reads the
    /// live size. Contract as `read_memory`. Called through
    /// `VisibilityReadContext::read_memory_size` from
    /// `snapshot_visible_tmemory_pages` (`vm/libcalls.rs`): the size query and
    /// the bounds check of a tmemory read when the transaction has not staged
    /// a size.
    fn read_memory_size<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<u64>
    where
        F: FnOnce() -> Result<u64>;

    /// The value of the transactional global `granule` (a `GranuleId::TGlobal`)
    /// visible at `snapshot`; `current` reads the live value. Contract as
    /// `read_memory`. Called through `VisibilityReadContext::read_global` by
    /// the global read libcall (`vm/libcalls.rs`) when the transaction has
    /// not staged the global; see `global_version_is_identity` for how a
    /// reference version is turned back into a word.
    fn read_global<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<GlobalSnapshot>
    where
        F: FnOnce() -> Result<GlobalSnapshot>;

    /// Whether `value`, a global version that `read_global` returned or the
    /// transaction staged, names its object by identity instead of holding
    /// a live reference word. The global read materialises such a version
    /// into the object's word itself (the addressing's
    /// `persistent_reference_for_object`, else the object's volatile handle),
    /// so the word names that object by construction and the read does not
    /// resolve it back to an identity to validate it, as it does a stored
    /// word (`vm/libcalls.rs`, `live_transaction_global_snapshot_for_read`).
    /// Single-version versions are always words: `false`. MVCC versions of
    /// object references are identities (`GlobalSnapshot::PersistentObjectRef`),
    /// because snapshots are shared across Stores and a word is one alias of
    /// one Store's storage view.
    #[inline(always)]
    fn global_version_is_identity(value: &GlobalSnapshot) -> bool {
        let _ = value;
        false
    }

    /// The elements of the table granule `granule` (a `GranuleId::TTable`,
    /// 16 elements) visible at `snapshot`; `current` reads the live granule.
    /// Contract as `read_memory`. Called through
    /// `VisibilityReadContext::read_table` by the table get libcalls
    /// (`vm/libcalls.rs`) for a granule the transaction has not staged.
    fn read_table<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<TableGranuleSnapshot>
    where
        F: FnOnce() -> Result<TableGranuleSnapshot>;

    /// The length of the table `granule` (a `GranuleId::TTableSize`) visible
    /// at `snapshot`; `current` reads the live length. Contract as
    /// `read_memory`. Called through `VisibilityReadContext::read_table_size`
    /// from `snapshot_visible_ttable_size` (`vm/libcalls.rs`): the table size
    /// query and the bounds check of a table get.
    fn read_table_size<F>(
        &self,
        snapshot: CommitTimestamp,
        granule: GranuleId,
        current: F,
    ) -> Result<u64>
    where
        F: FnOnce() -> Result<u64>;

    /// The whole payload of `object` visible at `snapshot`; `current` reads
    /// the live payload. `Ok(None)` means the object has no version visible
    /// at `snapshot` (it was born later, or `current` found none); the caller
    /// turns that into "object is not visible at transaction snapshot". MVCC
    /// never falls back to `current` for an object whose chain has no
    /// visible version. Equivalent to `read_object_request` with
    /// `ObjectRead::Payload`, which is the provided body. Test-only: the
    /// canonical read and the offset direct reads use `read_object_request`.
    #[cfg(test)]
    fn read_object<F>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        current: F,
    ) -> Result<Option<ObjectPayload>>
    where
        F: FnOnce() -> Result<Option<ObjectPayload>>,
    {
        self.read_object_request(snapshot, object, ObjectRead::Payload, || {
            Ok(current()?.map(ObjectReadResult::Payload))
        })?
        .map(ObjectReadResult::into_payload)
        .transpose()
    }

    /// One projection of `object` (`request`: the payload, a struct field, an
    /// array element or the array length) visible at `snapshot`; `current`
    /// answers the request from the live object. Called by the canonical
    /// object read (`TransactionState::read_object_request`) and the offset
    /// direct reads.
    /// Under in-place homes MVCC first asks the home version store
    /// (`InPlaceStore::select`): a stored version is decoded and projected, a
    /// version that is the home's calls `current`. `Ok(None)` as for
    /// `read_object`.
    fn read_object_request<F>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        request: ObjectRead,
        current: F,
    ) -> Result<Option<ObjectReadResult>>
    where
        F: FnOnce() -> Result<Option<ObjectReadResult>>;

    /// A snapshot read of an object whose versions are its home record and
    /// the region's home version store only (in-place homes on persistent
    /// offsets: the RAM history holds no version of a persistent payload).
    /// The store's version at `snapshot`, decoded by `image` (the caller's
    /// encoding of a home); else the home, read by `current`; `None` when the
    /// store's chain has no version at `snapshot`. Taken under the lock
    /// in-place registration takes, so a commit's pre-image is registered
    /// before or after the whole read. The caller has checked that the home
    /// record was born at or before `snapshot`. Single-version: `current`.
    fn read_home_version<T>(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        image: impl FnOnce(&[u8]) -> Result<T>,
        current: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        let _ = (snapshot, object, image);
        current().map(Some)
    }

    /// The RAM history's version of `object` at `snapshot`, never the home
    /// version store's: under in-place homes on offsets it holds only the
    /// volatile period before the object's first promotion, which a snapshot
    /// older than the home record reads. Single-version: none.
    fn read_object_history(
        &self,
        snapshot: CommitTimestamp,
        object: ObjectId,
        request: ObjectRead,
    ) -> Result<Option<ObjectReadResult>> {
        let _ = (snapshot, object, request);
        Ok(None)
    }

    // ---- The region's in-place home version store (`version_store.rs`) ----
    //
    // The region runtime calls these only where the build's derived facts
    // say the store and this visibility meet (`SNAPSHOT_PINS_VERSION_STORE`),
    // so the defaults are the single-version answers.

    /// The store's snapshot pin: no snapshot reads below it. `None`: no
    /// snapshot ever reads the store. Called once, when a region runtime
    /// builds its home version store (`RegionHomeVersions::for_selected_scheme`,
    /// `region_runtime/home_store.rs`); the pin goes into the store's
    /// `PinSet`, which keeps every version at or above it. MVCC returns the
    /// coordinator's published horizon, read without the coordinator mutex
    /// (`MvccRuntime::in_place_snapshot_pin`).
    fn home_version_snapshot_pin(&self) -> Option<Arc<dyn SnapshotPinSource>> {
        None
    }

    /// Let snapshot reads, certification and the full rebase see the store's
    /// versions. Called once per runtime, right after the store is built
    /// (`RegionHomeVersions::for_selected_scheme`), which treats an `Err` as
    /// a bug. MVCC keeps the store in a once-cell and fails if one is already
    /// attached; the default ignores the store.
    fn attach_home_version_store(&self, store: Arc<SelectedHomeStore>) -> Result<()> {
        let _ = store;
        Ok(())
    }

    /// After a drain: drop the store's chains that collapsed to their
    /// committed `InHome` entry and that no reader can need again. Without
    /// snapshots nothing reads a collapsed chain, so every one goes; MVCC
    /// keeps those certification or the domains still need. Returns how many
    /// were released; MVCC returns 0 if its lock is poisoned (the chains are
    /// only memory). Called after a successful install drain of the store
    /// (`drain_installs_with`, the install service in `state.rs`) and by the
    /// moving GC's drained-homes check after `VersionStore::advance`
    /// (`state/direct_moving_gc.rs`). `wait` says whether the release may
    /// skip a store shard another thread holds (`SweepWait::SkipBusy`, the
    /// per-transaction drain) or must visit every one (`SweepWait::Every`).
    /// Without snapshots the release is one full pass under write locks,
    /// which only runs after a pin ended, so it ignores `wait`.
    fn release_collapsed_home_chains(
        &self,
        store: &SelectedHomeStore,
        wait: super::home_versions::SweepWait,
    ) -> usize {
        let _ = wait;
        store.release_collapsed_chains()
    }

    // ---- Persistent GC admission (`gc_step.rs`, step 7) ----
    //
    // Single-version visibility admits every GC call with its full barrier
    // (there are no snapshots), so a call never asks these; the defaults
    // are the answers of that barrier.

    /// The stamp of the state a GC cycle's E cut captures: no snapshot at or
    /// after it can reach an object that is garbage at E. Called in every
    /// build when a GC call starts or recovers a cycle's E
    /// (`TransactionState::note_gc_cut`), and by `gc_step_admits` when the
    /// cycle was adopted from storage; the state keeps it as
    /// `gc_snapshot_floor`. MVCC returns its visible timestamp (and records
    /// the oldest open snapshot's age); single-version `BASELINE_TIMESTAMP`.
    fn gc_cut_timestamp(&self) -> Result<CommitTimestamp> {
        Ok(BASELINE_TIMESTAMP)
    }

    /// Whether `need` holds now, for a step of a call under a trace
    /// admission. Called only by `TransactionState::gc_step_admits` while
    /// `gc_call_traced` is set (MVCC; a full-barrier call never asks), with
    /// the step's need at the cycle's floor (`GcStep::need`). `Ok(false)` is
    /// a deferral, not an error: the call stops with the cycle intact. MVCC
    /// counts each deferral and never meets `Quiescent` here.
    fn gc_need_met(&self, need: GcVisibilityNeed) -> Result<bool> {
        let _ = need;
        Ok(true)
    }

    /// Whether the full GC barrier could be taken now: no snapshot is open
    /// and no commit is pending. A step that needs it
    /// ([`GcStep::Quiescent`](super::gc_step::GcStep), such as the offset
    /// moving epoch over in-place homes) defers instead of failing while it
    /// cannot be taken. Called by the moving GC's drained-homes check
    /// (`drained_homes_deferral`, `state/direct_moving_gc.rs`, where
    /// `MOVE_NEEDS_DRAINED_HOMES` holds); `false` defers the move
    /// (`DirectMoveDeferral::Snapshot`). MVCC also answers `false` while a GC
    /// call or trace is active, and fails while publication recovery is
    /// required.
    fn gc_barrier_available(&self) -> Result<bool> {
        Ok(true)
    }

    /// A reclaiming GC step collected `object`: drop whatever history the
    /// visibility still keeps for it. Called in every build by the resident
    /// cleanup of a paged GC cycle (`advance_paged_gc_cycle`, `state.rs`) for
    /// each unmarked object below the birth frontier, after the shared region
    /// (if any) forgot its persistent metadata. MVCC
    /// removes the object's RAM chain and advances and releases its home
    /// version store entries; an `Err` fails the cleanup step.
    fn forget_collected_object(&self, object: ObjectId) -> Result<()> {
        let _ = object;
        Ok(())
    }

    /// Count the slices a GC call ran under a trace admission. Called once
    /// per successful GC call with `gc_call_traced` set, with the report's
    /// `slices` (`state.rs`). MVCC adds them to its step-7 counters
    /// (`MvccGcSnapshotCounters::trace_slices`), ignoring a poisoned lock;
    /// only reporting and tests read the count.
    fn note_gc_trace_slices(&self, slices: u64) {
        let _ = slices;
    }
}

/// A timestamp assigned to an MVCC commit.
pub(crate) type CommitTimestamp = u64;

/// The immutable timestamp assigned to versions that predate MVCC commits.
pub(crate) const BASELINE_TIMESTAMP: CommitTimestamp = 0;

// The build's visibility: MVCC with `transaction-mvcc`, single-version
// otherwise (the default, so no arm is an error).
cfg_select! {
    feature = "transaction-mvcc" => {
        /// The build's visibility: `MvccVisibility`, under the cargo feature
        /// `transaction-mvcc`. The other arm selects `SingleVersionVisibility`
        /// (the default).
        pub(crate) type SelectedVisibility = mvcc::MvccVisibility;
    }
    _ => {
        /// The build's visibility: `SingleVersionVisibility`, the default
        /// (no `transaction-mvcc`). The other arm selects `MvccVisibility`.
        pub(crate) type SelectedVisibility = single_version::SingleVersionVisibility;
    }
}

/// The snapshot registration type of `SelectedVisibility`: `()` for
/// single-version, MVCC's `SnapshotRegistration` with `transaction-mvcc`.
pub(crate) type SelectedVisibilitySnapshot =
    <SelectedVisibility as Visibility>::Snapshot;

/// The visibility state of a transaction state built from bundle `K`.
pub(crate) type VisibilityStateOf<K> = <<K as super::TransactionComponents>::Visibility as Visibility>::State<
    <K as super::TransactionComponents>::Addressing,
>;

/// The read back-off of a transaction state built from bundle `K`.
pub(crate) type ReadBackoffOf<K> =
    <<K as super::TransactionComponents>::Visibility as Visibility>::ReadBackoff;

/// Cloneable facade and copied timestamp for reads in the active workspace.
#[derive(Clone, Debug)]
pub(crate) struct VisibilityReadContext {
    pub(crate) visibility: SelectedVisibility,
    pub(crate) snapshot: CommitTimestamp,
}

#[cfg(test)]
mod tests {
    use super::single_version::SingleVersionVisibility;
    use super::*;
    use crate::runtime::transaction::{
        GlobalSnapshot, GranuleId, ObjectId, ObjectPayload, ObjectValue, TableElementSnapshot,
        TableGranuleSnapshot,
    };

    #[test]
    fn single_version_visibility_passes_all_typed_reads_to_current_state() {
        let visibility = SingleVersionVisibility;
        let granule = GranuleId::TGlobal {
            volatile_owner: None,
            instance: None,
            global_index: 0,
        };
        let table = TableGranuleSnapshot::new(vec![TableElementSnapshot::FuncRef(4)]).unwrap();
        let object = ObjectPayload::Struct(vec![ObjectValue::I32(5)]);

        assert_eq!(
            visibility.read_memory(99, granule, || Ok(vec![1])).unwrap(),
            vec![1]
        );
        assert_eq!(
            visibility.read_memory_size(99, granule, || Ok(2)).unwrap(),
            2
        );
        assert_eq!(
            visibility
                .read_global(99, granule, || Ok(GlobalSnapshot::I32(3)))
                .unwrap(),
            GlobalSnapshot::I32(3)
        );
        assert_eq!(
            visibility
                .read_table(99, granule, || Ok(table.clone()))
                .unwrap(),
            table
        );
        assert_eq!(
            visibility.read_table_size(99, granule, || Ok(4)).unwrap(),
            4
        );
        assert_eq!(
            visibility
                .read_object(99, ObjectId { object_index: 6 }, || Ok(Some(
                    object.clone()
                )))
                .unwrap(),
            Some(object)
        );
        // Single-version global versions are words, which a global read
        // validates (`global_version_is_identity`).
        for value in [GlobalSnapshot::TxnRef(4), GlobalSnapshot::GcRef(4)] {
            assert!(!SingleVersionVisibility::global_version_is_identity(&value));
        }
    }
}
