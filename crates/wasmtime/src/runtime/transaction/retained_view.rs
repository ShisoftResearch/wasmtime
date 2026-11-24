//! Immutable committed graph reads for one retained application cut.

use super::ObjectKind;
use super::home_versions::{BytesRead, SelectedHomeStore, Stamp};
use super::ids::ObjectId;
use super::version_store::{SelectedVersionStore, VersionStore};
use super::durable_gc::{ReadBudget, ScanRead};
use super::object_heap::RetainedRecordFrame;
use super::persist::{GcObjectValidation, GcPageReader};
use super::type_layout::{PersistentTypeKind, TypeLayoutId, TypeLayoutRegistry};
use crate::prelude::*;
use crate::runtime::vm::block_region::MappedRegionSource;
use crate::runtime::vm::retained::{
    self, RetainedObjectCut, RetainedObjectInventory, RetainedObjectSource,
    RetainedSourceDescriptor,
};
use crate::runtime::vm::{PackedGranuleDomain, RecoveredRegion};
use alloc::collections::BTreeMap;
#[cfg(test)]
use alloc::collections::BTreeSet;
use alloc::sync::Arc;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SourcePreparation {
    pub(crate) bytes: u64,
    pub(crate) work: u64,
    pub(crate) done: bool,
}

/// Occupied E metadata payloads, separate from requested allocator bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg(test)]
pub(crate) struct RetainedViewUsage {
    pub(crate) inventory_entries: usize,
    pub(crate) version_entries: usize,
    pub(crate) region_slots: usize,
    pub(crate) prepared_entries: usize,
    pub(crate) preparing_entries: usize,
    pub(crate) layout_entries: usize,
    pub(crate) struct_trace_fields: usize,
    /// Includes the inline view (and its single preparation scratch), both
    /// inventory indexes, live region slots, prepared map key/value payloads,
    /// primary layout map payloads and live struct-field Vec elements.
    /// Excludes BTree nodes/slack, Vec spare capacity, the layout fingerprint
    /// index's heap payloads, Arc targets/shared mappings, allocator overhead,
    /// page cache/RSS, and the separate collector/capture/finalization state.
    /// This is a lower bound on described Rust metadata, not a heap census.
    pub(crate) inline_bytes_lower_bound: usize,
}

#[derive(Debug)]
struct PreparedRecord {
    frame: RetainedRecordFrame,
    layout: Option<TypeLayoutId>,
}

#[derive(Debug)]
struct PreparingRecord {
    object: u64,
    source: RetainedObjectSource,
    description: Option<RetainedSourceDescriptor>,
    validation: Option<GcObjectValidation>,
    next_block: u64,
    physical_done: bool,
}

/// Owns metadata, layouts and mapped backing for exactly one immutable E index.
/// The caller additionally holds the source-retirement/GC lock until final
/// authority is durable. Arc ownership alone does not pin physical generations.
/// No live ObjectTable or MVCC lookup participates in any read.
#[derive(Debug)]
pub(crate) struct RetainedGraphView {
    inventory: Arc<RetainedObjectInventory>,
    layouts: Arc<TypeLayoutRegistry>,
    source: Option<Arc<dyn MappedRegionSource>>,
    // Frames are metadata only. Keeping them avoids restarting a large CRC
    // when a partial array schedules a lower-ID child before its next slot.
    prepared: BTreeMap<u64, PreparedRecord>,
    preparing: Option<PreparingRecord>,
    /// In-place homes: read each object's E version through the home version
    /// store instead of the mapped home a later commit may have overwritten.
    e_home: Option<EHomeReader>,
}

/// The pinned E stamp and the store that reproduces the E version of every
/// in-place home while the pin is held.
#[derive(Clone)]
struct EHomeReader {
    store: Arc<SelectedHomeStore>,
    e: Stamp,
    /// Test hook: read the home directly, as the view did before the store.
    /// Shared with parallel worker clones so a test can flip it mid-cycle.
    #[cfg(test)]
    bypass_store: Arc<core::sync::atomic::AtomicBool>,
    #[cfg(test)]
    trace: Arc<EViewTrace>,
}

/// Test only: which objects the marker has started and finished scanning.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct EViewTrace {
    pub(crate) touched: std::sync::Mutex<BTreeSet<u64>>,
    pub(crate) scanned: std::sync::Mutex<BTreeSet<u64>>,
}

impl core::fmt::Debug for EHomeReader {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("EHomeReader").field("e", &self.e).finish_non_exhaustive()
    }
}

