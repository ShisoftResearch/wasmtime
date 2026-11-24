//! The version store of in-place object homes, as the rest of the runtime
//! sees it.
//!
//! An in-place home is overwritten, so a reader that needs an older version
//! of the object (an MVCC snapshot, the GC marker at E) or a newer one that is
//! not installed yet (Redo) reads it from the version store. The data
//! structure is one `home_versions::HomeVersionStore` for both modes, which
//! the TLA+ model `inplace_version_store` checks. This module names which
//! store a build has and the facts other components read about it, so that
//! shared code branches on constants rather than on combinations of logging
//! and visibility features.
//!
//! The logging scheme selects the store (`LoggingScheme::VersionStore`):
//!
//! | Scheme | Store | `CURRENT_IN_STORE` | `SERVES_SNAPSHOTS` | `SERVES_GC_E_VIEW` | `VALIDATES_CURRENT_READS` |
//! |---|---|---|---|---|---|
//! | Zero | [`NoVersionStore`] | no | no | no | no |
//! | Undo | [`PreImageStore`] | no | yes | yes | yes |
//! | Redo | [`DelayedInstallStore`] | yes | yes | yes | yes |
//!
//! The hooks say what each store does where versions may be released but no
//! Store's durable sink is at hand (a snapshot or GC pin ending, a collected
//! object, a full rebase): pre-images go right away
//! (`DRAINED_AT_FULL_REBASE`, `advance`, `drain_after_gc_unpin`); delayed
//! installs only request the install service. `snapshot_visible` is the
//! store's answer to an MVCC snapshot read. No hook is reached without a
//! store, so Zero takes the defaults.
//!
//! The derived constants at the end combine these facts with the selected
//! visibility. Each is pinned, in every build, to the feature expression it
//! replaces.

use super::ObjectId;
use super::home_versions::{
    CurrentRead, HomeKey, HomeStoreError, HomeVersionStore, Stamp, StoreVisible,
};
use super::logging::{LoggingScheme, SelectedLoggingScheme};
use super::concurrency::{ConcurrencyControl, SelectedConcurrencyControl};
use super::visibility::{SelectedVisibility, Visibility};
use alloc::sync::Arc;

/// The store that keeps the versions an in-place home overwrites, so that a
/// reader can still see an older version of an object.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VersionStoreKind {
    /// No store: the homes are not overwritten in place, or nothing reads
    /// older versions of them.
    None,
    /// Before-images: an overwritten home keeps its old bytes until no
    /// snapshot needs them (Undo).
    PreImage,
    /// Delayed install: committed after-images wait in the store until they
    /// are installed into the home (Redo).
    DelayedInstall,
}

