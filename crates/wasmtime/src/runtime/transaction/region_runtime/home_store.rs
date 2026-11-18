//! The region-owned in-place home version store (step 3 of
//! `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`).
//!
//! The store is RAM only: it is created empty with the runtime and is never
//! persisted. Recovery repairs homes from the durable log, and every open
//! builds a fresh runtime, so a reopen always starts with no chains.
//! `ensure_home_versions_empty` guards the storage transition anyway.
//!
//! Pin sources: `PinSet` without MVCC snapshot pins in non-MVCC builds, plus
//! the [`GcPinRegistry`] it owns. The registry lives here, next to
//! `GcCoordinationState` (the runtime inner), and step 4 pins E in it.
//! Lock order: `gc_state -> store shard -> pin source`. Nothing in this module
//! takes `gc_state`.

use super::TransactionRegionRuntime;
use crate::prelude::*;
use crate::runtime::transaction::home_versions::{
    GcPinRegistry, HomeIo, HomeLoc, HomeStoreConfig, HomeStoreCountersSnapshot, HomeVersionMode,
    HomeVersionStore, PinSet,
};
use crate::runtime::transaction::logging::{LoggingScheme, SelectedLoggingScheme};
use crate::runtime::vm::block_region::{GcDataRecordHeader, MappedRegionSource};
use std::sync::{Arc, RwLock};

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

/// What the runtime owns for in-place homes.
pub(crate) struct RegionHomeVersions {
    pub(crate) store: Arc<HomeVersionStore>,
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
    pub(crate) fn for_selected_scheme() -> Option<Self> {
        let mode = HomeVersionMode::for_kind(SelectedLoggingScheme::VERSION_STORE)?;
        let io = Arc::new(RegionHomeIo::default());
        // No MVCC snapshot pins: the coordinator source is added with MVCC
        // (step 6). GC pins are registered in `pins.gc()` by step 4.
        let pins = Arc::new(PinSet::new(None));
        let store = Arc::new(HomeVersionStore::new(
            HomeStoreConfig::new(mode),
            pins.clone(),
            io.clone(),
        ));
        Some(Self { store, pins, io })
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

    /// The GC E pin registry (step 4 pins E here; step 3 adds no pins).
    pub(crate) fn home_gc_pins(&self) -> Option<&GcPinRegistry> {
        self.0.home_versions.as_ref().map(|h| h.pins.gc())
    }

    /// Counter snapshot for the benchmark wiring (step 8).
    pub(crate) fn home_store_counters(&self) -> Option<HomeStoreCountersSnapshot> {
        self.home_versions().map(|store| store.snapshot())
    }

    /// Storage transitions (open, recovery) start from an empty RAM store.
    pub(super) fn ensure_home_versions_empty(&self) -> Result<()> {
        if let Some(home) = self.0.home_versions.as_ref() {
            ensure!(
                home.store.snapshot().chains_resident == 0 && home.store.held_bytes() == 0,
                "cannot replace storage while the home version store holds chains"
            );
            home.io.clear_reader();
        }
        Ok(())
    }
}