/// An object record held in memory, presented as the mapped region the frame
/// and slot readers expect: implements `MappedRegionSource` over one E
/// version that the home version store returned. An adapter over the same
/// decoder, not a second one.
///
/// **Selected by:** no feature or setting directly: built per object read
/// by `read_e_through_store`, only where the version store serves the GC E
/// view (`VersionStore::SERVES_GC_E_VIEW`: in-place homes under Undo/Redo)
/// and the view has a pinned E stamp (`attach_home_store`), and only when
/// the store returns the bytes (`BytesRead::Overlay` or `Home`). Otherwise
/// the read uses the view's mapped source.
///
/// **Compared with siblings:** `FileBackedMapping` (file and DAX) and
/// `CompositeMappedRegionSource` read the mapped log, where a later in-place
/// commit may have overwritten E's bytes; this source serves a private copy
/// of E's version, so the marker never sees a newer one. It has no native
/// backing: the identity, pin and forwarding-cell members keep the trait's
/// refusing defaults.
///
/// **State:** the record's region offset and an immutable copy of its bytes;
/// a read must lie inside `[base, base + bytes.len())`.
///
/// **Hot path:** not on the transaction path. Per marker read of an in-place
/// object: a store lookup, plus a copy into a new `Arc` when the store
/// returns `Home` bytes (an `Overlay` is shared).
///
/// Manual: M03 3.2.5 (Restrictions from the logging scheme).
#[derive(Debug)]
struct RecordBytesSource {
    /// Region offset of byte 0 of the record: the object header, after the
    /// data record header. Reads subtract it to index `bytes`.
    base: usize,
    /// The E version's record bytes from the home version store, starting at
    /// the object header.
    bytes: Arc<[u8]>,
}

impl MappedRegionSource for RecordBytesSource {
    /// Serves `[offset, offset + len)` from `bytes`, translated by `base`; a
    /// range that starts before the record or ends past it is an error.
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let start = offset
            .checked_sub(self.base)
            .context("E record read starts before the record")?;
        let end = start
            .checked_add(len)
            .context("E record read overflows")?;
        let bytes = self
            .bytes
            .get(start..end)
            .context("E record read is outside the record")?;
        f(bytes)
    }
}



impl RetainedGraphView {
    /// Read this view's object bodies at E through the home version store.
    /// Call once at the E cut, with the stamp pinned for the cycle.
    pub(crate) fn attach_home_store(&mut self, store: Arc<SelectedHomeStore>, e: Stamp) {
        self.e_home = Some(EHomeReader {
            store,
            e,
            #[cfg(test)]
            bypass_store: Default::default(),
            #[cfg(test)]
            trace: Default::default(),
        });
    }

    /// Test only: a switch that makes body reads bypass the store (the unsafe
    /// lazy view). It is shared with parallel worker clones.
    #[cfg(test)]
    pub(crate) fn home_store_bypass_for_test(&self) -> Option<Arc<core::sync::atomic::AtomicBool>> {
        self.e_home.as_ref().map(|e| e.bypass_store.clone())
    }

    #[cfg(test)]
    pub(crate) fn e_trace_for_test(&self) -> Option<Arc<EViewTrace>> {
        self.e_home.as_ref().map(|e| e.trace.clone())
    }
}

impl RetainedGraphView {
    /// Run `read` over the E version of `object`, whose record body starts at
    /// region offset `base`.
    ///
    /// With a home store (every `read_bytes(id, E)`; the marker never reads a
    /// home directly for an object the store has a chain for):
    /// - `Overlay`/`Home(bytes)`: the version is in memory, read from it;
    /// - `NoChain`: nothing overwrote the home while the pin was held, so the
    ///   mapped home is the E version. The generation is read before and
    ///   validated after the mapped read; a change means a writer registered
    ///   or dropped a chain entry meanwhile, and the read is repeated through
    ///   the store;
    /// - `NotVisible`: the store chain starts after E; the E version is the
    ///   E record (the object was published out of place after E), read
    ///   from the mapping like `NoChain`.
    fn with_e_source<T>(
        &self,
        object: u64,
        base: usize,
        mut read: impl FnMut(&dyn MappedRegionSource) -> Result<T>,
    ) -> Result<T> {
        let mapped = self
            .source
            .as_deref()
            .context("retained source mapping is absent")?;
        // Without a version store (Zero) no view ever has one attached.
        if <SelectedVersionStore as VersionStore>::SERVES_GC_E_VIEW {
            if let Some(home) = &self.e_home {
                return self.read_e_through_store(home, object, base, read);
            }
        }
        read(mapped)
    }