/// Static facts of one version store.
///
/// The store keeps the versions of in-place object homes that a reader needs
/// but the home does not hold. The data structure is the shared
/// `HomeVersionStore` (one per region, in `HomeVersionMode` of this kind);
/// this trait states what the kind guarantees, which the compatibility matrix
/// and the derived constants below read, and what the kind does at the sites
/// that release versions without a Store's durable sink.
///
/// Implemented by [`NoVersionStore`] (Zero), [`PreImageStore`] (Undo) and
/// [`DelayedInstallStore`] (Redo) in this file. The logging scheme names the
/// store (`LoggingScheme::VersionStore`); [`SelectedVersionStore`] is the
/// build's, and every call is `<SelectedVersionStore as VersionStore>`. The
/// facts are read by the derived constants below, the compatibility matrix
/// (rules 1, 3, 4, through the [`VersionStoreKind`] mirrors) and a few hot
/// read paths; the hooks are called by the MVCC runtime (`mvcc/in_place.rs`,
/// `mvcc/domains.rs`, `mvcc/gc.rs`), the region's home store
/// (`region_runtime/home_store.rs`), the object heap and the offset chain
/// read (`object_heap.rs`, `state/direct_chain_read.rs`), and the moving
/// epoch's drain (`state/direct_moving_gc.rs`). Contract: a hook is reached
/// only when the region has a store (never under Zero), takes the region's
/// `HomeVersionStore` keyed by the addressing's [`HomeKey`], and must not
/// need a durable sink (M06 6.1).
///
/// # Implementing
///
/// Provide a unit type, a `VersionStoreKind` variant (`KIND`) with its
/// `const fn` mirrors on `VersionStoreKind`, and a `HomeVersionMode` for it
/// (`HomeVersionMode::for_kind`, `home_versions.rs`) if it keeps chains. State
/// `CURRENT_IN_STORE`, `SERVES_SNAPSHOTS` and `DRAINED_AT_FULL_REBASE`;
/// override the derived `SERVES_GC_E_VIEW` and `VALIDATES_CURRENT_READS` only
/// if the kind does not keep the guarantee they state. Override the hooks the
/// kind needs; no hook may require a durable sink. A logging scheme names the
/// store (`LoggingScheme::VersionStore`), and the const assert at the end of
/// this file pins the scheme-to-store mapping. Checklist: component manual
/// M06 6.9.
pub(crate) trait VersionStore: 'static {
    /// The [`VersionStoreKind`] variant this type stands for. Read as
    /// `LoggingScheme::VERSION_STORE` (which picks the region's
    /// `HomeVersionMode`, or none for `None`), by the derived defaults of
    /// [`Self::SERVES_GC_E_VIEW`] and [`Self::VALIDATES_CURRENT_READS`], by
    /// the benchmark report, and by the const assert at the end of this file
    /// that pins the scheme-to-store mapping.
    const KIND: VersionStoreKind;
    /// The newest committed version of an object may be held only by the
    /// store, not yet installed into its home: a current read must ask the
    /// store before it reads the home (delayed install; true for Redo only).
    /// Read by [`HOME_OVERLAY`] and [`DEFERRED_INSTALLS`], and on the offset
    /// chain read (`state/direct_chain_read.rs`), which then asks
    /// [`Self::current_uninstalled_image`] before the mapped home.
    const CURRENT_IN_STORE: bool;
    /// Versions other than the one in the home answer MVCC snapshot reads, so
    /// MVCC may be combined with these in-place homes. Pre-images do (step
    /// 6a). Delayed install does because its installs wait for the snapshot
    /// horizon and the store answers every version it holds, the home's too
    /// (step 6b). Read by [`SNAPSHOT_PINS_VERSION_STORE`] and
    /// [`DEFERRED_INSTALLS`], and by compatibility rule 1, which rejects MVCC
    /// over in-place homes whose store does not serve snapshots.
    const SERVES_SNAPSHOTS: bool;
    /// The store reproduces the E version of every in-place home for a GC
    /// marker that runs while transactions commit (`read_bytes(id, E)`).
    /// Read by the retained GC view (`retained_view.rs`), which reads E
    /// through an attached store only when this is true, and by compatibility
    /// rule 4 (interleaved marking over in-place homes needs it). Derived:
    /// every kind but `None`; pinned below to the in-place logging features.
    const SERVES_GC_E_VIEW: bool = !matches!(Self::KIND, VersionStoreKind::None);
    /// A current (single-version) read through the store returns the newest
    /// committed version of a home, never a pending or torn one, without
    /// excluding a committer: under the shard read lock it takes the newest
    /// committed entry (an Undo pre-image while a writer is pending, a Redo
    /// image not installed yet), or reads the home outside the lock and
    /// validates the shard generation, retrying on a change
    /// (`HomeVersionStore::read_current_validated`). This is what matrix rule
    /// 3 asks of a store whose policy's reads do not exclude a committer.
    /// Also read by [`VALIDATED_HOME_READS`], which then routes every mapped
    /// home read through [`Self::current_read`]. Derived: every kind but
    /// `None`.
    const VALIDATES_CURRENT_READS: bool = !matches!(Self::KIND, VersionStoreKind::None);
    /// A full MVCC rebase (quiescent: no snapshot, no pending commit) drains
    /// the store right away (`MvccRuntime::drain_in_place`). Pre-images are
    /// dropped with no Store at hand. Draining delayed installs installs,
    /// which needs a Store's sink: the GC call that rebased does it after its
    /// collection (`StoreOpaque::collect_persistent_transaction_objects`).
    /// Read by the MVCC GC admission (`state/gc_admission_mvcc.rs`), which
    /// calls `MvccRuntime::drain_in_place` right after a full rebase only
    /// when this is true. True for Undo only.
    const DRAINED_AT_FULL_REBASE: bool;

    // ---- Releasing versions without a Store's sink -----------------------
    //
    // A snapshot ending, a GC pin ending, a collected object and a rebase let
    // versions go at sites that hold no Store, hence no durable sink. Each
    // store does there what it can without one: pre-images are dropped right
    // away; delayed installs only request the install service, and the next
    // Store call that owns a sink installs (`service_home_installs`). The
    // `store` passed is the region's, whose mode is this store's.

    /// Advance up to `budget` objects (`None`: all of them, until done) to
    /// what the pins allow. Called with `Some` after an MVCC snapshot ends
    /// (`MvccRuntime::advance_in_place`, no MVCC lock held) and with `None`
    /// by `MvccRuntime::drain_in_place` (after a full rebase) and by the
    /// moving epoch's drain (`state/direct_moving_gc.rs`). Undo drops the
    /// pre-images no pin needs; Redo only requests the install service when
    /// the store holds an uninstalled image, since installing needs a sink.
    /// A snapshot finish ignores the error (entries are only memory); a
    /// drain reports it. Default (Zero): nothing.
    fn advance<K: HomeKey>(
        _store: &HomeVersionStore<K>,
        _budget: Option<usize>,
    ) -> Result<(), HomeStoreError> {
        Ok(())
    }

    /// Advance one object the GC collected, before the caller releases its
    /// collapsed chain: called by `MvccRuntime::forget_collected_object`
    /// (MVCC builds). Best effort, errors are dropped (entries are only
    /// memory). Undo advances the object's chain (drops unneeded
    /// pre-images); the default (Zero, Redo) does nothing, as a Redo install
    /// would need a sink.
    fn advance_collected_object<K: HomeKey>(_store: &HomeVersionStore<K>, _object: ObjectId) {}

    /// A GC E pin ended (`RegionHomeVersions::drain_home_versions_after_unpin`).
    /// Returns whether the store drained, in which case the caller releases
    /// the collapsed chains the visibility says no reader needs. Undo drains
    /// the pre-images and returns whether that succeeded; Redo requests the
    /// install service and returns false (the chains stay until a Store with
    /// a sink installs); the default (Zero) returns false.
    fn drain_after_gc_unpin<K: HomeKey>(_store: &HomeVersionStore<K>) -> bool {
        false
    }

    /// The newest committed image of `object`, whose home is at
    /// `data_record_offset`, when the home does not hold it yet; `None`: read
    /// the mapped home. Only a store whose current version may be in the
    /// store (`CURRENT_IN_STORE`) has one: Redo overrides it, the default
    /// returns `None`. Called on the current-read path of the object heap
    /// (`ObjectHeap::uninstalled_image`) and of the offset chain read; the
    /// returned bytes are a complete object record, the same length as the
    /// home.
    fn current_uninstalled_image<K: HomeKey>(
        _store: &HomeVersionStore<K>,
        _object: ObjectId,
        _data_record_offset: u64,
    ) -> Option<Arc<[u8]>> {
        None
    }

    /// A validated current read of `object`, whose home record is at
    /// `data_record_offset` (`VALIDATES_CURRENT_READS`; the object heap's
    /// mapped read under `VALIDATED_HOME_READS`). `read_home` copies the
    /// mapped home. Both stores take the chain rule of
    /// `HomeVersionStore::read_current_validated`; a store that keeps current
    /// versions some other way overrides it. Called only where
    /// [`VALIDATED_HOME_READS`] holds: the object heap's validated mapped read
    /// and the offset chain read. `read_home` may run more than once (the
    /// read is retried when the shard generation changed). The result says
    /// whether the bytes came from the store (`Overlay`) or the home.
    fn current_read<K: HomeKey>(
        store: &HomeVersionStore<K>,
        object: ObjectId,
        data_record_offset: u64,
        read_home: impl FnMut() -> crate::Result<alloc::vec::Vec<u8>>,
    ) -> crate::Result<CurrentRead> {
        store.read_current_validated(object, data_record_offset, read_home)
    }

    /// The store's answer to an MVCC snapshot read of `object` at `snapshot`:
    /// no chain, not visible, the bytes of a stored version, or the home's
    /// version. Called under the MVCC domains lock by snapshot selection
    /// (`mvcc/in_place.rs`) and `read_home_version` (`mvcc/domains.rs`), where
    /// [`SNAPSHOT_PINS_VERSION_STORE`] holds. The default answers from the
    /// stored entries (`visible_entry`, Undo); Redo also reads the home under
    /// the shard lock (`visible_entry_reading_home`), because the home may lag
    /// the newest committed image. An error fails the read.
    fn snapshot_visible<K: HomeKey>(
        store: &HomeVersionStore<K>,
        object: ObjectId,
        snapshot: Stamp,
    ) -> Result<StoreVisible, HomeStoreError> {
        Ok(store.visible_entry(object, snapshot))
    }
}

