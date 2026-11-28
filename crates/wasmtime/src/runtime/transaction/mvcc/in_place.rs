//! Undo + MVCC: the MVCC side of objects updated in place (step 6a of
//! `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`).
//!
//! An object Undo updates in place has two version sources:
//!
//! - the region's home version store, which holds every version that was
//!   written into the home (`InHome` for the one the home holds now, `Bytes`
//!   pre-images for older ones), and
//! - the MVCC domains, which hold out-of-place versions: the object's
//!   creation, and any later version a commit had to publish as a new record
//!   (a transaction that also promotes objects in place publishes every
//!   object out of place).
//!
//! Both chains hold `(stamp, value)` pairs of the object's committed history,
//! so a snapshot reads the newest visible entry of the two, the store winning
//! a tie. Once an object has a store chain, every later version is registered
//! in it, an out-of-place publication too (as a pre-image whose `InHome` head
//! stands for the new record), so the store head is always the object's
//! newest version: neither a full rebase (which clears the domains) nor the
//! GC marker (which reads only the store) can see an older one. A new domains
//! chain's baseline entry is stamped no lower than the store's newest stamp.
//! Both rules come from `tests/transaction_gc_tla/inplace_version_store/
//! InPlaceMvcc.tla` (`FixRegisterOop`, `FixDomainBaseline`).
//!
//! Lock order (acyclic): `gc_state -> coordinator -> domains shards
//! (ascending) -> store shard -> GC pin registry`. The store reads its snapshot pin from the coordinator's
//! published horizon (an atomic), never from the coordinator mutex, and no
//! path that holds the coordinator mutex takes a shard lock: snapshot finish,
//! the rebase and the GC drains advance the store after releasing it.

use super::{MvccDomainState, MvccRuntime};
use crate::prelude::*;
use crate::runtime::transaction::home_versions::{
    SelectedHomeStore, SnapshotPinSource, Stamp, StoreVisible, SweepWait,
};
use crate::runtime::transaction::version_store::{SelectedVersionStore, VersionStore};
use crate::runtime::transaction::visibility::CommitTimestamp;
use crate::runtime::transaction::{ObjectId, ObjectPayload};
use alloc::sync::Arc;
use std::sync::OnceLock;

/// The attached store; empty until the region runtime attaches it.
#[derive(Default)]
pub(crate) struct InPlaceStore(OnceLock<Arc<SelectedHomeStore>>);

impl core::fmt::Debug for InPlaceStore {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(if self.0.get().is_some() {
            "InPlaceStore(attached)"
        } else {
            "InPlaceStore(none)"
        })
    }
}

/// Where a snapshot read of an object is answered.
#[derive(Debug)]
pub(crate) enum Selection {
    /// The store has no chain: the domains, else the current record.
    Unowned,
    /// The domains hold the newest visible version.
    Domains,
    /// An older in-place version, as a complete record.
    Bytes(Arc<[u8]>),
    /// The version the home holds now: read the current record.
    Home,
    /// No version is visible at the snapshot.
    Missing,
}

impl InPlaceStore {
    fn get(&self) -> Option<&Arc<SelectedHomeStore>> {
        self.0.get()
    }

    pub(crate) fn get_store(&self) -> Option<&Arc<SelectedHomeStore>> {
        self.0.get()
    }

    pub(crate) fn latest_committed_stamp(&self, object: ObjectId) -> Option<Stamp> {
        self.get()?.latest_committed_stamp(object)
    }