    fn read_e_through_store<T>(
        &self,
        home: &EHomeReader,
        object: u64,
        base: usize,
        mut read: impl FnMut(&dyn MappedRegionSource) -> Result<T>,
    ) -> Result<T> {
        let mapped = self
            .source
            .as_deref()
            .context("retained source mapping is absent")?;
        #[cfg(test)]
        if home.bypass_store.load(core::sync::atomic::Ordering::Acquire) {
            return read(mapped);
        }
        let id = ObjectId {
            object_index: object,
        };
        let counters = home.store.counters();
        loop {
            let before = home.store.generation(id);
            match home.store.read_bytes(id, home.e).map_err(|e| crate::format_err!("{e}"))? {
                BytesRead::Overlay(bytes) => return read(&RecordBytesSource { base, bytes }),
                BytesRead::Home(bytes) => {
                    return read(&RecordBytesSource {
                        base,
                        bytes: bytes.into(),
                    });
                }
                BytesRead::NotVisible => {
                    // The store chain starts after E. The object is in E's
                    // inventory, so E's version is in the other source: the
                    // object was published out of place after E (its E
                    // record, at `base`, is no longer its current record
                    // and is never written in place again) and its later
                    // in-place writes started the chain. Read the E record,
                    // as a snapshot at E reads the domains' version
                    // (`redo_mvcc_code_marker_not_visible`). If the chain
                    // instead writes the E record itself (a chain started
                    // after E over the same record, reachable only after a
                    // full rebase moved the baseline above a held E pin), the
                    // mapped bytes are not E's: fail the cycle as before.
                    let chain_home = home
                        .store
                        .home_location(id)
                        .and_then(|loc| usize::try_from(loc.data_record_offset).ok())
                        .and_then(|offset| {
                            offset.checked_add(core::mem::size_of::<
                                crate::runtime::vm::TxDataRecordHeader,
                            >())
                        });
                    ensure!(
                        chain_home.is_some_and(|start| start != base),
                        "retained E object {object} has no store entry at the pinned E stamp \
                         and its E record is the one the store chain overwrites in place"
                    );
                    let result = read(mapped);
                    if home.store.validate_generation(id, before) {
                        counters
                            .gc_e_home_reads
                            .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                        return result;
                    }
                    counters
                        .gc_generation_retries
                        .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                }
                BytesRead::NoChain => {
                    let result = read(mapped);
                    if home.store.validate_generation(id, before) {
                        counters
                            .gc_e_home_reads
                            .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                        return result;
                    }
                    counters
                        .gc_generation_retries
                        .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                }
            }
        }
    }

    /// Nonallocating metadata observation; no object bodies are inspected.
    #[cfg(test)]
    pub(crate) fn metadata_usage(&self) -> RetainedViewUsage {
        use super::type_layout::{PersistentTypeLayout, StructTraceField};
        let inventory = self.inventory.metadata_usage();
        let mut layout_entries = 0;
        let mut struct_trace_fields = 0;
        for layout in self.layouts.iter() {
            layout_entries += 1;
            if let PersistentTypeLayout::Struct { fields, .. } = layout {
                struct_trace_fields += fields.len();
            }
        }
        RetainedViewUsage {
            inventory_entries: inventory.object_entries,
            version_entries: inventory.version_entries,
            region_slots: inventory.region_slots,
            prepared_entries: self.prepared.len(),
            preparing_entries: usize::from(self.preparing.is_some()),
            layout_entries,
            struct_trace_fields,
            inline_bytes_lower_bound: core::mem::size_of::<Self>()
                + inventory.inline_bytes_lower_bound
                + core::mem::size_of::<TypeLayoutRegistry>()
                + self.prepared.len()
                    * (core::mem::size_of::<u64>() + core::mem::size_of::<PreparedRecord>())
                + layout_entries
                    * (core::mem::size_of::<TypeLayoutId>()
                        + core::mem::size_of::<PersistentTypeLayout>())
                + struct_trace_fields * core::mem::size_of::<StructTraceField>(),
        }
    }

    /// Capture an E view inside the same fresh, write-free recovery callback
    /// under exclusive source-retirement admission. Every committed candidate
    /// belongs to this current cut. Saved E recovery uses `new` below.
    pub(super) fn capture_current(
        recovered: &RecoveredRegion,
        reader: &GcPageReader,
    ) -> Result<(RetainedObjectCut, Self)> {
        let cut = RetainedObjectCut::capture_current_snapshot(recovered, reader)?;
        let view = Self::from_inventory(
            retained::current_inventory(recovered)?,
            recovered.type_layouts.clone(),
            recovered.cloned_mapped_region_source(),
        )?;
        Ok((cut, view))
    }

    pub(crate) fn new(
        recovered: &RecoveredRegion,
        cut: &RetainedObjectCut,
        reader: &GcPageReader,
    ) -> Result<Self> {
        cut.validate(recovered, reader)?;
        let inventory = retained::inventory_at(recovered, cut)?;
        Self::from_inventory(
            inventory,
            recovered.type_layouts.clone(),
            recovered.cloned_mapped_region_source(),
        )
    }

    pub(crate) fn from_inventory(
        inventory: RetainedObjectInventory,
        layouts: TypeLayoutRegistry,
        source: Option<Arc<dyn MappedRegionSource>>,
    ) -> Result<Self> {
        ensure!(
            inventory.versions().is_empty() || source.is_some(),
            "retained inventory has no mapped backing"
        );
        Ok(Self {
            inventory: Arc::new(inventory),
            layouts: Arc::new(layouts),
            source,
            prepared: BTreeMap::new(),
            preparing: None,
            e_home: None,
        })
    }

    #[cfg(feature = "transaction-gc-parallel")]
    pub(crate) fn for_parallel_worker(&self) -> Self {
        Self {
            inventory: self.inventory.clone(),
            layouts: self.layouts.clone(),
            source: self.source.clone(),
            prepared: BTreeMap::new(),
            preparing: None,
            e_home: self.e_home.clone(),
        }
    }

