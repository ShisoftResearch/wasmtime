//! The version store for in-place object homes (Undo pre-images, Redo delayed
//! install). Step 2 of `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`.
//!
//! One chain per overwritten object, newest first, reusing [`VersionChain`]:
//!
//! - Undo (`HomeVersionMode::PreImage`): the home holds the newest committed
//!   image. `[(c3, InHome), (c2, Bytes(image after c2)), ...]`.
//! - Redo (`HomeVersionMode::DelayedInstall`): the home holds an older base.
//!   `[(c3, Bytes(after3)), (c2, Bytes(after2)), (c1, InHome)]`.
//!
//! Rules fixed by the TLA+ model (`tests/transaction_gc_tla/inplace_version_store`):
//!
//! - The newest committed entry is always retained.
//! - Undo registers the entry before the caller writes the home.
//! - The Redo home write and the flip of the chain head to `InHome` are one
//!   step under the shard write lock.
//! - A pending entry counts as +infinity for retention: the committed
//!   predecessor of a pending writer is kept.
//! - The collector reads through [`HomeVersionStore::read_bytes`] at E, never
//!   directly from the home.
//!
//! Keys: chains are keyed by the addressing's home key ([`HomeKey`]): the
//! object identity under object-table addressing, the home record's location
//! under persistent offsets ([`DirectHomeKey`]). The public methods take the
//! object identity; a location-keyed store maps it to its chain's key through
//! an identity index that only lists objects with a chain.
//!
//! Locking: one `RwLock` per shard (`HomeKey::shard`, 64 shards). The pin set is
//! consulted while a shard lock is held, so the order is
//! `gc_state -> MVCC coordinator -> MVCC domains -> store shard -> pin set`.
//! The MVCC snapshot pin is the coordinator's published horizon, an atomic:
//! a shard lock never waits for the coordinator mutex, and no path holding
//! that mutex takes a shard lock. The GC pin registry's mutex is a leaf. MVCC
//! registrations (`register_pre_image_at`, `relocate_home`) and MVCC snapshot
//! reads (`visible_entry`) run under the domains lock. No other lock is taken
//! under a shard lock. The only blocking work under a shard lock is one
//! [`HomeIo`] call (Redo install, abort restore).
//!
//! Seqlock: every mutation of a chain bumps the shard generation (release). A
//! reader that did not find a chain, or found `InHome`, reads the home outside
//! the lock and must validate the generation afterwards;
//! [`HomeVersionStore::read_current_validated`] is that loop (and the
//! test-only `read_home_checked`, at a snapshot). Undo registers (and
//! bumps) before the caller touches the home, so a torn home read always sees
//! a changed generation.
//!
//! Decoding record bytes into object payloads is
//! `object_heap::decode_record_bytes`; the commit-path wiring is in
//! `vm/libcalls` (`CommitSequence` and `MvccCommitSequence` for `UndoLogging`
//! and `RedoLogging`) and the runtime owner in
//! `region_runtime/home_store.rs`.

use crate::prelude::*;
use super::ids::ObjectId;
#[cfg(test)]
use super::version_chain::Version;
use super::version_chain::{CommitRecord, CommitState, VersionChain};
use super::visibility::{BASELINE_TIMESTAMP, CommitTimestamp};
use super::version_store::VersionStoreKind;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;

pub(crate) type Stamp = CommitTimestamp;

const SHARDS: usize = 64;
/// Retention horizon used when no pin exists. Stamps are below `u64::MAX`
/// (aborted) so every committed stamp is `<=` this.
const NO_PIN: Stamp = u64::MAX - 1;

/// What an entry of the chain is.
#[derive(Clone, Debug)]
pub(crate) enum HomeBody {
    /// This version is what the home holds right now.
    InHome,
    /// A complete object record (same length and header as the home).
    Bytes(Arc<[u8]>),
}

/// Where the home of an object is. Opaque to the store; handed back to
/// [`HomeIo`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HomeLoc {
    pub(crate) data_record_offset: u64,
    pub(crate) logical_id: u64,
    pub(crate) home_version: u32,
    pub(crate) record_len: u32,
}

/// The store's access to the home records themselves: it reads a home's
/// current bytes and, where the caller passes no Store sink, durably
/// overwrites one. Injected so the store is testable without storage.
///
/// Held as `Arc<dyn HomeIo>` by [`HomeVersionStore`] (a test seam, manual
/// M00 0.1.2): the production implementation is `RegionHomeIo`
/// (`region_runtime/home_store.rs`), whose `write_home` always fails, because
/// the durable overwrite runs on the committing Store's log backend; every
/// production home write passes that Store's sink to the store's `*_with`
/// methods (`HomeWriteFn`). Tests use fakes that record each call. Only the
/// store calls it, often under one of its shard locks (M06 6.2).
///
/// # Implementing
///
/// Provide `read_home` and `write_home` (durable before it returns, or an
/// error). Neither may call back into the store: the only blocking work
/// under a shard lock is one of these calls. Component manual M06 6.2.
pub(crate) trait HomeIo: Send + Sync {
    /// Copy the bytes the home at `home` holds now: the `record_len` bytes of
    /// the object record after its data-record header, the same bytes a
    /// `HomeBody::Bytes` entry of that home would hold.
    ///
    /// The store calls it to freeze a home into a version (out-of-place
    /// registration) and to answer an `InHome` entry for a snapshot or the
    /// GC marker, often with one of its shard locks held, so it must not call
    /// back into the store. It must not write, and must fail (rather than
    /// return fewer bytes) if the home cannot be read; `RegionHomeIo` fails
    /// while no Store has attached the region's mapped source.
    fn read_home(&self, home: &HomeLoc) -> crate::Result<Vec<u8>>;
    /// Overwrite the home at `home` with `bytes` (a complete record, the
    /// home's `record_len`) and make it durable (one flush per call) before
    /// returning. The store calls it, under the shard write lock, only where
    /// the caller supplied no `HomeWriteFn`: the Undo abort that restores the
    /// home itself (`abort_pre_image_restoring`) and a Redo install without a
    /// writer. Production never takes those paths, and `RegionHomeIo` fails
    /// them. An error leaves the chain unchanged, so readers keep the
    /// version the store holds.
    fn write_home(&self, home: &HomeLoc, bytes: &[u8]) -> crate::Result<()>;
}

/// The key a store chain is filed under: what names an in-place home.
///
/// The store's public methods take the object identity. A key that *is* the
/// identity (`IDENTITY`, object-table addressing) needs no index; any other
/// key is derived from the home at registration (`for_home`) and found again
/// through the store's identity index while the chain exists.
///
/// Implemented by [`ObjectId`] (object table) and [`DirectHomeKey`]
/// (persistent offsets: the home record's data record offset); the
/// addressing names its key as `HomeAddressing::Key`, and
/// `SelectedHomeStore` is the region's `HomeVersionStore` over it. Only
/// [`HomeVersionStore`] calls it. Contract: a key that is not the identity
/// names a location, so a home may not move while its chain exists
/// (registration and `relocate_home` refuse it); the key must stay valid
/// until the chain is released (M06 6.2, "Keys").
///
/// # Implementing
///
/// One key per addressing mode, named as `HomeAddressing::Key`: state
/// `IDENTITY` (and make `from_identity` return `Some` exactly then), derive
/// the key of a home in `for_home`, and spread keys over the store's shards
/// in `shard`. Checklist: component manual M04 4.10 step 2.
pub(crate) trait HomeKey:
    Copy + Eq + core::hash::Hash + Ord + fmt::Debug + Send + Sync + 'static
{
    /// The key is the object identity (`from_identity` never returns `None`).
    /// Read on every keyed store call: when true the store resolves keys with
    /// `from_identity` and validates a home read by the key's shard
    /// generation; when false it keeps the identity index (`identities`, a
    /// leaf lock) and validates identity-only reads by the store-wide
    /// counter `any_generation`, since the shard is unknown before a chain
    /// exists. True for `ObjectId`, false for `DirectHomeKey`.
    const IDENTITY: bool;
    /// The key of `object`'s home at `home`. Called at registration
    /// (`registration_key`), where a non-identity key must equal the key of
    /// the object's existing chain (else the registration is refused as a
    /// moved home). `ObjectId` ignores `home`; `DirectHomeKey` uses only
    /// `home.data_record_offset`.
    fn for_home(object: ObjectId, home: &HomeLoc) -> Self;
    /// The key of `object` without its home: `Some` exactly when `IDENTITY`
    /// holds (`ObjectId`), `None` otherwise, in which case the store looks
    /// the key up in its identity index. Called by `key_of` and by the
    /// seqlock's `generation_cell` on every read, so it must be trivial.
    fn from_identity(object: ObjectId) -> Option<Self>;
    /// The shard of the chain and of its seqlock generation: an index below
    /// the store's 64 shards (`SHARDS`; the store indexes its shard vector
    /// with it). Called on every keyed access, so it must be cheap and must
    /// spread keys: `ObjectId` takes the object index modulo 64,
    /// `DirectHomeKey` the record offset shifted right by 3 (records are at
    /// least 4-byte aligned and tens of bytes long, so neighbouring records
    /// still differ) modulo 64.
    fn shard(&self) -> usize;
}

/// Object-table addressing: a home is named by the object identity; a home
/// may move (the slot is repointed) while its chain keeps its key.
impl HomeKey for ObjectId {
    const IDENTITY: bool = true;
    #[inline(always)]
    fn for_home(object: ObjectId, _home: &HomeLoc) -> Self {
        object
    }
    #[inline(always)]
    fn from_identity(object: ObjectId) -> Option<Self> {
        Some(object)
    }
    #[inline(always)]
    fn shard(&self) -> usize {
        (self.object_index % SHARDS as u64) as usize
    }
}

/// The home key of persistent-offset addressing: a chain is filed under
/// where the home record lies (the data record offset every reference word
/// to it carries), not under the object identity. Implements `HomeKey` with
/// `IDENTITY` false.
///
/// **Selected by:** `PersistentOffset`'s `HomeAddressing::Key` (cargo feature
/// `transaction-address-offset`), through `SelectedHomeKey` and so
/// `SelectedHomeStore`. Without that feature the key is `ObjectId`.
///
/// **Compared with siblings:** `ObjectId` (object-table addressing) is the
/// identity, so the store needs no index and a home may move (the slot is
/// repointed) while its chain keeps its key. A location key cannot follow a
/// move: registration and `relocate_home` refuse a different offset for an
/// object that has a chain. It is sound because offset homes never move while
/// a chain exists (they move only in the quiescent moving epoch, which needs
/// the store drained), and the chain of a collected object is forgotten
/// before its location can be reused. The cost is the store's identity index
/// (`identities`) and a store-wide seqlock counter (`any_generation`) for
/// identity-only reads.
///
/// **State:** one record offset; immutable.
///
/// **Hot path:** every keyed store call resolves the key through the
/// identity index (a leaf `RwLock` read and a `HashMap` lookup), and a
/// validated home read checks the store-wide `any_generation` rather than a
/// per-shard one, so it retries on a write to any shard. Not on the Zero
/// path (Zero keeps no store).
///
/// Manual: M06 6.2 (The data structure, "Keys"); M04 4.10.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct DirectHomeKey {
    /// Byte offset of the home's data record in the region (the start of its
    /// `GcDataRecordHeader`), as `HomeLoc::data_record_offset`. Set once by
    /// `for_home` at registration.
    data_record_offset: u64,
}

impl DirectHomeKey {
    pub(crate) fn new(data_record_offset: u64) -> Self {
        Self { data_record_offset }
    }
}

impl HomeKey for DirectHomeKey {
    const IDENTITY: bool = false;
    /// The key is `home.data_record_offset`; `object` is ignored.
    #[inline(always)]
    fn for_home(_object: ObjectId, home: &HomeLoc) -> Self {
        Self::new(home.data_record_offset)
    }
    /// Always `None`: the store looks the key up in its identity index.
    #[inline(always)]
    fn from_identity(_object: ObjectId) -> Option<Self> {
        None
    }
    /// `(data_record_offset >> 3) % 64`: drops the low bits, which
    /// alignment keeps (nearly) constant, so that neighbouring records land
    /// in different shards.
    #[inline(always)]
    fn shard(&self) -> usize {
        // Records are at least 4-byte aligned and tens of bytes long.
        ((self.data_record_offset >> 3) % SHARDS as u64) as usize
    }
}

/// A durable, flushed overwrite of one home record, supplied by the caller for
/// the duration of one store call (a Store's own sink). The shard write lock
/// is held across it, so it must be bounded: one record write and flush.
pub(crate) type HomeWriteFn<'a> = &'a mut dyn FnMut(&HomeLoc, &[u8]) -> crate::Result<()>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HomeVersionMode {
    /// Undo: keep pre-images of overwritten homes.
    PreImage,
    /// Redo: keep committed images until they are installed.
    DelayedInstall,
}

impl HomeVersionMode {
    pub(crate) fn for_kind(kind: VersionStoreKind) -> Option<Self> {
        match kind {
            VersionStoreKind::None => None,
            VersionStoreKind::PreImage => Some(Self::PreImage),
            VersionStoreKind::DelayedInstall => Some(Self::DelayedInstall),
        }
    }
}

/// When Redo images are installed into the homes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InstallPolicy {
    /// `publish_object` installs as soon as the pins allow.
    AtPublish,
    /// `publish_object` installs only once an object has `batch` or more
    /// committed uninstalled images; `advance_object`/`advance_all` always
    /// install. Intermediate images are skipped (superseded), which saves
    /// home writes and flushes. Test-only: production stores use
    /// `AtPublish` (`HomeStoreConfig::new`).
    #[cfg(test)]
    Lazy { batch: usize },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HomeStoreConfig {
    pub(crate) mode: HomeVersionMode,
    pub(crate) install_policy: InstallPolicy,
    /// Cap on the bytes held by `Bytes` entries. `u64::MAX` is unlimited.
    pub(crate) max_held_bytes: u64,
}

impl HomeStoreConfig {
    pub(crate) fn new(mode: HomeVersionMode) -> Self {
        Self {
            mode,
            install_policy: InstallPolicy::AtPublish,
            max_held_bytes: u64::MAX,
        }
    }
}

#[derive(Debug)]
pub(crate) enum HomeStoreError {
    /// The held-bytes cap would be exceeded. Retryable once `advance` or a
    /// snapshot release drops entries.
    CapExceeded { requested: u64, held: u64, cap: u64 },
    /// The operation does not belong to this store's mode.
    WrongMode(&'static str),
    /// The caller broke the protocol (for example registered over a pending
    /// writer).
    Invariant(&'static str),
    Io(crate::Error),
}

impl HomeStoreError {
    #[cfg(test)]
    pub(crate) fn is_retryable(&self) -> bool {
        matches!(self, Self::CapExceeded { .. })
    }
}

impl fmt::Display for HomeStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CapExceeded {
                requested,
                held,
                cap,
            } => write!(
                f,
                "home version store cap exceeded: {requested} requested, {held} held, cap {cap}"
            ),
            Self::WrongMode(what) => write!(f, "home version store: wrong mode: {what}"),
            Self::Invariant(what) => write!(f, "home version store invariant: {what}"),
            Self::Io(error) => write!(f, "home version store io: {error}"),
        }
    }
}

impl From<crate::Error> for HomeStoreError {
    fn from(error: crate::Error) -> Self {
        Self::Io(error)
    }
}

// ---------------------------------------------------------------------------
// Pins

/// The MVCC snapshot pin of the home version store: a stamp at or below the
/// oldest snapshot an MVCC reader may still read.
///
/// Held as `Arc<dyn SnapshotPinSource>` inside [`PinSet`] (a test seam, manual
/// M00 0.1.2); the production implementation is `CoordinatorHorizon`
/// (`mvcc/in_place.rs`), the coordinator's published pruning horizon: the
/// oldest active snapshot, else the visible timestamp. It is attached only
/// where `SNAPSHOT_PINS_VERSION_STORE` holds (through
/// `Visibility::home_version_snapshot_pin`); otherwise the set has no
/// snapshot pin. Called by `PinSet::min_snapshot_pin` while a store shard lock
/// is held, so it must not take the coordinator mutex or any lock ordered
/// before a shard (M06 6.2, "Locking"). Provide `oldest_snapshot` only.
pub(crate) trait SnapshotPinSource: Send + Sync {
    /// The stamp of the oldest snapshot a reader may still need, or `None`
    /// when nothing pins (test sources). The production source always
    /// returns `Some` (the horizon, an atomic load), which is the visible
    /// timestamp while no snapshot is open. The store's retention compares
    /// entry stamps against it, together with the GC pins (M06 6.2).
    fn oldest_snapshot(&self) -> Option<Stamp>;
}

/// GC E pins: `epoch -> E stamp`, held from capture until the replacement
/// authority is durable.
#[derive(Default)]
pub(crate) struct GcPinRegistry {
    pins: Mutex<BTreeMap<u64, Stamp>>,
}

impl GcPinRegistry {
    pub(crate) fn pin(&self, epoch: u64, stamp: Stamp) {
        self.lock().insert(epoch, stamp);
    }

    pub(crate) fn release(&self, epoch: u64) -> bool {
        self.lock().remove(&epoch).is_some()
    }

    pub(crate) fn min_stamp(&self) -> Option<Stamp> {
        self.lock().values().copied().min()
    }

    /// Drop every pin; returns how many were held.
    pub(crate) fn clear(&self) -> usize {
        let mut pins = self.lock();
        let held = pins.len();
        pins.clear();
        held
    }