    /// Choose the version source for `object` at `snapshot`. The caller holds
    /// the object's domains shard (`state`) for the lookup and the read that
    /// follows.
    ///
    /// Delayed install (`CURRENT_IN_STORE`): the store answers every version
    /// it holds, the home's too (read under its shard lock), so `Home` is
    /// never returned: the current record a caller would read is the newest
    /// committed image, not the home (`visible_entry_reading_home`).
    pub(crate) fn select(
        &self,
        state: &MvccDomainState,
        snapshot: CommitTimestamp,
        object: ObjectId,
    ) -> Result<Selection> {
        let Some(store) = self.get() else {
            return Ok(Selection::Unowned);
        };
        let domains = state
            .objects
            .chains
            .get(&object)
            .and_then(|chain| chain.read_visible_stamped(snapshot))
            .map(|(stamp, _)| stamp);
        let newer_in_domains = |stamp: Stamp| domains.is_some_and(|d| d > stamp);
        let visible =
            <SelectedVersionStore as VersionStore>::snapshot_visible(store, object, snapshot)
                .map_err(|error| crate::format_err!("home version store read failed: {error}"))?;
        Ok(match visible {
            StoreVisible::NoChain => Selection::Unowned,
            StoreVisible::NotVisible if domains.is_some() => Selection::Domains,
            StoreVisible::NotVisible => Selection::Missing,
            StoreVisible::Bytes { stamp, .. } | StoreVisible::Home { stamp }
                if newer_in_domains(stamp) =>
            {
                Selection::Domains
            }
            StoreVisible::Bytes { bytes, .. } => {
                store.note_snapshot_read_from_store();
                Selection::Bytes(bytes)
            }
            StoreVisible::Home { .. } => Selection::Home,
        })
    }
}

/// The MVCC coordinator's published pruning horizon as the home version
/// store's snapshot pin: the oldest active snapshot, else the visible
/// timestamp. Implements `SnapshotPinSource`.
///
/// **Selected by:** `MvccRuntime::in_place_snapshot_pin`, which the MVCC
/// visibility returns from `Visibility::home_version_snapshot_pin`;
/// `RegionHomeVersions::for_selected_scheme` installs it in the region's
/// `PinSet` only where `SNAPSHOT_PINS_VERSION_STORE` holds (MVCC with Undo
/// or Redo). Compiled only with `transaction-mvcc`.
///
/// **Compared with siblings:** the only production source (tests use their
/// own). It reads an atomic copy of the horizon instead of calling
/// `MvccCoordinator::pruning_horizon`, which takes the coordinator mutex:
/// the store reads the pin under a shard lock, and the coordinator mutex is
/// ordered before the shard locks. A stale load is never above the true
/// horizon (it only rises between recoveries), so it keeps more versions,
/// never fewer.
///
/// **State:** field 0 is a shared handle to the coordinator state's
/// `horizon`, a `CommitTimestamp` that the coordinator republishes
/// (`Release`) under its mutex after every change of the active snapshots or
/// the visible timestamp; this type only loads it.
///
/// **Hot path:** one `Acquire` load per pin check, no lock. Not on the Zero
/// path.
///
/// Manual: M06 6.2 (The data structure, "Locking", "Pins").
struct CoordinatorHorizon(Arc<core::sync::atomic::AtomicU64>);

impl SnapshotPinSource for CoordinatorHorizon {
    /// Always `Some`: the loaded horizon, which equals the visible timestamp
    /// while no snapshot is open.
    fn oldest_snapshot(&self) -> Option<Stamp> {
        Some(self.0.load(core::sync::atomic::Ordering::Acquire))
    }
}

/// Decode a store entry (a complete object record) into its payload.
pub(crate) fn decode(bytes: &[u8]) -> Result<ObjectPayload> {
    crate::runtime::transaction::object_heap::decode_record_bytes(bytes)
}

impl MvccRuntime {
    /// Attach the region's home version store. Once per runtime.
    pub(crate) fn attach_in_place_store(&self, store: Arc<SelectedHomeStore>) -> Result<()> {
        self.in_place
            .0
            .set(store)
            .map_err(|_| crate::format_err!("an in-place home version store is already attached"))
    }

    /// The coordinator's published horizon, the home version store's MVCC
    /// snapshot pin.
    pub(crate) fn snapshot_horizon(&self) -> Arc<core::sync::atomic::AtomicU64> {
        self.coordinator.published_horizon()
    }