/// The absent version store (`VersionStoreKind::None`): Zero writes objects
/// out of place and overwrites no home, so no reader ever needs a version a
/// home does not hold. Implements `VersionStore` with every fact false and
/// every hook the default.
///
/// **Selected by:** `ZeroLogging::VersionStore`, so `SelectedVersionStore` is
/// `NoVersionStore` in the default build (no `transaction-logging-*`
/// feature).
///
/// **Compared with siblings:** `PreImageStore` (Undo) and
/// `DelayedInstallStore` (Redo) back a per-region `HomeVersionStore` that
/// keeps chains of home versions; this kind makes
/// `RegionHomeVersions::for_selected_scheme` return `None`, so the region
/// keeps no store, no pin set and no `RegionHomeIo` at all. Every derived
/// fact (`SNAPSHOT_PINS_VERSION_STORE`, `VALIDATED_HOME_READS`,
/// `HOME_OVERLAY`, `DEFERRED_INSTALLS`) is false, and compatibility rules 1,
/// 3 and 4 do not apply (they concern in-place homes only).
///
/// **State:** stateless marker.
///
/// **Hot path:** on the Zero path, at no cost: the derived constants are
/// false at compile time, so the object heap reads homes directly and the
/// commit registers nothing. No hook is reached.
///
/// Manual: M06 6.1 (The component: `VersionStore`).
pub(crate) struct NoVersionStore;
/// The pre-image store (`VersionStoreKind::PreImage`, mode
/// `HomeVersionMode::PreImage`): the home holds the newest committed version, and the region's
/// `HomeVersionStore` keeps, per overwritten object, the before-images that
/// an MVCC snapshot, a GC E view or a reader racing a pending writer may
/// still need. Implements `VersionStore`.
///
/// **Selected by:** `UndoLogging::VersionStore` (cargo feature
/// `transaction-logging-undo`).
///
/// **Compared with siblings:** unlike `DelayedInstallStore` the current
/// version is always in the home (`CURRENT_IN_STORE` false), so a current
/// read asks the store only where `HOME_OVERLAY` holds (MVCC, or the
/// optimistic and timestamp-ordering policies), and releasing versions
/// needs no durable sink: pre-images are just dropped, so its hooks do the
/// work right away and a full MVCC rebase drains it at once
/// (`DRAINED_AT_FULL_REBASE`). The trade-off is memory: a long snapshot or
/// GC pin keeps a full record copy of every object overwritten meanwhile.
/// Unlike `NoVersionStore` it serves snapshots and the GC E view.
///
/// **State:** stateless marker; the chains live in the region's
/// `HomeVersionStore` in `PreImage` mode (`RegionHomeVersions`).
///
/// **Hot path:** per overwrite, one pre-image registration under a shard
/// write lock (Undo commit). Per validated current read
/// (`VALIDATED_HOME_READS`), one shard read lock for the chain lookup, then a
/// home read outside the lock validated by the shard generation (seqlock,
/// retried on a change). Not on the Zero path.
///
/// Manual: M06 6.1 (The component: `VersionStore`), 6.2 (The data structure).
pub(crate) struct PreImageStore;
/// The delayed-install store (`VersionStoreKind::DelayedInstall`,
/// `HomeVersionMode::DelayedInstall`): the home holds an installed base, and
/// the region's `HomeVersionStore` keeps each committed after-image until it
/// is installed into the home, which waits for the GC pins and, under MVCC,
/// the snapshot horizon. Implements `VersionStore`.
///
/// **Selected by:** `RedoLogging::VersionStore` (cargo feature
/// `transaction-logging-redo`).
///
/// **Compared with siblings:** the only kind whose newest committed version
/// may be in the store and not the home (`CURRENT_IN_STORE`), so every
/// current read asks the store first (`HOME_OVERLAY`, `DEFERRED_INSTALLS`)
/// and a snapshot read takes the home's bytes under the shard lock
/// (`visible_entry_reading_home`). Releasing versions means installing,
/// which needs a Store's durable sink, so its hooks only request the install
/// service and the next Store call with a sink installs. The trade-off
/// against `PreImageStore`: no home write before the commit point and no
/// home restore on abort, but reads pay the store probe and the redo chunks
/// stay in the log until the images install.
///
/// **State:** stateless marker; the chains live in the region's
/// `HomeVersionStore` in `DelayedInstall` mode (`RegionHomeVersions`).
///
/// **Hot path:** every current read of a mapped home asks the store: through
/// `current_uninstalled_image` (one atomic load of `chains_resident` when the
/// store holds no chain, else a key lookup and a shard read lock), or under
/// `VALIDATED_HOME_READS` through the seqlock-validated `current_read`. Each
/// install is one durable home write and a chain flip under the shard write
/// lock. Not on the Zero path.
///
/// Manual: M06 6.1 (The component: `VersionStore`), 6.2 (The data structure).
pub(crate) struct DelayedInstallStore;

