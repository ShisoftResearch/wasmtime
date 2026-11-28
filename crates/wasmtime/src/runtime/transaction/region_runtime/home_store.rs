//! The region-owned in-place home version store (step 3 of
//! `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`).
//!
//! The store is RAM only: it is created empty with the runtime and is never
//! persisted. Recovery repairs homes from the durable log, and every open
//! builds a fresh runtime, so a reopen always starts with no chains.
//! The storage transition resets the store (`reset_home_versions_for_recovery`)
//! rather than checking it: a commit whose commit point was attempted leaves
//! pending entries on purpose, and recovery decides its outcome.
//!
//! Compiled in every build; a scheme without a version store (Zero) has
//! none (`for_selected_scheme` returns `None`).
//!
//! Pin sources: the [`GcPinRegistry`] the `PinSet` owns, plus, where MVCC
//! snapshots read the store (`SNAPSHOT_PINS_VERSION_STORE`), the snapshot pin
//! the visibility supplies (the MVCC coordinator's published horizon: oldest
//! active snapshot, else the visible timestamp). The registry lives here,
//! next to `GcCoordinationState` (the runtime inner), and the cycle pins E in
//! it (`pin_gc_e_view`).
//!
//! Lock order: `gc_state -> MVCC coordinator -> MVCC domains -> store shard ->
//! GC pin registry`; the mapped region's arena lock is a leaf. The snapshot pin
//! is an atomic the coordinator republishes under its own mutex, so a shard
//! lock never waits for the coordinator. Nothing in this module takes
//! `gc_state` while holding a shard lock.

use super::{GcCoordinationState, TransactionRegionRuntime};
use crate::prelude::*;
#[cfg(test)]
use crate::runtime::transaction::home_versions::HomeStoreCountersSnapshot;
use crate::runtime::transaction::home_versions::{
    GcPinRegistry, HomeIo, HomeLoc, HomeStoreConfig, HomeStoreCounters,
    HomeVersionMode, SelectedHomeStore, PinSet, SnapshotPinSource, Stamp,
};
use crate::runtime::transaction::logging::{LoggingScheme, SelectedLoggingScheme};
use crate::runtime::transaction::version_store::{
    SNAPSHOT_PINS_VERSION_STORE, SelectedVersionStore, VersionStore,
};
use crate::runtime::transaction::visibility::Visibility;
use crate::runtime::vm::block_region::{GcDataRecordHeader, MappedRegionSource};
use std::sync::{Arc, RwLock};
use std::time::Instant;

/// The production `HomeIo` of a region's home version store: it reads home
/// records from the region's mapped bytes and has no writer of its own.
/// Implements `HomeIo`.
///
/// **Selected by:** `RegionHomeVersions::for_selected_scheme`, which builds
/// one per region whenever the selected scheme keeps a version store (Undo,
/// Redo; none under Zero). Not configurable.
///
/// **Compared with siblings:** the only production implementation; tests use
/// fakes that hold homes in memory and record each call. Unlike a fake,
/// `write_home` always fails: the durable overwrite
/// (`DurableSink::overwrite_object_home`: identity check, write, flush,
/// fence) runs on the committing Store's log backend, which only that Store
/// can reach. Every home write passes that Store's sink to the store's
/// `*_with` methods (`HomeWriteFn`): the Undo restore, the Redo install and
/// the install service. The store's own-writer paths
/// (`abort_pre_image_restoring`, a Redo install without a writer) therefore
/// fail in production, leaving the chain unchanged.
///
/// **State:** the mapped region source a Store attached (the same source the
/// object heap reads homes from), or none until a Store first attaches it and
/// again after a recovery reset.
///
/// **Hot path:** per `read_home`: one read lock of `reader`, an `Arc` clone,
/// one bounds-checked mapped slice and a `Vec` copy of `record_len` bytes,
/// often under a store shard lock (an `InHome` answer to a snapshot or the GC
/// marker, an out-of-place freeze). Not on the Zero path.
///
/// Manual: M06 6.2 (The data structure, "Writes go through a Store's sink").
#[derive(Default)]
pub(crate) struct RegionHomeIo {
    /// The region's mapped source, set when absent by
    /// `TransactionState::attach_home_store_source` (called by the in-place
    /// commit registrations and the read paths that consult the store) and
    /// cleared by `reset_home_versions_for_recovery`. `None`: `read_home`
    /// fails. The lock is held only to clone or swap the `Arc`.
    reader: RwLock<Option<Arc<dyn MappedRegionSource>>>,
}