    /// [`Self::snapshot_horizon`] as the store's snapshot pin source, loaded
    /// without the coordinator mutex (see the lock order above).
    pub(crate) fn in_place_snapshot_pin(&self) -> Arc<dyn SnapshotPinSource> {
        Arc::new(CoordinatorHorizon(self.snapshot_horizon()))
    }

    #[cfg(test)]
    pub(crate) fn in_place_store(&self) -> Option<&Arc<SelectedHomeStore>> {
        self.in_place.get()
    }

    /// Drop up to `budget` objects' worth of pre-images that no snapshot or
    /// GC pin needs any more. Called after a snapshot ends, with no MVCC lock
    /// held. Best effort: an error leaves entries (only memory) for the next
    /// advance.
    ///
    /// Delayed install (`CURRENT_IN_STORE`): advancing installs, and this
    /// site has no sink, so it only requests the install service when the
    /// store holds an image; the next Store call that owns a sink installs
    /// what the pins now allow.
    pub(crate) fn advance_in_place(&self, budget: usize) {
        if let Some(store) = self.in_place.get() {
            let _ = <SelectedVersionStore as VersionStore>::advance(store, Some(budget));
        }
    }

    /// Release the store chains that collapsed to their committed `InHome`
    /// entry and that nothing can need again: the stamp is at or below the
    /// horizon (every active and future snapshot is newer, so certification
    /// against the coordinator baseline gives the same answer) and the
    /// domains hold no chain for the object (whose stale value would
    /// otherwise answer reads). Returns how many were released.
    pub(crate) fn release_collapsed_in_place_chains(&self) -> Result<usize> {
        match self.in_place.get() {
            Some(store) => self.release_collapsed_in_place_chains_of(store, SweepWait::Every),
            None => Ok(0),
        }
    }

    /// `release_collapsed_in_place_chains` over `store` (the attached one).
    pub(crate) fn release_collapsed_in_place_chains_of(
        &self,
        store: &SelectedHomeStore,
        wait: SweepWait,
    ) -> Result<usize> {
        // Coordinator first and released, then domains shards, then store
        // shards.
        let horizon = self.coordinator.pruning_horizon()?;
        // Find the collapsed chains under the store shard read locks first
        // and take a domains shard only to decide its objects. The install
        // service runs this after every drain, which under Redo is the end
        // of most transactions. Each chain is still released only under its
        // object's domains shard and its store shard's write lock, with the
        // same predicate: the domains chain it checks for is created and
        // removed only under that domains shard. One that collapses after
        // the scan waits for the next release, as one collapsing after a
        // sweep always did. One domains shard is held at a time.
        let mut candidates = store.collapsed_chain_candidates(horizon, wait);
        if candidates.is_empty() {
            return Ok(0);
        }
        candidates.sort_by_key(|object| super::shard_of_object(*object));
        let mut released = 0;
        for group in
            candidates.chunk_by(|a, b| super::shard_of_object(*a) == super::shard_of_object(*b))
        {
            let state = self.domains.lock_object(group[0])?;
            released += store.release_collapsed_objects_where(group, |object, stamp| {
                stamp <= horizon && !state.objects.chains.contains_key(&object)
            });
        }
        Ok(released)
    }

    /// Drop every pre-image no pin needs, then release the collapsed chains
    /// nothing can need (`release_collapsed_in_place_chains`). Called after a
    /// full rebase (no snapshot, no pending commit, domains cleared: every
    /// collapsed chain goes) and after a GC pin ends.
    ///
    /// Delayed install: the installs need a Store's sink, so the drain only
    /// requests the install service (the next Store call with a sink installs
    /// and then releases); chains holding an image are not collapsed and stay.
    pub(crate) fn drain_in_place(&self) -> Result<usize> {
        let Some(store) = self.in_place.get() else {
            return Ok(0);
        };
        <SelectedVersionStore as VersionStore>::advance(store, None)
            .map_err(|error| crate::format_err!("home version store drain failed: {error}"))?;
        self.release_collapsed_in_place_chains()
    }
}
