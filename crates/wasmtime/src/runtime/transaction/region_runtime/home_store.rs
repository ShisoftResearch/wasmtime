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
//! Pin sources: the [`GcPinRegistry`] the `PinSet` owns, plus, under Undo +
//! MVCC, the MVCC coordinator's published horizon (oldest active snapshot,
//! else the visible timestamp) as the snapshot pin. The registry lives here,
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
use crate::runtime::transaction::home_versions::{
    GcPinRegistry, HomeIo, HomeLoc, HomeStoreConfig, HomeStoreCountersSnapshot, HomeVersionMode,
    HomeVersionStore, PinSet, SnapshotPinSource, Stamp,
};
use crate::runtime::transaction::logging::{LoggingScheme, SelectedLoggingScheme};
use crate::runtime::vm::block_region::{GcDataRecordHeader, MappedRegionSource};
use std::sync::{Arc, RwLock};
use std::time::Instant;

/// `HomeIo` over the region's mapped home bytes.
///
/// `read_home` reads the object record through the mapped region source a
/// Store attaches (the same source the object heap reads homes from).
///
/// `write_home` has no region handle of its own: the durable overwrite
/// (`DurableSink::overwrite_object_home`: identity check, write, flush, fence)
/// runs on the committing Store's log backend, which only that Store can reach.
/// A Store-bound writer is installed with [`RegionHomeIo::install_writer`];
/// step 3 installs none because the Undo path restores through the Store's own
/// sink and then calls `abort_pre_image`. Step 5 (Redo install) provides it.
#[derive(Default)]
pub(crate) struct RegionHomeIo {
    reader: RwLock<Option<Arc<dyn MappedRegionSource>>>,
    writer: RwLock<Option<Arc<dyn HomeWriter>>>,
}

/// A durable, flushed overwrite of one home record.
pub(crate) trait HomeWriter: Send + Sync {
    fn write_home(&self, home: &HomeLoc, bytes: &[u8]) -> Result<()>;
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

    #[allow(dead_code, reason = "installed by the Redo install in step 5")]
    pub(crate) fn install_writer(&self, writer: Arc<dyn HomeWriter>) {
        *self.writer.write().unwrap_or_else(|e| e.into_inner()) = Some(writer);
    }
}

impl HomeIo for RegionHomeIo {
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

    fn write_home(&self, home: &HomeLoc, bytes: &[u8]) -> Result<()> {
        let writer = self
            .writer
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .context("no home writer is installed: homes are written through a Store's sink")?;
        writer.write_home(home, bytes)
    }
}

/// Undo + MVCC: the coordinator's published horizon as the store's snapshot
/// pin, loaded without the coordinator mutex (see the lock order above).
#[cfg(all(feature = "transaction-mvcc", feature = "transaction-logging-undo"))]
struct CoordinatorHorizon(Arc<core::sync::atomic::AtomicU64>);

#[cfg(all(feature = "transaction-mvcc", feature = "transaction-logging-undo"))]
impl SnapshotPinSource for CoordinatorHorizon {
    fn oldest_snapshot(&self) -> Option<Stamp> {
        Some(self.0.load(core::sync::atomic::Ordering::Acquire))
    }
}