    #[cfg(any(
        feature = "transaction-gc-parallel",
        feature = "transaction-gc-reference"
    ))]
    pub(crate) fn release_prepared_object(&mut self, object: u64) {
        self.prepared.remove(&object);
    }

    pub(crate) fn contains(&self, object: u64) -> bool {
        self.inventory.contains(object)
    }

    pub(crate) fn validate_root(&self, object: u64) -> Result<()> {
        ensure!(
            self.contains(object),
            "root {object} is absent from retained E inventory"
        );
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn changed_versions(&self, current: &BTreeMap<u64, u32>) -> Result<BTreeSet<u64>> {
        changed_record_versions(self.inventory.versions(), current)
    }

    pub(crate) fn versions(&self) -> &BTreeMap<u64, u32> {
        self.inventory.versions()
    }

    /// Validate a bijection with the COMPLETE immutable original E inventory,
    /// including objects that the collector has not marked or prepared. Native
    /// source bodies must independently be read/authenticated from native
    /// backing and pass the moving transform proof under continuously held
    /// exclusive admission. CRC validation of supplied Vec bytes alone does
    /// not authenticate backing. This compares the proof's
    /// exact physical sources to E, never to the live directory or ID alone.
    /// No preparation cache, cursor or retained-cut authority is changed here.
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn direct_move_source_locations(
        &self,
    ) -> Result<Vec<super::PersistentRecoveredRecordLocation>> {
        ensure!(
            self.inventory.metadata_usage().region_slots == 1,
            "retained E movement requires one native region"
        );
        self.inventory
            .versions()
            .iter()
            .map(|(&object, &version)| {
                let mut source = self.inventory.source(object)?;
                let description = source.describe()?;
                let winner = description.winner;
                ensure!(
                    winner.object_id == object && winner.version == version,
                    "retained E source differs from selected inventory"
                );
                Ok(super::PersistentRecoveredRecordLocation {
                    object_id: super::ObjectId {
                        object_index: object,
                    },
                    version,
                    data_block: winner.data_block,
                    data_offset: winner.data_offset,
                    record_len: winner.record_len,
                })
            })
            .collect()
    }

    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(crate) fn validate_direct_move_sources(
        &self,
        sources: &[super::persist::direct_move_graph::DirectMoveGraphSource],
    ) -> Result<()> {
        use super::object_heap::TxObjectHeader;
        use crate::runtime::vm::block_region::{BLOCK_SIZE, GcBlockKind};
        use crate::runtime::vm::{TxDataRecordHeader, pack_object_granule_id};
        use core::mem::size_of;

        ensure!(
            self.inventory.metadata_usage().region_slots == 1,
            "retained E moving validation requires exactly one native region"
        );
        ensure!(
            sources.len() == self.inventory.versions().len(),
            "moving sources do not cover the complete original E inventory"
        );
        let mut seen = alloc::collections::BTreeSet::new();
        for source in sources {
            let reference = source.reference;
            reference.validate()?;
            ensure!(
                reference.region == 0,
                "retained E moving source must name native region zero"
            );
            ensure!(
                seen.insert(reference.object),
                "moving sources repeat an original E object"
            );
            let version = self
                .inventory
                .versions()
                .get(&reference.object)
                .context("moving source is absent from original E inventory")?;
            ensure!(
                *version == reference.version,
                "moving source version differs from original E"
            );
            let mut selected = self.inventory.source(reference.object)?;
            let description = selected.describe()?;
            let winner = &description.winner;
            ensure!(
                source.record.len() == usize::try_from(reference.len)?
                    && source.record.len()
                        >= size_of::<TxDataRecordHeader>() + size_of::<TxObjectHeader>(),
                "retained E moving source record is truncated"
            );
            let outer =
                TxDataRecordHeader::from_bytes(&source.record[..size_of::<TxDataRecordHeader>()])?;
            let header = TxObjectHeader::read_from_prefix(
                &source.record[size_of::<TxDataRecordHeader>()..],
            )?;
            let immutable_len = super::persist::gc_object_immutable_len(outer, header)?;
            ensure!(
                immutable_len == source.record.len(),
                "retained moving immutable bundle length mismatch"
            );
            super::persist::direct_chain_format::metadata(&source.record)?
                .context("retained moving native offset record lacks chain metadata")?;
            let domain = match winner.kind {
                kind if kind == ObjectKind::Struct as u16 => PackedGranuleDomain::TStruct,
                kind if kind == ObjectKind::Array as u16 => PackedGranuleDomain::TArray,
                _ => bail!("original E source is not a persistent struct or array"),
            };
            ensure!(
                winner.object_id == reference.object
                    && winner.version == *version
                    && winner.type_layout_id == reference.layout
                    && outer.logical_id == pack_object_granule_id(domain, winner.object_id)?
                    && outer.version == winner.version
                    && outer.kind == domain as u16
                    && outer.role == 0
                    && outer.type_info == winner.type_layout_id
                    && u64::from(outer.payload_len) == winner.record_len
                    && header.object_id == winner.object_id
                    && header.version == winner.version
                    && header.kind == winner.kind
                    && header.type_layout_id == winner.type_layout_id
                    && header.record_len == winner.record_len
                    && header.flags & super::direct_address::DIRECT_OBJECT_RECORD_FLAG != 0,
                "moving source header/kind/layout differs from original E"
            );
            let absolute = u64::from(reference.block)
                .checked_mul(BLOCK_SIZE as u64)
                .and_then(|n| n.checked_add(u64::from(reference.offset)))
                .context("retained E moving source offset overflow")?;
            let end = absolute
                .checked_add(u64::from(reference.len))
                .and_then(|n| n.checked_add(8))
                .context("retained E moving source range overflow")?;
            ensure!(
                reference.offset < BLOCK_SIZE as u32
                    && winner.data_block == reference.block
                    && winner.data_offset == reference.offset
                    && u64::try_from(winner.data_record_offset)? == absolute
                    && u64::try_from(immutable_len)? == u64::from(reference.len)
                    && description.first_block == reference.block
                    && u64::from(description.last_block) == (end - 1) / BLOCK_SIZE as u64,
                "moving source physical range differs from original E"
            );
            selected.with_region_view(|view| {
                let incarnation = view.storage_incarnation()?;
                let metadata = view.block_meta(description.first_block)?;
                ensure!(
                    view.block_size() == BLOCK_SIZE
                        && incarnation.high == reference.incarnation_high
                        && incarnation.low == reference.incarnation_low
                        && metadata.is_active_or_sealed()?
                        && metadata.kind()? == GcBlockKind::ObjectData
                        && metadata.chunk_start == reference.chunk
                        && metadata.chunk_blocks == description.chunk_blocks
                        && metadata.generation == reference.generation,
                    "moving source incarnation/generation differs from original E"
                );
                Ok(())
            })?;
            if let Some(expected) = description.validation_reference() {
                ensure!(
                    expected == reference,
                    "moving source differs from the selected original E physical reference"
                );
            }
        }
        Ok(())
    }

    /// Explicit RAM-only source admission, called before core.slice while the
    /// store is quiescent. No GC cursor moves until this returns done. Recovery
    /// can discard this state and repeat validation against the same E index.
    /// Bytes count record/header/CRC bytes; fixed native metadata checks are
    /// charged as preparation work, as in GcObjectValidation::step.
    pub(crate) fn prepare_object(
        &mut self,
        object: u64,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        self.validate_root(object)?;
        #[cfg(test)]
        if let Some(home) = &self.e_home {
            home.trace.touched.lock().unwrap().insert(object);
        }
        if self.prepared.contains_key(&object) {
            return Ok(SourcePreparation {
                done: true,
                ..SourcePreparation::default()
            });
        }
        if budget.work == 0 {
            return Ok(SourcePreparation::default());
        }
        if self.preparing.is_none() {
            self.preparing = Some(PreparingRecord {
                object,
                source: self.inventory.source(object)?,
                description: None,
                validation: None,
                next_block: 0,
                physical_done: false,
            });
        }
        let pending = self.preparing.as_mut().unwrap();
        ensure!(
            pending.object == object,
            "retained source preparation switched objects before completion"
        );
        if pending.description.is_none() {
            if budget.bytes < 56 {
                return Ok(SourcePreparation::default());
            }
            let description = pending.source.describe()?;
            ensure!(
                description.winner.object_id == object
                    && self.inventory.versions().get(&object) == Some(&description.winner.version),
                "retained source differs from immutable E version"
            );
            pending.next_block = u64::from(description.first_block);
            pending.validation = description
                .validation_reference()
                .map(|reference| GcObjectValidation::from_reference(reference, false))
                .transpose()?;
            pending.description = Some(description);
            return Ok(SourcePreparation {
                bytes: 56,
                work: 1,
                done: false,
            });
        }
        let description = pending.description.as_ref().unwrap();
        if !pending.physical_done {
            if let Some(validation) = pending.validation.as_mut() {
                if budget.bytes < 56 {
                    return Ok(SourcePreparation::default());
                }
                let progress = pending.source.with_region_view(|view| {
                    validation.step(
                        view,
                        usize::try_from(budget.bytes)?,
                        usize::try_from(budget.work)?,
                    )
                })?;
                if progress.done {
                    let proof = pending.validation.take().unwrap().finish()?;
                    let reference = proof.reference();
                    let expected_kind = if description.winner.kind == ObjectKind::Struct as u16 {
                        PackedGranuleDomain::TStruct
                    } else {
                        PackedGranuleDomain::TArray
                    };
                    ensure!(
                        reference.object == object
                            && reference.version == description.winner.version
                            && reference.layout == description.winner.type_layout_id
                            && proof.object_record_len() == description.winner.record_len
                            && proof.kind() == expected_kind as u32,
                        "verified retained copy differs from E descriptor"
                    );
                    pending.physical_done = true;
                }
                return Ok(SourcePreparation {
                    bytes: progress.bytes as u64,
                    work: (progress.blocks as u64).max(1),
                    done: false,
                });
            }
            pending
                .source
                .validate_block(u32::try_from(pending.next_block)?)?;
            pending.next_block += 1;
            pending.physical_done = pending.next_block > u64::from(description.last_block);
            return Ok(SourcePreparation {
                bytes: 0,
                work: 1,
                done: false,
            });
        }
        let bytes = RetainedRecordFrame::read_bytes(&description.winner)?;
        if budget.bytes < bytes {
            return Ok(SourcePreparation::default());
        }
        let id = TypeLayoutId::new(description.winner.type_layout_id)
            .context("retained layout ID is zero")?;
        let kind = match description.winner.kind {
            kind if kind == ObjectKind::Struct as u16 => PersistentTypeKind::Struct,
            kind if kind == ObjectKind::Array as u16 => PersistentTypeKind::Array,
            _ => bail!("retained source has a non-object kind"),
        };
        let layout = if id == TypeLayoutId::DEFAULT_STRUCT || id == TypeLayoutId::DEFAULT_ARRAY {
            ensure!(
                (id == TypeLayoutId::DEFAULT_STRUCT && kind == PersistentTypeKind::Struct)
                    || (id == TypeLayoutId::DEFAULT_ARRAY && kind == PersistentTypeKind::Array),
                "retained placeholder layout has wrong object kind"
            );
            None
        } else {
            let layout = self
                .layouts
                .get(id)
                .context("retained source layout is missing from E registry")?;
            ensure!(
                layout.kind() == kind,
                "retained source layout has wrong object kind"
            );
            Some(id)
        };
        let winner = description.winner.clone();
        let record_base = winner
            .data_record_offset
            .checked_add(core::mem::size_of::<crate::runtime::vm::TxDataRecordHeader>())
            .context("retained record offset overflow")?;
        let frame = self.with_e_source(object, record_base, |source| {
            RetainedRecordFrame::read(&winner, source)
        })?;
        self.prepared
            .insert(object, PreparedRecord { frame, layout });
        self.preparing = None;
        Ok(SourcePreparation {
            bytes,
            work: 1,
            done: true,
        })
    }

    pub(crate) fn edge_at(&self, object: u64, cursor: u64, budget: ReadBudget) -> Result<ScanRead> {
        self.validate_root(object)?;
        if budget.work == 0 {
            return Ok(ScanRead::Yield);
        }
        let Some(prepared) = self.prepared.get(&object) else {
            return Ok(ScanRead::Yield);
        };
        let layout = prepared
            .layout
            .map(|id| {
                self.layouts
                    .get(id)
                    .context("prepared retained layout is missing")
            })
            .transpose()?;
        let slot = self.with_e_source(object, prepared.frame.record_start(), |source| {
            prepared
                .frame
                .trace_slot(source, layout, cursor, budget.bytes)
        })?;
        if let Some(child) = slot.child {
            ensure!(
                self.inventory.contains(child.object_index),
                "retained edge target {} is absent at E",
                child.object_index
            );
        }
        #[cfg(test)]
        if slot.done {
            if let Some(home) = &self.e_home {
                home.trace.scanned.lock().unwrap().insert(object);
            }
        }
        if slot.inspected_slots == 0 {
            return Ok(if slot.done {
                ScanRead::End {
                    bytes: slot.bytes_read,
                    work: 1,
                }
            } else {
                ScanRead::Yield
            });
        }
        Ok(ScanRead::Item {
            target: slot.child.map(|id| id.object_index),
            next_cursor: slot.next_cursor,
            bytes: slot.bytes_read,
            work: 1,
        })
    }
}

