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
//! Lock order (acyclic): `gc_state -> coordinator -> domains -> store shard ->
//! GC pin registry`. The store reads its snapshot pin from the coordinator's
//! published horizon (an atomic), never from the coordinator mutex, and no
//! path that holds the coordinator mutex takes a shard lock: snapshot finish,
//! the rebase and the GC drains advance the store after releasing it.

use super::{MvccDomainState, MvccRuntime};
use crate::prelude::*;
use crate::runtime::transaction::home_versions::{HomeVersionStore, Stamp, StoreVisible};
use crate::runtime::transaction::visibility::CommitTimestamp;
use crate::runtime::transaction::{ObjectId, ObjectPayload};
use alloc::sync::Arc;
use std::sync::OnceLock;

/// The attached store; empty until the region runtime attaches it.
#[derive(Default)]
pub(crate) struct InPlaceStore(OnceLock<Arc<HomeVersionStore>>);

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
    fn get(&self) -> Option<&Arc<HomeVersionStore>> {
        self.0.get()
    }

    pub(crate) fn latest_committed_stamp(&self, object: ObjectId) -> Option<Stamp> {
        self.get()?.latest_committed_stamp(object)
    }

    /// Choose the version source for `object` at `snapshot`. The caller holds
    /// the domains lock (`state`) for the lookup and the read that follows.
    pub(crate) fn select(
        &self,
        state: &MvccDomainState,
        snapshot: CommitTimestamp,
        object: ObjectId,
    ) -> Selection {
        let Some(store) = self.get() else {
            return Selection::Unowned;
        };
        let domains = state
            .objects
            .chains
            .get(&object)
            .and_then(|chain| chain.read_visible_stamped(snapshot))
            .map(|(stamp, _)| stamp);
        let newer_in_domains = |stamp: Stamp| domains.is_some_and(|d| d > stamp);
        match store.visible_entry(object, snapshot) {
            StoreVisible::NoChain => Selection::Unowned,
            StoreVisible::NotVisible if domains.is_some() => Selection::Domains,
            StoreVisible::NotVisible => Selection::Missing,
            StoreVisible::Bytes { stamp, .. } | StoreVisible::Home { stamp }
                if newer_in_domains(stamp) =>
            {
                Selection::Domains
            }
            StoreVisible::Bytes { bytes, .. } => Selection::Bytes(bytes),
            StoreVisible::Home { .. } => Selection::Home,
        }
    }
}

/// Decode a store entry (a complete object record) into its payload.
pub(crate) fn decode(bytes: &[u8]) -> Result<ObjectPayload> {
    crate::runtime::transaction::object_heap::decode_record_bytes(bytes)
}

impl MvccRuntime {
    /// Attach the region's home version store. Once per runtime.
    pub(crate) fn attach_in_place_store(&self, store: Arc<HomeVersionStore>) -> Result<()> {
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

    pub(crate) fn in_place_store(&self) -> Option<&Arc<HomeVersionStore>> {
        self.in_place.get()
    }

    /// Drop up to `budget` objects' worth of pre-images that no snapshot or
    /// GC pin needs any more. Called after a snapshot ends, with no MVCC lock
    /// held. Best effort: an error leaves entries (only memory) for the next
    /// advance.
    pub(crate) fn advance_in_place(&self, budget: usize) {
        if let Some(store) = self.in_place.get() {
            let _ = store.advance_all(budget);
        }
    }

    /// Release the store chains that collapsed to their committed `InHome`
    /// entry and that nothing can need again: the stamp is at or below the
    /// horizon (every active and future snapshot is newer, so certification
    /// against the coordinator baseline gives the same answer) and the
    /// domains hold no chain for the object (whose stale value would
    /// otherwise answer reads). Returns how many were released.
    pub(crate) fn release_collapsed_in_place_chains(&self) -> Result<usize> {
        let Some(store) = self.in_place.get() else {
            return Ok(0);
        };
        // Coordinator first and released, then domains, then shards.
        let horizon = self.coordinator.pruning_horizon()?;
        let state = self.domains.lock()?;
        Ok(store.release_collapsed_chains_where(|object, stamp| {
            stamp <= horizon && !state.objects.chains.contains_key(&object)
        }))
    }

    /// Drop every pre-image no pin needs, then release the collapsed chains
    /// nothing can need (`release_collapsed_in_place_chains`). Called after a
    /// full rebase (no snapshot, no pending commit, domains cleared: every
    /// collapsed chain goes) and after a GC pin ends.
    pub(crate) fn drain_in_place(&self) -> Result<usize> {
        let Some(store) = self.in_place.get() else {
            return Ok(0);
        };
        loop {
            let report = store
                .advance_all(4096)
                .map_err(|error| crate::format_err!("home version store drain failed: {error}"))?;
            if !report.more {
                break;
            }
        }
        self.release_collapsed_in_place_chains()
    }
}