impl RegionHomeIo {
    pub(crate) fn attach_reader(&self, source: Arc<dyn MappedRegionSource>) {
        *self.reader.write().unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    pub(crate) fn has_reader(&self) -> bool {
        self.reader.read().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    pub(crate) fn clear_reader(&self) {
        *self.reader.write().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl HomeIo for RegionHomeIo {
    /// Copies `home.record_len` bytes starting just after the data record
    /// header at `home.data_record_offset`. Fails, rather than returning
    /// fewer bytes, when no source is attached, the offset overflows or the
    /// source returns a short slice.
    fn read_home(&self, home: &HomeLoc) -> Result<Vec<u8>> {
        let source = self
            .reader
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .context("no mapped region source is attached to the home store")?;
        let offset = usize::try_from(home.data_record_offset)?
            .checked_add(size_of::<GcDataRecordHeader>())
            .context("object home offset overflow")?;
        let len = usize::try_from(home.record_len)?;
        let mut out = Vec::new();
        source.with_mapped_slice(offset, len, &mut |bytes| {
            out.clear();
            out.extend_from_slice(bytes);
            Ok(())
        })?;
        ensure!(out.len() == len, "object home read returned a short record");
        Ok(out)
    }

    /// Always an error: the region has no home writer; every production home
    /// write passes a Store's sink to the store instead.
    fn write_home(&self, _home: &HomeLoc, _bytes: &[u8]) -> Result<()> {
        bail!("the region has no home writer: homes are written through a Store's sink")
    }
}

/// What the runtime owns for in-place homes.
pub(crate) struct RegionHomeVersions {
    pub(crate) store: Arc<SelectedHomeStore>,
    pub(crate) pins: Arc<PinSet>,
    pub(crate) io: Arc<RegionHomeIo>,
}

impl core::fmt::Debug for RegionHomeVersions {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RegionHomeVersions")
            .field("counters", &self.store.snapshot())
            .finish_non_exhaustive()
    }
}

impl RegionHomeVersions {
    /// `None` when the selected logging scheme keeps no version store (Zero).
    /// Where snapshots read the store (`SNAPSHOT_PINS_VERSION_STORE`), its
    /// snapshot pin is `visibility`'s, and the store is attached to
    /// `visibility` so snapshot reads, certification and the rebase see the
    /// in-place versions.
    pub(crate) fn for_selected_scheme(
        visibility: &crate::runtime::transaction::visibility::SelectedVisibility,
    ) -> Option<Self> {
        let mode = HomeVersionMode::for_kind(SelectedLoggingScheme::VERSION_STORE)?;
        let io = Arc::new(RegionHomeIo::default());
        // GC pins are registered in `pins.gc()`.
        let snapshots: Option<Arc<dyn SnapshotPinSource>> = if SNAPSHOT_PINS_VERSION_STORE {
            visibility.home_version_snapshot_pin()
        } else {
            None
        };
        let pins = Arc::new(PinSet::new(snapshots));
        let store = Arc::new(SelectedHomeStore::new_keyed(
            HomeStoreConfig::new(mode),
            pins.clone(),
            io.clone(),
        ));
        if SNAPSHOT_PINS_VERSION_STORE {
            visibility
                .attach_home_version_store(store.clone())
                .expect("a fresh MVCC runtime has no home version store attached");
        }
        Some(Self { store, pins, io })
    }
}

impl TransactionRegionRuntime {
    /// The in-place home version store, when the selected scheme has one.
    pub(crate) fn home_versions(&self) -> Option<&Arc<SelectedHomeStore>> {
        self.0.home_versions.as_ref().map(|h| &h.store)
    }

    pub(crate) fn home_io(&self) -> Option<&Arc<RegionHomeIo>> {
        self.0.home_versions.as_ref().map(|h| &h.io)
    }

    /// The GC E pin registry.
    pub(crate) fn home_gc_pins(&self) -> Option<&GcPinRegistry> {
        self.0.home_versions.as_ref().map(|h| h.pins.gc())
    }

    /// Count an in-place event in the home version store's counters.
    /// Compiled out where the selected scheme keeps no in-place homes
    /// (Zero), which has no store.
    #[inline]
    pub(crate) fn count_in_place(&self, count: impl FnOnce(&HomeStoreCounters)) {
        if !<SelectedLoggingScheme as LoggingScheme>::IN_PLACE_OBJECTS {
            return;
        }
        if let Some(store) = self.home_versions() {
            count(store.counters());
        }
    }

    /// Counter snapshot for the benchmark wiring (step 8).
    #[cfg(test)]
    pub(crate) fn home_store_counters(&self) -> Option<HomeStoreCountersSnapshot> {
        self.home_versions().map(|store| store.snapshot())
    }

    /// Cut E for an interleaved cycle: pin `E = clock_now()` under `epoch`.
    ///
    /// Must run under exclusive GC admission with no commit pending, which is
    /// what makes the clock a stable E (the same condition under which the
    /// cycle's inventory is captured). A pin left by an earlier cycle that was
    /// abandoned without an exit hook is released first, so at most one pin is
    /// ever held. Returns the store and E for the marker's view, or `None`
    /// when the scheme keeps no store.
    pub(crate) fn pin_gc_e_view(&self, epoch: u64) -> Result<Option<(Arc<SelectedHomeStore>, Stamp)>> {
        let Some(home) = self.0.home_versions.as_ref() else {
            return Ok(None);
        };
        let mut state = self.lock_gc_state()?;
        ensure!(
            state.gc_active && state.user_commits() == 0,
            "a GC E pin requires exclusive admission with no commit pending"
        );
        if let Some(stale) = state.home_gc_pin.take() {
            self.end_gc_pin(home, stale);
        }
        let stamp = self.home_e_stamp(home)?;
        home.pins.gc().pin(epoch, stamp);
        state.home_gc_pin = Some(HomeGcPin {
            key: epoch,
            since: Instant::now(),
        });
        Ok(Some((home.store.clone(), stamp)))
    }

    /// The stamp of the state E captures. Without MVCC, the store's own
    /// clock; with MVCC, commits are stamped by the coordinator, so E is its
    /// visible timestamp (stable: no commit is pending).
    fn home_e_stamp(&self, home: &RegionHomeVersions) -> Result<Stamp> {
        #[cfg(feature = "transaction-mvcc")]
        {
            let _ = home;
            self.0.visibility.visible_timestamp()
        }
        #[cfg(not(feature = "transaction-mvcc"))]
        Ok(home.store.clock_now())
    }

    /// `pin_gc_e_view`, then attach the store and E to the cycle's view.
    /// Returns whether a pin was taken.
    pub(crate) fn pin_gc_e_view_into(
        &self,
        epoch: u64,
        view: &mut crate::runtime::transaction::retained_view::RetainedGraphView,
    ) -> Result<bool> {
        let Some((store, stamp)) = self.pin_gc_e_view(epoch)? else {
            return Ok(false);
        };
        view.attach_home_store(store, stamp);
        Ok(true)
    }

    /// Release the cycle's E pin if one is held. Returns whether it was.
    /// Callers that hold `gc_state` use `release_gc_pin_locked` and then
    /// `drain_home_versions_after_unpin` after dropping it.
    pub(crate) fn release_gc_e_pin(&self) -> Result<bool> {
        let released = {
            let mut state = self.lock_gc_state()?;
            self.release_gc_pin_locked(&mut state)
        };
        self.drain_home_versions_after_unpin(released);
        Ok(released)
    }

    pub(super) fn release_gc_pin_locked(&self, state: &mut GcCoordinationState) -> bool {
        match (state.home_gc_pin.take(), self.0.home_versions.as_ref()) {
            (Some(pin), Some(home)) => {
                self.end_gc_pin(home, pin);
                true
            }
            _ => false,
        }
    }

    fn end_gc_pin(&self, home: &RegionHomeVersions, pin: HomeGcPin) {
        home.pins.gc().release(pin.key);
        let held = u64::try_from(pin.since.elapsed().as_nanos()).unwrap_or(u64::MAX);
        home.store
            .counters()
            .gc_pin_duration_ns
            .fetch_add(held, core::sync::atomic::Ordering::Relaxed);
    }

    /// After a pin ended: advance the store so the pre-images it held drop,
    /// then release the collapsed chains the visibility says no reader can
    /// need (under MVCC certification and old snapshots may still need one).
    /// An error leaves entries in place (they are only memory) and is dropped
    /// here; the next advance or the reset at recovery retries it.
    ///
    /// Redo advancing installs images, which needs a Store's sink: only the
    /// request is recorded here (`install_service`), and the Store call that
    /// ends or follows the GC step performs it.
    pub(super) fn drain_home_versions_after_unpin(&self, unpinned: bool) {
        if unpinned {
            if let Some(home) = self.0.home_versions.as_ref() {
                if <SelectedVersionStore as VersionStore>::drain_after_gc_unpin(&home.store) {
                    self.0.visibility.release_collapsed_home_chains(
                        &home.store,
                        super::super::home_versions::SweepWait::Every,
                    );
                }
            }
        }
    }

    /// Redo: take the request to install what an ended pin released.
    pub(crate) fn take_install_service_request(&self) -> bool {
        self.0
            .home_versions
            .as_ref()
            .is_some_and(|home| home.store.take_install_service_request())
    }

    pub(crate) fn request_install_service(&self) {
        if let Some(home) = self.0.home_versions.as_ref() {
            home.store.request_install_service();
        }
    }

    /// Redo: a commit's redo chunks still wait for a delayed install, so the
    /// image log blocks that hold them must stay.
    pub(crate) fn redo_installs_outstanding(&self) -> bool {
        self.0.home_versions.as_ref().is_some_and(|home| {
            home.store
                .counters()
                .redo_groups_retained
                .load(core::sync::atomic::Ordering::Acquire)
                != 0
        })
    }

    /// Test only: end the pin without draining, to observe the store between.
    #[cfg(test)]
    pub(super) fn release_gc_pin_for_test_without_drain(&self) {
        let mut state = self.lock_gc_state().unwrap();
        assert!(self.release_gc_pin_locked(&mut state));
    }

    /// Whether a GC E pin holds home versions. While one is held no full
    /// MVCC rebase may run (step 7): the baseline must not move above E.
    pub(crate) fn home_gc_pin_held(&self) -> bool {
        self.home_gc_pins().is_some_and(|pins| pins.len() != 0)
    }

    /// The stamp of the held GC pin, if any.
    #[cfg(test)]
    pub(crate) fn gc_e_pin_stamp(&self) -> Option<Stamp> {
        self.home_gc_pins().and_then(|pins| pins.min_stamp())
    }

    /// An unfinished interleaved cycle was abandoned by recovery.
    pub(crate) fn note_gc_progress_lost_on_crash(&self, lost: u64) {
        if let Some(store) = self.home_versions() {
            store
                .counters()
                .gc_progress_lost_on_crash
                .fetch_add(lost, core::sync::atomic::Ordering::Relaxed);
        }
    }

    /// In-place compaction moves homes, so it needs a store with no chains and
    /// no pin (the cycle's pin is released at `Finalized`, before compaction).
    pub(crate) fn ensure_home_versions_drained(&self) -> Result<()> {
        if let Some(home) = self.0.home_versions.as_ref() {
            ensure!(
                home.pins.gc().len() == 0
                    && home.store.is_drained()
                    && !home.store.install_service_requested(),
                "in-place compaction requires an empty home version store with no GC pin"
            );
        }
        Ok(())
    }

    /// Storage transitions (open, recovery) run under the recovery admission:
    /// no reader exists and the durable log is authoritative. Whatever the RAM
    /// store holds (pre-images, the pending entries a commit left after its
    /// commit point was attempted, a GC pin) is dropped, not checked.
    pub(super) fn reset_home_versions_for_recovery(&self) -> Result<()> {
        if let Some(home) = self.0.home_versions.as_ref() {
            let mut state = self.lock_gc_state()?;
            state.home_gc_pin = None;
            home.store.reset();
            self.0.held_image_streams.reset_install_births();
            drop(state);
            home.io.clear_reader();
        }
        Ok(())
    }
}

/// The open cycle's E pin (see `pin_gc_e_view`).
#[derive(Debug)]
pub(super) struct HomeGcPin {
    key: u64,
    since: Instant,
}