/// Compare complete, unfiltered committed inventories, never reservation floors.
/// Semantic record versions must be monotone and IDs must not disappear before
/// final publication. Physical copies preserving a version are not changes.
#[cfg(test)]
fn changed_record_versions(
    retained: &BTreeMap<u64, u32>,
    current: &BTreeMap<u64, u32>,
) -> Result<BTreeSet<u64>> {
    for (&object, &version) in retained {
        let now = current.get(&object).with_context(|| {
            format!("retained object {object} disappeared from current committed inventory")
        })?;
        ensure!(
            *now >= version,
            "committed record version regressed for retained object {object}: {version} -> {now}"
        );
    }
    Ok(current
        .iter()
        .filter_map(|(&object, &version)| {
            (retained.get(&object) != Some(&version)).then_some(object)
        })
        .collect())
}

#[cfg(test)]
#[path = "retained_view/tests.rs"]
mod tests;

#[cfg(all(test, feature = "cranelift", feature = "gc", feature = "wat", unix))]
#[path = "retained_view/image_tests.rs"]
mod image_tests;

#[cfg(test)]
impl RetainedGraphView {
    /// Immutable E physical descriptors. Does not prepare/copy or acquire pins.
    pub(crate) fn protection_winners_for_test(
        &self,
    ) -> Result<Vec<crate::runtime::vm::RecoveredObjectWinner>> {
        self.inventory
            .versions()
            .keys()
            .map(|&id| Ok(self.inventory.source(id)?.describe()?.winner))
            .collect()
    }
}