/// Zero has no store: the region keeps none, so no hook is ever reached.
impl VersionStore for NoVersionStore {
    const KIND: VersionStoreKind = VersionStoreKind::None;
    const CURRENT_IN_STORE: bool = false;
    const SERVES_SNAPSHOTS: bool = false;
    const DRAINED_AT_FULL_REBASE: bool = false;
}

impl VersionStore for PreImageStore {
    const KIND: VersionStoreKind = VersionStoreKind::PreImage;
    const CURRENT_IN_STORE: bool = false;
    const SERVES_SNAPSHOTS: bool = true;
    const DRAINED_AT_FULL_REBASE: bool = true;

    /// Drop the pre-images no snapshot or GC pin needs: with a budget, one
    /// `advance_all(budget)` pass over up to that many chains (round-robin
    /// over shards); with `None`, `drain_pre_images`, which repeats such passes
    /// until one reports no further candidate.
    fn advance<K: HomeKey>(
        store: &HomeVersionStore<K>,
        budget: Option<usize>,
    ) -> Result<(), HomeStoreError> {
        match budget {
            Some(budget) => store.advance_all(budget).map(|_| ()),
            None => store.drain_pre_images(),
        }
    }

    /// `HomeVersionStore::advance_object`: drops the collected object's
    /// pre-images no pin needs; the error is ignored (entries are only
    /// memory).
    fn advance_collected_object<K: HomeKey>(store: &HomeVersionStore<K>, object: ObjectId) {
        // Pre-images only: no sink is needed. An error leaves memory.
        let _ = store.advance_object(object);
    }