    pub(crate) fn len(&self) -> usize {
        self.lock().len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, Stamp>> {
        self.pins.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The pins of a region's home version store: the optional MVCC snapshot pin
/// plus the GC E pin registry. `min_pin()` is what the retention rule
/// compares against.
///
/// **Selected by:** always, wherever a region keeps a store:
/// `RegionHomeVersions::for_selected_scheme` builds one per region (none for
/// Zero), with a snapshot source only where `SNAPSHOT_PINS_VERSION_STORE`
/// holds (MVCC over Undo or Redo). The store holds it as `Arc<PinSet>`, a
/// concrete type (static calls); tests use `PinSet` too, over a test
/// `SnapshotPinSource` (`TestSnapshots`).
///
/// **State:** see the fields. The GC registry holds at most one pin in
/// production (`pin_gc_e_view` releases a stale one first).
///
/// **Hot path:** read under a store shard lock by every advance, publish and
/// install, so that a pin check and the install or prune it allows are one
/// step; the set is therefore a leaf in the lock order (M06 6.2). One virtual
/// call (the snapshot source) and one atomic load for the snapshot pin, and
/// one lock of the registry's leaf mutex with a scan of its (at most one)
/// entries for the GC pin. Not on the Zero path.
///
/// Manual: M06 6.2 (The data structure, "Pins").
#[derive(Default)]
pub(crate) struct PinSet {
    /// The MVCC snapshot pin (production: `CoordinatorHorizon`, the
    /// coordinator's published horizon); `None` in single-version builds and
    /// wherever snapshots do not read the store. Fixed at construction.
    snapshots: Option<Arc<dyn SnapshotPinSource>>,
    /// The GC E pins, `epoch -> E`, behind the registry's own mutex (a leaf
    /// in the lock order). Written by `pin_gc_e_view` and its release paths
    /// through `PinSet::gc`; cleared by `clear_gc_pins`.
    gc: GcPinRegistry,
}

impl PinSet {
    pub(crate) fn new(snapshots: Option<Arc<dyn SnapshotPinSource>>) -> Self {
        Self {
            snapshots,
            gc: GcPinRegistry::default(),
        }
    }

    pub(crate) fn gc(&self) -> &GcPinRegistry {
        &self.gc
    }

    /// The oldest stamp an open MVCC snapshot reads, if any: the snapshot
    /// source's `oldest_snapshot` (production: an atomic load, always
    /// `Some`), or `None` without a source. Read through `min_pin` by
    /// retention, and alone by the Redo install to count installs a snapshot
    /// held back (`installs_blocked_by_snapshot`).
    pub(crate) fn min_snapshot_pin(&self) -> Option<Stamp> {
        self.snapshots.as_ref().and_then(|s| s.oldest_snapshot())
    }

    /// The oldest stamp a GC E view pins, if any: the smallest E in the
    /// registry (pinned from capture until the replacement authority is
    /// durable), taken under its mutex; `None` when no GC cycle holds a pin.
    /// Read through `min_pin` by retention, and alone by the Redo install to
    /// count installs a GC pin held back.
    pub(crate) fn min_gc_pin(&self) -> Option<Stamp> {
        self.gc.min_stamp()
    }

    /// Drop every GC pin and return how many were held. Called only by
    /// `HomeVersionStore::reset`, the recovery admission's reset, when no
    /// reader exists. The snapshot pin is not affected.
    pub(crate) fn clear_gc_pins(&self) -> usize {
        self.gc.clear()
    }

    /// The oldest stamp any reader needs, the minimum of the two pins: the
    /// retention bound, read under the shard lock by every advance and
    /// publish. `None` means no pin: every committed entry but the newest may
    /// go (Undo) or be installed (Redo). The store's retention rule:
    /// component manual M06 6.2.
    pub(crate) fn min_pin(&self) -> Option<Stamp> {
        match (self.min_snapshot_pin(), self.min_gc_pin()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// Shared by the images of one transaction. The last version to be installed
/// or superseded finds `retire_one() == true` and may retire the transaction's
/// redo chunks (`finish_tmemory_redo_install`).
#[derive(Debug)]
pub(crate) struct InstallGroup {
    remaining: AtomicU32,
}

impl InstallGroup {
    pub(crate) fn new(images: u32) -> Arc<Self> {
        Arc::new(Self {
            remaining: AtomicU32::new(images),
        })
    }

    pub(crate) fn remaining(&self) -> u32 {
        self.remaining.load(Ordering::Acquire)
    }

    /// Returns true for the call that retires the last image.
    fn retire_one(&self) -> bool {
        self.remaining.fetch_sub(1, Ordering::AcqRel) == 1
    }
}

/// A Redo image that left the store: installed into the home, or superseded by
/// a newer installed image (recovery replays only the newest committed image,
/// so a superseded one is dead). Step 3 uses these for `InstallGroup` chunk
/// retirement: when `group_complete` is true, retire the transaction's chunks
/// (after the home write, which the install writer makes durable: a Store's
/// sink in production, `HomeIo::write_home` in the store's own tests).
#[derive(Debug)]
pub(crate) struct InstalledVersion {
    pub(crate) id: ObjectId,
    pub(crate) stamp: Stamp,
    pub(crate) superseded: bool,
    pub(crate) group: Option<Arc<InstallGroup>>,
    pub(crate) group_complete: bool,
}

#[derive(Debug, Default)]
pub(crate) struct AdvanceReport {
    pub(crate) objects_visited: usize,
    pub(crate) installed: Vec<InstalledVersion>,
    /// True when the budget ran out before every candidate was visited.
    pub(crate) more: bool,
}

/// Whether a store-wide sweep waits for a shard another thread holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SweepWait {
    /// Visit every pending shard and candidate, waiting for their locks: the
    /// callers that need everything the pins allow done before they go on
    /// (a GC reclaim, compaction, the drain after a rebase).
    Every,
    /// Skip a shard or candidate whose lock another thread holds. A skipped
    /// shard keeps its pending bit; under delayed install the sweep asks for
    /// the install service again, so the next service point visits it, as
    /// after a failed install. The drains every transaction end runs (MVCC
    /// Redo: every transaction defers its own install): the holder is
    /// another committer registering, or another drain installing, and the
    /// drain would wait behind its home write and flush for work that is
    /// either that holder's or the next drain's.
    SkipBusy,
}

// ---------------------------------------------------------------------------
// Counters

macro_rules! counters {
    ($($(#[$doc:meta])* $name:ident),* $(,)?) => {
        #[derive(Default)]
        pub(crate) struct HomeStoreCounters {
            $($(#[$doc])* pub(crate) $name: AtomicU64,)*
        }

        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
        pub(crate) struct HomeStoreCountersSnapshot {
            $(pub(crate) $name: u64,)*
        }

        impl HomeStoreCounters {
            pub(crate) fn snapshot(&self) -> HomeStoreCountersSnapshot {
                HomeStoreCountersSnapshot {
                    $($name: self.$name.load(Ordering::Relaxed),)*
                }
            }
        }

        #[cfg(test)]
        impl HomeStoreCountersSnapshot {
            /// Every counter by name, in declaration order (benchmark reports).
            pub(crate) fn fields(&self) -> Vec<(&'static str, u64)> {
                vec![$((stringify!($name), self.$name),)*]
            }
        }
    };
}

#[cfg(test)]
impl HomeStoreCountersSnapshot {
    /// The counters that are levels (a current value, a peak or a maximum),
    /// not running totals: a measurement window reports their value at its
    /// end rather than a difference.
    pub(crate) const LEVELS: &[&str] = &[
        "preimage_bytes_held",
        "preimage_bytes_held_peak",
        "preimage_entries",
        "preimage_entries_peak",
        "chains_resident",
        "old_read_chain_len_max",
        "redo_groups_retained",
        "redo_groups_retained_peak",
        "redo_log_blocks_retained_peak",
    ];
}

counters! {
    /// Sum of `Bytes` lengths (pre-images, uninstalled images), and its peak.
    preimage_bytes_held,
    preimage_bytes_held_peak,
    /// Number of `Bytes` entries, and its peak.
    preimage_entries,
    preimage_entries_peak,
    chains_resident,
    preimage_registered,
    preimage_dropped,
    /// Dropped by the `publish_object` call right after the commit point.
    preimage_dropped_at_publish,
    old_read_walks,
    old_read_chain_len_sum,
    old_read_chain_len_max,
    current_read_store_probes,
    /// Probes that found no chain: the caller reads the home directly.
    fast_path_hits,
    generation_retries,
    installs,
    /// Images skipped because a newer image was installed over them.
    installs_superseded,
    installs_blocked_by_snapshot,
    installs_blocked_by_gc_pin,
    install_flushes,
    /// Redo: time from an image being seen committed to the start of its
    /// install write, summed over installed and superseded images, and the
    /// number of those images.
    install_delay_ns,
    install_delay_samples,
    /// Redo: transactions whose redo chunks wait for a delayed install
    /// (gauge, current and peak), and the most committed image-log blocks the
    /// stores held back because of such waits (peak).
    redo_groups_retained,
    redo_groups_retained_peak,
    redo_log_blocks_retained_peak,
    /// Delayed install under MVCC: committed images an install pass left
    /// uninstalled because a snapshot older than their stamp was active
    /// (each image counted once).
    installs_deferred_by_snapshot,
    /// Images that left the store without being installed: superseded by
    /// a newer install, pruned, or made dead by an out-of-place publication
    /// of the object (their record is no longer the object's).
    images_superseded_uninstalled,
    /// Of those, the images made dead by an out-of-place publication.
    images_dead_after_out_of_place,
    /// MVCC snapshot reads the store answered from its own bytes (an older
    /// or uninstalled version, or, under delayed install, a home read under
    /// the shard lock).
    snapshot_reads_from_store,
    /// Of those, delayed install: the snapshot's version was the home's,
    /// read under the shard lock while a newer image waited.
    snapshot_home_reads,
    gc_e_overlay_hits,
    gc_e_home_reads,
    /// Retries of a marker home read because a writer touched the shard.
    gc_generation_retries,
    /// Total time GC E pins were held, summed over cycles.
    gc_pin_duration_ns,
    /// Unfinished interleaved cycles abandoned by recovery (marking progress
    /// that a crash made unusable; nothing was reclaimed).
    gc_progress_lost_on_crash,
    /// `reset()` calls (recovery replaced the storage under this store).
    store_resets,
    txn_aborts_due_to_cap,
    /// Homes overwritten in place at commit (`write_object_home`: Undo
    /// before the commit point, Redo right after it when nothing holds the
    /// image back), either addressing. Delayed Redo installs are `installs`.
    homes_written_in_place,
    // Rule B's `aborted_births_forgotten` and `orphan_births_dropped` are
    // the direct-chain registry's (`direct_chain::DirectChainCounters`),
    // counted in every logging scheme on offsets; the benchmark reports put
    // them beside these in `metrics.in_place`.
    /// The offset moving epoch over in-place homes skipped after a
    /// completed cycle, by deferral cause (`state::DirectMoveDeferral`,
    /// design Phase 4 notes): an MVCC snapshot or a pending commit, a GC E
    /// pin, an uninstalled Redo image, versions left in the store, and an
    /// image body of this runtime not yet retired.
    moving_epochs_skipped_snapshot,
    moving_epochs_skipped_gc_pin,
    moving_epochs_skipped_uninstalled_image,
    moving_epochs_skipped_store_versions,
    moving_epochs_skipped_image_body,
    /// The moving control's bootstrap deferred for the same causes (the GC
    /// call returns incomplete with transactions allowed).
    moving_bootstraps_deferred,
    /// Commit-time image-log retirement (`retire_committed_image_logs`):
    /// blocks retired, and retirement attempts of a block put off because an
    /// install group or a Redo commit born before the block closed still has
    /// live chunks (retried at a later commit).
    image_log_blocks_retired,
    image_log_blocks_held_by_install_group,
    /// Retirement attempts with candidates that a region-wide guard put off
    /// (a deferred or leftover chunk retirement, or this Store's own pending
    /// chunks).
    image_log_retirements_put_off_region_wide,
}

fn bump_max(cell: &AtomicU64, value: u64) {
    cell.fetch_max(value, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Store

struct ObjChain {
    /// The object whose home this chain describes.
    object: ObjectId,
    chain: VersionChain<HomeBody>,
    home: HomeLoc,
    groups: Vec<(Arc<CommitRecord>, Arc<InstallGroup>)>,
    /// Redo: when each uninstalled image was first seen committed by an
    /// `advance`/`publish` call (for `install_delay_ns`).
    published: Vec<(Arc<CommitRecord>, Option<Instant>)>,
    /// Redo: the newest stamp already counted in
    /// `installs_deferred_by_snapshot`. Images are registered in stamp order
    /// (R10), so an image is counted once: when a snapshot first defers it
    /// and its stamp is above this.
    deferred_through: Stamp,
    /// Out-of-place registrations that froze an `InHome` entry into
    /// `Bytes`: `(registering commit, frozen entry's commit)`. An abort flips
    /// that entry back (under delayed install it can lie below uninstalled
    /// images, so it is not the head).
    frozen: Vec<(Arc<CommitRecord>, Arc<CommitRecord>)>,
}

impl ObjChain {
    fn new(object: ObjectId, chain: VersionChain<HomeBody>, home: HomeLoc) -> Self {
        Self {
            object,
            chain,
            home,
            groups: Vec::new(),
            published: Vec::new(),
            deferred_through: BASELINE_TIMESTAMP,
            frozen: Vec::new(),
        }
    }
}

struct ShardState<K> {
    chains: HashMap<K, ObjChain>,
}

impl<K> Default for ShardState<K> {
    fn default() -> Self {
        Self {
            chains: HashMap::new(),
        }
    }
}

/// The deferred work a write section may leave in its shard, recorded in
/// [`PendingShards`] while the section holds the write lock. Every
/// `write_shard` caller names it.
#[derive(Clone, Copy)]
struct ShardWork {
    /// The section may leave a chain with more than one entry, which
    /// `advance_all` visits (a pre-image to drop, an image to install).
    advance: bool,
    /// The section may leave a chain with exactly one entry, which
    /// `collapsed_chain_candidates` visits.
    release: bool,
}

impl ShardWork {
    /// A registration pushes an entry: its chain has at least two.
    const GROWS: Self = Self {
        advance: true,
        release: false,
    };
    /// An install, a prune or an abort only removes entries, so it can leave
    /// a single one. A chain it leaves longer than one was already longer
    /// than one, so the shard's advance bit is already set.
    const SHRINKS: Self = Self {
        advance: false,
        release: true,
    };
    /// The section changes no chain's length (relocation, replacing a
    /// pending image) or only removes whole chains (release, reset).
    const KEEPS: Self = Self {
        advance: false,
        release: false,
    };
}

const _: () = assert!(SHARDS <= u64::BITS as usize);

/// The shards that may hold work for the two store-wide sweeps, one bit per
/// shard, so a sweep visits those shards only instead of read-locking all 64
/// on every call. Under MVCC Redo every transaction end drains the store
/// (its own snapshot deferred its installs), and two full sweeps per drain
/// were the commit path's largest wait at 16 workers.
///
/// Invariant, for each shard whenever no write section of it runs: a chain
/// with more than one entry implies its `advance` bit, a chain with exactly
/// one entry implies its `release` bit. It holds because
///
/// - a write section sets the bits of the work it may leave (`ShardWork`)
///   while it holds the write lock, so at its end the bit is set;
/// - a bit is cleared only by a sweep that holds the shard's read lock and
///   found no such chain. No write section runs under a read lock, so that
///   is the shard's state at the clear, and the next section that creates
///   such a chain sets the bit again after the clear.
///
/// A sweep loads the bits once at its start. A registration that completes
/// after the load is not visited by that sweep, as a registration after the
/// old sweep's read of its shard was not: it is installed by its own publish
/// or by the drain its install's blocker requests when it ends (MVCC Redo:
/// the committer's own snapshot, whose finish requests the install service
/// after the registration, in program order). See
/// `tests/transaction_gc_tla/home_store_pending_shards`.
#[derive(Default)]
struct PendingShards {
    advance: AtomicU64,
    release: AtomicU64,
}

impl PendingShards {
    /// Set the bits of `work` for shard `index`. Called under its write lock.
    /// The plain load first keeps a section whose bit is already set from
    /// writing the shared word: no clear of this bit can run concurrently (a
    /// clear needs this shard's read lock), so the load sees its current value.
    fn mark(&self, index: usize, work: ShardWork) {
        let bit = 1u64 << index;
        for (wanted, word) in [(work.advance, &self.advance), (work.release, &self.release)] {
            if wanted && word.load(Ordering::Relaxed) & bit == 0 {
                word.fetch_or(bit, Ordering::Release);
            }
        }
    }

    /// Clear shard `index`'s bit in `word`. Called under its read lock, by a
    /// sweep that found no work of that kind, or under its write lock.
    fn clear(word: &AtomicU64, index: usize) {
        let bit = 1u64 << index;
        if word.load(Ordering::Relaxed) & bit != 0 {
            word.fetch_and(!bit, Ordering::Release);
        }
    }
}

/// The shards set in `mask`, from shard `start` on, wrapping (round-robin
/// across calls, as the sweeps always were).
fn pending_shards_from(mask: u64, start: usize) -> impl Iterator<Item = usize> {
    let shift = (start % u64::BITS as usize) as u32;
    let mut rotated = mask.rotate_right(shift);
    core::iter::from_fn(move || {
        if rotated == 0 {
            return None;
        }
        let bit = rotated.trailing_zeros();
        rotated &= rotated - 1;
        Some(((bit + shift) % u64::BITS) as usize)
    })
}

/// What a lock-light [`HomeVersionStore::read`] found (test-only, as is
/// the read).
#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) enum ReadOutcome {
    /// The visible version is what the home holds. Validate the generation
    /// around the home read (see [`HomeVersionStore::read_home_checked`]).
    Home,
    /// An older (or uninstalled) version, in RAM.
    Bytes(Arc<[u8]>),
    /// No version is visible at that snapshot.
    NotVisible,
    /// The store has no chain for the object: read the home, validating the
    /// generation.
    NoChain,
}

/// The result of reading through the store under the shard lock
/// ([`HomeVersionStore::read_bytes`], the GC marker form).
#[derive(Clone, Debug)]
pub(crate) enum BytesRead {
    Overlay(Arc<[u8]>),
    Home(Vec<u8>),
    NotVisible,
    /// No chain: the object was never overwritten while the store watched, so
    /// the caller reads the home (validating the generation).
    NoChain,
}

/// [`HomeVersionStore::read_current_validated`]: the newest committed
/// version of a home, from the store or a validated copy of the home.
#[derive(Clone, Debug)]
pub(crate) enum CurrentRead {
    Overlay(Arc<[u8]>),
    Home(Vec<u8>),
}

/// What [`HomeVersionStore::read_home_checked`] found (test-only, as is the
/// read).
#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) enum CheckedRead {
    Overlay(Arc<[u8]>),
    Home(Vec<u8>),
    NotVisible,
}

/// [`HomeVersionStore::visible_entry`]: the entry visible at a snapshot, with
/// its stamp.
#[derive(Clone, Debug)]
pub(crate) enum StoreVisible {
    /// The store has no chain for the object.
    NoChain,
    /// The chain has no committed entry at or below the snapshot.
    NotVisible,
    /// An older version, in RAM.
    Bytes { stamp: Stamp, bytes: Arc<[u8]> },
    /// The visible version is what the home holds.
    Home { stamp: Stamp },
}

/// The region's store in this build: `HomeVersionStore` keyed by the
/// selected addressing's home key (`SelectedHomeKey`), so `DirectHomeKey`
/// under `transaction-address-offset` and `ObjectId` otherwise. No cfg of its
/// own; under Zero the type exists but no region builds one.
pub(crate) type SelectedHomeStore = HomeVersionStore<super::addressing::SelectedHomeKey>;

/// The store, generic over the key its chains are filed under (see
/// [`HomeKey`]); `HomeVersionStore` alone is the identity-keyed store.
pub(crate) struct HomeVersionStore<K: HomeKey = ObjectId> {
    config: HomeStoreConfig,
    shards: Vec<RwLock<ShardState<K>>>,
    generation: Vec<AtomicU64>,
    /// Keys that are not the identity: the key of every object with a chain.
    /// A leaf lock; taken under a shard lock, never the other way round.
    identities: RwLock<HashMap<ObjectId, K>>,
    /// Keys that are not the identity: bumped with every shard generation,
    /// so an identity-only reader validates a home read even while the
    /// object's chain (and so its shard) is being created.
    any_generation: AtomicU64,
    pins: Arc<PinSet>,
    io: Arc<dyn HomeIo>,
    counters: HomeStoreCounters,
    baseline: Arc<CommitRecord>,
    /// Stamp source for builds without MVCC (stamped at the commit LP).
    home_clock: AtomicU64,
    rotate: AtomicUsize,
    pending: PendingShards,
    /// Delayed install: a pin ended (a GC pin, an MVCC snapshot), so images
    /// it held back may now be installed. An install needs a Store's sink,
    /// which the site that ends a pin may not have: the flag asks the next
    /// Store call that owns one (`TransactionState::service_home_installs`).
    install_service: AtomicBool,
}

fn is_committed(commit: &CommitRecord) -> Option<Stamp> {
    match commit.state() {
        CommitState::Committed(stamp) => Some(stamp),
        CommitState::Pending | CommitState::Aborted => None,
    }
}

fn body_len(body: &HomeBody) -> u64 {
    match body {
        HomeBody::Bytes(bytes) => bytes.len() as u64,
        HomeBody::InHome => 0,
    }
}

/// R10: committed stamps strictly decrease from newest to oldest.
fn stamps_strictly_decrease(chain: &VersionChain<HomeBody>) -> bool {
    let mut previous: Option<Stamp> = None;
    for version in chain.iter() {
        if let Some(stamp) = is_committed(&version.commit) {
            if previous.is_some_and(|p| stamp >= p) {
                return false;
            }
            previous = Some(stamp);
        }
    }
    true
}

// Test-only: production stores, identity-keyed included, are built by
// `new_keyed` (`RegionHomeVersions::for_selected_scheme`).
#[cfg(test)]
impl HomeVersionStore {
    /// An identity-keyed store (object-table addressing, and unit tests).
    pub(crate) fn new(config: HomeStoreConfig, pins: Arc<PinSet>, io: Arc<dyn HomeIo>) -> Self {
        Self::new_keyed(config, pins, io)
    }
}

impl<K: HomeKey> HomeVersionStore<K> {
    pub(crate) fn new_keyed(
        config: HomeStoreConfig,
        pins: Arc<PinSet>,
        io: Arc<dyn HomeIo>,
    ) -> Self {
        Self {
            config,
            shards: (0..SHARDS).map(|_| RwLock::new(ShardState::default())).collect(),
            generation: (0..SHARDS).map(|_| AtomicU64::new(0)).collect(),
            identities: RwLock::new(HashMap::new()),
            any_generation: AtomicU64::new(0),
            pins,
            io,
            counters: HomeStoreCounters::default(),
            baseline: Arc::new(
                CommitRecord::committed_for_baseline(BASELINE_TIMESTAMP)
                    .expect("the baseline stamp is a valid committed stamp"),
            ),
            home_clock: AtomicU64::new(0),
            rotate: AtomicUsize::new(0),
            pending: PendingShards::default(),
            install_service: AtomicBool::new(false),
        }
    }

    /// Ask the next Store call with a sink to install what the pins now
    /// allow (see `install_service`). A read-modify-write, not a store: the
    /// drain that takes the flag then happens after every request made before
    /// it, not only the last one, so it sees the pending-shard bits each
    /// requester's registrations set (`PendingShards`).
    pub(crate) fn request_install_service(&self) {
        self.install_service.swap(true, Ordering::AcqRel);
    }

    /// Take the request made by `request_install_service`.
    pub(crate) fn take_install_service_request(&self) -> bool {
        self.install_service.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn install_service_requested(&self) -> bool {
        self.install_service.load(Ordering::Acquire)
    }

    pub(crate) fn counters(&self) -> &HomeStoreCounters {
        &self.counters
    }

    /// Redo: count one transaction whose redo chunks now wait for a delayed
    /// install (`redo_groups_retained`, and its peak). Returns the store's
    /// reset count, which `release_redo_group` takes back: `reset` zeroes
    /// the gauge, so a group counted before a reset is no longer in it.
    pub(crate) fn retain_redo_group(&self) -> u64 {
        let epoch = self.counters.store_resets.load(Ordering::Acquire);
        let now = self
            .counters
            .redo_groups_retained
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        self.counters
            .redo_groups_retained_peak
            .fetch_max(now, Ordering::Relaxed);
        epoch
    }

    /// Redo: the group `retain_redo_group` counted at reset count `epoch`
    /// retired. Uncounted only if no reset came between; the gauge never
    /// goes below zero (a plain decrement wrapped it to `u64::MAX` after a
    /// reset, and `redo_installs_outstanding` then held image logs forever).
    pub(crate) fn release_redo_group(&self, epoch: u64) {
        if self.counters.store_resets.load(Ordering::Acquire) != epoch {
            return;
        }
        let released = self.counters.redo_groups_retained.try_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |retained| retained.checked_sub(1),
        );
        debug_assert!(released.is_ok(), "redo_groups_retained released below zero");
    }

    pub(crate) fn snapshot(&self) -> HomeStoreCountersSnapshot {
        self.counters.snapshot()
    }

    /// Next commit stamp for builds without MVCC. Call at the commit LP, then
    /// `CommitRecord::commit(stamp)`. Stamps start at 1 (0 is the baseline).
    pub(crate) fn next_stamp(&self) -> Stamp {
        self.home_clock.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// The newest stamp handed out; valid as an E stamp when no commit is
    /// pending (exclusive admission).
    pub(crate) fn clock_now(&self) -> Stamp {
        self.home_clock.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn held_bytes(&self) -> u64 {
        self.counters.preimage_bytes_held.load(Ordering::Relaxed)
    }

    // -- locking helpers

    #[track_caller]
    fn read_shard(&self, index: usize) -> RwLockReadGuard<'_, ShardState<K>> {
        let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new(
            crate::runtime::vm::block_region::wait_timer::site(
                "w_home_shard_read",
                core::panic::Location::caller(),
            ),
        );
        self.shards[index]
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The write lock of shard `index`, recording in `pending` the work the
    /// caller's section may leave there (see [`PendingShards`]).
    #[track_caller]
    fn write_shard(&self, index: usize, work: ShardWork) -> RwLockWriteGuard<'_, ShardState<K>> {
        let guard = {
            let _timed = crate::runtime::vm::block_region::wait_timer::Timed::new(
                crate::runtime::vm::block_region::wait_timer::site(
                    "w_home_shard_write",
                    core::panic::Location::caller(),
                ),
            );
            self.shards[index]
                .write()
                .unwrap_or_else(PoisonError::into_inner)
        };
        self.pending.mark(index, work);
        guard
    }

    /// Test builds: the [`PendingShards`] invariant, checked for every shard
    /// under its read lock (no write section runs, so it must hold). A shard
    /// another thread holds is skipped rather than waited for, so the check
    /// adds no wait the sweep itself does not have.
    #[cfg(test)]
    fn assert_pending_covers_work(&self) {
        for index in 0..SHARDS {
            let shard = match self.shards[index].try_read() {
                Ok(shard) => shard,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => continue,
            };
            let bit = 1u64 << index;
            let advance = self.pending.advance.load(Ordering::Relaxed) & bit != 0;
            let release = self.pending.release.load(Ordering::Relaxed) & bit != 0;
            for object in shard.chains.values() {
                let len = object.chain.len();
                assert!(
                    advance || len <= 1,
                    "shard {index} holds a chain of {len} entries without its advance bit"
                );
                assert!(
                    release || len != 1,
                    "shard {index} holds a single-entry chain without its release bit"
                );
            }
        }
    }

    /// Test builds: the `(advance, release)` pending-shard bits.
    #[cfg(test)]
    fn pending_bits(&self) -> (u64, u64) {
        (
            self.pending.advance.load(Ordering::Acquire),
            self.pending.release.load(Ordering::Acquire),
        )
    }

    /// Seqlock writer side. The release fence keeps the home stores a
    /// caller makes after this call (the Undo home write after the
    /// registration, the Redo install after the first bump) from being
    /// reordered before the bump, so a reader whose copy saw any of those
    /// bytes sees the bump at its re-check (`validate_generation`).
    fn bump_generation(&self, shard: usize) {
        self.generation[shard].fetch_add(1, Ordering::Release);
        if !K::IDENTITY {
            self.any_generation.fetch_add(1, Ordering::Release);
        }
        fence(Ordering::Release);
    }

    // -- keys

    /// The key of `id`'s chain: the identity itself, or the indexed key of an
    /// existing chain (`None`: no chain).
    #[inline]
    fn key_of(&self, id: ObjectId) -> Option<K> {
        if K::IDENTITY {
            K::from_identity(id)
        } else {
            self.identities
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&id)
                .copied()
        }
    }

    /// The key a registration files `id`'s home under. A key that is not the
    /// identity names the home's location, so a chain cannot follow a home
    /// that moved: that is refused (offset homes never move while a chain
    /// exists; out-of-place publications of a chained object are object-table
    /// only).
    fn registration_key(&self, id: ObjectId, home: &HomeLoc) -> Result<K, HomeStoreError> {
        let key = K::for_home(id, home);
        if !K::IDENTITY {
            if let Some(existing) = self.key_of(id) {
                if existing != key {
                    return Err(HomeStoreError::Invariant(
                        "a home keyed by its location cannot move while it has a chain",
                    ));
                }
            }
        }
        Ok(key)
    }

    /// Index a new chain (keys that are not the identity). Called under the
    /// chain's shard write lock.
    fn index_chain(&self, id: ObjectId, key: K) {
        if !K::IDENTITY {
            self.identities
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id, key);
        }
    }

    /// Drop a released chain from the index. Called under its shard lock.
    fn unindex_chain(&self, id: ObjectId) {
        if !K::IDENTITY {
            self.identities
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
        }
    }

    // -- seqlock

    /// The counter that validates a home read of `id`: the shard generation
    /// of its key, or, for keys that are not the identity, the store-wide
    /// counter (the shard is unknown while the object has no chain).
    #[inline]
    fn generation_cell(&self, id: ObjectId) -> &AtomicU64 {
        match K::from_identity(id) {
            Some(key) if K::IDENTITY => &self.generation[key.shard()],
            _ => &self.any_generation,
        }
    }

    /// The generation of the shard of `id`. Load it before probing.
    pub(crate) fn generation(&self, id: ObjectId) -> u64 {
        self.generation_cell(id).load(Ordering::Acquire)
    }

    /// True when nothing in the shard changed since `before`. Call after the
    /// unlocked home read.
    pub(crate) fn validate_generation(&self, id: ObjectId, before: u64) -> bool {
        fence(Ordering::Acquire);
        self.generation_cell(id).load(Ordering::Relaxed) == before
    }

    /// Resolve `id` at `snapshot`, reading the home (through `read_home`)
    /// outside the lock and retrying while a writer overlaps. Test-only.
    #[cfg(test)]
    pub(crate) fn read_home_checked(
        &self,
        id: ObjectId,
        snapshot: Stamp,
        mut read_home: impl FnMut() -> crate::Result<Vec<u8>>,
    ) -> Result<CheckedRead, HomeStoreError> {
        loop {
            let before = self.generation(id);
            match self.read(id, snapshot) {
                ReadOutcome::Bytes(bytes) => return Ok(CheckedRead::Overlay(bytes)),
                ReadOutcome::NotVisible => return Ok(CheckedRead::NotVisible),
                ReadOutcome::Home | ReadOutcome::NoChain => {
                    let bytes = read_home()?;
                    if self.validate_generation(id, before) {
                        return Ok(CheckedRead::Home(bytes));
                    }
                    self.counters
                        .generation_retries
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    /// A validated current read: the newest committed version of `id`,
    /// whose home record is at `data_record_offset`, for a reader that does
    /// not exclude the object's committers (single-version optimistic or
    /// timestamp-ordering policies, `version_store::VALIDATED_HOME_READS`).
    ///
    /// Under the shard read lock the newest committed entry decides: `Bytes`
    /// (an Undo pre-image while a writer is pending, a Redo image not yet
    /// installed) is the answer; `InHome`, no chain, or a chain whose home is
    /// another record (the caller holds an older copy of the object) means
    /// `read_home` is called outside the lock and its result is kept only if
    /// the shard generation did not move (every chain mutation, and the
    /// Redo install before and after its home write, bumps it; Undo registers
    /// before its home write and flips after its restore). A pending entry is
    /// never answered, so the reader neither waits for nor sees an
    /// uncommitted writer. Model: `tests/transaction_gc_tla/inplace_occ`.
    pub(crate) fn read_current_validated(
        &self,
        id: ObjectId,
        data_record_offset: u64,
        mut read_home: impl FnMut() -> crate::Result<Vec<u8>>,
    ) -> crate::Result<CurrentRead> {
        loop {
            let before = self.generation(id);
            let answer = match self.key_of(id) {
                None => None,
                Some(key) => {
                    let shard = self.read_shard(key.shard());
                    match shard.chains.get(&key) {
                        Some(object) if object.home.data_record_offset == data_record_offset => {
                            match self.locate(object, NO_PIN) {
                                Some((HomeBody::Bytes(bytes), _, _)) => Some(bytes.clone()),
                                Some((HomeBody::InHome, _, _)) => None,
                                None => {
                                    return Err(crate::format_err!(
                                        "in-place home of {id:?} has no committed version"
                                    ));
                                }
                            }
                        }
                        _ => None,
                    }
                }
            };
            if let Some(bytes) = answer {
                return Ok(CurrentRead::Overlay(bytes));
            }
            let bytes = read_home()?;
            if self.validate_generation(id, before) {
                return Ok(CurrentRead::Home(bytes));
            }
            self.counters
                .generation_retries
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    // -- accounting

    fn try_reserve(&self, len: u64) -> Result<(), HomeStoreError> {
        let held = &self.counters.preimage_bytes_held;
        let cap = self.config.max_held_bytes;
        let mut current = held.load(Ordering::Relaxed);
        loop {
            if current.saturating_add(len) > cap {
                self.counters
                    .txn_aborts_due_to_cap
                    .fetch_add(1, Ordering::Relaxed);
                return Err(HomeStoreError::CapExceeded {
                    requested: len,
                    held: current,
                    cap,
                });
            }
            match held.compare_exchange_weak(
                current,
                current + len,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    bump_max(&self.counters.preimage_bytes_held_peak, current + len);
                    return Ok(());
                }
                Err(observed) => current = observed,
            }
        }
    }

    fn release(&self, len: u64) {
        if len != 0 {
            self.counters
                .preimage_bytes_held
                .fetch_sub(len, Ordering::AcqRel);
        }
    }

    fn entries_added(&self, count: u64) {
        let now = self
            .counters
            .preimage_entries
            .fetch_add(count, Ordering::Relaxed)
            + count;
        bump_max(&self.counters.preimage_entries_peak, now);
    }

    fn entries_removed(&self, count: u64) {
        self.counters
            .preimage_entries
            .fetch_sub(count, Ordering::Relaxed);
    }

    fn chain_created(&self) {
        self.counters
            .chains_resident
            .fetch_add(1, Ordering::Relaxed);
    }

    // -- Undo

    /// Undo, before the home write: push a pending `(commit, InHome)` and turn
    /// the previous head into `Bytes(before)`. `before` is the full record the
    /// home holds now. Fails with a retryable `CapExceeded` when the cap would
    /// be exceeded (nothing is changed). The caller must not write the home
    /// before this returns.
    ///
    /// A new chain's baseline entry is stamped with the baseline (0): without
    /// MVCC no reader is older than an object. MVCC callers use
    /// [`Self::register_pre_image_at`].
    pub(crate) fn register_pre_image(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
        home: HomeLoc,
        before: Arc<[u8]>,
    ) -> Result<(), HomeStoreError> {
        self.register_pre_image_at(commit, id, home, before, BASELINE_TIMESTAMP)
    }

    /// `register_pre_image` with the stamp of the version `before` belongs
    /// to: the object's newest committed stamp from every source (MVCC: its
    /// domain chain, this store and the coordinator baseline). It stamps a new
    /// chain's baseline entry, so a snapshot older than that version (for
    /// example older than the object's creation) finds no version here
    /// instead of `before`.
    ///
    /// The head of an existing chain is committed. `InHome` becomes
    /// `Bytes(before)` as usual. A committed `Bytes` head (no current caller
    /// leaves one; the branches mirror `RegisterPre` of `InPlaceMvcc.tla`) is
    /// kept if it is the newest version (`stamp >= predecessor`); otherwise
    /// `(predecessor, Bytes(before))` is pushed first.
    pub(crate) fn register_pre_image_at(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
        home: HomeLoc,
        before: Arc<[u8]>,
        predecessor: Stamp,
    ) -> Result<(), HomeStoreError> {
        enum Head {
            InHome,
            FrozenCurrent,
            FrozenStale,
        }
        if self.config.mode != HomeVersionMode::PreImage {
            return Err(HomeStoreError::WrongMode("register_pre_image needs PreImage"));
        }
        let len = before.len() as u64;
        let key = self.registration_key(id, &home)?;
        let index = key.shard();
        let mut shard = self.write_shard(index, ShardWork::GROWS);
        let mut bytes_entry = true;
        let created = match shard.chains.get_mut(&key) {
            Some(object) => {
                let head = match object.chain.iter().next() {
                    Some(head) => match (is_committed(&head.commit), &head.value) {
                        (Some(_), HomeBody::InHome) => Head::InHome,
                        (Some(stamp), HomeBody::Bytes(_)) if stamp >= predecessor => {
                            Head::FrozenCurrent
                        }
                        (Some(_), HomeBody::Bytes(_)) => Head::FrozenStale,
                        (None, _) => {
                            return Err(HomeStoreError::Invariant(
                                "pre-image over a pending or aborted head",
                            ));
                        }
                    },
                    None => return Err(HomeStoreError::Invariant("pre-image over an empty chain")),
                };
                match head {
                    Head::InHome => {
                        self.try_reserve(len)?;
                        if let Some(head) = object.chain.iter_mut().next() {
                            head.value = HomeBody::Bytes(before.clone());
                        }
                    }
                    Head::FrozenCurrent => bytes_entry = false,
                    Head::FrozenStale => {
                        let base = self.baseline_at(predecessor)?;
                        self.try_reserve(len)?;
                        object.chain.push_newest(base, HomeBody::Bytes(before.clone()));
                    }
                }
                object.chain.push_newest(commit.clone(), HomeBody::InHome);
                object.home = home;
                false
            }
            None => {
                let base = self.baseline_at(predecessor)?;
                let mut chain = VersionChain::new_baseline(base, HomeBody::Bytes(before))?;
                self.try_reserve(len)?;
                chain.push_newest(commit.clone(), HomeBody::InHome);
                shard.chains.insert(key, ObjChain::new(id, chain, home));
                self.index_chain(id, key);
                true
            }
        };
        self.bump_generation(index);
        drop(shard);
        if created {
            self.chain_created();
        }
        if bytes_entry {
            self.entries_added(1);
        }
        self.counters
            .preimage_registered
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// The committed record that stamps a baseline entry at `stamp`.
    fn baseline_at(&self, stamp: Stamp) -> Result<Arc<CommitRecord>, HomeStoreError> {
        if stamp == BASELINE_TIMESTAMP {
            return Ok(self.baseline.clone());
        }
        Ok(Arc::new(CommitRecord::committed_for_baseline(stamp)?))
    }

    /// MVCC, an object registered for an out-of-place publication: once the
    /// new record is installed, and before `commit` is stamped, point the
    /// object's entries at it (the pending `InHome` head stands for it). The
    /// GC marker's E read (`read_bytes`) follows this location. Returns
    /// whether the head was `commit`'s.
    pub(crate) fn relocate_home(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
        home: HomeLoc,
    ) -> Result<bool, HomeStoreError> {
        let key = self.registration_key(id, &home)?;
        let index = key.shard();
        let mut shard = self.write_shard(index, ShardWork::KEEPS);
        let object = shard
            .chains
            .get_mut(&key)
            .ok_or(HomeStoreError::Invariant("relocation without a chain"))?;
        let head_is_commit = object
            .chain
            .iter()
            .next()
            .is_some_and(|head| Arc::ptr_eq(&head.commit, commit));
        if !head_is_commit {
            return Err(HomeStoreError::Invariant("relocation: head is not this commit"));
        }
        object.home = home;
        self.bump_generation(index);
        Ok(true)
    }

    /// Undo abort, after the caller restored the home: remove the pending head
    /// and turn the previous head back into `InHome`. The order (restore, then
    /// flip) matters: flipping first lets a current reader read a torn home.
    pub(crate) fn abort_pre_image(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
    ) -> Result<(), HomeStoreError> {
        let key = self
            .key_of(id)
            .ok_or(HomeStoreError::Invariant("abort without a chain"))?;
        let index = key.shard();
        let mut shard = self.write_shard(index, ShardWork::SHRINKS);
        self.abort_pre_image_locked(&mut shard, index, commit, key)
    }

    /// Undo abort that restores the home itself, from the RAM pre-image, under
    /// the shard write lock, then flips. On an I/O error nothing changes and
    /// readers keep using the pre-image. Test-only.
    #[cfg(test)]
    pub(crate) fn abort_pre_image_restoring(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
    ) -> Result<(), HomeStoreError> {
        let key = self
            .key_of(id)
            .ok_or(HomeStoreError::Invariant("abort without a chain"))?;
        let index = key.shard();
        let mut shard = self.write_shard(index, ShardWork::SHRINKS);
        let (home, before) = {
            let object = shard
                .chains
                .get(&key)
                .ok_or(HomeStoreError::Invariant("abort without a chain"))?;
            let mut versions = object.chain.iter();
            let head = versions.next();
            let previous = versions.next();
            match (head, previous) {
                (
                    Some(head),
                    Some(Version {
                        value: HomeBody::Bytes(before),
                        ..
                    }),
                ) if Arc::ptr_eq(&head.commit, commit) => (object.home, before.clone()),
                _ => {
                    return Err(HomeStoreError::Invariant(
                        "abort: head is not this commit or has no pre-image",
                    ));
                }
            }
        };
        self.io.write_home(&home, &before)?;
        self.abort_pre_image_locked(&mut shard, index, commit, key)
    }

    fn abort_pre_image_locked(
        &self,
        shard: &mut ShardState<K>,
        index: usize,
        commit: &Arc<CommitRecord>,
        key: K,
    ) -> Result<(), HomeStoreError> {
        let object = shard
            .chains
            .get_mut(&key)
            .ok_or(HomeStoreError::Invariant("abort without a chain"))?;
        if !object.chain.remove_newest_for_commit(commit) {
            return Err(HomeStoreError::Invariant("abort: head is not this commit"));
        }
        let mut released = 0;
        if let Some(previous) = object.chain.iter_mut().next() {
            if let HomeBody::Bytes(bytes) = &previous.value {
                released = bytes.len() as u64;
                previous.value = HomeBody::InHome;
            }
        }
        self.bump_generation(index);
        self.release(released);
        if released != 0 {
            self.entries_removed(1);
        }
        Ok(())
    }

    // -- Redo

    /// Redo, before the commit point: push a pending `(commit, Bytes(after))`,
    /// creating `[(commit, after), (baseline, InHome)]` when there is no chain.
    /// Invisible to readers until `commit` is committed. `group` is retired
    /// when this image is installed or superseded.
    ///
    /// A new chain's base entry is stamped with the baseline (0): without
    /// MVCC no reader is older than an object. MVCC callers use
    /// [`Self::register_after_image_at`].
    pub(crate) fn register_after_image(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
        home: HomeLoc,
        after: Arc<[u8]>,
        group: Option<Arc<InstallGroup>>,
    ) -> Result<(), HomeStoreError> {
        self.register_after_image_at(commit, id, home, after, group, BASELINE_TIMESTAMP)
    }

    /// `register_after_image` with the stamp of the version the home holds:
    /// the object's newest committed stamp from every source (MVCC: its
    /// domains chain, this store and the coordinator baseline). It stamps a
    /// new chain's base `InHome` entry, so a snapshot older than that version
    /// (for example older than the object's creation) finds no version here
    /// instead of the home (`bad_redo_after_baseline_zero` of
    /// `InPlaceMvccRedo.tla`). An existing chain keeps its entries.
    pub(crate) fn register_after_image_at(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
        home: HomeLoc,
        after: Arc<[u8]>,
        group: Option<Arc<InstallGroup>>,
        predecessor: Stamp,
    ) -> Result<(), HomeStoreError> {
        if self.config.mode != HomeVersionMode::DelayedInstall {
            return Err(HomeStoreError::WrongMode(
                "register_after_image needs DelayedInstall",
            ));
        }
        let len = after.len() as u64;
        let key = self.registration_key(id, &home)?;
        self.try_reserve(len)?;
        let index = key.shard();
        let mut shard = self.write_shard(index, ShardWork::GROWS);
        let created = match shard.chains.get_mut(&key) {
            Some(object) => {
                if object
                    .chain
                    .iter()
                    .next()
                    .is_some_and(|head| matches!(head.commit.state(), CommitState::Pending))
                {
                    drop(shard);
                    self.release(len);
                    return Err(HomeStoreError::Invariant("after-image over a pending head"));
                }
                object.chain.push_newest(commit.clone(), HomeBody::Bytes(after));
                object.home = home;
                if let Some(group) = group {
                    object.groups.push((commit.clone(), group));
                }
                object.published.push((commit.clone(), None));
                false
            }
            None => {
                let chain = self.baseline_at(predecessor).and_then(|base| {
                    VersionChain::new_baseline(base, HomeBody::InHome).map_err(Into::into)
                });
                let mut chain = match chain {
                    Ok(chain) => chain,
                    Err(error) => {
                        drop(shard);
                        self.release(len);
                        return Err(error);
                    }
                };
                chain.push_newest(commit.clone(), HomeBody::Bytes(after));
                let mut object = ObjChain::new(id, chain, home);
                object.groups = group.map(|g| (commit.clone(), g)).into_iter().collect();
                object.published = vec![(commit.clone(), None)];
                shard.chains.insert(key, object);
                self.index_chain(id, key);
                true
            }
        };
        self.bump_generation(index);
        drop(shard);
        if created {
            self.chain_created();
        }
        self.entries_added(1);
        self.counters
            .preimage_registered
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// An in-place write of `id` by `commit`, before its commit point, in
    /// this store's mode: `image` is the record the home holds now (Undo,
    /// [`Self::register_pre_image_at`]; the caller writes the home after this
    /// returns) or the record it will hold (Redo,
    /// [`Self::register_after_image_at`]; installed after the commit point).
    /// `group` is the delayed install's retirement group (ignored by Undo).
    pub(crate) fn register_in_place_at(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
        home: HomeLoc,
        image: Arc<[u8]>,
        group: Option<Arc<InstallGroup>>,
        predecessor: Stamp,
    ) -> Result<(), HomeStoreError> {
        match self.config.mode {
            HomeVersionMode::PreImage => {
                self.register_pre_image_at(commit, id, home, image, predecessor)
            }
            HomeVersionMode::DelayedInstall => {
                self.register_after_image_at(commit, id, home, image, group, predecessor)
            }
        }
    }

    /// Abort a [`Self::register_in_place_at`] (Undo: after the caller restored
    /// the home).
    pub(crate) fn abort_in_place(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
    ) -> Result<(), HomeStoreError> {
        match self.config.mode {
            HomeVersionMode::PreImage => self.abort_pre_image(commit, id),
            HomeVersionMode::DelayedInstall => self.abort_after_image(commit, id),
        }
    }

    /// MVCC: `commit` publishes the store-chained object `id` out of place
    /// (as a new record), before its commit point. The object's newest
    /// committed `InHome` entry is frozen into `Bytes(the record the home
    /// holds)` and a pending `(commit, InHome)` is pushed; it stands for the
    /// new record once [`Self::relocate_home`] points the chain at it. So
    /// the store head stays the object's newest version (`FixRegisterOop` of
    /// `InPlaceMvcc.tla`).
    ///
    /// Undo: the `InHome` entry is the head and `before` is the home's record
    /// ([`Self::register_pre_image_at`]). Delayed install: committed
    /// uninstalled images may lie above the `InHome` entry; the frozen bytes
    /// are read from the home under the shard lock (`before`, read through
    /// the object heap, would be the newest image), and the images left
    /// between stay readable for snapshots but are never installed: their
    /// record is no longer the object's (`bad_redo_install_after_oop`).
    /// Their install groups are retired as superseded once `commit` is
    /// committed (the next advance of the object).
    pub(crate) fn register_out_of_place_at(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
        home: HomeLoc,
        before: Arc<[u8]>,
        predecessor: Stamp,
    ) -> Result<(), HomeStoreError> {
        if self.config.mode == HomeVersionMode::PreImage {
            return self.register_pre_image_at(commit, id, home, before, predecessor);
        }
        let key = self.registration_key(id, &home)?;
        let index = key.shard();
        let mut shard = self.write_shard(index, ShardWork::GROWS);
        let object = shard
            .chains
            .get_mut(&key)
            .ok_or(HomeStoreError::Invariant("out-of-place registration without a chain"))?;
        if object
            .chain
            .iter()
            .next()
            .is_some_and(|head| is_committed(&head.commit).is_none())
        {
            return Err(HomeStoreError::Invariant(
                "out-of-place registration over a pending or aborted head",
            ));
        }
        let position = object
            .chain
            .iter()
            .position(|version| {
                matches!(version.value, HomeBody::InHome) && is_committed(&version.commit).is_some()
            })
            .ok_or(HomeStoreError::Invariant(
                "out-of-place registration: no committed home entry",
            ))?;
        let current = self.io.read_home(&object.home)?;
        let len = current.len() as u64;
        self.try_reserve(len)?;
        let frozen = match object.chain.iter_mut().nth(position) {
            Some(version) => {
                version.value = HomeBody::Bytes(Arc::from(current));
                version.commit.clone()
            }
            None => unreachable!("the position was found above"),
        };
        object.chain.push_newest(commit.clone(), HomeBody::InHome);
        object.frozen.push((commit.clone(), frozen));
        object.home = home;
        self.bump_generation(index);
        drop(shard);
        self.entries_added(1);
        self.counters
            .preimage_registered
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Abort a [`Self::register_out_of_place_at`]: remove the pending head and
    /// flip the frozen entry back to `InHome` (under delayed install it is not
    /// the head, `bad_redo_abort_flips_head`). The home was never written.
    pub(crate) fn abort_out_of_place(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
    ) -> Result<(), HomeStoreError> {
        if self.config.mode == HomeVersionMode::PreImage {
            return self.abort_pre_image(commit, id);
        }
        let key = self
            .key_of(id)
            .ok_or(HomeStoreError::Invariant("abort without a chain"))?;
        let index = key.shard();
        let mut shard = self.write_shard(index, ShardWork::SHRINKS);
        let object = shard
            .chains
            .get_mut(&key)
            .ok_or(HomeStoreError::Invariant("abort without a chain"))?;
        let at = object
            .frozen
            .iter()
            .position(|(c, _)| Arc::ptr_eq(c, commit))
            .ok_or(HomeStoreError::Invariant("out-of-place abort: nothing frozen"))?;
        if !object.chain.remove_newest_for_commit(commit) {
            return Err(HomeStoreError::Invariant("abort: head is not this commit"));
        }
        let (_, frozen) = object.frozen.swap_remove(at);
        let mut released = 0;
        if let Some(version) = object
            .chain
            .iter_mut()
            .find(|version| Arc::ptr_eq(&version.commit, &frozen))
        {
            if let HomeBody::Bytes(bytes) = &version.value {
                released = bytes.len() as u64;
            }
            version.value = HomeBody::InHome;
        }
        self.bump_generation(index);
        drop(shard);
        self.release(released);
        if released != 0 {
            self.entries_removed(1);
        }
        Ok(())
    }

    /// Redo abort before the commit point: drop the pending head. Nothing was
    /// written to the home.
    pub(crate) fn abort_after_image(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
    ) -> Result<(), HomeStoreError> {
        let key = self
            .key_of(id)
            .ok_or(HomeStoreError::Invariant("abort without a chain"))?;
        let index = key.shard();
        let mut shard = self.write_shard(index, ShardWork::SHRINKS);
        let object = shard
            .chains
            .get_mut(&key)
            .ok_or(HomeStoreError::Invariant("abort without a chain"))?;
        let released = match object.chain.iter().next() {
            Some(head) if Arc::ptr_eq(&head.commit, commit) => body_len(&head.value),
            _ => return Err(HomeStoreError::Invariant("abort: head is not this commit")),
        };
        object.chain.remove_newest_for_commit(commit);
        object.groups.retain(|(c, _)| !Arc::ptr_eq(c, commit));
        object.published.retain(|(c, _)| !Arc::ptr_eq(c, commit));
        self.bump_generation(index);
        drop(shard);
        self.release(released);
        self.entries_removed(1);
        Ok(())
    }

    /// Delayed install, before the commit point: replace the pending
    /// after-image `commit` registered for `id` with `image`, of the same
    /// length. An addressing whose home images name records the same commit
    /// publishes (offsets) registers the draft at prepare and its durable
    /// encoding once the publications have their words
    /// (`HomeAddressing::finalize_home_updates`). No reader sees a pending
    /// entry, so nothing read the draft.
    pub(crate) fn replace_pending_after_image(
        &self,
        commit: &Arc<CommitRecord>,
        id: ObjectId,
        image: Arc<[u8]>,
    ) -> Result<(), HomeStoreError> {
        let key = self
            .key_of(id)
            .ok_or(HomeStoreError::Invariant("replace without a chain"))?;
        let index = key.shard();
        let mut shard = self.write_shard(index, ShardWork::KEEPS);
        let object = shard
            .chains
            .get_mut(&key)
            .ok_or(HomeStoreError::Invariant("replace without a chain"))?;
        let head = object
            .chain
            .iter_mut()
            .next()
            .filter(|head| Arc::ptr_eq(&head.commit, commit))
            .ok_or(HomeStoreError::Invariant("replace: head is not this commit"))?;
        match &mut head.value {
            HomeBody::Bytes(bytes)
                if matches!(head.commit.state(), CommitState::Pending)
                    && bytes.len() == image.len() =>
            {
                *bytes = image;
            }
            _ => {
                return Err(HomeStoreError::Invariant(
                    "replace: not a pending after-image of the same length",
                ));
            }
        }
        self.bump_generation(index);
        Ok(())
    }

    // -- retirement and install

    /// Call right after the commit record was committed. Undo: drop the
    /// entries no pin needs. Redo: install according to the policy, through
    /// the injected [`HomeIo`] (tests); production Redo callers use
    /// [`Self::publish_object_with`].
    pub(crate) fn publish_object(
        &self,
        id: ObjectId,
    ) -> Result<Vec<InstalledVersion>, HomeStoreError> {
        self.publish_inner(id, None)
    }

    /// `publish_object` writing the home through `writer`, the committing
    /// Store's own sink (the region store has no writer of its own).
    pub(crate) fn publish_object_with(
        &self,
        id: ObjectId,
        writer: HomeWriteFn<'_>,
    ) -> Result<Vec<InstalledVersion>, HomeStoreError> {
        self.publish_inner(id, Some(writer))
    }

    fn publish_inner(
        &self,
        id: ObjectId,
        writer: Option<HomeWriteFn<'_>>,
    ) -> Result<Vec<InstalledVersion>, HomeStoreError> {
        match self.config.mode {
            HomeVersionMode::PreImage => self.advance_inner(id, true, 1, writer),
            HomeVersionMode::DelayedInstall => match self.config.install_policy {
                InstallPolicy::AtPublish => self.advance_inner(id, true, 1, writer),
                #[cfg(test)]
                InstallPolicy::Lazy { batch } => {
                    self.advance_inner(id, true, batch.max(1), writer)
                }
            },
        }
    }

    /// Maintenance: drop entries no pin needs (Undo) or install every image
    /// the pins allow (Redo), whatever the install policy.
    pub(crate) fn advance_object(
        &self,
        id: ObjectId,
    ) -> Result<Vec<InstalledVersion>, HomeStoreError> {
        self.advance_inner(id, false, 1, None)
    }

    #[cfg(test)]
    pub(crate) fn advance_object_with(
        &self,
        id: ObjectId,
        writer: HomeWriteFn<'_>,
    ) -> Result<Vec<InstalledVersion>, HomeStoreError> {
        self.advance_inner(id, false, 1, Some(writer))
    }

    /// `advance_object` for up to `budget` objects that have more than one
    /// entry. Shards are visited round-robin across calls.
    ///
    /// Opportunistic ([`SweepWait::SkipBusy`]): the bounded advance at every
    /// snapshot finish. `drain_pre_images` visits everything.
    pub(crate) fn advance_all(&self, budget: usize) -> Result<AdvanceReport, HomeStoreError> {
        self.advance_all_inner(budget, None, SweepWait::SkipBusy)
    }

    pub(crate) fn advance_all_with(
        &self,
        budget: usize,
        writer: HomeWriteFn<'_>,
        wait: SweepWait,
    ) -> Result<AdvanceReport, HomeStoreError> {
        self.advance_all_inner(budget, Some(writer), wait)
    }

    fn advance_all_inner(
        &self,
        budget: usize,
        mut writer: Option<HomeWriteFn<'_>>,
        wait: SweepWait,
    ) -> Result<AdvanceReport, HomeStoreError> {
        let mut report = AdvanceReport::default();
        // Nothing to drop or install. A registration racing with this load is
        // advanced by its own publish or by the next call.
        if self.counters.preimage_entries.load(Ordering::Acquire) == 0 {
            return Ok(report);
        }
        #[cfg(test)]
        self.assert_pending_covers_work();
        let start = self.rotate.fetch_add(1, Ordering::Relaxed);
        // Only the shards that may hold a chain of more than one entry; the
        // same race with a concurrent registration as the load above.
        let pending = self.pending.advance.load(Ordering::Acquire);
        let mut skipped = false;
        for index in pending_shards_from(pending, start) {
            let candidates: Vec<K> = {
                let Some(shard) = self.sweep_read_shard(index, wait) else {
                    skipped = true;
                    continue;
                };
                let candidates: Vec<K> = shard
                    .chains
                    .iter()
                    .filter(|(_, object)| object.chain.len() > 1)
                    .map(|(key, _)| *key)
                    .collect();
                if candidates.is_empty() {
                    // The shard's state under its read lock: nothing to
                    // advance until a registration sets the bit again.
                    PendingShards::clear(&self.pending.advance, index);
                }
                candidates
            };
            for key in candidates {
                if report.objects_visited >= budget {
                    report.more = true;
                    self.after_sweep_skipped(skipped);
                    return Ok(report);
                }
                report.objects_visited += 1;
                let reborrowed: Option<HomeWriteFn<'_>> = match writer.as_mut() {
                    Some(w) => Some(&mut **w),
                    None => None,
                };
                match self.advance_key_in_sweep(key, reborrowed, wait)? {
                    Some(installed) => report.installed.extend(installed),
                    None => skipped = true,
                }
            }
        }
        self.after_sweep_skipped(skipped);
        Ok(report)
    }

    /// A sweep's read lock of shard `index`: `None` if `wait` is
    /// [`SweepWait::SkipBusy`] and another thread holds the shard's write lock.
    #[track_caller]
    fn sweep_read_shard(
        &self,
        index: usize,
        wait: SweepWait,
    ) -> Option<RwLockReadGuard<'_, ShardState<K>>> {
        match wait {
            SweepWait::Every => Some(self.read_shard(index)),
            SweepWait::SkipBusy => match self.shards[index].try_read() {
                Ok(shard) => Some(shard),
                Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => None,
            },
        }
    }

    /// A sweep's `advance_key`: `None` if `wait` is [`SweepWait::SkipBusy`]
    /// and another thread holds the key's shard.
    fn advance_key_in_sweep(
        &self,
        key: K,
        writer: Option<HomeWriteFn<'_>>,
        wait: SweepWait,
    ) -> Result<Option<Vec<InstalledVersion>>, HomeStoreError> {
        let index = key.shard();
        let shard = match wait {
            SweepWait::Every => self.write_shard(index, ShardWork::SHRINKS),
            SweepWait::SkipBusy => match self.shards[index].try_write() {
                Ok(shard) => shard,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            },
        };
        // The bits of a `write_shard` section (see `write_shard`).
        self.pending.mark(index, ShardWork::SHRINKS);
        self.advance_key_locked(shard, index, key, false, 1, writer)
            .map(Some)
    }

    /// A sweep skipped a busy shard or candidate: under delayed install the
    /// work there may be an image only a drain installs, so ask for the
    /// install service again (the pending bits keep the shard listed). Undo
    /// pruning needs no request: every snapshot finish advances again.
    fn after_sweep_skipped(&self, skipped: bool) {
        if skipped && self.config.mode == HomeVersionMode::DelayedInstall {
            self.request_install_service();
        }
    }

    fn advance_inner(
        &self,
        id: ObjectId,
        at_publish: bool,
        min_batch: usize,
        writer: Option<HomeWriteFn<'_>>,
    ) -> Result<Vec<InstalledVersion>, HomeStoreError> {
        match self.key_of(id) {
            Some(key) => self.advance_key(key, at_publish, min_batch, writer),
            None => Ok(Vec::new()),
        }
    }

    fn advance_key(
        &self,
        key: K,
        at_publish: bool,
        min_batch: usize,
        writer: Option<HomeWriteFn<'_>>,
    ) -> Result<Vec<InstalledVersion>, HomeStoreError> {
        let index = key.shard();
        let shard = self.write_shard(index, ShardWork::SHRINKS);
        self.advance_key_locked(shard, index, key, at_publish, min_batch, writer)
    }

    /// `advance_key` under the shard write lock the caller took (with
    /// `ShardWork::SHRINKS` marked).
    fn advance_key_locked(
        &self,
        mut shard: RwLockWriteGuard<'_, ShardState<K>>,
        index: usize,
        key: K,
        at_publish: bool,
        min_batch: usize,
        writer: Option<HomeWriteFn<'_>>,
    ) -> Result<Vec<InstalledVersion>, HomeStoreError> {
        let Some(object) = shard.chains.get_mut(&key) else {
            return Ok(Vec::new());
        };
        let id = object.object;
        debug_assert!(
            stamps_strictly_decrease(&object.chain),
            "per-object committed stamps must strictly increase (R10)"
        );
        // The pins are read under the shard lock so that an install and the
        // pin check are one step.
        let min_pin = self.pins.min_pin();
        match self.config.mode {
            HomeVersionMode::PreImage => {
                self.prune_pre_images(index, object, min_pin, at_publish);
                Ok(Vec::new())
            }
            HomeVersionMode::DelayedInstall => {
                let mut installed =
                    self.install_images(index, id, object, min_pin, min_batch, writer)?;
                // Below the newest committed `InHome` entry the chain holds
                // only pre-images (an out-of-place publication left them):
                // the Undo retention rule applies to them (rule 6 of the 6b
                // notes). An image left there is never installed; its group
                // is retired as superseded (rule 9).
                self.prune_below_home(index, object, min_pin);
                installed.extend(self.retire_dead_images(id, object));
                Ok(installed)
            }
        }
    }

    /// Delayed install: apply the pre-image retention rule to the entries at
    /// and below the newest committed `InHome` entry. Entries above it
    /// (uninstalled images, a pending head) are untouched.
    fn prune_below_home(&self, index: usize, object: &mut ObjChain, min_pin: Option<Stamp>) {
        let Some(home_at) = object.chain.iter().position(|version| {
            matches!(version.value, HomeBody::InHome) && is_committed(&version.commit).is_some()
        }) else {
            return;
        };
        if home_at + 1 >= object.chain.len() {
            return;
        }
        let horizon = min_pin.unwrap_or(NO_PIN);
        let mut kept_predecessor = false;
        let mut position = 0usize;
        let mut dropped = 0u64;
        let mut dropped_bytes = 0u64;
        object.chain.retain(|version| {
            let at = position;
            position += 1;
            if at < home_at {
                return true;
            }
            let keep = match version.commit.state() {
                CommitState::Pending => true,
                CommitState::Aborted => false,
                CommitState::Committed(stamp) => {
                    if stamp > horizon {
                        true
                    } else if !kept_predecessor {
                        kept_predecessor = true;
                        true
                    } else {
                        false
                    }
                }
            };
            if !keep {
                dropped += 1;
                dropped_bytes += body_len(&version.value);
            }
            keep
        });
        if dropped != 0 {
            self.bump_generation(index);
            self.release(dropped_bytes);
            self.entries_removed(dropped);
            self.counters
                .preimage_dropped
                .fetch_add(dropped, Ordering::Relaxed);
        }
    }

    /// Delayed install: retire, as superseded, the install group of every
    /// image that can no longer be installed: it lies below a committed
    /// `InHome` entry (an out-of-place publication moved the object to a new
    /// record, so recovery skips the image, `bad_redo_replay_ignores_record`)
    /// or it was pruned. Without this its group would hold the commit's redo
    /// chunks (and `redo_groups_retained`) forever. Also forgets the frozen
    /// entries of out-of-place registrations that are no longer pending.
    fn retire_dead_images(&self, id: ObjectId, object: &mut ObjChain) -> Vec<InstalledVersion> {
        object
            .frozen
            .retain(|(commit, _)| matches!(commit.state(), CommitState::Pending));
        let Some(home_at) = object.chain.iter().position(|version| {
            matches!(version.value, HomeBody::InHome) && is_committed(&version.commit).is_some()
        }) else {
            return Vec::new();
        };
        let mut dead = Vec::new();
        let mut at = 0;
        while at < object.groups.len() {
            let position = object
                .chain
                .iter()
                .position(|version| Arc::ptr_eq(&version.commit, &object.groups[at].0));
            if position.is_some_and(|position| position < home_at) {
                at += 1;
                continue;
            }
            let (commit, group) = object.groups.swap_remove(at);
            if position.is_some() {
                self.counters
                    .images_dead_after_out_of_place
                    .fetch_add(1, Ordering::Relaxed);
            }
            self.counters
                .images_superseded_uninstalled
                .fetch_add(1, Ordering::Relaxed);
            let group_complete = group.retire_one();
            dead.push(InstalledVersion {
                id,
                stamp: is_committed(&commit).unwrap_or(BASELINE_TIMESTAMP),
                superseded: true,
                group: Some(group),
                group_complete,
            });
        }
        if !dead.is_empty() {
            let chain = &object.chain;
            object.published.retain(|(c, _)| {
                chain
                    .iter()
                    .position(|v| Arc::ptr_eq(&v.commit, c))
                    .is_some_and(|position| position < home_at)
            });
        }
        dead
    }

    /// Undo: the retention rule of `prune_for_horizon` applied to `Bytes`
    /// entries. Pending and the newest committed entry are always kept.
    fn prune_pre_images(
        &self,
        index: usize,
        object: &mut ObjChain,
        min_pin: Option<Stamp>,
        at_publish: bool,
    ) {
        let horizon = min_pin.unwrap_or(NO_PIN);
        let mut kept_predecessor = false;
        let mut dropped = 0u64;
        let mut dropped_bytes = 0u64;
        object.chain.retain(|version| {
            let keep = match version.commit.state() {
                CommitState::Pending => true,
                CommitState::Aborted => matches!(version.value, HomeBody::InHome),
                CommitState::Committed(stamp) => {
                    if stamp > horizon {
                        true
                    } else if !kept_predecessor {
                        kept_predecessor = true;
                        true
                    } else {
                        matches!(version.value, HomeBody::InHome)
                    }
                }
            };
            if !keep {
                dropped += 1;
                dropped_bytes += body_len(&version.value);
            }
            keep
        });
        if dropped != 0 {
            self.bump_generation(index);
            self.release(dropped_bytes);
            self.entries_removed(dropped);
            self.counters
                .preimage_dropped
                .fetch_add(dropped, Ordering::Relaxed);
            if at_publish {
                self.counters
                    .preimage_dropped_at_publish
                    .fetch_add(dropped, Ordering::Relaxed);
            }
        }
    }

    /// Redo: install the newest committed image whose stamp is `<= min_pin`
    /// (so no pin needs the base or any image between), as one write plus flip
    /// under the shard lock, then drop everything older.
    ///
    /// An E pin needs no separate "E-blocked" rule: an image with stamp `> E`
    /// is held back by `min_pin <= E`, and an image with stamp `<= E` belongs
    /// to the E version, which stays readable through the entry that becomes
    /// `InHome`.
    fn install_images(
        &self,
        index: usize,
        id: ObjectId,
        object: &mut ObjChain,
        min_pin: Option<Stamp>,
        min_batch: usize,
        writer: Option<HomeWriteFn<'_>>,
    ) -> Result<Vec<InstalledVersion>, HomeStoreError> {
        // Aborted images are garbage.
        let mut aborted = 0u64;
        let mut aborted_bytes = 0u64;
        object.chain.retain(|version| {
            let keep = !(matches!(version.commit.state(), CommitState::Aborted)
                && matches!(version.value, HomeBody::Bytes(_)));
            if !keep {
                aborted += 1;
                aborted_bytes += body_len(&version.value);
            }
            keep
        });
        if aborted != 0 {
            self.bump_generation(index);
            self.release(aborted_bytes);
            self.entries_removed(aborted);
            self.counters
                .preimage_dropped
                .fetch_add(aborted, Ordering::Relaxed);
        }

        let Some(in_home) = object
            .chain
            .iter()
            .position(|version| matches!(version.value, HomeBody::InHome))
        else {
            return Ok(Vec::new());
        };
        // Committed uninstalled images above the base, newest first.
        let uninstalled: Vec<(usize, Stamp)> = object
            .chain
            .iter()
            .enumerate()
            .take(in_home)
            .filter_map(|(position, version)| {
                is_committed(&version.commit).map(|stamp| (position, stamp))
            })
            .collect();
        if uninstalled.is_empty() {
            return Ok(Vec::new());
        }
        // Every image in `published` is still in the chain above its base
        // (installed, superseded and aborted ones were removed), so a
        // committed one without a time is first seen committed now.
        let seen = Instant::now();
        for (commit, first_seen) in object.published.iter_mut() {
            if first_seen.is_none() && is_committed(commit).is_some() {
                *first_seen = Some(seen);
            }
        }
        if uninstalled.len() < min_batch {
            return Ok(Vec::new());
        }
        let horizon = min_pin.unwrap_or(NO_PIN);
        let eligible = uninstalled.iter().position(|(_, stamp)| *stamp <= horizon);
        let blocked_stamp = match eligible {
            Some(0) => None,
            Some(first) => Some(uninstalled[first - 1].1),
            None => uninstalled.last().map(|(_, stamp)| *stamp),
        };
        if let Some(blocked) = blocked_stamp {
            let snapshot_pin = self.pins.min_snapshot_pin();
            if snapshot_pin.is_some_and(|pin| pin < blocked) {
                self.counters
                    .installs_blocked_by_snapshot
                    .fetch_add(1, Ordering::Relaxed);
                // Each image a snapshot holds back, once: the committed
                // images left uninstalled (above the target, or every one if
                // none is eligible) with a stamp above the snapshot pin and
                // above the newest one already counted.
                let floor = snapshot_pin
                    .unwrap_or(NO_PIN)
                    .max(object.deferred_through);
                let left = &uninstalled[..eligible.unwrap_or(uninstalled.len())];
                let newly = left.iter().filter(|(_, stamp)| *stamp > floor).count();
                if let Some((_, newest)) = left.first() {
                    object.deferred_through = object.deferred_through.max(*newest);
                }
                self.counters
                    .installs_deferred_by_snapshot
                    .fetch_add(newly as u64, Ordering::Relaxed);
            }
            if self.pins.min_gc_pin().is_some_and(|pin| pin < blocked) {
                self.counters
                    .installs_blocked_by_gc_pin
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        let Some(eligible) = eligible else {
            return Ok(Vec::new());
        };
        let (target, _) = uninstalled[eligible];
        let image = match object.chain.iter().nth(target).map(|v| &v.value) {
            Some(HomeBody::Bytes(bytes)) => bytes.clone(),
            _ => return Err(HomeStoreError::Invariant("install target has no bytes")),
        };

        // The write and the flip are one step: the caller of any reader holds
        // the shard read lock or validates the generation, which is bumped
        // before the write starts and again after the flip.
        self.bump_generation(index);
        let write_started = Instant::now();
        match writer {
            Some(write) => write(&object.home, &image)?,
            None => self.io.write_home(&object.home, &image)?,
        }
        self.counters.install_flushes.fetch_add(1, Ordering::Relaxed);

        let retired: Vec<(Arc<CommitRecord>, Stamp)> = uninstalled[eligible..]
            .iter()
            .filter_map(|(position, stamp)| {
                object
                    .chain
                    .iter()
                    .nth(*position)
                    .map(|version| (version.commit.clone(), *stamp))
            })
            .collect();
        if let Some(version) = object.chain.iter_mut().nth(target) {
            version.value = HomeBody::InHome;
        }
        let mut position = 0usize;
        let mut dropped_bytes = 0u64;
        object.chain.retain(|version| {
            let keep = position <= target;
            position += 1;
            if !keep {
                dropped_bytes += body_len(&version.value);
            }
            keep
        });
        self.bump_generation(index);

        let image_len = image.len() as u64;
        self.release(image_len + dropped_bytes);
        // The installed entry stopped being a Bytes entry; superseded ones
        // were Bytes entries; the old base was not.
        let bytes_entries_dropped = 1 + (retired.len() as u64 - 1);
        self.entries_removed(bytes_entries_dropped);
        self.counters
            .preimage_dropped
            .fetch_add(retired.len() as u64 - 1, Ordering::Relaxed);
        self.counters.installs.fetch_add(1, Ordering::Relaxed);
        self.counters
            .installs_superseded
            .fetch_add(retired.len() as u64 - 1, Ordering::Relaxed);
        self.counters
            .images_superseded_uninstalled
            .fetch_add(retired.len() as u64 - 1, Ordering::Relaxed);

        let mut installed = Vec::with_capacity(retired.len());
        for (number, (commit, stamp)) in retired.into_iter().enumerate() {
            let group = object
                .groups
                .iter()
                .position(|(c, _)| Arc::ptr_eq(c, &commit))
                .map(|at| object.groups.swap_remove(at).1);
            let group_complete = group.as_ref().is_some_and(|g| g.retire_one());
            let delay = object
                .published
                .iter()
                .position(|(c, _)| Arc::ptr_eq(c, &commit))
                .map(|at| object.published.swap_remove(at).1)
                .flatten()
                .map_or(0, |seen| {
                    u64::try_from(write_started.saturating_duration_since(seen).as_nanos())
                        .unwrap_or(u64::MAX)
                });
            self.counters
                .install_delay_ns
                .fetch_add(delay, Ordering::Relaxed);
            self.counters
                .install_delay_samples
                .fetch_add(1, Ordering::Relaxed);
            installed.push(InstalledVersion {
                id,
                stamp,
                superseded: number != 0,
                group,
                group_complete,
            });
        }
        // Entries of aborted images that were dropped above are gone too.
        let chain = &object.chain;
        object
            .published
            .retain(|(c, _)| chain.iter().any(|v| Arc::ptr_eq(&v.commit, c)));
        Ok(installed)
    }

    /// Undo: prune every chain down to what the pins need, without releasing
    /// any chain.
    pub(crate) fn drain_pre_images(&self) -> Result<(), HomeStoreError> {
        loop {
            if !self.advance_all_inner(4096, None, SweepWait::Every)?.more {
                return Ok(());
            }
        }
    }

    /// Delayed install: install every image the pins allow through the
    /// caller's sink, without releasing any chain. Returns every installed or
    /// superseded image so the caller can reach the retirement of the groups
    /// that completed.
    ///
    /// With [`SweepWait::SkipBusy`] a shard or image another thread holds is
    /// left for the next service point (the install service is requested
    /// again); [`SweepWait::Every`] waits for it.
    pub(crate) fn drain_installs_with(
        &self,
        writer: HomeWriteFn<'_>,
        wait: SweepWait,
    ) -> Result<Vec<InstalledVersion>, HomeStoreError> {
        let mut installed = Vec::new();
        loop {
            let report = self.advance_all_with(4096, &mut *writer, wait)?;
            installed.extend(report.installed);
            if !report.more {
                return Ok(installed);
            }
        }
    }

    /// Redo: the number of committed-but-uninstalled images plus pending ones
    /// the store holds (`Bytes` entries).
    pub(crate) fn uninstalled_entries(&self) -> u64 {
        self.counters.preimage_entries.load(Ordering::Relaxed)
    }

    /// No chain, no held bytes: what compaction and recovery require.
    pub(crate) fn is_drained(&self) -> bool {
        let c = &self.counters;
        c.chains_resident.load(Ordering::Relaxed) == 0
            && c.preimage_entries.load(Ordering::Relaxed) == 0
            && c.preimage_bytes_held.load(Ordering::Relaxed) == 0
    }

    // -- reset

    /// Forget every chain, the bytes they hold and every GC pin. Only for the
    /// recovery admission: no reader exists and the durable log, not this RAM
    /// store, is authoritative. Counts the call in `store_resets`.
    pub(crate) fn reset(&self) {
        let mut chains = 0u64;
        let mut entries = 0u64;
        let mut bytes = 0u64;
        for index in 0..SHARDS {
            let mut shard = self.write_shard(index, ShardWork::KEEPS);
            for object in shard.chains.values() {
                chains += 1;
                for version in object.chain.iter() {
                    if let HomeBody::Bytes(body) = &version.value {
                        entries += 1;
                        bytes += body.len() as u64;
                    }
                }
            }
            shard.chains.clear();
            // The shard is empty and its write lock is held.
            PendingShards::clear(&self.pending.advance, index);
            PendingShards::clear(&self.pending.release, index);
            self.bump_generation(index);
        }
        if !K::IDENTITY {
            self.identities
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
        self.release(bytes);
        self.entries_removed(entries);
        self.counters
            .chains_resident
            .fetch_sub(chains, Ordering::Relaxed);
        self.pins.clear_gc_pins();
        self.install_service.store(false, Ordering::Release);
        // Deferred retirements of the old storage never complete; recovery
        // replays or discards their chunks.
        // Count the reset first: a group retained from here on is in the new
        // gauge (`retain_redo_group` reads the count before it adds).
        self.counters.store_resets.fetch_add(1, Ordering::AcqRel);
        self.counters.redo_groups_retained.store(0, Ordering::Release);
    }

    // -- reads

    /// Resolve `id` at `snapshot` without reading the home. See
    /// [`ReadOutcome`]. Test-only: production reads go through
    /// `read_current_validated`, `read_bytes` and `visible_entry`.
    #[cfg(test)]
    pub(crate) fn read(&self, id: ObjectId, snapshot: Stamp) -> ReadOutcome {
        self.counters
            .current_read_store_probes
            .fetch_add(1, Ordering::Relaxed);
        let Some(key) = self.key_of(id) else {
            self.counters.fast_path_hits.fetch_add(1, Ordering::Relaxed);
            return ReadOutcome::NoChain;
        };
        let shard = self.read_shard(key.shard());
        let Some(object) = shard.chains.get(&key) else {
            self.counters.fast_path_hits.fetch_add(1, Ordering::Relaxed);
            return ReadOutcome::NoChain;
        };
        match self.locate(object, snapshot) {
            Some((HomeBody::Bytes(bytes), walked, old)) => {
                if old {
                    self.note_old_read(walked);
                }
                ReadOutcome::Bytes(bytes.clone())
            }
            Some((HomeBody::InHome, _, _)) => {
                self.counters.fast_path_hits.fetch_add(1, Ordering::Relaxed);
                ReadOutcome::Home
            }
            None => ReadOutcome::NotVisible,
        }
    }

    /// The GC marker form: the version visible at `snapshot` (E), read under
    /// the shard read lock, including the home bytes for an `InHome` entry.
    /// Never reads the home directly for an object that has a chain, which is
    /// what makes a Redo image committed before E but not yet installed
    /// visible to the marker.
    pub(crate) fn read_bytes(
        &self,
        id: ObjectId,
        snapshot: Stamp,
    ) -> Result<BytesRead, HomeStoreError> {
        let Some(key) = self.key_of(id) else {
            return Ok(BytesRead::NoChain);
        };
        let shard = self.read_shard(key.shard());
        let Some(object) = shard.chains.get(&key) else {
            return Ok(BytesRead::NoChain);
        };
        match self.locate(object, snapshot) {
            Some((HomeBody::Bytes(bytes), walked, old)) => {
                if old {
                    self.note_old_read(walked);
                }
                self.counters
                    .gc_e_overlay_hits
                    .fetch_add(1, Ordering::Relaxed);
                Ok(BytesRead::Overlay(bytes.clone()))
            }
            Some((HomeBody::InHome, _, _)) => {
                let bytes = self.io.read_home(&object.home)?;
                self.counters
                    .gc_e_home_reads
                    .fetch_add(1, Ordering::Relaxed);
                Ok(BytesRead::Home(bytes))
            }
            None => Ok(BytesRead::NotVisible),
        }
    }

    /// Redo, current readers: the newest committed image of `id` when it is
    /// not in the home yet (committed, uninstalled), else `None` and the
    /// caller reads the home. Cheap when the store holds no chain at all.
    ///
    /// An uninstalled image is a committed `Bytes` entry above every entry the
    /// home stands for. A pending `InHome` head (an out-of-place publication
    /// whose new record is installed but not yet stamped) stands for the
    /// record the caller reads, so the images below it are not that record's
    /// newest version; neither is a frozen pre-image.
    ///
    /// For current readers only. A lock-based current reader excludes the
    /// object's writers, so no image of `id` can be registered or committed
    /// while it reads; installs of older images happen only while a newer
    /// uninstalled image exists, in which case this returns that newest
    /// image. MVCC snapshot readers never come here for a store-chained
    /// object: their version is answered by the store under its shard lock
    /// ([`Self::visible_entry_reading_home`]), because a commit stamped
    /// during their read would make its image the newest committed one.
    pub(crate) fn current_uninstalled_image(
        &self,
        id: ObjectId,
        data_record_offset: u64,
    ) -> Option<Arc<[u8]>> {
        if self.counters.chains_resident.load(Ordering::Acquire) == 0 {
            return None;
        }
        let key = self.key_of(id)?;
        let shard = self.read_shard(key.shard());
        let object = shard.chains.get(&key)?;
        if object.home.data_record_offset != data_record_offset {
            // A record handle for another copy of the object (GC moved it).
            return None;
        }
        for version in object.chain.iter() {
            match (&version.value, version.commit.state()) {
                (_, CommitState::Aborted) | (HomeBody::Bytes(_), CommitState::Pending) => {}
                (HomeBody::InHome, _) => return None,
                (HomeBody::Bytes(bytes), CommitState::Committed(_)) => {
                    return Some(bytes.clone());
                }
            }
        }
        None
    }

    /// The visible body, how many entries were walked, and whether the entry
    /// is older than the newest committed one.
    fn locate<'a>(
        &self,
        object: &'a ObjChain,
        snapshot: Stamp,
    ) -> Option<(&'a HomeBody, u64, bool)> {
        self.locate_stamped(object, snapshot)
            .map(|(body, _, walked, old)| (body, walked, old))
    }

    /// `locate` with the stamp of the visible entry.
    fn locate_stamped<'a>(
        &self,
        object: &'a ObjChain,
        snapshot: Stamp,
    ) -> Option<(&'a HomeBody, Stamp, u64, bool)> {
        let mut seen_committed = false;
        for (position, version) in object.chain.iter().enumerate() {
            if let Some(stamp) = is_committed(&version.commit) {
                if stamp <= snapshot {
                    return Some((&version.value, stamp, position as u64 + 1, seen_committed));
                }
                seen_committed = true;
            }
        }
        None
    }

    /// MVCC readers: the entry visible at `snapshot` with its stamp, so the
    /// caller can compare it with the object's other version source (the
    /// MVCC domains). A pending or aborted entry is never visible. Holds the
    /// shard read lock only for the lookup; an `InHome` answer is safe to
    /// follow with a home read only while no writer can register for the
    /// object (the MVCC caller holds the domains lock, which every MVCC
    /// registration takes).
    pub(crate) fn visible_entry(&self, id: ObjectId, snapshot: Stamp) -> StoreVisible {
        self.counters
            .current_read_store_probes
            .fetch_add(1, Ordering::Relaxed);
        let Some(key) = self.key_of(id) else {
            self.counters.fast_path_hits.fetch_add(1, Ordering::Relaxed);
            return StoreVisible::NoChain;
        };
        let shard = self.read_shard(key.shard());
        let Some(object) = shard.chains.get(&key) else {
            self.counters.fast_path_hits.fetch_add(1, Ordering::Relaxed);
            return StoreVisible::NoChain;
        };
        match self.locate_stamped(object, snapshot) {
            Some((HomeBody::Bytes(bytes), stamp, walked, old)) => {
                if old {
                    self.note_old_read(walked);
                }
                StoreVisible::Bytes {
                    stamp,
                    bytes: bytes.clone(),
                }
            }
            Some((HomeBody::InHome, stamp, _, _)) => StoreVisible::Home { stamp },
            None => StoreVisible::NotVisible,
        }
    }

    /// Delayed install, MVCC readers: [`Self::visible_entry`], with an
    /// `InHome` answer read from the home under the same shard read lock and
    /// returned as `Bytes`. Under delayed install the record a reader would
    /// otherwise read (through the object heap's overlay) is the newest
    /// committed image, which a commit stamped during the read can make newer
    /// than the snapshot; an install, the only home write, needs the shard
    /// write lock, so the bytes read here are the visible version.
    pub(crate) fn visible_entry_reading_home(
        &self,
        id: ObjectId,
        snapshot: Stamp,
    ) -> Result<StoreVisible, HomeStoreError> {
        self.counters
            .current_read_store_probes
            .fetch_add(1, Ordering::Relaxed);
        let Some(key) = self.key_of(id) else {
            self.counters.fast_path_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(StoreVisible::NoChain);
        };
        let shard = self.read_shard(key.shard());
        let Some(object) = shard.chains.get(&key) else {
            self.counters.fast_path_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(StoreVisible::NoChain);
        };
        Ok(match self.locate_stamped(object, snapshot) {
            Some((HomeBody::Bytes(bytes), stamp, walked, old)) => {
                if old {
                    self.note_old_read(walked);
                }
                StoreVisible::Bytes {
                    stamp,
                    bytes: bytes.clone(),
                }
            }
            Some((HomeBody::InHome, stamp, walked, old)) => {
                if old {
                    self.note_old_read(walked);
                }
                let bytes = self.io.read_home(&object.home)?;
                self.counters
                    .snapshot_home_reads
                    .fetch_add(1, Ordering::Relaxed);
                StoreVisible::Bytes {
                    stamp,
                    bytes: Arc::from(bytes),
                }
            }
            None => StoreVisible::NotVisible,
        })
    }

    /// Count one MVCC snapshot read answered from the store's bytes.
    pub(crate) fn note_snapshot_read_from_store(&self) {
        self.counters
            .snapshot_reads_from_store
            .fetch_add(1, Ordering::Relaxed);
    }

    fn note_old_read(&self, walked: u64) {
        self.counters.old_read_walks.fetch_add(1, Ordering::Relaxed);
        self.counters
            .old_read_chain_len_sum
            .fetch_add(walked, Ordering::Relaxed);
        bump_max(&self.counters.old_read_chain_len_max, walked);
    }

    // -- introspection and residency

    /// Newest committed stamp of the chain, for certification
    /// (`latest_committed_timestamp`). `None` when the store has no chain.
    pub(crate) fn latest_committed_stamp(&self, id: ObjectId) -> Option<Stamp> {
        let key = self.key_of(id)?;
        let shard = self.read_shard(key.shard());
        shard
            .chains
            .get(&key)
            .and_then(|object| object.chain.newest_committed_timestamp())
    }

    /// The record the chain of `id` stands for (its `InHome` entry), if the
    /// store has a chain.
    pub(crate) fn home_location(&self, id: ObjectId) -> Option<HomeLoc> {
        let key = self.key_of(id)?;
        let shard = self.read_shard(key.shard());
        shard.chains.get(&key).map(|object| object.home)
    }

    pub(crate) fn chain_len(&self, id: ObjectId) -> usize {
        let Some(key) = self.key_of(id) else {
            return 0;
        };
        let shard = self.read_shard(key.shard());
        shard.chains.get(&key).map_or(0, |object| object.chain.len())
    }

    /// `release_collapsed_chains` for one object: drop its chain when it was
    /// collapsed to a single committed `InHome` entry. For builds with no
    /// certification consumer of the chain (no MVCC), which call it right
    /// after `publish_object` so that, without pins, the store holds nothing.
    /// Returns whether a chain was released.
    pub(crate) fn release_collapsed_object(&self, id: ObjectId) -> bool {
        let Some(key) = self.key_of(id) else {
            return false;
        };
        let index = key.shard();
        let mut shard = self.write_shard(index, ShardWork::KEEPS);
        let collapsed = shard.chains.get(&key).is_some_and(|object| {
            object.chain.len() == 1
                && object.groups.is_empty()
                && object.chain.iter().all(|version| {
                    matches!(version.value, HomeBody::InHome)
                        && is_committed(&version.commit).is_some()
                })
        });
        if collapsed {
            shard.chains.remove(&key);
            self.unindex_chain(id);
            self.bump_generation(index);
            self.counters
                .chains_resident
                .fetch_sub(1, Ordering::Relaxed);
        }
        collapsed
    }

    /// Residency bound: a chain that was collapsed to a single committed
    /// `InHome` entry stays resident for certification. At rebase (no
    /// snapshots, no pending commits) the caller may release such chains.
    /// Returns the number released.
    pub(crate) fn release_collapsed_chains(&self) -> usize {
        self.release_collapsed_chains_where(|_, _| true)
    }

    /// `release_collapsed_chains` limited to the chains for which
    /// `releasable(id, stamp)` holds, `stamp` being the chain's only (committed
    /// `InHome`) entry. MVCC passes a predicate that keeps a chain while a
    /// snapshot might certify against its stamp or another version source
    /// still describes the object.
    pub(crate) fn release_collapsed_chains_where(
        &self,
        mut releasable: impl FnMut(ObjectId, Stamp) -> bool,
    ) -> usize {
        let mut released = 0;
        for index in 0..SHARDS {
            let mut shard = self.write_shard(index, ShardWork::KEEPS);
            let doomed: Vec<(K, ObjectId)> = shard
                .chains
                .iter()
                .filter(|(_, object)| {
                    Self::collapsed_stamp(object)
                        .is_some_and(|stamp| releasable(object.object, stamp))
                })
                .map(|(key, object)| (*key, object.object))
                .collect();
            for (key, id) in &doomed {
                shard.chains.remove(key);
                self.unindex_chain(*id);
            }
            let gone = doomed.len();
            if gone != 0 {
                self.bump_generation(index);
                released += gone;
            }
        }
        self.counters
            .chains_resident
            .fetch_sub(released as u64, Ordering::Relaxed);
        released
    }

    /// The stamp of a chain collapsed to its single committed `InHome` entry
    /// with no install group left, the only chains a release may drop.
    fn collapsed_stamp(object: &ObjChain) -> Option<Stamp> {
        if object.chain.len() != 1 || !object.groups.is_empty() {
            return None;
        }
        object.chain.iter().next().and_then(|version| {
            matches!(version.value, HomeBody::InHome)
                .then(|| is_committed(&version.commit))
                .flatten()
        })
    }

    /// The objects whose chains are collapsed (`collapsed_stamp`) at a stamp
    /// at or below `max_stamp`, found under the shard read locks only. A
    /// candidate list for `release_collapsed_objects_where`, which decides
    /// each one again under its shard's write lock, so a chain that changed
    /// in between is kept.
    ///
    /// Visits only the shards whose release bit is set ([`PendingShards`]).
    /// A shard's bit is cleared only when it holds no single-entry chain at
    /// all, not when its single-entry chains are merely above `max_stamp`
    /// or not collapsed: those can become releasable without any write
    /// section of the shard (the horizon advances, the commit is stamped,
    /// the domains drop the object's chain), so their shard is visited again.
    ///
    /// With [`SweepWait::SkipBusy`] a shard another thread holds is skipped
    /// and keeps its bit: its chains wait for a later release, as one that
    /// collapses after the scan does.
    pub(crate) fn collapsed_chain_candidates(
        &self,
        max_stamp: Stamp,
        wait: SweepWait,
    ) -> Vec<ObjectId> {
        #[cfg(test)]
        self.assert_pending_covers_work();
        let mut candidates = Vec::new();
        let pending = self.pending.release.load(Ordering::Acquire);
        for index in pending_shards_from(pending, 0) {
            let Some(shard) = self.sweep_read_shard(index, wait) else {
                continue;
            };
            let mut single = false;
            candidates.extend(
                shard
                    .chains
                    .values()
                    .filter(|object| {
                        single |= object.chain.len() == 1;
                        Self::collapsed_stamp(object).is_some_and(|s| s <= max_stamp)
                    })
                    .map(|object| object.object),
            );
            if !single {
                PendingShards::clear(&self.pending.release, index);
            }
        }
        candidates
    }

    /// `release_collapsed_chains_where` for the listed objects only: each
    /// chain is dropped when, under its shard's write lock, it is collapsed
    /// and `releasable(id, stamp)` holds. Returns the number released.
    pub(crate) fn release_collapsed_objects_where(
        &self,
        objects: &[ObjectId],
        mut releasable: impl FnMut(ObjectId, Stamp) -> bool,
    ) -> usize {
        let mut released = 0;
        for &id in objects {
            let Some(key) = self.key_of(id) else {
                continue;
            };
            let index = key.shard();
            let mut shard = self.write_shard(index, ShardWork::KEEPS);
            let doomed = shard
                .chains
                .get(&key)
                .is_some_and(|object| {
                    object.object == id
                        && Self::collapsed_stamp(object).is_some_and(|stamp| releasable(id, stamp))
                });
            if doomed {
                shard.chains.remove(&key);
                self.unindex_chain(id);
                self.bump_generation(index);
                released += 1;
            }
        }
        self.counters
            .chains_resident
            .fetch_sub(released as u64, Ordering::Relaxed);
        released
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::{Duration, Instant};

    const WORDS: usize = 8;
    const RECORD_LEN: usize = WORDS * 8;

    fn rec(seq: u64) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(RECORD_LEN);
        for _ in 0..WORDS {
            bytes.extend_from_slice(&seq.to_le_bytes());
        }
        bytes
    }

    fn arc(seq: u64) -> Arc<[u8]> {
        Arc::from(rec(seq))
    }

    /// The sequence number of a record, or None when its words disagree
    /// (a torn read).
    fn seq_of(bytes: &[u8]) -> Option<u64> {
        assert_eq!(bytes.len(), RECORD_LEN);
        let mut words = bytes
            .chunks(8)
            .map(|w| u64::from_le_bytes(w.try_into().unwrap()));
        let first = words.next().unwrap();
        words.all(|w| w == first).then_some(first)
    }

    const ID: ObjectId = ObjectId { object_index: 7 };
    const HOME: HomeLoc = HomeLoc {
        data_record_offset: 4096,
        logical_id: 7,
        home_version: 1,
        record_len: RECORD_LEN as u32,
    };

    #[derive(Default)]
    struct FakeIo {
        homes: Mutex<HashMap<u64, Vec<u8>>>,
        log: Mutex<Vec<String>>,
    }

    impl FakeIo {
        fn set(&self, seq: u64) {
            self.homes.lock().unwrap().insert(HOME.data_record_offset, rec(seq));
        }
        fn home_seq(&self) -> u64 {
            seq_of(&self.homes.lock().unwrap()[&HOME.data_record_offset]).unwrap()
        }
        fn events(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    impl HomeIo for FakeIo {
        fn read_home(&self, home: &HomeLoc) -> crate::Result<Vec<u8>> {
            Ok(self.homes.lock().unwrap()[&home.data_record_offset].clone())
        }
        fn write_home(&self, home: &HomeLoc, bytes: &[u8]) -> crate::Result<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("write {}", seq_of(bytes).unwrap()));
            self.homes
                .lock()
                .unwrap()
                .insert(home.data_record_offset, bytes.to_vec());
            Ok(())
        }
    }

    /// A multiset of snapshot stamps.
    #[derive(Default)]
    struct TestSnapshots {
        pins: Mutex<BTreeMap<Stamp, usize>>,
        /// When set, the visible timestamp the oldest snapshot defaults to
        /// with no pin, as the MVCC coordinator's horizon does (a snapshot
        /// that begins later begins there, so nothing above it may go).
        visible: Mutex<Option<Arc<AtomicU64>>>,
    }

    impl TestSnapshots {
        fn pin(&self, stamp: Stamp) {
            *self.pins.lock().unwrap().entry(stamp).or_default() += 1;
        }
        fn unpin(&self, stamp: Stamp) {
            let mut pins = self.pins.lock().unwrap();
            let count = pins.get_mut(&stamp).unwrap();
            *count -= 1;
            if *count == 0 {
                pins.remove(&stamp);
            }
        }
        /// Pin the stamp `published` holds, atomically with respect to
        /// `oldest_snapshot` (the coordinator's `begin_snapshot`).
        fn pin_published(&self, published: &AtomicU64) -> Stamp {
            let mut pins = self.pins.lock().unwrap();
            let stamp = published.load(Ordering::SeqCst);
            *pins.entry(stamp).or_default() += 1;
            stamp
        }
    }

    impl SnapshotPinSource for TestSnapshots {
        fn oldest_snapshot(&self) -> Option<Stamp> {
            let pins = self.pins.lock().unwrap();
            pins.keys().next().copied().or_else(|| {
                self.visible
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|visible| visible.load(Ordering::SeqCst))
            })
        }
    }

    struct Env {
        store: HomeVersionStore,
        io: Arc<FakeIo>,
        snapshots: Arc<TestSnapshots>,
        pins: Arc<PinSet>,
    }

    fn env_with(config: HomeStoreConfig) -> Env {
        let io = Arc::new(FakeIo::default());
        io.set(0);
        let snapshots = Arc::new(TestSnapshots::default());
        let pins = Arc::new(PinSet::new(Some(snapshots.clone())));
        let store = HomeVersionStore::new(config, pins.clone(), io.clone());
        Env {
            store,
            io,
            snapshots,
            pins,
        }
    }

    fn undo_env() -> Env {
        env_with(HomeStoreConfig::new(HomeVersionMode::PreImage))
    }

    fn redo_env() -> Env {
        env_with(HomeStoreConfig::new(HomeVersionMode::DelayedInstall))
    }

    impl Env {
        /// One Undo commit whose new image has sequence `seq` and stamp `seq`.
        fn undo_commit(&self, seq: u64) -> Arc<CommitRecord> {
            let commit = self.undo_begin(seq);
            self.undo_finish(&commit, seq);
            commit
        }

        /// Register and write the home, leaving the commit pending.
        fn undo_begin(&self, seq: u64) -> Arc<CommitRecord> {
            let commit = Arc::new(CommitRecord::pending());
            let before: Arc<[u8]> = Arc::from(self.io.read_home(&HOME).unwrap());
            self.store
                .register_pre_image(&commit, ID, HOME, before)
                .unwrap();
            self.io.set(seq);
            commit
        }

        fn undo_finish(&self, commit: &Arc<CommitRecord>, stamp: Stamp) {
            commit.commit(stamp).unwrap();
            self.store.publish_object(ID).unwrap();
        }

        fn redo_commit(&self, seq: u64) -> (Arc<CommitRecord>, Vec<InstalledVersion>) {
            let commit = self.redo_begin(seq, None);
            commit.commit(seq).unwrap();
            let installed = self.store.publish_object(ID).unwrap();
            (commit, installed)
        }

        fn redo_begin(&self, seq: u64, group: Option<Arc<InstallGroup>>) -> Arc<CommitRecord> {
            let commit = Arc::new(CommitRecord::pending());
            self.store
                .register_after_image(&commit, ID, HOME, arc(seq), group)
                .unwrap();
            commit
        }

        fn read_seq(&self, snapshot: Stamp) -> Option<u64> {
            match self
                .store
                .read_home_checked(ID, snapshot, || self.io.read_home(&HOME))
                .unwrap()
            {
                CheckedRead::Overlay(bytes) => Some(seq_of(&bytes).unwrap()),
                CheckedRead::Home(bytes) => Some(seq_of(&bytes).unwrap()),
                CheckedRead::NotVisible => None,
            }
        }
    }

    /// Undo + MVCC: a new chain's baseline entry carries the stamp of the
    /// version `before` belongs to, so a snapshot older than it (older than
    /// the object's creation) finds nothing instead of `before`.
    #[test]
    fn baseline_entry_is_stamped_with_the_predecessor_version() {
        let env = undo_env();
        env.snapshots.pin(3);
        let commit = Arc::new(CommitRecord::pending());
        let before: Arc<[u8]> = Arc::from(env.io.read_home(&HOME).unwrap());
        env.store
            .register_pre_image_at(&commit, ID, HOME, before, 5)
            .unwrap();
        env.io.set(9);
        commit.commit(9).unwrap();
        env.store.publish_object(ID).unwrap();
        assert!(matches!(env.store.visible_entry(ID, 4), StoreVisible::NotVisible));
        assert!(matches!(
            env.store.visible_entry(ID, 5),
            StoreVisible::Bytes { stamp: 5, .. }
        ));
        assert!(matches!(env.store.visible_entry(ID, 9), StoreVisible::Home { stamp: 9 }));
        assert_eq!(env.store.latest_committed_stamp(ID), Some(9));
        // The non-MVCC form keeps the baseline stamp.
        let env = undo_env();
        env.snapshots.pin(0);
        env.undo_commit(1);
        assert!(matches!(
            env.store.visible_entry(ID, 0),
            StoreVisible::Bytes { stamp: 0, .. }
        ));
    }

    /// An out-of-place publication of a chained object registers like an
    /// in-place write; the pending head is then moved to the new record, which
    /// the E read follows once the commit is stamped.
    #[test]
    fn an_out_of_place_registration_is_relocated_before_its_stamp() {
        const NEW: HomeLoc = HomeLoc {
            data_record_offset: 8192,
            ..HOME
        };
        let env = undo_env();
        env.undo_commit(1);
        let commit = Arc::new(CommitRecord::pending());
        env.store
            .register_pre_image_at(&commit, ID, HOME, arc(1), 1)
            .unwrap();
        let other = Arc::new(CommitRecord::pending());
        assert!(env.store.relocate_home(&other, ID, NEW).is_err());
        assert!(env.store.relocate_home(&commit, ID, NEW).unwrap());
        env.io.homes.lock().unwrap().insert(NEW.data_record_offset, rec(2));
        commit.commit(2).unwrap();
        match env.store.read_bytes(ID, 2).unwrap() {
            BytesRead::Home(bytes) => assert_eq!(seq_of(&bytes), Some(2)),
            other => panic!("expected the new record, got {other:?}"),
        }
        match env.store.read_bytes(ID, 1).unwrap() {
            BytesRead::Overlay(bytes) => assert_eq!(seq_of(&bytes), Some(1)),
            other => panic!("expected the pre-image, got {other:?}"),
        }
    }

    #[test]
    fn collapsed_chains_are_released_only_where_allowed() {
        let env = undo_env();
        env.undo_commit(1);
        assert_eq!(env.store.chain_len(ID), 1);
        assert_eq!(env.store.release_collapsed_chains_where(|_, stamp| stamp < 1), 0);
        assert_eq!(env.store.chain_len(ID), 1);
        assert_eq!(env.store.release_collapsed_chains_where(|id, stamp| id == ID && stamp == 1), 1);
        assert_eq!(env.store.chain_len(ID), 0);
        assert!(env.store.is_drained());
    }

    /// The two-phase release (scan under read locks, then decide each
    /// candidate under its write lock) releases what the one-pass sweep
    /// would, and keeps a candidate whose chain changed after the scan.
    #[test]
    fn collapsed_candidates_are_decided_again_under_the_write_lock() {
        let env = undo_env();
        env.undo_commit(1);
        assert!(env.store.collapsed_chain_candidates(0, SweepWait::Every).is_empty(), "stamp 1 is above 0");
        assert_eq!(env.store.collapsed_chain_candidates(1, SweepWait::Every), vec![ID]);
        // The chain changes after the scan: a new commit registers.
        let pending = env.undo_begin(2);
        assert_eq!(env.store.release_collapsed_objects_where(&[ID], |_, _| true), 0);
        assert_eq!(env.store.chain_len(ID), 2, "a pending writer's chain is kept");
        env.undo_finish(&pending, 2);
        let candidates = env.store.collapsed_chain_candidates(2, SweepWait::Every);
        assert_eq!(candidates, vec![ID]);
        assert_eq!(
            env.store.release_collapsed_objects_where(&candidates, |_, stamp| stamp < 2),
            0,
            "the predicate is applied"
        );
        assert_eq!(
            env.store.release_collapsed_objects_where(&candidates, |id, stamp| id == ID && stamp == 2),
            1
        );
        assert_eq!(env.store.chain_len(ID), 0);
        assert_eq!(env.store.release_collapsed_objects_where(&candidates, |_, _| true), 0);
        assert!(env.store.is_drained());
        assert_eq!(env.store.snapshot().chains_resident, 0);
    }

    #[test]
    fn undo_chain_rules_for_old_snapshots() {
        for commits in [1u64, 2, 5] {
            let env = undo_env();
            env.snapshots.pin(0);
            for seq in 1..=commits {
                env.undo_commit(seq);
            }
            // The snapshot older than every commit still reads the base, and
            // every intermediate snapshot reads its own version.
            assert_eq!(env.read_seq(0), Some(0), "commits={commits}");
            for snapshot in 1..=commits {
                assert_eq!(env.read_seq(snapshot), Some(snapshot));
            }
            assert_eq!(env.io.home_seq(), commits);
            assert_eq!(env.store.chain_len(ID), commits as usize + 1);
            env.snapshots.unpin(0);
            env.store.advance_object(ID).unwrap();
            assert_eq!(env.store.chain_len(ID), 1);
            assert_eq!(env.read_seq(commits), Some(commits));
        }
    }

    #[test]
    fn redo_chain_rules_for_old_snapshots() {
        for commits in [1u64, 2, 5] {
            let env = redo_env();
            env.snapshots.pin(0);
            for seq in 1..=commits {
                let (_, installed) = env.redo_commit(seq);
                assert!(installed.is_empty());
            }
            // Nothing was installed: the base is the home.
            assert_eq!(env.io.home_seq(), 0);
            assert_eq!(env.read_seq(0), Some(0));
            for snapshot in 1..=commits {
                assert_eq!(env.read_seq(snapshot), Some(snapshot));
            }
            env.snapshots.unpin(0);
            let installed = env.store.advance_object(ID).unwrap();
            assert_eq!(installed.len() as u64, commits);
            assert_eq!(env.io.home_seq(), commits);
            assert_eq!(env.store.chain_len(ID), 1);
            assert_eq!(env.read_seq(commits), Some(commits));
        }
    }

    #[test]
    fn pending_writer_is_invisible() {
        let env = undo_env();
        env.undo_commit(1);
        let pending = env.undo_begin(2);
        // The home already holds image 2, a reader at any snapshot gets 1.
        assert_eq!(env.io.home_seq(), 2);
        assert_eq!(env.read_seq(u64::MAX - 2), Some(1));
        assert_eq!(env.read_seq(1), Some(1));
        env.undo_finish(&pending, 2);
        assert_eq!(env.read_seq(2), Some(2));

        let env = redo_env();
        env.redo_commit(1);
        let pending = env.redo_begin(2, None);
        assert_eq!(env.read_seq(u64::MAX - 2), Some(1));
        pending.commit(2).unwrap();
        env.store.publish_object(ID).unwrap();
        assert_eq!(env.read_seq(2), Some(2));
    }

    #[test]
    fn undo_abort_restores_home_before_the_flip() {
        let env = undo_env();
        env.undo_commit(1);
        let pending = env.undo_begin(2);
        assert_eq!(env.store.chain_len(ID), 2);
        env.store.abort_pre_image_restoring(&pending, ID).unwrap();
        pending.abort().unwrap();
        // The log shows the restore write; the home is image 1 again and the
        // head is InHome with image 1.
        assert_eq!(env.io.events().last().unwrap(), "write 1");
        assert_eq!(env.io.home_seq(), 1);
        assert_eq!(env.read_seq(u64::MAX - 2), Some(1));
        assert_eq!(env.store.chain_len(ID), 1);
        assert_eq!(env.store.held_bytes(), 0);
        assert!(matches!(env.store.read(ID, 1), ReadOutcome::Home));
    }

    #[test]
    fn undo_abort_after_caller_restore_flips_the_entry() {
        let env = undo_env();
        env.undo_commit(1);
        let pending = env.undo_begin(2);
        // Between the two steps a reader at a current snapshot is still served
        // from the pre-image, never from the torn home.
        env.io.set(1); // the caller restores first
        assert!(matches!(env.store.read(ID, 1), ReadOutcome::Bytes(_)));
        env.store.abort_pre_image(&pending, ID).unwrap();
        pending.abort().unwrap();
        assert!(matches!(env.store.read(ID, 1), ReadOutcome::Home));
        assert_eq!(env.store.held_bytes(), 0);
        // A new writer can register over the restored head.
        env.undo_commit(3);
        assert_eq!(env.read_seq(3), Some(3));
    }

    #[test]
    fn redo_abort_drops_the_pending_head() {
        let env = redo_env();
        env.redo_commit(1);
        let pending = env.redo_begin(2, None);
        assert_eq!(env.store.held_bytes(), RECORD_LEN as u64);
        env.store.abort_after_image(&pending, ID).unwrap();
        pending.abort().unwrap();
        assert_eq!(env.store.held_bytes(), 0);
        assert_eq!(env.io.home_seq(), 1);
        assert_eq!(env.read_seq(u64::MAX - 2), Some(1));
        // A wrong commit cannot abort.
        let other = Arc::new(CommitRecord::pending());
        assert!(env.store.abort_after_image(&other, ID).is_err());
    }

    #[test]
    fn drops_at_publish_when_no_pin() {
        let env = undo_env();
        for seq in 1..=3 {
            env.undo_commit(seq);
        }
        let counters = env.store.snapshot();
        assert_eq!(counters.preimage_registered, 3);
        assert_eq!(counters.preimage_dropped, 3);
        assert_eq!(counters.preimage_dropped_at_publish, 3);
        assert_eq!(counters.preimage_bytes_held, 0);
        assert_eq!(env.store.chain_len(ID), 1);

        let env = redo_env();
        for seq in 1..=3 {
            let (_, installed) = env.redo_commit(seq);
            assert_eq!(installed.len(), 1);
        }
        assert_eq!(env.io.home_seq(), 3);
        assert_eq!(env.store.held_bytes(), 0);
        assert_eq!(env.store.chain_len(ID), 1);
        assert_eq!(env.store.snapshot().installs, 3);
    }

    #[test]
    fn retention_while_pinned_and_release_after_unpin() {
        let env = undo_env();
        env.undo_commit(1);
        env.snapshots.pin(1);
        env.undo_commit(2);
        env.undo_commit(3);
        // Pin 1 needs the version 1 image: chain keeps 3, 2 and 1 (2 is above
        // the pin, 1 is the predecessor).
        assert_eq!(env.store.chain_len(ID), 3);
        assert_eq!(env.read_seq(1), Some(1));
        assert_eq!(env.store.held_bytes(), 2 * RECORD_LEN as u64);
        env.snapshots.unpin(1);
        env.store.advance_object(ID).unwrap();
        assert_eq!(env.store.chain_len(ID), 1);
        assert_eq!(env.store.held_bytes(), 0);
        assert_eq!(env.store.snapshot().preimage_bytes_held_peak, 2 * RECORD_LEN as u64);
    }

    // ---- Step 6b (Redo + MVCC) store rules ------------------------------

    /// Rule 2: a new delayed-install chain's base is stamped with the
    /// object's newest committed stamp, so an older snapshot finds nothing
    /// (`bad_redo_after_baseline_zero`).
    #[test]
    fn redo_after_image_at_stamps_the_base_with_the_predecessor() {
        let env = redo_env();
        env.snapshots.pin(1);
        let commit = Arc::new(CommitRecord::pending());
        env.store
            .register_after_image_at(&commit, ID, HOME, arc(5), None, 3)
            .unwrap();
        commit.commit(5).unwrap();
        env.store.publish_object(ID).unwrap();
        assert!(matches!(env.store.visible_entry(ID, 2), StoreVisible::NotVisible));
        assert!(matches!(
            env.store.visible_entry(ID, 3),
            StoreVisible::Home { stamp: 3 }
        ));
        assert!(matches!(
            env.store.visible_entry(ID, 5),
            StoreVisible::Bytes { stamp: 5, .. }
        ));
        env.snapshots.unpin(1);
    }

    /// The MVCC read of a delayed-install chain answers the home's version
    /// from the home, under the shard lock, and counts it.
    #[test]
    fn redo_visible_entry_reading_home_returns_the_base_bytes() {
        let env = redo_env();
        env.snapshots.pin(0);
        env.redo_commit(1);
        match env.store.visible_entry_reading_home(ID, 0).unwrap() {
            StoreVisible::Bytes { stamp: 0, bytes } => assert_eq!(seq_of(&bytes), Some(0)),
            other => panic!("unexpected {other:?}"),
        }
        match env.store.visible_entry_reading_home(ID, 1).unwrap() {
            StoreVisible::Bytes { stamp: 1, bytes } => assert_eq!(seq_of(&bytes), Some(1)),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(env.store.snapshot().snapshot_home_reads, 1);
        env.snapshots.unpin(0);
    }

    /// Rule 3: an out-of-place registration over an uninstalled image freezes
    /// the `InHome` base (not the head), a pending `InHome` head blocks the
    /// current-image overlay and every install; abort flips the frozen entry
    /// back (`bad_redo_abort_flips_head`) and the image installs again.
    #[test]
    fn redo_out_of_place_freezes_the_base_and_abort_flips_it_back() {
        let env = redo_env();
        env.snapshots.pin(0);
        let group = InstallGroup::new(1);
        let image = env.redo_begin(1, Some(group.clone()));
        image.commit(1).unwrap();
        env.store.publish_object(ID).unwrap();
        assert_eq!(
            env.store
                .current_uninstalled_image(ID, HOME.data_record_offset)
                .as_deref()
                .and_then(seq_of),
            Some(1)
        );
        let oop = Arc::new(CommitRecord::pending());
        env.store
            .register_out_of_place_at(&oop, ID, HOME, arc(99), 1)
            .unwrap();
        // The pending head stands for the new record: no current image, no
        // install candidate, the frozen base still reads at 0.
        assert!(env
            .store
            .current_uninstalled_image(ID, HOME.data_record_offset)
            .is_none());
        env.snapshots.unpin(0);
        assert!(env.store.advance_object(ID).unwrap().is_empty());
        assert_eq!(env.io.home_seq(), 0);
        assert_eq!(env.read_seq(0), Some(0), "the frozen base holds the home's bytes");
        assert_eq!(env.read_seq(1), Some(1));

        oop.abort().unwrap();
        env.store.abort_out_of_place(&oop, ID).unwrap();
        assert_eq!(env.store.chain_len(ID), 2);
        let installed = env.store.advance_object(ID).unwrap();
        assert_eq!(installed.len(), 1, "the image installs after the abort");
        assert!(installed[0].group_complete);
        assert_eq!(env.io.home_seq(), 1);
        assert_eq!(env.store.snapshot().preimage_entries, 0);
    }

    /// Rules 6 and 9: once the out-of-place commit is committed, the images
    /// left below its `InHome` head are dead: their groups retire as
    /// superseded at its publication, nothing is installed over the new
    /// record, and the retention rule prunes them once no snapshot needs them.
    #[test]
    fn redo_out_of_place_commit_retires_dead_images_and_prunes_them() {
        let env = redo_env();
        env.snapshots.pin(0);
        let group = InstallGroup::new(1);
        let image = env.redo_begin(1, Some(group.clone()));
        image.commit(1).unwrap();
        env.store.publish_object(ID).unwrap();
        let oop = Arc::new(CommitRecord::pending());
        env.store
            .register_out_of_place_at(&oop, ID, HOME, arc(99), 1)
            .unwrap();
        oop.commit(2).unwrap();
        let retired = env.store.publish_object(ID).unwrap();
        assert_eq!(retired.len(), 1);
        assert!(retired[0].superseded && retired[0].group_complete);
        assert_eq!(group.remaining(), 0);
        let c = env.store.snapshot();
        assert_eq!(c.images_dead_after_out_of_place, 1);
        assert_eq!(c.images_superseded_uninstalled, 1);
        assert_eq!(c.installs, 0, "an image of the old record was installed");
        // Snapshot 0 still reads the frozen base, 1 the dead image.
        assert_eq!(env.read_seq(0), Some(0));
        assert_eq!(env.read_seq(1), Some(1));
        env.snapshots.unpin(0);
        assert!(env.store.advance_object(ID).unwrap().is_empty());
        assert_eq!(env.store.chain_len(ID), 1, "the pre-images below the home were pruned");
        assert_eq!(env.store.snapshot().preimage_entries, 0);
        assert_eq!(env.io.home_seq(), 0);
    }

    /// Rule 5 with a snapshot at an intermediate version: the install stops
    /// at the newest image the horizon allows; the snapshot keeps reading it.
    #[test]
    fn redo_install_with_an_intermediate_snapshot() {
        let env = redo_env();
        env.snapshots.pin(0);
        env.redo_commit(1);
        env.redo_commit(2);
        env.snapshots.pin(2);
        env.redo_commit(3);
        env.snapshots.unpin(0);
        let installed = env.store.advance_object(ID).unwrap();
        assert_eq!(installed.len(), 2, "1 superseded, 2 installed");
        assert_eq!(env.io.home_seq(), 2);
        assert_eq!(env.read_seq(2), Some(2));
        assert_eq!(env.read_seq(3), Some(3));
        assert_eq!(env.store.snapshot().installs_deferred_by_snapshot, 3);
        env.snapshots.unpin(2);
        env.store.advance_object(ID).unwrap();
        assert_eq!(env.io.home_seq(), 3);
    }

    #[test]
    fn redo_install_blocked_by_snapshot_then_installed() {
        let env = redo_env();
        env.snapshots.pin(0);
        let (_, installed) = env.redo_commit(1);
        assert!(installed.is_empty());
        assert_eq!(env.io.home_seq(), 0);
        assert_eq!(env.store.snapshot().installs_blocked_by_snapshot, 1);
        assert_eq!(env.store.snapshot().installs_blocked_by_gc_pin, 0);
        env.snapshots.unpin(0);
        let installed = env.store.advance_object(ID).unwrap();
        assert_eq!(installed.len(), 1);
        assert!(!installed[0].superseded);
        assert_eq!(env.io.home_seq(), 1);
        assert_eq!(env.store.snapshot().installs, 1);
        assert_eq!(env.store.snapshot().install_flushes, 1);
    }

    #[test]
    fn redo_install_blocked_by_gc_pin_then_installed() {
        let env = redo_env();
        env.redo_commit(1);
        // E = 1 pinned: image 2 must not replace image 1 in the home.
        env.pins.gc().pin(10, 1);
        let (_, installed) = env.redo_commit(2);
        assert!(installed.is_empty());
        assert_eq!(env.io.home_seq(), 1);
        assert_eq!(env.store.snapshot().installs_blocked_by_gc_pin, 1);
        assert_eq!(env.store.snapshot().installs_blocked_by_snapshot, 0);
        assert!(env.pins.gc().release(10));
        assert_eq!(env.store.advance_object(ID).unwrap().len(), 1);
        assert_eq!(env.io.home_seq(), 2);
    }

    #[test]
    fn newest_committed_entry_is_always_retained() {
        // Undo: a pending writer on top, no pins: the committed image stays.
        let env = undo_env();
        env.undo_commit(1);
        let pending = env.undo_begin(2);
        env.store.advance_object(ID).unwrap();
        assert_eq!(env.read_seq(100), Some(1));
        assert_eq!(env.store.chain_len(ID), 2);
        env.undo_finish(&pending, 2);
        assert_eq!(env.store.chain_len(ID), 1);
        // The collapsed chain keeps its newest committed stamp.
        assert_eq!(env.store.latest_committed_stamp(ID), Some(2));
        // Advancing again never empties the chain.
        env.store.advance_object(ID).unwrap();
        assert_eq!(env.read_seq(2), Some(2));

        // Redo: an uninstalled committed image is never pruned.
        let env = redo_env();
        env.snapshots.pin(0);
        env.redo_commit(1);
        env.redo_commit(2);
        env.snapshots.unpin(0);
        env.snapshots.pin(1);
        env.store.advance_object(ID).unwrap();
        assert_eq!(env.io.home_seq(), 1);
        assert_eq!(env.read_seq(100), Some(2));
        assert_eq!(env.store.latest_committed_stamp(ID), Some(2));
    }

    #[test]
    fn read_bytes_at_e_sees_the_e_version() {
        // Undo: the home holds image 3, E = 2 reads the pre-image.
        let env = undo_env();
        env.undo_commit(1);
        env.undo_commit(2);
        env.pins.gc().pin(1, 2);
        env.undo_commit(3);
        match env.store.read_bytes(ID, 2).unwrap() {
            BytesRead::Overlay(bytes) => assert_eq!(seq_of(&bytes), Some(2)),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(env.io.home_seq(), 3);

        // Redo, the model-checking correction: image 1 committed before E = 1
        // but is not installed (a snapshot pin at 0 blocked it). The marker
        // must read image 1, not the base in the home.
        let env = redo_env();
        env.snapshots.pin(0);
        env.redo_commit(1);
        env.pins.gc().pin(1, 1);
        assert_eq!(env.io.home_seq(), 0);
        match env.store.read_bytes(ID, 1).unwrap() {
            BytesRead::Overlay(bytes) => assert_eq!(seq_of(&bytes), Some(1)),
            other => panic!("unexpected {other:?}"),
        }
        // A later image (stamp 2 > E) does not change what E sees.
        env.redo_commit(2);
        match env.store.read_bytes(ID, 1).unwrap() {
            BytesRead::Overlay(bytes) => assert_eq!(seq_of(&bytes), Some(1)),
            other => panic!("unexpected {other:?}"),
        }
        // Once installed, the same E reads the home through the store.
        env.snapshots.unpin(0);
        env.pins.gc().release(1);
        env.store.advance_object(ID).unwrap();
        match env.store.read_bytes(ID, 2).unwrap() {
            BytesRead::Home(bytes) => assert_eq!(seq_of(&bytes), Some(2)),
            other => panic!("unexpected {other:?}"),
        }
        let counters = env.store.snapshot();
        assert_eq!(counters.gc_e_overlay_hits, 2);
        assert_eq!(counters.gc_e_home_reads, 1);
        assert!(matches!(
            env.store.read_bytes(ObjectId { object_index: 99 }, 1).unwrap(),
            BytesRead::NoChain
        ));
    }

    #[test]
    fn seqlock_retries_when_a_writer_registers_between_probe_and_recheck() {
        let env = undo_env();
        env.io.set(0);
        let mut attempts = 0;
        let result = env
            .store
            .read_home_checked(ID, 0, || {
                attempts += 1;
                let bytes = env.io.read_home(&HOME)?;
                if attempts == 1 {
                    // A writer registers after the probe found no chain.
                    let commit = Arc::new(CommitRecord::pending());
                    env.store
                        .register_pre_image(&commit, ID, HOME, Arc::from(bytes.clone()))
                        .unwrap();
                    env.io.set(1);
                }
                Ok(bytes)
            })
            .unwrap();
        // The retry went through the locked path and got the pre-image.
        match result {
            CheckedRead::Overlay(bytes) => assert_eq!(seq_of(&bytes), Some(0)),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(attempts, 1);
        assert_eq!(env.store.snapshot().generation_retries, 1);
        assert!(!env.store.validate_generation(ID, 0));
    }

    fn current_seq(env: &Env) -> u64 {
        match env
            .store
            .read_current_validated(ID, HOME.data_record_offset, || env.io.read_home(&HOME))
            .unwrap()
        {
            CurrentRead::Overlay(bytes) => seq_of(&bytes).expect("torn overlay"),
            CurrentRead::Home(bytes) => seq_of(&bytes).expect("torn home"),
        }
    }

    /// Validated current reads (item C): a pending Undo writer has written
    /// the home, and the read returns the committed pre-image; after the
    /// commit point the home; after an abort (home restored, entry flipped)
    /// the restored home.
    #[test]
    fn current_reads_skip_a_pending_undo_writer() {
        let env = undo_env();
        env.undo_commit(1);
        assert_eq!(current_seq(&env), 1);
        let commit = env.undo_begin(2);
        assert_eq!(env.io.home_seq(), 2, "the home holds the uncommitted write");
        assert_eq!(current_seq(&env), 1);
        env.undo_finish(&commit, 2);
        assert_eq!(current_seq(&env), 2);

        let commit = env.undo_begin(3);
        assert_eq!(current_seq(&env), 2);
        env.io.set(2);
        env.store.abort_pre_image(&commit, ID).unwrap();
        assert_eq!(current_seq(&env), 2);
    }

    /// Redo: a pending image is never a current read's answer; a committed
    /// image not yet installed (held back by a GC pin) is.
    #[test]
    fn current_reads_take_committed_uninstalled_redo_images_only() {
        let env = redo_env();
        env.redo_commit(1);
        assert_eq!(env.io.home_seq(), 1);
        env.pins.gc().pin(1, 1);
        let commit = env.redo_begin(2, None);
        assert_eq!(current_seq(&env), 1, "a pending image was read");
        commit.commit(2).unwrap();
        env.store.publish_object(ID).unwrap();
        assert_eq!(env.io.home_seq(), 1, "the pin holds the install back");
        assert_eq!(current_seq(&env), 2);
        assert!(env.pins.gc().release(1));
        env.store.advance_object(ID).unwrap();
        assert_eq!(env.io.home_seq(), 2);
        assert_eq!(current_seq(&env), 2);
    }

    /// A writer registering while the home is being copied makes the copy
    /// stale: the read retries and takes the pre-image.
    #[test]
    fn current_read_retries_when_a_writer_registers_during_the_copy() {
        let env = undo_env();
        let mut attempts = 0;
        let read = env
            .store
            .read_current_validated(ID, HOME.data_record_offset, || {
                attempts += 1;
                let bytes = env.io.read_home(&HOME)?;
                if attempts == 1 {
                    let commit = Arc::new(CommitRecord::pending());
                    env.store
                        .register_pre_image(&commit, ID, HOME, Arc::from(bytes.clone()))
                        .unwrap();
                    env.io.set(1);
                    // The torn copy this models.
                    let mut torn = bytes.clone();
                    torn[..8].copy_from_slice(&1u64.to_le_bytes());
                    return Ok(torn);
                }
                Ok(bytes)
            })
            .unwrap();
        match read {
            CurrentRead::Overlay(bytes) => assert_eq!(seq_of(&bytes), Some(0)),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(attempts, 1);
        assert_eq!(env.store.snapshot().generation_retries, 1);
    }

    /// A record handle for another copy of the object (not the chain's home)
    /// reads its own record; the chain's versions belong to the home.
    #[test]
    fn current_read_of_another_record_reads_that_record() {
        let env = undo_env();
        let _pending = env.undo_begin(1);
        let other = HomeLoc {
            data_record_offset: 8192,
            ..HOME
        };
        env.io.homes.lock().unwrap().insert(other.data_record_offset, rec(5));
        let read = env
            .store
            .read_current_validated(ID, other.data_record_offset, || env.io.read_home(&other))
            .unwrap();
        match read {
            CurrentRead::Home(bytes) => assert_eq!(seq_of(&bytes), Some(5)),
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Validated current readers against writers that overwrite the home word
    /// by word (torn-visible) and sometimes fail before their commit point
    /// (restoring the home word by word, then flipping the entry), with a GC
    /// pin coming and going (Redo: delayed installs). Every read is untorn, a
    /// committed version, never an aborted one, and never older than a
    /// version the same reader read before.
    /// The stress writers' hang guard. Their version count bounds the work and
    /// load slows each version, not their number, so time bounds only one
    /// version's step: a bound on the whole run can fail on a loaded host.
    struct StressStallGuard(Instant);

    impl StressStallGuard {
        fn new() -> Self {
            Self(Instant::now())
        }

        fn step(&mut self, seq: u64) {
            assert!(
                self.0.elapsed() < Duration::from_secs(300),
                "stress writer stalled before version {seq}"
            );
            self.0 = Instant::now();
        }
    }

    fn run_current_read_stress(env: Env, redo: bool) {
        const VERSIONS: u64 = 3000;
        let env = Arc::new(env);
        let done = Arc::new(AtomicBool::new(false));
        let committed = Arc::new(Mutex::new(std::collections::BTreeSet::from([0u64])));
        let aborted = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
        let reads = Arc::new(AtomicU64::new(0));
        let torn_write = |env: &Env, seq: u64| {
            for (i, chunk) in rec(seq).chunks(8).enumerate() {
                env.io.homes.lock().unwrap().get_mut(&HOME.data_record_offset).unwrap()
                    [i * 8..i * 8 + 8]
                    .copy_from_slice(chunk);
                if i % 3 == 0 {
                    thread::yield_now();
                }
            }
        };
        let writer = {
            let (env, committed, aborted) = (env.clone(), committed.clone(), aborted.clone());
            thread::spawn(move || {
                let mut stamp = 0;
                let mut stall = StressStallGuard::new();
                for seq in 1..=VERSIONS {
                    stall.step(seq);
                    let fail = seq % 7 == 0;
                    let commit = Arc::new(CommitRecord::pending());
                    if redo {
                        env.store
                            .register_after_image(&commit, ID, HOME, arc(seq), None)
                            .unwrap();
                        thread::yield_now();
                        if fail {
                            env.store.abort_after_image(&commit, ID).unwrap();
                            env.store.release_collapsed_object(ID);
                            aborted.lock().unwrap().insert(seq);
                            continue;
                        }
                    } else {
                        // Under the commit latch the home holds the newest
                        // committed version, so it is the pre-image.
                        let before: Arc<[u8]> = Arc::from(env.io.read_home(&HOME).unwrap());
                        let before_seq = seq_of(&before).unwrap();
                        env.store
                            .register_pre_image(&commit, ID, HOME, before)
                            .unwrap();
                        torn_write(&env, seq);
                        if fail {
                            torn_write(&env, before_seq);
                            env.store.abort_pre_image(&commit, ID).unwrap();
                            env.store.release_collapsed_object(ID);
                            aborted.lock().unwrap().insert(seq);
                            continue;
                        }
                    }
                    stamp += 1;
                    // Visible to the checker before it is visible to readers.
                    committed.lock().unwrap().insert(seq);
                    commit.commit(stamp).unwrap();
                    env.store.publish_object(ID).unwrap();
                    env.store.release_collapsed_object(ID);
                }
            })
        };
        // Redo: a GC pin that comes and goes delays installs, so readers also
        // meet committed uninstalled images and installs racing their copy.
        let pinner = redo.then(|| {
            let (env, done) = (env.clone(), done.clone());
            thread::spawn(move || {
                let mut epoch = 0;
                while !done.load(Ordering::Acquire) {
                    epoch += 1;
                    env.pins.gc().pin(epoch, env.store.clock_now());
                    thread::yield_now();
                    assert!(env.pins.gc().release(epoch));
                    env.store.advance_all(8).unwrap();
                }
            })
        });
        let readers: Vec<_> = (0..3)
            .map(|_| {
                let (env, done, reads) = (env.clone(), done.clone(), reads.clone());
                let (committed, aborted) = (committed.clone(), aborted.clone());
                thread::spawn(move || {
                    let mut last = 0;
                    while !done.load(Ordering::Acquire) {
                        let got = env
                            .store
                            .read_current_validated(ID, HOME.data_record_offset, || {
                                env.io.read_home(&HOME)
                            })
                            .unwrap();
                        let bytes = match &got {
                            CurrentRead::Overlay(b) => b.to_vec(),
                            CurrentRead::Home(b) => b.clone(),
                        };
                        let seq = seq_of(&bytes).expect("torn current read");
                        assert!(!aborted.lock().unwrap().contains(&seq), "read aborted {seq}");
                        assert!(committed.lock().unwrap().contains(&seq), "read uncommitted {seq}");
                        assert!(seq >= last, "read {seq} after {last}");
                        last = seq;
                        reads.fetch_add(1, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        writer.join().unwrap();
        done.store(true, Ordering::Release);
        for reader in readers {
            reader.join().unwrap();
        }
        if let Some(pinner) = pinner {
            pinner.join().unwrap();
        }
        assert!(reads.load(Ordering::Relaxed) > 0);
        env.store.advance_object(ID).unwrap();
        let newest = *committed.lock().unwrap().iter().next_back().unwrap();
        assert_eq!(env.io.home_seq(), newest);
        assert_eq!(current_seq(&env), newest);
        assert_eq!(env.store.held_bytes(), 0);
    }

    #[test]
    fn stress_current_readers_against_undo_writers_with_aborts() {
        run_current_read_stress(undo_env(), false);
    }

    #[test]
    fn stress_current_readers_against_redo_writers_with_aborts() {
        run_current_read_stress(redo_env(), true);
    }

    #[test]
    fn cap_applies_back_pressure_and_recovers() {
        let mut config = HomeStoreConfig::new(HomeVersionMode::PreImage);
        config.max_held_bytes = RECORD_LEN as u64 + 10;
        let env = env_with(config);
        env.undo_commit(1);
        env.snapshots.pin(1);
        let pending = env.undo_begin(2);
        assert_eq!(env.store.held_bytes(), RECORD_LEN as u64);
        // A second writer on another object does not fit.
        let other = Arc::new(CommitRecord::pending());
        let error = env
            .store
            .register_pre_image(&other, ObjectId { object_index: 8 }, HOME, arc(0))
            .unwrap_err();
        assert!(error.is_retryable());
        assert_eq!(env.store.snapshot().txn_aborts_due_to_cap, 1);
        assert_eq!(env.store.held_bytes(), RECORD_LEN as u64);
        // Nothing was registered by the failed call.
        assert_eq!(env.store.chain_len(ObjectId { object_index: 8 }), 0);
        env.undo_finish(&pending, 2);
        env.snapshots.unpin(1);
        env.store.advance_object(ID).unwrap();
        assert_eq!(env.store.held_bytes(), 0);
        env.store
            .register_pre_image(&other, ObjectId { object_index: 8 }, HOME, arc(0))
            .unwrap();

        // Redo: the cap bounds uninstalled images.
        let mut config = HomeStoreConfig::new(HomeVersionMode::DelayedInstall);
        config.max_held_bytes = RECORD_LEN as u64;
        let env = env_with(config);
        env.snapshots.pin(0);
        env.redo_commit(1);
        let second = Arc::new(CommitRecord::pending());
        assert!(
            env.store
                .register_after_image(&second, ID, HOME, arc(2), None)
                .unwrap_err()
                .is_retryable()
        );
        env.snapshots.unpin(0);
        env.store.advance_object(ID).unwrap();
        env.store
            .register_after_image(&second, ID, HOME, arc(2), None)
            .unwrap();
    }

    #[test]
    fn counters_track_reads_and_residency() {
        let env = undo_env();
        assert!(matches!(env.store.read(ID, 0), ReadOutcome::NoChain));
        env.snapshots.pin(0);
        env.undo_commit(1);
        env.undo_commit(2);
        env.undo_commit(3);
        assert_eq!(env.read_seq(0), Some(0)); // walks 4 entries
        assert_eq!(env.read_seq(2), Some(2)); // walks 2
        assert!(matches!(env.store.read(ID, 3), ReadOutcome::Home));
        let c = env.store.snapshot();
        assert_eq!(c.fast_path_hits, 2); // NoChain + Home
        assert_eq!(c.current_read_store_probes, 4);
        assert_eq!(c.old_read_walks, 2);
        assert_eq!(c.old_read_chain_len_sum, 4 + 2);
        assert_eq!(c.old_read_chain_len_max, 4);
        assert_eq!(c.chains_resident, 1);
        assert_eq!(c.preimage_entries, 3);
        assert_eq!(c.preimage_entries_peak, 3);
        assert_eq!(c.preimage_bytes_held, 3 * RECORD_LEN as u64);
        assert_eq!(c.preimage_registered, 3);
        assert_eq!(c.preimage_dropped, 0);
        env.snapshots.unpin(0);
        env.store.advance_object(ID).unwrap();
        let c = env.store.snapshot();
        assert_eq!(c.preimage_dropped, 3);
        assert_eq!(c.preimage_dropped_at_publish, 0);
        assert_eq!(c.preimage_entries, 0);
        assert_eq!(c.preimage_entries_peak, 3);
        // Collapsed chains stay resident until released.
        assert_eq!(c.chains_resident, 1);
        assert_eq!(env.store.release_collapsed_chains(), 1);
        assert_eq!(env.store.snapshot().chains_resident, 0);
        assert!(matches!(env.store.read(ID, 3), ReadOutcome::NoChain));
    }

    /// The sweeps visit only the shards with pending work: with a clean
    /// shard's write lock held elsewhere, `advance_all` and
    /// `collapsed_chain_candidates` still finish (the full sweeps waited
    /// for it). A sweep clears a bit only when the shard holds no such work.
    #[test]
    fn sweeps_skip_shards_without_pending_work() {
        let env = redo_env();
        let bit = 1u64 << ID.shard();
        assert_eq!(env.store.pending_bits(), (0, 0));
        env.snapshots.pin(0);
        env.redo_commit(1);
        assert_eq!(env.store.pending_bits(), (bit, bit), "registered, then the blocked publish");
        let clean = (ID.shard() + 1) % SHARDS;
        thread::scope(|scope| {
            let held = env.store.shards[clean].write().unwrap();
            let (done, finished) = std::sync::mpsc::channel();
            let env = &env;
            scope.spawn(move || {
                let report = env
                    .store
                    .advance_all_inner(usize::MAX, None, SweepWait::Every)
                    .unwrap();
                let candidates = env.store.collapsed_chain_candidates(NO_PIN, SweepWait::Every);
                done.send((report.objects_visited, candidates)).unwrap();
            });
            let (visited, candidates) = finished
                .recv_timeout(Duration::from_secs(30))
                .expect("a sweep waited for a shard without pending work");
            drop(held);
            assert_eq!(visited, 1);
            assert!(candidates.is_empty(), "the chain holds an uninstalled image");
        });
        // The image is still blocked, so the advance bit stays; the chain
        // has two entries, so the release scan cleared its bit.
        assert_eq!(env.store.pending_bits(), (bit, 0));
        env.snapshots.unpin(0);
        let report = env.store.advance_all(usize::MAX).unwrap();
        assert_eq!(report.installed.len(), 1);
        assert_eq!(env.io.home_seq(), 1);
        assert_eq!(env.store.pending_bits(), (bit, bit), "visited with a candidate; installed");
        let candidates = env.store.collapsed_chain_candidates(NO_PIN, SweepWait::Every);
        assert_eq!(candidates, vec![ID]);
        assert_eq!(env.store.pending_bits().1, bit, "a single-entry chain is still there");
        assert_eq!(env.store.release_collapsed_objects_where(&candidates, |_, _| true), 1);
        assert!(env.store.collapsed_chain_candidates(NO_PIN, SweepWait::Every).is_empty());
        assert_eq!(env.store.pending_bits().1, 0, "no single-entry chain left");
        assert!(env.store.is_drained());
        // Another image, held back: the advance sweep visits the shard and
        // keeps the bit; once installed, a sweep that finds no chain of two
        // entries clears it.
        env.snapshots.pin(1);
        env.redo_commit(2);
        env.redo_commit(3);
        env.snapshots.unpin(1);
        assert_eq!(env.store.advance_all(usize::MAX).unwrap().installed.len(), 2);
        env.snapshots.pin(3);
        env.redo_commit(4);
        assert_eq!(env.store.advance_all(usize::MAX).unwrap().objects_visited, 1);
        assert_eq!(env.store.pending_bits().0, bit);
        env.snapshots.unpin(3);
        assert_eq!(env.store.advance_all(usize::MAX).unwrap().installed.len(), 1);
        let other = ObjectId {
            object_index: ID.object_index + 1,
        };
        env.io.homes.lock().unwrap().insert(8192, rec(0));
        env.snapshots.pin(4);
        let commit = Arc::new(CommitRecord::pending());
        let other_home = HomeLoc {
            data_record_offset: 8192,
            ..HOME
        };
        env.store
            .register_after_image(&commit, other, other_home, arc(5), None)
            .unwrap();
        commit.commit(5).unwrap();
        // Entries exist (the other object's), so the sweep runs: it visits
        // the other shard and clears this one's bit.
        assert_eq!(env.store.advance_all(usize::MAX).unwrap().objects_visited, 1);
        assert_eq!(env.store.pending_bits().0, 1u64 << other.shard());
        env.snapshots.unpin(4);
    }

    /// The per-transaction drain (`SweepWait::SkipBusy`) does not wait for a
    /// pending shard another thread holds: it skips it, keeps its bit and
    /// asks for the install service again, so the next service point
    /// installs the image. `SweepWait::Every` would wait for it.
    #[test]
    fn a_skip_busy_sweep_leaves_a_held_shard_for_the_next_service_point() {
        let env = redo_env();
        let bit = 1u64 << ID.shard();
        env.snapshots.pin(0);
        env.redo_commit(1);
        env.snapshots.unpin(0);
        let _ = env.store.take_install_service_request();
        {
            // Held by this thread: a waiting sweep would deadlock here.
            let held = env.store.shards[ID.shard()].write().unwrap();
            let report = env.store.advance_all(usize::MAX).unwrap();
            assert_eq!(report.objects_visited, 0);
            assert!(report.installed.is_empty());
            assert!(
                env.store
                    .collapsed_chain_candidates(NO_PIN, SweepWait::SkipBusy)
                    .is_empty()
            );
            drop(held);
        }
        assert!(
            env.store.take_install_service_request(),
            "the skipped image asks for the install service again"
        );
        assert_eq!(env.store.pending_bits(), (bit, bit), "the skipped shard stays pending");
        let report = env.store.advance_all(usize::MAX).unwrap();
        assert_eq!(report.installed.len(), 1);
        assert_eq!(env.io.home_seq(), 1);
        assert!(!env.store.take_install_service_request(), "nothing was skipped");
    }

    /// A single-entry chain that cannot be released yet keeps its shard's
    /// release bit: it becomes releasable without a write section of its
    /// shard (the horizon advances), so a later sweep must still visit it.
    #[test]
    fn a_collapsed_chain_above_the_horizon_keeps_its_shard_pending() {
        let env = undo_env();
        let bit = 1u64 << ID.shard();
        env.undo_commit(1);
        assert_eq!(env.store.chain_len(ID), 1);
        assert!(env.store.collapsed_chain_candidates(0, SweepWait::Every).is_empty());
        assert_eq!(env.store.pending_bits().1, bit);
        assert_eq!(env.store.collapsed_chain_candidates(1, SweepWait::Every), vec![ID]);
    }

    /// Registrations, blocked publishes, drains and releases on many shards
    /// at once: after the last drain nothing is left uninstalled or
    /// resident, so no sweep's clear lost a registration it raced with. The
    /// test build also checks the pending-shard invariant at every sweep.
    #[test]
    fn concurrent_registrations_and_sweeps_leave_nothing_behind() {
        const THREADS: u64 = 8;
        const ROUNDS: u64 = 300;
        let env = redo_env();
        let visible = AtomicU64::new(0);
        let clock = AtomicU64::new(0);
        let home = |object: u64| HomeLoc {
            data_record_offset: 4096 + object * RECORD_LEN as u64,
            logical_id: object,
            home_version: 1,
            record_len: RECORD_LEN as u32,
        };
        // Two objects per thread, 64 apart: they share a shard.
        let objects = |thread: u64| [thread, thread + SHARDS as u64];
        for thread in 0..THREADS {
            for object in objects(thread) {
                env.io
                    .homes
                    .lock()
                    .unwrap()
                    .insert(home(object).data_record_offset, rec(0));
            }
        }
        thread::scope(|scope| {
            for thread in 0..THREADS {
                let (env, visible, clock) = (&env, &visible, &clock);
                scope.spawn(move || {
                    for round in 0..ROUNDS {
                        let object = objects(thread)[(round % 2) as usize];
                        let id = ObjectId {
                            object_index: object,
                        };
                        // The committer's own snapshot holds its image back,
                        // as under MVCC Redo.
                        let pin = env.snapshots.pin_published(visible);
                        let commit = Arc::new(CommitRecord::pending());
                        env.store
                            .register_after_image(&commit, id, home(object), arc(round + 1), None)
                            .unwrap();
                        let stamp = clock.fetch_add(1, Ordering::SeqCst) + 1;
                        commit.commit(stamp).unwrap();
                        env.store.publish_object(id).unwrap();
                        visible.fetch_max(stamp, Ordering::SeqCst);
                        env.snapshots.unpin(pin);
                        env.store.advance_all(8).unwrap();
                        let horizon = env.pins.min_pin().unwrap_or(NO_PIN);
                        let candidates = env.store.collapsed_chain_candidates(horizon, SweepWait::Every);
                        env.store.release_collapsed_objects_where(&candidates, |_, _| true);
                    }
                });
            }
        });
        loop {
            if !env.store.advance_all(4096).unwrap().more {
                break;
            }
        }
        let candidates = env.store.collapsed_chain_candidates(NO_PIN, SweepWait::Every);
        env.store.release_collapsed_objects_where(&candidates, |_, _| true);
        assert_eq!(env.store.uninstalled_entries(), 0);
        assert!(env.store.is_drained(), "{:?}", env.store.snapshot());
        assert!(env.store.collapsed_chain_candidates(NO_PIN, SweepWait::Every).is_empty());
        assert_eq!(env.store.pending_bits().1, 0);
    }

    #[test]
    fn install_skips_superseded_images_and_retires_groups() {
        let env = redo_env();
        env.snapshots.pin(0);
        let g1 = InstallGroup::new(2);
        let g2 = InstallGroup::new(1);
        let c1 = env.redo_begin(1, Some(g1.clone()));
        c1.commit(1).unwrap();
        env.store.publish_object(ID).unwrap();
        let c2 = env.redo_begin(2, Some(g2.clone()));
        c2.commit(2).unwrap();
        env.store.publish_object(ID).unwrap();
        env.snapshots.unpin(0);
        let installed = env.store.advance_object(ID).unwrap();
        // One home write (image 2); image 1 is superseded.
        assert_eq!(env.io.events(), vec!["write 2".to_string()]);
        assert_eq!(installed.len(), 2);
        assert!(installed.iter().any(|i| i.superseded && i.stamp == 1));
        assert!(installed.iter().any(|i| !i.superseded && i.stamp == 2));
        assert!(installed.iter().all(|i| i.group.is_some()));
        // g2 is complete; g1 still waits for its second image.
        let done: Vec<_> = installed.iter().filter(|i| i.group_complete).collect();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].stamp, 2);
        assert_eq!(g1.remaining(), 1);
        assert_eq!(g2.remaining(), 0);
        assert_eq!(env.store.snapshot().installs_superseded, 1);
        assert_eq!(env.store.held_bytes(), 0);
    }

    #[test]
    fn lazy_policy_installs_on_advance() {
        let mut config = HomeStoreConfig::new(HomeVersionMode::DelayedInstall);
        config.install_policy = InstallPolicy::Lazy { batch: 3 };
        let env = env_with(config);
        env.redo_commit(1);
        env.redo_commit(2);
        assert_eq!(env.io.home_seq(), 0);
        assert_eq!(env.read_seq(2), Some(2));
        env.redo_commit(3); // third image reaches the batch size
        assert_eq!(env.io.home_seq(), 3);
        assert_eq!(env.io.events().len(), 1);
        env.redo_commit(4);
        assert_eq!(env.io.home_seq(), 3);
        let report = env.store.advance_all(usize::MAX).unwrap();
        assert_eq!(report.objects_visited, 1);
        assert!(!report.more);
        assert_eq!(env.io.home_seq(), 4);
    }

    #[test]
    fn modes_are_enforced_and_clock_is_monotonic() {
        let env = undo_env();
        let commit = Arc::new(CommitRecord::pending());
        assert!(env.store.register_after_image(&commit, ID, HOME, arc(1), None).is_err());
        let env2 = redo_env();
        assert!(env2.store.register_pre_image(&commit, ID, HOME, arc(1)).is_err());
        let a = env.store.next_stamp();
        let b = env.store.next_stamp();
        assert!(a >= 1 && b > a);
        assert_eq!(env.store.clock_now(), b);
        assert_eq!(
            HomeVersionMode::for_kind(VersionStoreKind::PreImage),
            Some(HomeVersionMode::PreImage)
        );
        assert_eq!(HomeVersionMode::for_kind(VersionStoreKind::None), None);
        // Registering over a pending head is a protocol error.
        let _pending = env.undo_begin(1);
        let again = Arc::new(CommitRecord::pending());
        assert!(env.store.register_pre_image(&again, ID, HOME, arc(1)).is_err());
        assert_eq!(env.store.held_bytes(), RECORD_LEN as u64);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "strictly increase")]
    fn equal_commit_stamps_trip_the_monotonicity_assertion() {
        let env = undo_env();
        env.undo_commit(5);
        let commit = env.undo_begin(6);
        // A second commit with the same stamp breaks R10.
        commit.commit(5).unwrap();
        let _ = env.store.publish_object(ID);
    }

    fn run_stress(env: Env, redo: bool) {
        const VERSIONS: u64 = 5000;
        let env = Arc::new(env);
        let published = Arc::new(AtomicU64::new(0));
        // The pins follow the coordinator's horizon: no pin means the
        // visible timestamp (`published`, which a reader pins), never
        // "anything". Without this floor an installer that saw no pin could
        // install an image committed after a reader read `published` but
        // before it pinned, dropping the version that reader then asks for
        // ("version N invisible", a flake of the test, not of the store).
        *env.snapshots.visible.lock().unwrap() = Some(published.clone());
        let done = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(AtomicU64::new(0));

        // A home whose overwrite is slow and torn-visible.
        let writer = {
            let env = env.clone();
            let published = published.clone();
            thread::spawn(move || {
                let mut stall = StressStallGuard::new();
                for seq in 1..=VERSIONS {
                    stall.step(seq);
                    let commit = Arc::new(CommitRecord::pending());
                    if redo {
                        env.store
                            .register_after_image(&commit, ID, HOME, arc(seq), None)
                            .unwrap();
                    } else {
                        let before: Arc<[u8]> = Arc::from(env.io.read_home(&HOME).unwrap());
                        env.store
                            .register_pre_image(&commit, ID, HOME, before)
                            .unwrap();
                        // Overwrite the home word by word, like a torn write.
                        for (i, chunk) in rec(seq).chunks(8).enumerate() {
                            env.io.homes.lock().unwrap().get_mut(&HOME.data_record_offset).unwrap()
                                [i * 8..i * 8 + 8]
                                .copy_from_slice(chunk);
                            if i % 3 == 0 {
                                thread::yield_now();
                            }
                        }
                    }
                    commit.commit(seq).unwrap();
                    published.store(seq, Ordering::SeqCst);
                    env.store.publish_object(ID).unwrap();
                }
            })
        };
        let installer = redo.then(|| {
            let env = env.clone();
            let done = done.clone();
            thread::spawn(move || {
                while !done.load(Ordering::Acquire) {
                    env.store.advance_all(8).unwrap();
                    thread::yield_now();
                }
            })
        });
        let readers: Vec<_> = (0..3)
            .map(|_| {
                let env = env.clone();
                let published = published.clone();
                let done = done.clone();
                let reads = reads.clone();
                thread::spawn(move || {
                    // Read at least once even when the writer finishes before
                    // this thread is first scheduled (a loaded host).
                    loop {
                        let stop = done.load(Ordering::Acquire);
                        let snapshot = env.snapshots.pin_published(&published);
                        let got = env
                            .store
                            .read_home_checked(ID, snapshot, || env.io.read_home(&HOME))
                            .unwrap();
                        env.snapshots.unpin(snapshot);
                        let bytes = match &got {
                            CheckedRead::Overlay(b) => b.to_vec(),
                            CheckedRead::Home(b) => b.clone(),
                            CheckedRead::NotVisible => panic!("version {snapshot} invisible"),
                        };
                        let seq = seq_of(&bytes).expect("torn read");
                        assert_eq!(seq, snapshot, "wrong version for snapshot {snapshot}");
                        reads.fetch_add(1, Ordering::Relaxed);
                        if stop {
                            break;
                        }
                    }
                })
            })
            .collect();
        writer.join().unwrap();
        done.store(true, Ordering::Release);
        for reader in readers {
            reader.join().unwrap();
        }
        if let Some(installer) = installer {
            installer.join().unwrap();
        }
        assert!(reads.load(Ordering::Relaxed) > 0);
        env.store.advance_object(ID).unwrap();
        assert_eq!(env.io.home_seq(), VERSIONS);
        assert_eq!(env.store.held_bytes(), 0);
        assert_eq!(env.store.chain_len(ID), 1);
    }

    #[test]
    fn stress_readers_against_an_undo_writer() {
        run_stress(undo_env(), false);
    }

    #[test]
    fn stress_readers_against_a_redo_installer() {
        run_stress(redo_env(), true);
    }

    // ---- the store over both home keys

    /// A store filed under `K`, with the fake I/O and snapshot pins of `Env`.
    fn keyed_env<K: HomeKey>(
        mode: HomeVersionMode,
    ) -> (HomeVersionStore<K>, Arc<FakeIo>, Arc<TestSnapshots>) {
        let io = Arc::new(FakeIo::default());
        io.set(0);
        let snapshots = Arc::new(TestSnapshots::default());
        let pins = Arc::new(PinSet::new(Some(snapshots.clone())));
        let store = HomeVersionStore::<K>::new_keyed(HomeStoreConfig::new(mode), pins, io.clone());
        (store, io, snapshots)
    }

    fn checked_seq<K: HomeKey>(
        store: &HomeVersionStore<K>,
        io: &FakeIo,
        snapshot: Stamp,
    ) -> Option<u64> {
        match store
            .read_home_checked(ID, snapshot, || io.read_home(&HOME))
            .unwrap()
        {
            CheckedRead::Overlay(bytes) => Some(seq_of(&bytes).unwrap()),
            CheckedRead::Home(bytes) => Some(seq_of(&bytes).unwrap()),
            CheckedRead::NotVisible => None,
        }
    }

    fn validated_seq<K: HomeKey>(store: &HomeVersionStore<K>, io: &FakeIo) -> u64 {
        match store
            .read_current_validated(ID, HOME.data_record_offset, || io.read_home(&HOME))
            .unwrap()
        {
            CurrentRead::Overlay(bytes) => seq_of(&bytes).unwrap(),
            CurrentRead::Home(bytes) => seq_of(&bytes).unwrap(),
        }
    }

    /// Undo over any key: a pinned snapshot reads the pre-image, a current
    /// reader the home; once the pin ends the pre-image drops and the
    /// collapsed chain is released (and unindexed).
    fn undo_round_trip<K: HomeKey>() {
        let (store, io, snapshots) = keyed_env::<K>(HomeVersionMode::PreImage);
        snapshots.pin(0);
        let before = store.generation(ID);
        let commit = Arc::new(CommitRecord::pending());
        store
            .register_pre_image(&commit, ID, HOME, arc(0))
            .unwrap();
        assert!(
            !store.validate_generation(ID, before),
            "registration must invalidate an identity reader's home read"
        );
        io.set(1);
        assert_eq!(validated_seq(&store, &io), 0, "a pending writer's home was read");
        commit.commit(1).unwrap();
        store.publish_object(ID).unwrap();
        assert_eq!(validated_seq(&store, &io), 1);
        assert_eq!(checked_seq(&store, &io, 0), Some(0));
        assert_eq!(checked_seq(&store, &io, 1), Some(1));
        assert_eq!(store.latest_committed_stamp(ID), Some(1));
        assert_eq!(store.home_location(ID), Some(HOME));
        assert_eq!(store.chain_len(ID), 2);
        snapshots.unpin(0);
        store.advance_object(ID).unwrap();
        assert_eq!(store.chain_len(ID), 1);
        assert!(store.release_collapsed_object(ID));
        assert_eq!(store.chain_len(ID), 0);
        assert!(matches!(store.read(ID, 1), ReadOutcome::NoChain));
        assert!(store.is_drained());
    }

    /// Redo over any key: the image waits for the snapshot older than it,
    /// a current reader sees it from the store, and the install writes it.
    fn redo_round_trip<K: HomeKey>() {
        let (store, io, snapshots) = keyed_env::<K>(HomeVersionMode::DelayedInstall);
        snapshots.pin(0);
        let commit = Arc::new(CommitRecord::pending());
        store
            .register_after_image(&commit, ID, HOME, arc(1), None)
            .unwrap();
        commit.commit(1).unwrap();
        assert!(store.publish_object(ID).unwrap().is_empty());
        assert_eq!(io.home_seq(), 0);
        assert_eq!(validated_seq(&store, &io), 1, "the uninstalled image was not read");
        assert_eq!(
            store
                .current_uninstalled_image(ID, HOME.data_record_offset)
                .as_deref()
                .and_then(seq_of),
            Some(1)
        );
        assert_eq!(checked_seq(&store, &io, 0), Some(0));
        snapshots.unpin(0);
        let installed = store.advance_object(ID).unwrap();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].id, ID);
        assert_eq!(io.home_seq(), 1);
        assert!(store.current_uninstalled_image(ID, HOME.data_record_offset).is_none());
        // An aborted image leaves the home and the chain's head alone.
        let aborted = Arc::new(CommitRecord::pending());
        store
            .register_after_image(&aborted, ID, HOME, arc(2), None)
            .unwrap();
        store.abort_after_image(&aborted, ID).unwrap();
        assert_eq!(checked_seq(&store, &io, u64::MAX - 2), Some(1));
        store.reset();
        assert_eq!(store.chain_len(ID), 0);
        assert!(store.home_location(ID).is_none());
    }

    #[test]
    fn identity_keys_round_trip() {
        undo_round_trip::<ObjectId>();
        redo_round_trip::<ObjectId>();
    }

    #[test]
    fn location_keys_round_trip() {
        undo_round_trip::<DirectHomeKey>();
        redo_round_trip::<DirectHomeKey>();
    }

    /// A location-keyed chain cannot follow its home to another record (an
    /// out-of-place publication, a relocation); an identity-keyed one can.
    #[test]
    fn a_location_keyed_home_cannot_move() {
        const NEW: HomeLoc = HomeLoc {
            data_record_offset: 8192,
            ..HOME
        };
        let (store, _io, snapshots) = keyed_env::<DirectHomeKey>(HomeVersionMode::PreImage);
        snapshots.pin(0);
        let first = Arc::new(CommitRecord::pending());
        store
            .register_pre_image(&first, ID, HOME, arc(0))
            .unwrap();
        first.commit(1).unwrap();
        let second = Arc::new(CommitRecord::pending());
        assert!(matches!(
            store.register_pre_image_at(&second, ID, NEW, arc(1), 1),
            Err(HomeStoreError::Invariant(_))
        ));
        assert!(matches!(
            store.relocate_home(&first, ID, NEW),
            Err(HomeStoreError::Invariant(_))
        ));
        assert_eq!(store.home_location(ID), Some(HOME));
        let (store, _io, snapshots) = keyed_env::<ObjectId>(HomeVersionMode::PreImage);
        snapshots.pin(0);
        let first = Arc::new(CommitRecord::pending());
        store
            .register_pre_image(&first, ID, HOME, arc(0))
            .unwrap();
        assert!(store.relocate_home(&first, ID, NEW).unwrap());
    }

    /// Two objects whose homes lie in different records keep separate
    /// location-keyed chains, and releasing one leaves the other indexed.
    #[test]
    fn location_keys_index_each_object() {
        const OTHER: ObjectId = ObjectId { object_index: 8 };
        const OTHER_HOME: HomeLoc = HomeLoc {
            data_record_offset: 4096 + RECORD_LEN as u64,
            logical_id: 8,
            ..HOME
        };
        assert_ne!(
            DirectHomeKey::for_home(ID, &HOME).shard(),
            DirectHomeKey::for_home(OTHER, &OTHER_HOME).shard()
        );
        let (store, io, _snapshots) = keyed_env::<DirectHomeKey>(HomeVersionMode::PreImage);
        io.homes
            .lock()
            .unwrap()
            .insert(OTHER_HOME.data_record_offset, rec(5));
        for (id, home, before) in [(ID, HOME, 0), (OTHER, OTHER_HOME, 5)] {
            let commit = Arc::new(CommitRecord::pending());
            store
                .register_pre_image(&commit, id, home, arc(before))
                .unwrap();
            commit.commit(1).unwrap();
        }
        assert_eq!(store.home_location(OTHER), Some(OTHER_HOME));
        store.advance_all(16).unwrap();
        assert!(store.release_collapsed_object(ID));
        assert_eq!(store.chain_len(ID), 0);
        assert_eq!(store.chain_len(OTHER), 1);
        assert_eq!(store.release_collapsed_chains_where(|id, _| id == OTHER), 1);
        assert!(store.is_drained());
    }
}

#[cfg(test)]
mod decode_tests {
    use super::super::object_heap::{decode_record_bytes, encode_object_record};
    use super::super::object_value::{ObjectKind, ObjectValue};
    use super::super::ObjectPayload;
    use crate::prelude::*;

    #[test]
    fn decode_record_bytes_round_trips_a_staged_record() -> Result<()> {
        let payload = ObjectPayload::Struct(vec![
            ObjectValue::I32(-7),
            ObjectValue::I64(1 << 40),
            ObjectValue::Ref(None),
        ]);
        let record = encode_object_record(9, 3, ObjectKind::Struct as u16, 5, &payload)?;
        // The store holds the record as shared bytes; decoding reads them back.
        let held: std::sync::Arc<[u8]> = std::sync::Arc::from(record);
        assert_eq!(decode_record_bytes(&held)?, payload);

        let array = ObjectPayload::Array(vec![ObjectValue::I32(1), ObjectValue::I32(2)]);
        let record = encode_object_record(10, 3, ObjectKind::Array as u16, 6, &array)?;
        assert_eq!(decode_record_bytes(&record)?, array);
        assert!(decode_record_bytes(&record[..8]).is_err());
        Ok(())
    }
}