#[cfg(all(test, feature = "transaction-gc-offset-moving"))]
mod direct_move_source_tests {
    use super::*;
    use crate::runtime::transaction::object_heap::encode_object_record_for_test;
    use crate::runtime::transaction::persist::direct_move_graph::DirectMoveGraphSource;
    use crate::runtime::transaction::persist::{PendingPublication, StreamPublisher, TxDurableLog};
    use crate::runtime::transaction::region_runtime::{
        RegionStoreAttachment, TransactionRegionRuntime,
    };
    use crate::runtime::transaction::{
        ObjectId, ObjectPayload, ObjectValue, PersistentRecoveredRecordLocation,
    };

    struct Fixture {
        _directory: tempfile::TempDir,
        _log: TxDurableLog,
        _attachment: RegionStoreAttachment,
        runtime: TransactionRegionRuntime,
        view: RetainedGraphView,
        original: Vec<DirectMoveGraphSource>,
        copy: DirectMoveGraphSource,
        changed_version: DirectMoveGraphSource,
        changed_kind: DirectMoveGraphSource,
        changed_layout: DirectMoveGraphSource,
        outside: DirectMoveGraphSource,
    }

    fn publish(
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        txid: u32,
        object: u64,
        version: u32,
        layout: u32,
        array: bool,
    ) -> Result<DirectMoveGraphSource> {
        let values = vec![ObjectValue::I64(91)];
        let payload = if array {
            ObjectPayload::Array(values)
        } else {
            ObjectPayload::Struct(values)
        };
        let body = encode_object_record_for_test(object, version, layout, &payload)?;
        let record_len = body.len() as u64;
        let publication = PendingPublication::persistent_object(
            if array {
                PackedGranuleDomain::TArray
            } else {
                PackedGranuleDomain::TStruct
            },
            object,
            version,
            layout,
            body,
        )?;
        let target = log.prepare_publication_target(runtime)?;
        let segment = runtime.acquire_log_segment()?;
        let binding = target.bind(runtime, segment, txid)?.1;
        let marker = {
            let mut sink = log.bound_stream_sink(&binding)?;
            // Standalone physical comparison inputs still need the native
            // immutable auxiliary frame and adjacent rebuildable cell.
            let mut publisher = StreamPublisher::new(&mut sink, binding.stream_id(), txid)
                .with_direct_chain(
                    crate::runtime::transaction::persist::DirectPublicationPlan {
                        timestamp: u64::from(txid),
                        ..Default::default()
                    },
                );
            let marker = publisher.publish_object_publication_before_commit(&publication)?;
            publisher.publish_commit_lp(marker)?;
            marker
        };
        let reference = log.describe_gc_object_source(PersistentRecoveredRecordLocation {
            object_id: ObjectId {
                object_index: object,
            },
            version,
            data_block: marker.data_block,
            data_offset: marker.data_offset,
            record_len,
        })?;
        let record = log.gc_page_reader()?.with_region_view(0, |view| {
            crate::runtime::transaction::persist::read_gc_object_ref_in_view(
                view,
                view.storage_incarnation()?,
                reference,
                false,
            )
        })?;
        Ok(DirectMoveGraphSource { reference, record })
    }