    /// `drain_pre_images` (rounds of `advance_all(4096)` until no candidate
    /// is left); true when it succeeded, so the caller may release the
    /// collapsed chains.
    fn drain_after_gc_unpin<K: HomeKey>(store: &HomeVersionStore<K>) -> bool {
        store.drain_pre_images().is_ok()
    }
}

impl VersionStore for DelayedInstallStore {
    const KIND: VersionStoreKind = VersionStoreKind::DelayedInstall;
    const CURRENT_IN_STORE: bool = true;
    const SERVES_SNAPSHOTS: bool = true;
    const DRAINED_AT_FULL_REBASE: bool = false;

    /// Advancing installs, which needs a sink: request the install service
    /// when the store holds an image.
    fn advance<K: HomeKey>(
        store: &HomeVersionStore<K>,
        _budget: Option<usize>,
    ) -> Result<(), HomeStoreError> {
        if store.uninstalled_entries() != 0 {
            store.request_install_service();
        }
        Ok(())
    }

    /// The images an ended pin released are installed by the Store call that
    /// ends or follows the GC step; the chains stay until then.
    fn drain_after_gc_unpin<K: HomeKey>(store: &HomeVersionStore<K>) -> bool {
        store.request_install_service();
        false
    }

    /// `HomeVersionStore::current_uninstalled_image`: the newest committed
    /// `Bytes` entry above the chain's `InHome` entry, or `None` when the
    /// store has no chain, the chain's home is at another offset (a moved
    /// copy) or the head is installed. Pending and aborted entries are
    /// skipped.
    fn current_uninstalled_image<K: HomeKey>(
        store: &HomeVersionStore<K>,
        object: ObjectId,
        data_record_offset: u64,
    ) -> Option<Arc<[u8]>> {
        store.current_uninstalled_image(object, data_record_offset)
    }