/// What the runtime owns for in-place homes.
pub(crate) struct RegionHomeVersions {
    pub(crate) store: Arc<HomeVersionStore>,
    pub(crate) pins: Arc<PinSet>,
    pub(crate) io: Arc<RegionHomeIo>,
    /// Redo: a GC pin ended, so images it held back may now be installed.
    /// The install needs a Store's sink, which the pin release site (the
    /// region runtime) does not have: the flag asks the next Store call that
    /// owns one (`TransactionState::service_home_installs`) to do it.
    pub(crate) install_service: core::sync::atomic::AtomicBool,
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
    /// Under Undo + MVCC the store's snapshot pin is `visibility`'s published
    /// horizon, and the store is attached to `visibility` so snapshot reads
    /// and certification see in-place versions.
    pub(crate) fn for_selected_scheme(
        visibility: &crate::runtime::transaction::visibility::SelectedTransactionVisibility,
    ) -> Option<Self> {
        let mode = HomeVersionMode::for_kind(SelectedLoggingScheme::VERSION_STORE)?;
        let io = Arc::new(RegionHomeIo::default());
        // GC pins are registered in `pins.gc()`. Redo + MVCC (step 6b) gets
        // no snapshot pin yet: it is rejected when the components are
        // validated.
        #[cfg(all(feature = "transaction-mvcc", feature = "transaction-logging-undo"))]
        let snapshots: Option<Arc<dyn SnapshotPinSource>> = Some(Arc::new(CoordinatorHorizon(
            visibility.runtime().snapshot_horizon(),
        )));
        #[cfg(not(all(feature = "transaction-mvcc", feature = "transaction-logging-undo")))]
        let snapshots: Option<Arc<dyn SnapshotPinSource>> = {
            let _ = visibility;
            None
        };
        let pins = Arc::new(PinSet::new(snapshots));
        let store = Arc::new(HomeVersionStore::new(
            HomeStoreConfig::new(mode),
            pins.clone(),
            io.clone(),
        ));
        #[cfg(all(feature = "transaction-mvcc", feature = "transaction-logging-undo"))]
        visibility
            .runtime()
            .attach_in_place_store(store.clone())
            .expect("a fresh MVCC runtime has no home version store attached");
        Some(Self {
            store,
            pins,
            io,
            install_service: core::sync::atomic::AtomicBool::new(false),
        })
    }
}

impl TransactionRegionRuntime {
    /// The in-place home version store, when the selected scheme has one.
    pub(crate) fn home_versions(&self) -> Option<&Arc<HomeVersionStore>> {
        self.0.home_versions.as_ref().map(|h| &h.store)
    }

    pub(crate) fn home_io(&self) -> Option<&Arc<RegionHomeIo>> {
        self.0.home_versions.as_ref().map(|h| &h.io)
    }

    /// The GC E pin registry.
    pub(crate) fn home_gc_pins(&self) -> Option<&GcPinRegistry> {
        self.0.home_versions.as_ref().map(|h| h.pins.gc())
    }

    /// Counter snapshot for the benchmark wiring (step 8).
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
    pub(crate) fn pin_gc_e_view(&self, epoch: u64) -> Result<Option<(Arc<HomeVersionStore>, Stamp)>> {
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
            stamp,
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

    /// After a pin ended: advance the store so the pre-images it held drop.
    /// An error leaves entries in place (they are only memory) and is dropped
    /// here; the next advance or the reset at recovery retries it.
    ///
    /// Redo advancing installs images, which needs a Store's sink: only the
    /// request is recorded here (`install_service`), and the Store call that
    /// ends or follows the GC step performs it.
    pub(super) fn drain_home_versions_after_unpin(&self, unpinned: bool) {
        if unpinned {
            if let Some(home) = self.0.home_versions.as_ref() {
                match home.store.mode() {
                    // MVCC: certification and old snapshots may still need a
                    // collapsed chain, so only the ones nothing can need go.
                    #[cfg(all(feature = "transaction-mvcc", feature = "transaction-logging-undo"))]
                    HomeVersionMode::PreImage => {
                        let _ = self.0.visibility.runtime().drain_in_place();
                    }
                    #[cfg(not(all(feature = "transaction-mvcc", feature = "transaction-logging-undo")))]
                    HomeVersionMode::PreImage => {
                        let _ = home.store.drain_after_unpin();
                    }
                    HomeVersionMode::DelayedInstall => {
                        home.install_service
                            .store(true, core::sync::atomic::Ordering::Release);
                    }
                }
            }
        }
    }

    /// Redo: take the request to install what an ended pin released.
    #[cfg(all(feature = "transaction-logging-redo", not(feature = "transaction-mvcc")))]
    pub(crate) fn take_install_service_request(&self) -> bool {
        self.0.home_versions.as_ref().is_some_and(|home| {
            home.install_service
                .swap(false, core::sync::atomic::Ordering::AcqRel)
        })
    }

    #[cfg(all(feature = "transaction-logging-redo", not(feature = "transaction-mvcc")))]
    pub(crate) fn request_install_service(&self) {
        if let Some(home) = self.0.home_versions.as_ref() {
            home.install_service
                .store(true, core::sync::atomic::Ordering::Release);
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
                    && !home
                        .install_service
                        .load(core::sync::atomic::Ordering::Acquire),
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
            home.install_service
                .store(false, core::sync::atomic::Ordering::Release);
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
    #[allow(dead_code, reason = "read by tests and diagnostics")]
    stamp: Stamp,
    since: Instant,
}