    fn fixture() -> Result<Fixture> {
        // Genuine bound publications and a captured native E index. Later
        // suffix records are negative comparison inputs, not E rebinding or
        // retirement authority. No collector runs while the view is captured.
        let directory = tempfile::tempdir()?;
        let runtime = TransactionRegionRuntime::default();
        let attachment = runtime.attach_store_for_test();
        let mut log = TxDurableLog::create_file_backed_for_execution(
            &directory.path().join("retained-move"),
            96,
            None,
            runtime.storage_execution_owner()?,
        )?;
        let original = vec![
            publish(&mut log, &runtime, 1, 10, 1, 1, false)?,
            publish(&mut log, &runtime, 2, 20, 7, 2, true)?,
        ];
        let reader = log.gc_page_reader()?;
        let mut view = None;
        ensure!(
            log.with_recovered_region_snapshot(&mut |recovered, _| {
                ensure!(view.is_none(), "repeated retained snapshot callback");
                let cut = RetainedObjectCut::capture(recovered, &reader)?;
                view = Some(RetainedGraphView::new(recovered, &cut, &reader)?);
                Ok(())
            })?,
            "native retained snapshot unavailable"
        );
        let copy = publish(&mut log, &runtime, 3, 10, 1, 1, false)?;
        let changed_version = publish(&mut log, &runtime, 4, 10, 2, 1, false)?;
        let changed_kind = publish(&mut log, &runtime, 5, 10, 1, 1, true)?;
        let changed_layout = publish(&mut log, &runtime, 6, 10, 1, 101, false)?;
        let outside = publish(&mut log, &runtime, 7, 30, 1, 1, false)?;
        Ok(Fixture {
            _directory: directory,
            _log: log,
            _attachment: attachment,
            runtime,
            view: view.context("missing retained snapshot")?,
            original,
            copy,
            changed_version,
            changed_kind,
            changed_layout,
            outside,
        })
    }