    /// The store answers every version it holds, the home's too (read under
    /// its shard lock): the home may lag the newest committed image.
    fn snapshot_visible<K: HomeKey>(
        store: &HomeVersionStore<K>,
        object: ObjectId,
        snapshot: Stamp,
    ) -> Result<StoreVisible, HomeStoreError> {
        store.visible_entry_reading_home(object, snapshot)
    }
}

impl VersionStoreKind {
    /// [`VersionStore::CURRENT_IN_STORE`] of this store.
    pub(crate) const fn current_in_store(self) -> bool {
        match self {
            Self::None => NoVersionStore::CURRENT_IN_STORE,
            Self::PreImage => PreImageStore::CURRENT_IN_STORE,
            Self::DelayedInstall => DelayedInstallStore::CURRENT_IN_STORE,
        }
    }

    /// [`VersionStore::SERVES_SNAPSHOTS`] of this store.
    pub(crate) const fn serves_snapshots(self) -> bool {
        match self {
            Self::None => NoVersionStore::SERVES_SNAPSHOTS,
            Self::PreImage => PreImageStore::SERVES_SNAPSHOTS,
            Self::DelayedInstall => DelayedInstallStore::SERVES_SNAPSHOTS,
        }
    }

    /// [`VersionStore::VALIDATES_CURRENT_READS`] of this store.
    pub(crate) const fn validates_current_reads(self) -> bool {
        match self {
            Self::None => NoVersionStore::VALIDATES_CURRENT_READS,
            Self::PreImage => PreImageStore::VALIDATES_CURRENT_READS,
            Self::DelayedInstall => DelayedInstallStore::VALIDATES_CURRENT_READS,
        }
    }

    /// [`VersionStore::SERVES_GC_E_VIEW`] of this store.
    pub(crate) const fn serves_gc_e_view(self) -> bool {
        match self {
            Self::None => NoVersionStore::SERVES_GC_E_VIEW,
            Self::PreImage => PreImageStore::SERVES_GC_E_VIEW,
            Self::DelayedInstall => DelayedInstallStore::SERVES_GC_E_VIEW,
        }
    }
}

/// The version store compiled into this library: the selected logging
/// scheme's `LoggingScheme::VersionStore`, so `NoVersionStore` by default,
/// `PreImageStore` under `transaction-logging-undo` and
/// `DelayedInstallStore` under `transaction-logging-redo`. No cfg of its
/// own; a const assert below pins it to the scheme's identity.
pub(crate) type SelectedVersionStore = <SelectedLoggingScheme as LoggingScheme>::VersionStore;

const MULTIVERSION: bool =
    <SelectedVisibility as Visibility>::MULTIVERSION;

// ---- Derived facts of this build: version store x visibility ---------------

/// MVCC snapshots read old versions of in-place objects from the version
/// store, so the store's retention is pinned by the snapshot horizon, and
/// snapshot selection, certification (`latest_committed_timestamp`) and the
/// full rebase consult it. It also means MVCC readers take no lock on a home,
/// so a mapped record may not be borrowed across a later in-place write.
pub(crate) const SNAPSHOT_PINS_VERSION_STORE: bool =
    MULTIVERSION && <SelectedVersionStore as VersionStore>::SERVES_SNAPSHOTS;

/// Single-version current reads of an in-place home do not exclude a
/// committer (the policy validates instead: optimistic validation, timestamp
/// ordering), so the object heap reads every mapped home through the store's
/// validated read (`VersionStore::VALIDATES_CURRENT_READS`) and never borrows
/// one: a commit may overwrite the home under the reader (matrix rule 3).
/// False for Zero (no store, homes are never overwritten) and for every
/// lock-based build, whose heap reads keep their unvalidated path.
pub(crate) const VALIDATED_HOME_READS: bool = !MULTIVERSION
    && !<SelectedConcurrencyControl as ConcurrencyControl>::READS_EXCLUDE_COMMITTER
    && <SelectedVersionStore as VersionStore>::VALIDATES_CURRENT_READS;