    #[test]
    fn direct_move_sources_require_all_original_e_objects_including_unprepared() -> Result<()> {
        let mut f = fixture()?;
        let _relocation = f.runtime.begin_direct_reference_relocation()?;
        let _gc = f.runtime.begin_persistent_gc()?;
        f.runtime.set_durable_gc_pending(true)?;
        assert_eq!(f.view.inventory.versions().len(), 2);
        assert!(f.view.prepared.is_empty());
        // Preparing one object must not turn the other, unrooted/unprepared
        // E object into an optional source or mutate the preparation cursor.
        f.view
            .prepare_object(10, ReadBudget { bytes: 56, work: 1 })?;
        let usage = f.view.metadata_usage();
        f.view.validate_direct_move_sources(&f.original)?;
        let mut reversed = f.original.clone();
        reversed.reverse();
        f.view.validate_direct_move_sources(&reversed)?;
        assert_eq!(f.view.metadata_usage(), usage);
        assert!(
            f.view
                .validate_direct_move_sources(&f.original[..1])
                .unwrap_err()
                .to_string()
                .contains("complete original E inventory")
        );
        let duplicate = [f.original[0].clone(), f.original[0].clone()];
        assert!(
            f.view
                .validate_direct_move_sources(&duplicate)
                .unwrap_err()
                .to_string()
                .contains("repeat an original E object")
        );
        let unknown = [f.original[0].clone(), f.outside.clone()];
        assert!(
            f.view
                .validate_direct_move_sources(&unknown)
                .unwrap_err()
                .to_string()
                .contains("absent from original E inventory")
        );
        Ok(())
    }

    #[test]
    fn direct_move_sources_reject_changed_original_e_version_kind_and_layout() -> Result<()> {
        let f = fixture()?;
        let _relocation = f.runtime.begin_direct_reference_relocation()?;
        let _gc = f.runtime.begin_persistent_gc()?;
        f.runtime.set_durable_gc_pending(true)?;
        for (changed, expected) in [
            (&f.changed_version, "version differs from original E"),
            (
                &f.changed_kind,
                "header/kind/layout differs from original E",
            ),
            (
                &f.changed_layout,
                "header/kind/layout differs from original E",
            ),
        ] {
            let sources = [changed.clone(), f.original[1].clone()];
            let error = f.view.validate_direct_move_sources(&sources).unwrap_err();
            assert!(error.to_string().contains(expected), "{error:#}");
        }
        Ok(())
    }

    #[test]
    fn direct_move_sources_reject_same_version_other_physical_copy_and_scope() -> Result<()> {
        let f = fixture()?;
        let _relocation = f.runtime.begin_direct_reference_relocation()?;
        let _gc = f.runtime.begin_persistent_gc()?;
        f.runtime.set_durable_gc_pending(true)?;
        assert_eq!(f.copy.reference.object, f.original[0].reference.object);
        assert_eq!(f.copy.reference.version, f.original[0].reference.version);
        let outer_bytes = core::mem::size_of::<crate::runtime::vm::TxDataRecordHeader>();
        let original_outer = crate::runtime::vm::TxDataRecordHeader::from_bytes(
            &f.original[0].record[..outer_bytes],
        )?;
        let application_len = outer_bytes + original_outer.payload_len as usize;
        assert_eq!(
            f.copy.record[..application_len],
            f.original[0].record[..application_len]
        );
        let original_metadata =
            crate::runtime::transaction::persist::direct_chain_format::metadata(
                &f.original[0].record,
            )?
            .context("original native fixture has no chain metadata")?;
        let copy_metadata =
            crate::runtime::transaction::persist::direct_chain_format::metadata(&f.copy.record)?
                .context("copy native fixture has no chain metadata")?;
        assert_eq!(copy_metadata.predecessor, original_metadata.predecessor);
        assert_ne!(copy_metadata.timestamp, original_metadata.timestamp);
        assert_ne!(copy_metadata.publication, original_metadata.publication);
        let copies = [f.copy.clone(), f.original[1].clone()];
        assert!(
            f.view
                .validate_direct_move_sources(&copies)
                .unwrap_err()
                .to_string()
                .contains("physical range differs from original E")
        );
        for field in ["region", "incarnation", "generation", "chunk"] {
            let mut sources = f.original.clone();
            let reference = &mut sources[0].reference;
            match field {
                "region" => reference.region = 1,
                "incarnation" => reference.incarnation_low ^= 1,
                "generation" => reference.generation += 1,
                "chunk" => reference.chunk += 1,
                _ => unreachable!(),
            }
            assert!(
                f.view.validate_direct_move_sources(&sources).is_err(),
                "{field}"
            );
        }
        Ok(())
    }
}