/// The object heap reads an in-place object through the version store before
/// its mapped home (`object_heap::HomeOverlay`): either the home may lag the
/// newest committed version (delayed install), or a snapshot may need a
/// version the home no longer holds, or the read must be validated against
/// a committer (`VALIDATED_HOME_READS`).
pub(crate) const HOME_OVERLAY: bool = <SelectedVersionStore as VersionStore>::CURRENT_IN_STORE
    || SNAPSHOT_PINS_VERSION_STORE
    || VALIDATED_HOME_READS;

/// Committed images are installed into their homes after the commit point,
/// possibly later than the commit (behind a GC pin or, with MVCC, the snapshot
/// horizon). The install needs a Store's sink, so a site without one requests
/// the install service and the next Store call that owns a sink performs it
/// (`service_home_installs`); the image log chunks stay retained until then
/// (`DeferredRedoRetirement`). The second term is compatibility rule 1: a
/// delayed-install store under MVCC is admitted only when it serves
/// snapshots (it does since step 6b).
pub(crate) const DEFERRED_INSTALLS: bool = <SelectedVersionStore as VersionStore>::CURRENT_IN_STORE
    && (!MULTIVERSION || <SelectedVersionStore as VersionStore>::SERVES_SNAPSHOTS);

// Each constant equals the feature expression it replaces, in every build.
// Step 6b set `DelayedInstallStore::SERVES_SNAPSHOTS`, which turned the Redo +
// MVCC row of `SNAPSHOT_PINS_VERSION_STORE` and `DEFERRED_INSTALLS` on.
const _: () = assert!(
    <SelectedVersionStore as VersionStore>::SERVES_GC_E_VIEW
        == cfg!(any(
            feature = "transaction-logging-undo",
            feature = "transaction-logging-redo"
        ))
);
const _: () = assert!(
    <SelectedVersionStore as VersionStore>::CURRENT_IN_STORE
        == cfg!(feature = "transaction-logging-redo")
);
const _: () = assert!(
    SNAPSHOT_PINS_VERSION_STORE
        == cfg!(all(
            feature = "transaction-mvcc",
            any(
                feature = "transaction-logging-undo",
                feature = "transaction-logging-redo"
            )
        ))
);
const _: () = assert!(
    VALIDATED_HOME_READS
        == cfg!(all(
            not(feature = "transaction-mvcc"),
            any(
                feature = "transaction-logging-undo",
                feature = "transaction-logging-redo"
            ),
            any(
                feature = "transaction-cc-optimistic-validation",
                feature = "transaction-cc-timestamp-ordering"
            )
        ))
);
const _: () = assert!(
    HOME_OVERLAY
        == cfg!(any(
            feature = "transaction-logging-redo",
            all(
                feature = "transaction-logging-undo",
                any(
                    feature = "transaction-mvcc",
                    feature = "transaction-cc-optimistic-validation",
                    feature = "transaction-cc-timestamp-ordering"
                )
            )
        ))
);
const _: () = assert!(DEFERRED_INSTALLS == cfg!(feature = "transaction-logging-redo"));
const _: () = assert!(
    <SelectedVersionStore as VersionStore>::VALIDATES_CURRENT_READS
        == cfg!(any(
            feature = "transaction-logging-undo",
            feature = "transaction-logging-redo"
        ))
);
const _: () = assert!(
    <SelectedVersionStore as VersionStore>::DRAINED_AT_FULL_REBASE
        == cfg!(feature = "transaction-logging-undo")
);
// The selection agrees with the logging scheme's identity.
const _: () = assert!(matches!(
    (
        <SelectedVersionStore as VersionStore>::KIND,
        <SelectedLoggingScheme as LoggingScheme>::KIND,
    ),
    (VersionStoreKind::None, super::TransactionLoggingScheme::Zero)
        | (VersionStoreKind::PreImage, super::TransactionLoggingScheme::Undo)
        | (
            VersionStoreKind::DelayedInstall,
            super::TransactionLoggingScheme::Redo
        )
));
