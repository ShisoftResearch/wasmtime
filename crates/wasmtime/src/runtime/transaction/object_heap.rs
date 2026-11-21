use super::object_value::{ObjectRead, ObjectReadResult};
use super::type_layout::{PersistentTypeLayout, TraceSlotKind};
use super::{
    ObjectId, ObjectKind, ObjectPayload, ObjectValue, ObjectValueAbi,
    PersistentObjectRecordLocation,
};
use crate::prelude::*;
use crate::runtime::vm::TxDataRecordHeader;
use crate::runtime::vm::block_region::{BLOCK_SIZE, IMMIX_LINE_SIZE};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
#[cfg(test)]
use core::cell::Cell;
use core::mem::size_of;
use core::sync::atomic::{AtomicUsize, Ordering};

mod cells;
mod table_borrowed;
use cells::RecordCells;
pub(crate) use table_borrowed::{TableBorrowedRecord, TableObjectRead};
mod arena;
use arena::{Allocation as ArenaAllocation, Arena as ObjectHeapRegion};
#[cfg(test)]
#[path = "object_heap/arena/heap_tests.rs"]
mod arena_heap_tests;
#[cfg(test)]
#[path = "object_heap/cells/heap_tests.rs"]
mod cell_heap_tests;

const OBJECT_RECORD_ALIGN: usize = 8;
const OBJECT_VALUE_RECORD_LEN: usize = 20;
const TX_DATA_RECORD_ROLE_OBJECT_PUBLICATION: u16 = 0;

/// Checked serialized ranges, independent of record cells and value encoding.
/// Direct storage uses the same shape/bounds planner with its own ref decoder.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ObjectRecordProjection {
    Payload { offset: usize, elements: usize },
    Value { offset: usize },
    ArrayLen { offset: usize, length: usize },
}

pub(crate) fn project_object_record(
    header: TxObjectHeader,
    array_length: Option<u32>,
    request: ObjectRead,
) -> Result<ObjectRecordProjection> {
    let is_array = header.kind == ObjectKind::Array as u16;
    ensure!(
        is_array || header.kind == ObjectKind::Struct as u16,
        "object is not a struct or array"
    );
    ensure!(
        is_array == array_length.is_some(),
        "object array header mismatch"
    );
    let start = payload_offset(array_length);
    let bytes = usize::try_from(header.record_len)?
        .checked_sub(start)
        .context("serialized object record is shorter than expected")?;
    ensure!(
        bytes % OBJECT_VALUE_RECORD_LEN == 0,
        "invalid object payload size"
    );
    let elements = bytes / OBJECT_VALUE_RECORD_LEN;
    if let Some(length) = array_length {
        ensure!(
            usize::try_from(length)? == elements,
            "serialized array payload length does not match array length"
        );
    }
    let (index, bounds_error) = match request {
        ObjectRead::Payload => {
            return Ok(ObjectRecordProjection::Payload {
                offset: start,
                elements,
            });
        }
        ObjectRead::StructField(index) => {
            ensure!(!is_array, "object is not a struct");
            (index, "out of bounds struct access")
        }
        ObjectRead::ArrayElement(index) => {
            ensure!(is_array, "object is not an array");
            (index, "out of bounds array access")
        }
        ObjectRead::ArrayLen => {
            ensure!(is_array, "object is not an array");
            return Ok(ObjectRecordProjection::ArrayLen {
                offset: TxObjectHeader::BYTE_LEN,
                length: elements,
            });
        }
    };
    ensure!(index < elements, "{bounds_error}");
    let offset = index
        .checked_mul(OBJECT_VALUE_RECORD_LEN)
        .and_then(|n| start.checked_add(n))
        .context("object value projection offset overflow")?;
    Ok(ObjectRecordProjection::Value { offset })
}

#[cfg(test)]
std::thread_local! {
    static DECODE_RECORD_CALLS_FOR_TEST: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct TxRecordHandle(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PersistentTraceSlot {
    pub(crate) child: Option<ObjectId>,
    pub(crate) inspected_slots: u64,
    pub(crate) bytes_read: u64,
    pub(crate) next_cursor: u64,
    pub(crate) done: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ObjectRecordLocation {
    pub(crate) chunk_start_block: u32,
    pub(crate) chunk_blocks: u32,
    pub(crate) data_block: u32,
    pub(crate) data_offset: u32,
    pub(crate) record_len: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TxObjectHeader {
    pub(crate) record_len: u64,
    pub(crate) object_id: u64,
    pub(crate) version: u32,
    pub(crate) kind: u16,
    pub(crate) flags: u16,
    pub(crate) type_layout_id: u32,
}

impl TxObjectHeader {
    const BYTE_LEN: usize = size_of::<Self>();

    pub(crate) fn as_bytes(&self) -> [u8; Self::BYTE_LEN] {
        let mut bytes = [0u8; Self::BYTE_LEN];
        bytes[0..8].copy_from_slice(&self.record_len.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.object_id.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.version.to_le_bytes());
        bytes[20..22].copy_from_slice(&self.kind.to_le_bytes());
        bytes[22..24].copy_from_slice(&self.flags.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.type_layout_id.to_le_bytes());
        bytes
    }

    pub(crate) fn read_from_prefix(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= Self::BYTE_LEN,
            "transaction object header prefix is shorter than expected"
        );
        Ok(Self {
            record_len: u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            object_id: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            version: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
            kind: u16::from_le_bytes(bytes[20..22].try_into().unwrap()),
            flags: u16::from_le_bytes(bytes[22..24].try_into().unwrap()),
            type_layout_id: u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
        })
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TxArrayHeader {
    pub(crate) base: TxObjectHeader,
    pub(crate) length: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TraceValueKind {
    Scalar,
    ObjectIdRef,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TraceFieldDescriptor {
    pub(crate) field_index: u32,
    pub(crate) field_offset: u32,
    pub(crate) kind: TraceValueKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TraceArrayDescriptor {
    pub(crate) element_kind: TraceValueKind,
    pub(crate) length: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TraceDescriptor {
    Struct(Vec<TraceFieldDescriptor>),
    Array(TraceArrayDescriptor),
    Scalar,
}

#[derive(Clone, Debug)]
enum ObjectRecordStorage {
    Volatile {
        offset: usize,
        location: ObjectRecordLocation,
        payload: ObjectPayload,
        allocation: ArenaAllocation,
    },
    PersistentMapped {
        source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
        data_record_offset: usize,
        record_len: u64,
        location: ObjectRecordLocation,
    },
}

#[derive(Clone, Debug)]
struct ObjectRecord {
    header: TxObjectHeader,
    array_length: Option<u32>,
    storage: ObjectRecordStorage,
}

#[cfg(feature = "transaction-gc-offset-moving")]
#[derive(Debug)]
struct DirectMoveHeapEdit {
    handle: TxRecordHandle,
    expected: ObjectRecord,
    // Before installation: destination metadata. After installation: displaced
    // source metadata. Neither side owns or copies an object body.
    replacement: Option<ObjectRecord>,
    removed: Option<ObjectRecord>,
}

#[cfg(feature = "transaction-gc-offset-moving")]
#[derive(Debug)]
pub(crate) struct PreparedDirectMoveHeap {
    edits: Vec<DirectMoveHeapEdit>,
    expected_cells: cells::Usage,
    expected_mapped: usize,
}

#[cfg(feature = "transaction-gc-offset-moving")]
impl PreparedDirectMoveHeap {
    pub(super) fn validate(&self, heap: &ObjectHeap) -> Result<()> {
        ensure!(
            heap.records.usage() == self.expected_cells
                && heap.mapped_records == self.expected_mapped,
            "moving RAM record inventory changed after preparation"
        );
        for edit in &self.edits {
            let current = heap.record(edit.handle)?;
            ensure!(
                same_direct_mapped_record(current, &edit.expected),
                "moving RAM record cell changed after preparation"
            );
        }
        Ok(())
    }

    /// The complete plan was validated under continuous exclusive admission.
    /// Every affected cell is mapped: removal needs neither arena release nor
    /// any body/source read. All displaced Arcs remain owned by this plan.
    pub(super) unsafe fn apply(&mut self, heap: &mut ObjectHeap) {
        for edit in &mut self.edits {
            if let Some(replacement) = &mut edit.replacement {
                core::mem::swap(
                    heap.records
                        .get_mut(edit.handle)
                        .expect("prepared mapped record cell"),
                    replacement,
                );
            } else {
                edit.removed = Some(
                    heap.records
                        .remove(edit.handle)
                        .expect("prepared obsolete mapped record cell"),
                );
                heap.mapped_records -= 1;
            }
        }
    }
}

#[cfg(feature = "transaction-gc-offset-moving")]
fn same_direct_mapped_record(a: &ObjectRecord, b: &ObjectRecord) -> bool {
    if a.header != b.header || a.array_length != b.array_length {
        return false;
    }
    match (&a.storage, &b.storage) {
        (
            ObjectRecordStorage::PersistentMapped {
                source: a,
                data_record_offset: ao,
                record_len: al,
                location: ap,
            },
            ObjectRecordStorage::PersistentMapped {
                source: b,
                data_record_offset: bo,
                record_len: bl,
                location: bp,
            },
        ) => {
            Arc::ptr_eq(a, b)
                && ao == bo
                && al == bl
                && ap.data_block == bp.data_block
                && ap.data_offset == bp.data_offset
                && ap.record_len == bp.record_len
        }
        _ => false,
    }
}

/// Limits for this heap's retained metadata, owned payloads and scratch. These
/// exclude caller-owned results/workspaces, source mappings and allocator
/// overhead; they are not a claim about total Store memory or process RSS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ObjectHeapLimits {
    pub(crate) max_record_cells: usize,
    pub(crate) max_cell_bytes: usize,
    /// Retained fixed raw-body chunks. Arena metadata is capped separately;
    /// allocator overhead and caller-owned payloads are not process-peak claims.
    pub(crate) max_volatile_bytes: usize,
    pub(crate) max_owned_payload_bytes: usize,
    pub(crate) max_transient_bytes: usize,
    /// Arena fixed state, indexed nodes, free lists, chunk descriptors and history.
    pub(crate) max_arena_metadata_bytes: usize,
    /// Order/bitmap probes and intrusive split/coalesce/free-list work per op.
    pub(crate) max_arena_work: usize,
    /// Active allocation/admission byte work, including zeroing and copying;
    /// this is not a maximum persisted-record or range-read size.
    pub(crate) max_arena_admission_bytes: usize,
}

impl Default for ObjectHeapLimits {
    fn default() -> Self {
        Self {
            max_record_cells: u32::MAX as usize,
            max_cell_bytes: usize::MAX,
            max_volatile_bytes: (u32::MAX as usize)
                .checked_mul(IMMIX_LINE_SIZE)
                .and_then(|bytes| bytes.checked_sub(1))
                .unwrap_or(usize::MAX),
            max_owned_payload_bytes: usize::MAX,
            max_transient_bytes: usize::MAX,
            max_arena_metadata_bytes: usize::MAX,
            max_arena_work: usize::MAX,
            max_arena_admission_bytes: usize::MAX,
        }
    }
}

impl ObjectHeapLimits {
    fn arena_policy(self) -> arena::Policy {
        arena::Policy {
            raw_bytes: self.max_volatile_bytes,
            metadata_bytes: self.max_arena_metadata_bytes,
            work: self.max_arena_work,
            admission_bytes: self.max_arena_admission_bytes,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ObjectHeapUsage {
    pub(crate) record_cells: usize,
    pub(crate) occupied_cells: usize,
    pub(crate) free_cells: usize,
    pub(crate) disabled_cells: usize,
    pub(crate) cell_capacity: usize,
    pub(crate) cell_bytes: usize,
    pub(crate) volatile_records: usize,
    pub(crate) mapped_records: usize,
    pub(crate) volatile_backing_bytes: usize,
    pub(crate) volatile_encoded_bytes: u64,
    /// Sum of installed volatile payload Vec capacities * size_of(ObjectValue).
    pub(crate) owned_payload_bytes: usize,
    pub(crate) transient_reserved_bytes: usize,
    /// Reservation watermark for heap-controlled construction, not allocator RSS.
    pub(crate) transient_peak_reserved_bytes: usize,
    pub(crate) arena_metadata_bytes: usize,
    pub(crate) arena_metadata_overlap_peak_bytes: usize,
    pub(crate) arena_admission_transient_peak_bytes: usize,
    pub(crate) arena_free_bytes: usize,
    pub(crate) arena_occupied_bytes: usize,
    /// Live power-of-two spans minus encoded bytes; minimum span is 256 bytes.
    pub(crate) arena_internal_slack_bytes: usize,
    pub(crate) arena_reused_line_bytes: u64,
    pub(crate) arena_freed_span_bytes: u64,
    /// Zero without a deferred queue; rejected frees remain occupied/charged.
    pub(crate) arena_reclamation_debt_bytes: usize,
    pub(crate) arena_splits: u64,
    pub(crate) arena_coalesces: u64,
    pub(crate) arena_free_list_probes: u64,
    pub(crate) arena_order_probes: u64,
    pub(crate) arena_history_word_touches: u64,
    pub(crate) arena_admitted_zeroed_bytes: u64,
    pub(crate) arena_allocation_zeroed_bytes: u64,
    pub(crate) arena_payload_copied_bytes: u64,
    pub(crate) arena_metadata_written_bytes: u64,
    pub(crate) arena_max_steps: usize,
    pub(crate) arena_max_byte_work: usize,
}

#[derive(Debug)]
struct TransientBudget {
    limit: usize,
    current: AtomicUsize,
    peak: AtomicUsize,
}

struct TransientReservation {
    budget: Arc<TransientBudget>,
    bytes: usize,
}

impl TransientBudget {
    fn reserve(self: &Arc<Self>, bytes: usize) -> Result<TransientReservation> {
        let previous = self
            .current
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current
                    .checked_add(bytes)
                    .filter(|&next| next <= self.limit)
            })
            .map_err(|_| crate::format_err!("object heap transient byte limit reached"))?;
        self.peak.fetch_max(previous + bytes, Ordering::Relaxed);
        Ok(TransientReservation {
            budget: self.clone(),
            bytes,
        })
    }
}

impl Drop for TransientReservation {
    fn drop(&mut self) {
        self.budget.current.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

#[derive(Debug)]
pub(crate) struct ObjectHeap {
    records: RecordCells<ObjectRecord>,
    limits: ObjectHeapLimits,
    transient: Arc<TransientBudget>,
    owned_payload_bytes: usize,
    volatile_encoded_bytes: u64,
    volatile_records: usize,
    mapped_records: usize,
    region: ObjectHeapRegion,
    /// The region's home version store. Redo: a committed image the store
    /// still holds (a GC pin delayed its install) is the object's current
    /// value, not the mapped home, so every mapped read consults it first.
    /// Undo + MVCC: homes are overwritten under readers that hold no lock, so
    /// a borrowed home record is refused (see `mapped_home_is_current`).
    /// Single-version reads that do not exclude a committer
    /// (`VALIDATED_HOME_READS`): every mapped read is the store's validated
    /// read, and no home is borrowed.
    home_overlay: HomeOverlay,
}

#[derive(Default)]
struct HomeOverlay(Option<Arc<super::home_versions::SelectedHomeStore>>);

impl core::fmt::Debug for HomeOverlay {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(if self.0.is_some() { "HomeOverlay(attached)" } else { "HomeOverlay(none)" })
    }
}

impl Default for ObjectHeap {
    fn default() -> Self {
        Self::with_limits(ObjectHeapLimits::default()).expect("valid default object heap limits")
    }
}

impl ObjectHeap {
    pub(crate) fn borrow_current_table_record(
        &self,
        handle: TxRecordHandle,
    ) -> Result<Option<TableBorrowedRecord>> {
        table_borrowed::borrow_current_record(self, handle)
    }
    pub(crate) fn with_limits(limits: ObjectHeapLimits) -> Result<Self> {
        Self::with_generation_floor(limits, 1)
    }

    fn with_generation_floor(limits: ObjectHeapLimits, generation: u32) -> Result<Self> {
        Ok(Self {
            records: RecordCells::new(limits.max_record_cells, limits.max_cell_bytes, generation)?,
            limits,
            transient: Arc::new(TransientBudget {
                limit: limits.max_transient_bytes,
                current: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
            }),
            owned_payload_bytes: 0,
            volatile_encoded_bytes: 0,
            volatile_records: 0,
            mapped_records: 0,
            region: ObjectHeapRegion::new(limits.arena_policy())?,
            home_overlay: HomeOverlay::default(),
        })
    }

    /// Read through `store` (see `home_overlay`). `None` detaches. Builds
    /// whose reads never consult the store (`HOME_OVERLAY` false) keep none.
    pub(crate) fn set_home_overlay(
        &mut self,
        store: Option<Arc<super::home_versions::SelectedHomeStore>>,
    ) {
        self.home_overlay = HomeOverlay(store.filter(|_| super::version_store::HOME_OVERLAY));
    }

    /// An empty heap for a rebuild from recovery, keeping the overlay.
    pub(crate) fn replacement(&self) -> Self {
        let mut heap = Self::default();
        heap.home_overlay = HomeOverlay(self.home_overlay.0.clone());
        heap
    }

    /// The newest committed image of the record's object when it is not yet
    /// in the home (Redo, delayed install), else `None`: read the mapped home.
    fn uninstalled_image(&self, record: &ObjectRecord) -> Option<Arc<[u8]>> {
        use super::version_store::{SelectedVersionStore, VersionStore};
        let ObjectRecordStorage::PersistentMapped {
            data_record_offset, ..
        } = &record.storage
        else {
            return None;
        };
        <SelectedVersionStore as VersionStore>::current_uninstalled_image(
            self.home_overlay.0.as_ref()?,
            ObjectId {
                object_index: record.header.object_id,
            },
            u64::try_from(*data_record_offset).ok()?,
        )
    }

    /// Whether a mapped record's bytes may be borrowed in place (the table
    /// fast path keeps the borrow for the rest of the transaction).
    ///
    /// Redo: false while the store holds an uninstalled newer image of the
    /// object. Undo + MVCC: false for every record while the store is
    /// attached. Snapshot reads take no lock and certify no read, so a later
    /// commit may overwrite the home under a cached borrow, and there is no
    /// read witness to notice it. The owned read path selects the snapshot's
    /// version through the store instead.
    ///
    /// Validated home reads (`VALIDATED_HOME_READS`): false for every mapped
    /// record while the store is attached. The reader excludes no committer,
    /// so a borrow could see a later in-place write; the owned read path
    /// validates every read instead.
    pub(crate) fn mapped_home_is_current(&self, handle: TxRecordHandle) -> Result<bool> {
        if super::version_store::VALIDATED_HOME_READS
            && self.home_overlay.0.is_some()
            && matches!(
                self.record(handle)?.storage,
                ObjectRecordStorage::PersistentMapped { .. }
            )
        {
            return Ok(false);
        }
        if self.uninstalled_image(self.record(handle)?).is_some() {
            return Ok(false);
        }
        if super::version_store::SNAPSHOT_PINS_VERSION_STORE
            && self.home_overlay.0.is_some()
            && matches!(
                self.record(handle)?.storage,
                ObjectRecordStorage::PersistentMapped { .. }
            )
        {
            return Ok(false);
        }
        Ok(true)
    }

    pub(crate) fn limits(&self) -> ObjectHeapLimits {
        self.limits
    }

    pub(crate) fn usage(&self) -> ObjectHeapUsage {
        let cells = self.records.usage();
        let arena = self.region.usage();
        ObjectHeapUsage {
            record_cells: cells.cells,
            occupied_cells: cells.occupied,
            free_cells: cells.free,
            disabled_cells: cells.disabled,
            cell_capacity: cells.capacity,
            cell_bytes: cells.bytes,
            volatile_records: self.volatile_records,
            mapped_records: self.mapped_records,
            volatile_backing_bytes: self.volatile_capacity_bytes(),
            volatile_encoded_bytes: self.volatile_encoded_bytes,
            owned_payload_bytes: self.owned_payload_bytes,
            transient_reserved_bytes: self.transient.current.load(Ordering::Relaxed),
            transient_peak_reserved_bytes: self.transient.peak.load(Ordering::Relaxed),
            arena_metadata_bytes: arena.metadata_bytes,
            arena_metadata_overlap_peak_bytes: arena.counters.metadata_overlap_peak_bytes,
            arena_admission_transient_peak_bytes: arena.counters.admission_transient_peak_bytes,
            arena_free_bytes: arena.free_bytes,
            arena_occupied_bytes: arena.occupied_bytes,
            arena_internal_slack_bytes: arena.slack_bytes,
            arena_reused_line_bytes: arena.counters.reused_line_bytes,
            arena_freed_span_bytes: arena.counters.freed_span_bytes,
            arena_reclamation_debt_bytes: arena.debt_bytes,
            arena_splits: arena.counters.splits,
            arena_coalesces: arena.counters.coalesces,
            arena_free_list_probes: arena.counters.free_list_probes,
            arena_order_probes: arena.counters.order_probes,
            arena_history_word_touches: arena.counters.history_word_touches,
            arena_admitted_zeroed_bytes: arena.counters.admitted_zeroed_bytes,
            arena_allocation_zeroed_bytes: arena.counters.allocation_zeroed_bytes,
            arena_payload_copied_bytes: arena.counters.payload_copied_bytes,
            arena_metadata_written_bytes: arena.counters.metadata_written_bytes,
            arena_max_steps: arena.counters.max_steps,
            arena_max_byte_work: arena.counters.max_byte_work,
        }
    }

    fn prepare_record(&mut self) -> Result<()> {
        let bytes = self.records.prepare_bytes()?;
        let _reservation = self.transient.reserve(bytes)?;
        #[cfg(all(test, target_os = "linux"))]
        let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
        self.records.prepare()
    }

    fn preflight_payload(
        &self,
        elements: usize,
        encoded_scratch: usize,
    ) -> Result<TransientReservation> {
        let bytes = elements
            .checked_mul(size_of::<ObjectValue>())
            .context("object payload capacity overflow")?;
        ensure!(
            self.owned_payload_bytes
                .checked_add(bytes)
                .is_some_and(|n| n <= self.limits.max_owned_payload_bytes),
            "object heap owned payload byte limit reached"
        );
        self.transient.reserve(
            bytes
                .checked_add(encoded_scratch)
                .context("object heap scratch size overflow")?,
        )
    }

    fn preflight_volatile(&self, bytes: usize) -> Result<arena::Plan> {
        self.region.plan(bytes)
    }

    fn allocate_volatile(
        &mut self,
        bytes: &[u8],
        plan: arena::Plan,
    ) -> Result<(ArenaAllocation, ObjectRecordLocation)> {
        #[cfg(all(test, target_os = "linux"))]
        let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
        self.region.allocate(bytes, plan)
    }

    fn commit_record(&mut self, record: ObjectRecord) -> TxRecordHandle {
        match &record.storage {
            ObjectRecordStorage::Volatile { payload, .. } => {
                self.owned_payload_bytes += payload_capacity_bytes(payload);
                self.volatile_encoded_bytes += record.header.record_len;
                self.volatile_records += 1;
            }
            ObjectRecordStorage::PersistentMapped { .. } => self.mapped_records += 1,
        }
        self.records.insert_prepared(record)
    }

    /// Drop the free arena only when no volatile record owns a span. Keep
    /// generation cells and mapped records intact; partial arenas retain their
    /// free pools for reuse instead of copying surviving encoded records.
    pub(crate) fn release_empty_volatile_arena(&mut self) -> Result<()> {
        if self.volatile_records == 0 && self.volatile_capacity_bytes() != 0 {
            self.region = ObjectHeapRegion::new(self.limits.arena_policy())?;
        }
        Ok(())
    }

    pub(crate) fn record_count(&self) -> usize {
        self.records.usage().occupied
    }

    pub(crate) fn volatile_capacity_bytes(&self) -> usize {
        self.region.usage().backing_bytes
    }

    pub(crate) fn volatile_record_bytes(&self) -> u64 {
        self.volatile_encoded_bytes
    }

    pub(crate) fn allocate_record(
        &mut self,
        object_id: ObjectId,
        version: u32,
        kind: ObjectKind,
        flags: u16,
        type_layout_id: u32,
        payload: &ObjectPayload,
    ) -> Result<TxRecordHandle> {
        self.prepare_record()?;
        ensure!(
            kind == payload.kind(),
            "object payload kind does not match record kind"
        );

        let array_length = match payload {
            ObjectPayload::Array(elements) => Some(
                u32::try_from(elements.len()).context("array payload length does not fit u32")?,
            ),
            _ => None,
        };
        let record_len = logical_record_len(payload, array_length)?;
        let encoded_len = usize::try_from(record_len).context("object record length overflow")?;
        let plan = self.preflight_volatile(encoded_len)?;
        let overlap = encoded_len
            .checked_add(plan.transient_bytes())
            .context("arena allocation scratch overflow")?;
        let _reservation = self.preflight_payload(payload_values(payload).len(), overlap)?;
        let header = TxObjectHeader {
            record_len,
            object_id: object_id.object_index,
            version,
            kind: kind as u16,
            flags,
            type_layout_id,
        };
        let bytes = serialize_record(&header, array_length, payload)?;
        let payload = {
            #[cfg(all(test, target_os = "linux"))]
            let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
            clone_payload(payload)?
        };
        let (allocation, location) = self.allocate_volatile(&bytes, plan)?;
        Ok(self.commit_record(ObjectRecord {
            header,
            array_length,
            storage: ObjectRecordStorage::Volatile {
                offset: location.absolute_offset()?,
                location,
                payload,
                allocation,
            },
        }))
    }

    pub(crate) fn install_record_bytes(&mut self, bytes: &[u8]) -> Result<TxRecordHandle> {
        self.prepare_record()?;
        let (header, array_length) = decode_record_metadata(bytes)?;
        let plan = self.preflight_volatile(bytes.len())?;
        let elements = (bytes.len() - payload_offset(array_length)) / OBJECT_VALUE_RECORD_LEN;
        let _reservation = self.preflight_payload(elements, plan.transient_bytes())?;
        let payload = {
            #[cfg(all(test, target_os = "linux"))]
            let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
            decode_payload_bytes(header, array_length, bytes)?
        };
        let (allocation, location) = self.allocate_volatile(bytes, plan)?;
        Ok(self.commit_record(ObjectRecord {
            header,
            array_length,
            storage: ObjectRecordStorage::Volatile {
                offset: location.absolute_offset()?,
                location,
                payload,
                allocation,
            },
        }))
    }

    pub(crate) fn install_mapped_persistent_record(
        &mut self,
        winner: &crate::runtime::vm::RecoveredObjectWinner,
        source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
        record_bytes: &[u8],
    ) -> Result<TxRecordHandle> {
        self.prepare_record()?;
        let record = Self::mapped_record(winner, source, record_bytes)?;
        Ok(self.commit_record(record))
    }

    fn mapped_record(
        winner: &crate::runtime::vm::RecoveredObjectWinner,
        source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
        record_bytes: &[u8],
    ) -> Result<ObjectRecord> {
        let (header, array_length) = decode_record_metadata(record_bytes)?;
        ensure!(
            header.object_id == winner.object_id
                && header.version == winner.version
                && header.kind == winner.kind
                && header.type_layout_id == winner.type_layout_id
                && header.record_len == winner.record_len,
            "mapped object record does not match winner"
        );
        // Published mapped records are immutable. Validate every ABI value at
        // admission, including fields a later projection will never select.
        for bytes in
            record_bytes[payload_offset(array_length)..].chunks_exact(OBJECT_VALUE_RECORD_LEN)
        {
            decode_object_value(bytes)?;
            #[cfg(test)]
            super::object_value::update_object_read_counters_for_test(|c| {
                c.admission_validated_values += 1
            });
        }
        let location = ObjectRecordLocation {
            chunk_start_block: winner.data_block,
            chunk_blocks: 0,
            data_block: winner.data_block,
            data_offset: winner.data_offset,
            record_len: winner.record_len,
        };
        Ok(ObjectRecord {
            header,
            array_length,
            storage: ObjectRecordStorage::PersistentMapped {
                source,
                data_record_offset: winner.data_record_offset,
                record_len: winner.record_len,
                location,
            },
        })
    }

    pub(crate) fn install_mapped_persistent_record_from_source(
        &mut self,
        object_id: ObjectId,
        kind: ObjectKind,
        version: u32,
        type_layout_id: u32,
        source: &Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
        location: &PersistentObjectRecordLocation,
    ) -> Result<TxRecordHandle> {
        self.prepare_record()?;
        let record_len = usize::try_from(location.record_len)
            .context("mapped persistent object record length overflow")?;
        let _reservation = self.transient.reserve(record_len)?;
        let winner = Self::validate_mapped_persistent_record_from_source(
            object_id,
            kind,
            version,
            type_layout_id,
            source,
            location,
        )?;
        let payload_offset = winner
            .data_record_offset
            .checked_add(size_of::<TxDataRecordHeader>())
            .context("mapped persistent object payload offset overflow")?;
        let mut record = None;
        source.with_mapped_slice(payload_offset, record_len, &mut |record_bytes| {
            ensure!(
                record.is_none(),
                "mapped record callback used more than once"
            );
            record = Some(Self::mapped_record(&winner, source.clone(), record_bytes)?);
            Ok(())
        })?;
        Ok(
            self.commit_record(
                record.context("mapped persistent object record was not installed")?,
            ),
        )
    }

    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(super) fn prepare_direct_move_heap(
        &self,
        mappings: &[super::direct_move_install::DirectMoveMapping],
        resident: &BTreeMap<super::GcObjectRecordRef, TxRecordHandle>,
        current: &alloc::collections::BTreeSet<TxRecordHandle>,
    ) -> Result<PreparedDirectMoveHeap> {
        let obsolete = self
            .records
            .iter()
            .filter(|(handle, record)| {
                !current.contains(handle)
                    && matches!(
                        &record.storage,
                        ObjectRecordStorage::PersistentMapped { .. }
                    )
            })
            .count();
        let capacity = resident
            .len()
            .checked_add(obsolete)
            .context("moving RAM record edit count overflow")?;
        let mut edits = Vec::new();
        edits.try_reserve_exact(capacity)?;
        for mapping in mappings {
            // The producer proof authenticated incarnation/generation and the
            // full exact graph transformation. Recheck both mapped records now
            // while that preparation is still held, and stage ONLY metadata.
            let old = Self::prepare_direct_mapped_record(
                mapping.expected,
                mapping.kind,
                &mapping.expected_source,
            )?;
            let new = Self::prepare_direct_mapped_record(
                mapping.replacement,
                mapping.kind,
                &mapping.replacement_source,
            )?;
            ensure!(
                old.header == new.header && old.array_length == new.array_length,
                "moving RAM replacement changes application header or array shape"
            );
            if let Some(&handle) = resident.get(&mapping.expected) {
                let expected = self.record(handle)?;
                ensure!(
                    expected.header == old.header
                        && expected.array_length == old.array_length
                        && self.record_matches_mapped_source(handle, &mapping.expected_source)?,
                    "moving RAM current record differs from the verified source"
                );
                edits.push(DirectMoveHeapEdit {
                    handle,
                    expected: expected.clone(),
                    replacement: Some(new),
                    removed: None,
                });
            }
        }
        // The first supported admission has fully rebased MVCC and no active
        // historical reader. Remove every non-current mapped cell, including
        // old versions unrelated to a moved current cell. Otherwise a later
        // obsolete-record walk could read already retired physical sources.
        for (handle, record) in self.records.iter() {
            if !current.contains(&handle)
                && matches!(
                    &record.storage,
                    ObjectRecordStorage::PersistentMapped { .. }
                )
            {
                edits.push(DirectMoveHeapEdit {
                    handle,
                    expected: record.clone(),
                    replacement: None,
                    removed: None,
                });
            }
        }
        Ok(PreparedDirectMoveHeap {
            edits,
            expected_cells: self.records.usage(),
            expected_mapped: self.mapped_records,
        })
    }

    /// Strict direct-record admission for the moving metadata plan. This is
    /// separate from the object-table format's mapped reader; there is no
    /// fallback which treats an old logical-ID slot as a physical reference.
    #[cfg(feature = "transaction-gc-offset-moving")]
    fn prepare_direct_mapped_record(
        reference: super::GcObjectRecordRef,
        kind: ObjectKind,
        source: &super::PersistentObjectRecordSource,
    ) -> Result<ObjectRecord> {
        use super::persist::direct_address::{
            DIRECT_OBJECT_VALUE_ABI_TAG_REF, decode_direct_root_slot,
        };
        reference.validate()?;
        let mut admitted = None;
        source.mapped_source.with_mapped_slice(
            usize::try_from(source.location.data_record_offset)?,
            usize::try_from(reference.len)?,
            &mut |bytes| {
                ensure!(
                    admitted.is_none() && bytes.len() == reference.len as usize,
                    "invalid moving RAM mapping callback"
                );
                ensure!(
                    super::persist::gc_record_checksum(bytes) == reference.checksum,
                    "moving RAM source checksum differs from verified record"
                );
                let outer =
                    TxDataRecordHeader::from_bytes(&bytes[..size_of::<TxDataRecordHeader>()])?;
                let domain = match kind {
                    ObjectKind::Struct => crate::runtime::vm::PackedGranuleDomain::TStruct,
                    ObjectKind::Array => crate::runtime::vm::PackedGranuleDomain::TArray,
                    _ => bail!("moving RAM source is not a struct or array"),
                };
                ensure!(
                    outer.logical_id
                        == crate::runtime::vm::pack_object_granule_id(domain, reference.object)?
                        && outer.version == reference.version
                        && outer.kind == domain as u16
                        && outer.type_info == reference.layout
                        && outer.role == TX_DATA_RECORD_ROLE_OBJECT_PUBLICATION,
                    "moving RAM source data header differs from verified identity"
                );
                let inner =
                    TxObjectHeader::read_from_prefix(&bytes[size_of::<TxDataRecordHeader>()..])?;
                ensure!(
                    super::persist::gc_object_immutable_len(outer, inner)? == bytes.len(),
                    "moving RAM source immutable bundle length mismatch"
                );
                super::persist::direct_chain_format::metadata(bytes)?;
                let object_end = size_of::<TxDataRecordHeader>()
                    .checked_add(outer.payload_len as usize)
                    .context("moving RAM application frame overflow")?;
                let body = &bytes[size_of::<TxDataRecordHeader>()..object_end];
                let (header, array_length) = decode_record_metadata(body)?;
                ensure!(
                    header.object_id == reference.object
                        && header.version == reference.version
                        && header.kind == kind as u16
                        && header.type_layout_id == reference.layout
                        && header.record_len == source.location.record_len
                        && header.flags & super::direct_address::DIRECT_OBJECT_RECORD_FLAG != 0,
                    "moving RAM source object header differs from verified identity"
                );
                for slot in
                    body[payload_offset(array_length)..].chunks_exact(OBJECT_VALUE_RECORD_LEN)
                {
                    let tag = u32::from_le_bytes(slot[..4].try_into().unwrap());
                    if tag == DIRECT_OBJECT_VALUE_ABI_TAG_REF {
                        decode_direct_root_slot(&slot[4..])?;
                    } else {
                        ensure!(
                            tag != super::object_value::OBJECT_VALUE_ABI_TAG_REF,
                            "logical object-ID reference in moving direct record"
                        );
                        decode_object_value(slot)?;
                    }
                }
                admitted = Some(ObjectRecord {
                    header,
                    array_length,
                    storage: ObjectRecordStorage::PersistentMapped {
                        source: source.mapped_source.clone(),
                        data_record_offset: usize::try_from(source.location.data_record_offset)?,
                        record_len: source.location.record_len,
                        location: ObjectRecordLocation {
                            chunk_start_block: reference.chunk,
                            chunk_blocks: 0,
                            data_block: reference.block,
                            data_offset: reference.offset,
                            record_len: source.location.record_len,
                        },
                    },
                });
                Ok(())
            },
        )?;
        admitted.context("moving RAM mapping callback did not provide the record")
    }

    pub(crate) fn validate_mapped_persistent_record_from_source(
        object_id: ObjectId,
        kind: ObjectKind,
        version: u32,
        type_layout_id: u32,
        source: &Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
        location: &PersistentObjectRecordLocation,
    ) -> Result<crate::runtime::vm::RecoveredObjectWinner> {
        let domain = match kind {
            ObjectKind::Struct => crate::runtime::vm::PackedGranuleDomain::TStruct,
            ObjectKind::Array => crate::runtime::vm::PackedGranuleDomain::TArray,
            other => bail!("object kind {other:?} is not a persistent object granule"),
        };
        let data_record_offset = usize::try_from(location.data_record_offset)
            .context("mapped persistent object data record offset overflow")?;
        let data_block = usize::try_from(location.data_block)
            .context("mapped persistent object data block index overflow")?;
        let data_offset = usize::try_from(location.data_offset)
            .context("mapped persistent object data offset overflow")?;
        ensure!(
            data_offset < BLOCK_SIZE,
            "mapped persistent object location offset is outside block bounds"
        );
        let expected_data_record_offset = data_block
            .checked_mul(BLOCK_SIZE)
            .and_then(|offset| offset.checked_add(data_offset))
            .context("mapped persistent object location absolute offset overflow")?;
        ensure!(
            expected_data_record_offset == data_record_offset,
            "mapped persistent object location does not match data record offset"
        );
        let mut data_header = None;
        source.with_mapped_slice(
            data_record_offset,
            size_of::<TxDataRecordHeader>(),
            &mut |bytes| {
                data_header = Some(TxDataRecordHeader::from_bytes(bytes)?);
                Ok(())
            },
        )?;
        let data_header =
            data_header.context("mapped persistent object data header was not mapped")?;
        ensure!(
            data_header.logical_id
                == crate::runtime::vm::pack_object_granule_id(domain, object_id.object_index)?
                && data_header.version == version
                && data_header.kind == domain as u16
                && data_header.role == TX_DATA_RECORD_ROLE_OBJECT_PUBLICATION
                && data_header.type_info == type_layout_id,
            "mapped persistent object data header does not match object identity"
        );
        ensure!(
            u64::from(data_header.payload_len) == location.record_len,
            "mapped persistent object data payload length does not match object record"
        );

        let winner = crate::runtime::vm::RecoveredObjectWinner {
            object_id: object_id.object_index,
            version,
            kind: kind as u16,
            type_layout_id,
            data_block: location.data_block,
            data_offset: location.data_offset,
            data_record_offset,
            record_len: location.record_len,
        };
        let payload_offset = data_record_offset
            .checked_add(size_of::<TxDataRecordHeader>())
            .context("mapped persistent object payload offset overflow")?;
        let record_len = usize::try_from(location.record_len)
            .context("mapped persistent object record length overflow")?;
        source.with_mapped_slice(payload_offset, record_len, &mut |record_bytes| {
            let (header, _) = decode_record_metadata(record_bytes)?;
            ensure!(
                header.object_id == object_id.object_index,
                "mapped persistent object record id does not match object identity"
            );
            ensure!(
                header.version == version,
                "mapped persistent object record version does not match object identity"
            );
            ensure!(
                header.kind == kind as u16,
                "mapped persistent object record kind does not match object identity"
            );
            ensure!(
                header.type_layout_id == type_layout_id,
                "mapped persistent object record type layout id does not match object identity"
            );
            Ok(())
        })?;
        Ok(winner)
    }

    /// Repeat normal mapped admission without allocating another record cell.
    /// Even an identical physical source must retain the original framing and
    /// ABI-value checks; address equality is not a body validation shortcut.
    pub(crate) fn validate_reused_mapped_record(
        &self,
        handle: TxRecordHandle,
        source: &super::PersistentObjectRecordSource,
    ) -> Result<()> {
        let current = self.record(handle)?;
        let header = current.header;
        let winner = Self::validate_mapped_persistent_record_from_source(
            ObjectId {
                object_index: header.object_id,
            },
            super::object_value::object_kind_from_u16(header.kind)?,
            header.version,
            header.type_layout_id,
            &source.mapped_source,
            &source.location,
        )?;
        let offset = winner
            .data_record_offset
            .checked_add(size_of::<TxDataRecordHeader>())
            .context("reused mapped payload offset overflow")?;
        let mut validated = false;
        source.mapped_source.with_mapped_slice(
            offset,
            usize::try_from(winner.record_len)?,
            &mut |bytes| {
                ensure!(!validated, "reused mapped callback used more than once");
                let admitted = Self::mapped_record(&winner, source.mapped_source.clone(), bytes)?;
                ensure!(
                    admitted.header == header && admitted.array_length == current.array_length,
                    "reused mapped record changed after admission"
                );
                validated = true;
                Ok(())
            },
        )?;
        ensure!(validated, "reused mapped record was not validated");
        Ok(())
    }

    pub(crate) fn header(&self, handle: TxRecordHandle) -> Result<TxObjectHeader> {
        Ok(self.record(handle)?.header)
    }

    pub(crate) fn array_header(&self, handle: TxRecordHandle) -> Result<TxArrayHeader> {
        let record = self.record(handle)?;
        let length = record
            .array_length
            .context("record does not contain an array header")?;
        Ok(TxArrayHeader {
            base: record.header,
            length,
        })
    }

    pub(crate) fn record_len(&self, handle: TxRecordHandle) -> Result<u64> {
        Ok(self.record(handle)?.header.record_len)
    }

    pub(crate) fn record_location(&self, handle: TxRecordHandle) -> Result<ObjectRecordLocation> {
        Ok(self.record_location_from_record(self.record(handle)?))
    }

    /// Clone mapped backing identity and addressing without reading record bytes.
    pub(crate) fn mapped_record_source(
        &self,
        handle: TxRecordHandle,
    ) -> Result<Option<super::PersistentObjectRecordSource>> {
        Ok(match &self.record(handle)?.storage {
            ObjectRecordStorage::PersistentMapped {
                source,
                data_record_offset,
                record_len,
                location,
            } => Some(super::PersistentObjectRecordSource {
                mapped_source: source.clone(),
                location: super::PersistentObjectRecordLocation {
                    data_block: location.data_block,
                    data_offset: location.data_offset,
                    data_record_offset: u64::try_from(*data_record_offset)?,
                    record_len: *record_len,
                },
            }),
            ObjectRecordStorage::Volatile { .. } => None,
        })
    }

    /// Physical identity comparison without decoding the object. Relocation
    /// can change backing storage while retaining every logical version field.
    pub(crate) fn record_matches_mapped_source(
        &self,
        handle: TxRecordHandle,
        expected: &super::PersistentObjectRecordSource,
    ) -> Result<bool> {
        Ok(match &self.record(handle)?.storage {
            ObjectRecordStorage::PersistentMapped {
                source,
                data_record_offset,
                record_len,
                location,
            } => {
                if *record_len != expected.location.record_len {
                    return Ok(false);
                }
                let len = usize::try_from(*record_len)?
                    .checked_add(size_of::<TxDataRecordHeader>())
                    .context("mapped record identity range overflow")?;
                match (
                    source.storage_coordination_key_for_range(*data_record_offset, len)?,
                    expected.mapped_source.storage_coordination_key_for_range(
                        usize::try_from(expected.location.data_record_offset)?,
                        len,
                    )?,
                ) {
                    (Some(actual), Some(expected)) => actual == expected,
                    (None, None) => {
                        Arc::ptr_eq(source, &expected.mapped_source)
                            && u64::try_from(*data_record_offset)?
                                == expected.location.data_record_offset
                            && location.data_block == expected.location.data_block
                            && location.data_offset == expected.location.data_offset
                    }
                    _ => false,
                }
            }
            ObjectRecordStorage::Volatile { .. } => false,
        })
    }

    pub(crate) fn record_bytes(&self, handle: TxRecordHandle) -> Result<Vec<u8>> {
        let _reservation = self
            .transient
            .reserve(usize::try_from(self.record(handle)?.header.record_len)?)?;
        self.with_record_bytes(handle, |bytes| Ok(bytes.to_vec()))
    }

    pub(crate) fn publication_record(
        &self,
        handle: TxRecordHandle,
    ) -> Result<(TxObjectHeader, Vec<u8>)> {
        let header = self.record(handle)?.header;
        Ok((header, self.record_bytes(handle)?))
    }

    pub(crate) fn read(
        &self,
        handle: TxRecordHandle,
        request: ObjectRead,
    ) -> Result<ObjectReadResult> {
        if matches!(request, ObjectRead::Payload) {
            return self.payload(handle).map(ObjectReadResult::Payload);
        }
        let record = self.record(handle)?;
        if let ObjectRecordStorage::Volatile { payload, .. } = &record.storage {
            return request.project(payload);
        }
        let offset = match project_object_record(record.header, record.array_length, request)? {
            ObjectRecordProjection::Value { offset } => offset,
            ObjectRecordProjection::ArrayLen { offset, length } => {
                // Keep mapped source/incarnation validation on metadata-only
                // reads too. A length read exposes just the four-byte header
                // field through the same guarded source as element projections.
                return self.with_record_range(handle, offset, size_of::<u32>(), |bytes| {
                    ensure!(
                        usize::try_from(u32::from_le_bytes(bytes.try_into().unwrap()))? == length,
                        "mapped array length changed after admission"
                    );
                    #[cfg(test)]
                    super::object_value::update_object_read_counters_for_test(|c| {
                        c.projected_mapped_bytes += bytes.len()
                    });
                    Ok(ObjectReadResult::Len(length))
                });
            }
            ObjectRecordProjection::Payload { .. } => unreachable!(),
        };
        self.with_record_range(handle, offset, OBJECT_VALUE_RECORD_LEN, |bytes| {
            let value = decode_object_value(bytes)?;
            #[cfg(test)]
            super::object_value::update_object_read_counters_for_test(|c| {
                c.projected_mapped_slots += 1;
                c.projected_mapped_bytes += bytes.len();
            });
            Ok(ObjectReadResult::Value(value))
        })
    }

    pub(crate) fn payload(&self, handle: TxRecordHandle) -> Result<ObjectPayload> {
        let record = self.record(handle)?;
        // Returned payload ownership transfers to the caller. This reserves its
        // construction, not its lifetime in external workspaces (parent lane).
        let elements = record_payload_elements(record)?;
        let _reservation = self.transient.reserve(
            elements
                .checked_mul(size_of::<ObjectValue>())
                .context("payload scratch overflow")?,
        )?;
        self.load_payload(handle)
    }

    fn load_payload(&self, handle: TxRecordHandle) -> Result<ObjectPayload> {
        let record = self.record(handle)?;
        match &record.storage {
            ObjectRecordStorage::Volatile { payload, .. } => clone_payload(payload),
            ObjectRecordStorage::PersistentMapped { .. } => self
                .with_record_bytes(handle, |bytes| {
                    decode_payload_bytes(record.header, record.array_length, bytes)
                }),
        }
    }

    pub(crate) fn payload_bytes(&self, handle: TxRecordHandle) -> Result<Vec<u8>> {
        let record = self.record(handle)?;
        let bytes = usize::try_from(record.header.record_len)?
            .checked_sub(payload_offset(record.array_length))
            .context("payload length underflow")?;
        let _reservation = self.transient.reserve(bytes)?;
        self.with_payload_bytes(handle, |payload| Ok(payload.to_vec()))
    }

    pub(crate) fn trace_descriptor(&self, handle: TxRecordHandle) -> Result<TraceDescriptor> {
        let record = self.record(handle)?;
        let elements = record_payload_elements(record)?;
        let descriptors = if record.array_length.is_none() {
            size_of::<TraceFieldDescriptor>()
        } else {
            0
        };
        let _reservation = self.transient.reserve(
            elements
                .checked_mul(size_of::<ObjectValue>() + descriptors)
                .context("trace descriptor scratch overflow")?,
        )?;
        let payload = self.load_payload(handle)?;
        Ok(match &payload {
            ObjectPayload::Struct(fields) => {
                let mut descriptors = Vec::new();
                descriptors.try_reserve_exact(fields.len())?;
                ensure!(
                    descriptors.capacity() == fields.len(),
                    "trace allocator exceeded reserved capacity"
                );
                for (field_index, value) in fields.iter().enumerate() {
                    descriptors.push(TraceFieldDescriptor {
                        field_index: u32::try_from(field_index)
                            .context("field index does not fit u32")?,
                        field_offset: object_value_offset(fields, field_index)?,
                        kind: trace_value_kind(value),
                    });
                }
                TraceDescriptor::Struct(descriptors)
            }
            ObjectPayload::Array(elements) => TraceDescriptor::Array(TraceArrayDescriptor {
                element_kind: trace_array_element_kind(elements),
                length: record.array_length.unwrap_or(0),
            }),
        })
    }

    pub(crate) fn trace_object_ids(&self, handle: TxRecordHandle) -> Result<Vec<ObjectId>> {
        let record = self.record(handle)?;
        let elements = record_payload_elements(record)?;
        let per_element = match record.storage {
            ObjectRecordStorage::Volatile { .. } => size_of::<ObjectId>(),
            ObjectRecordStorage::PersistentMapped { .. } => {
                size_of::<ObjectValue>() + size_of::<ObjectId>()
            }
        };
        let _reservation = self.transient.reserve(
            elements
                .checked_mul(per_element)
                .context("trace reference scratch overflow")?,
        )?;
        let mapped_payload;
        let payload = match &record.storage {
            // The shared borrow keeps the authoritative payload stable for this
            // trace. Only child IDs need scratch; no owned payload is copied.
            ObjectRecordStorage::Volatile { payload, .. } => payload,
            ObjectRecordStorage::PersistentMapped { .. } => {
                mapped_payload = self.load_payload(handle)?;
                &mapped_payload
            }
        };
        let mut children = Vec::new();
        children.try_reserve_exact(elements)?;
        ensure!(
            children.capacity() == elements,
            "trace allocator exceeded reserved capacity"
        );
        for value in payload_values(payload) {
            if let ObjectValue::Ref(Some(child)) = value {
                children.push(*child);
            }
        }
        Ok(children)
    }

    pub(crate) fn trace_slot(
        &self,
        handle: TxRecordHandle,
        layout: Option<&PersistentTypeLayout>,
        cursor: u64,
        read_budget: u64,
    ) -> Result<PersistentTraceSlot> {
        let record = self.record(handle)?;
        trace_record_slot(
            record.header,
            record.array_length,
            layout,
            cursor,
            read_budget,
            |offset| {
                self.with_record_range(handle, offset, OBJECT_VALUE_RECORD_LEN, |bytes| {
                    decode_trace_slot(bytes, layout.is_some())
                })
            },
        )
    }

    pub(crate) fn published_records(
        &self,
    ) -> impl Iterator<Item = (TxRecordHandle, TxObjectHeader)> + '_ {
        self.records
            .iter()
            .map(|(handle, record)| (handle, record.header))
    }

    /// One resident record candidate, including a discarded-handle hole. The
    /// caller charges every index rather than searching for a mapped record.
    pub(crate) fn record_candidate(
        &self,
        index: usize,
    ) -> Option<Option<(TxRecordHandle, TxObjectHeader, Option<ObjectRecordLocation>)>> {
        self.records.candidate(index).map(|record| {
            record.map(|(handle, record)| {
                let location = match record.storage {
                    ObjectRecordStorage::PersistentMapped { location, .. } => Some(location),
                    ObjectRecordStorage::Volatile { .. } => None,
                };
                (handle, record.header, location)
            })
        })
    }

    /// Requires caller proof that no current slot, reader, view, or recovery
    /// consumer holds this handle. Retired handles permanently fail reads.
    pub(crate) fn discard_unreferenced_record(&mut self, handle: TxRecordHandle) -> Result<bool> {
        let Some(record) = self.records.get(handle) else {
            return Ok(false);
        };
        // A rejected free retains both the charged record and its body. The
        // arena validates the private allocation token before any mutation.
        if let ObjectRecordStorage::Volatile { allocation, .. } = &record.storage {
            self.region.release(*allocation)?;
        }
        let record = self.records.remove(handle).expect("validated live record");
        match &record.storage {
            ObjectRecordStorage::Volatile { payload, .. } => {
                self.owned_payload_bytes -= payload_capacity_bytes(payload);
                self.volatile_encoded_bytes -= record.header.record_len;
                self.volatile_records -= 1;
            }
            ObjectRecordStorage::PersistentMapped { .. } => self.mapped_records -= 1,
        }
        Ok(true)
    }

    fn record(&self, handle: TxRecordHandle) -> Result<&ObjectRecord> {
        self.records
            .get(handle)
            .with_context(|| format!("object heap record is not live: {handle:?}"))
    }

    fn with_record_bytes<T>(
        &self,
        handle: TxRecordHandle,
        f: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        let len = usize::try_from(self.record(handle)?.header.record_len)?;
        self.with_record_range(handle, 0, len, f)
    }

    fn with_record_range<T>(
        &self,
        handle: TxRecordHandle,
        offset: usize,
        len: usize,
        f: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        let record = self.record(handle)?;
        let end = offset
            .checked_add(len)
            .context("object record read range overflow")?;
        ensure!(
            end <= usize::try_from(record.header.record_len)?,
            "object record read range is out of bounds"
        );
        match &record.storage {
            ObjectRecordStorage::Volatile { offset: base, .. } => {
                let _reservation = self.transient.reserve(len)?;
                let start = base
                    .checked_add(offset)
                    .context("object heap read offset overflow")?;
                let bytes = self.region()?.read(start, len)?;
                f(&bytes)
            }
            ObjectRecordStorage::PersistentMapped {
                source,
                data_record_offset,
                record_len,
                ..
            } => {
                let payload_offset = data_record_offset
                    .checked_add(size_of::<TxDataRecordHeader>())
                    .and_then(|start| start.checked_add(offset))
                    .context("mapped persistent object payload offset overflow")?;
                ensure!(
                    end <= usize::try_from(*record_len)?,
                    "mapped persistent object read range is out of bounds"
                );
                if super::version_store::VALIDATED_HOME_READS
                    && let Some(store) = self.home_overlay.0.as_ref()
                {
                    return self.with_validated_home_range(
                        store,
                        record,
                        source,
                        payload_offset,
                        offset..end,
                        f,
                    );
                }
                if let Some(image) = self.uninstalled_image(record) {
                    ensure!(
                        u64::try_from(image.len())? == *record_len,
                        "uninstalled object image length differs from its home"
                    );
                    return f(&image[offset..end]);
                }
                let mut result = None;
                let mut f = Some(f);
                source.with_mapped_slice(payload_offset, len, &mut |bytes| {
                    let f = f.take().context("mapped record callback already used")?;
                    result = Some(f(bytes)?);
                    Ok(())
                })?;
                result.context("mapped persistent object record was not read")
            }
        }
    }

    /// `with_record_range` for a mapped home when reads are validated
    /// (`VALIDATED_HOME_READS`): the newest committed version from the home
    /// version store, or a copy of the home that no chain mutation of its
    /// shard overlapped (`HomeVersionStore::read_current_validated`). `range`
    /// is relative to the record payload, as in `with_record_range`; the home
    /// copy covers only that range.
    fn with_validated_home_range<T>(
        &self,
        store: &super::home_versions::SelectedHomeStore,
        record: &ObjectRecord,
        source: &Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
        payload_offset: usize,
        range: core::ops::Range<usize>,
        f: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        use super::home_versions::CurrentRead;
        use super::version_store::{SelectedVersionStore, VersionStore};
        let ObjectRecordStorage::PersistentMapped {
            data_record_offset,
            record_len,
            ..
        } = &record.storage
        else {
            bail!("validated home read of a record that is not a mapped home");
        };
        let len = range.end - range.start;
        let read = <SelectedVersionStore as VersionStore>::current_read(
            store,
            ObjectId {
                object_index: record.header.object_id,
            },
            u64::try_from(*data_record_offset)?,
            || {
                let mut copy = Vec::with_capacity(len);
                source.with_mapped_slice(payload_offset, len, &mut |bytes| {
                    copy.clear();
                    copy.extend_from_slice(bytes);
                    Ok(())
                })?;
                ensure!(copy.len() == len, "mapped home read returned a short range");
                Ok(copy)
            },
        )?;
        match read {
            CurrentRead::Overlay(image) => {
                ensure!(
                    u64::try_from(image.len())? == *record_len,
                    "in-place object image length differs from its home"
                );
                f(&image[range])
            }
            CurrentRead::Home(copy) => f(&copy),
        }
    }

    pub(crate) fn with_payload_bytes<T>(
        &self,
        handle: TxRecordHandle,
        f: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        let array_length = self.record(handle)?.array_length;
        self.with_record_bytes(handle, |bytes| {
            let payload = bytes
                .get(payload_offset(array_length)..)
                .context("object heap payload is out of bounds")?;
            f(payload)
        })
    }

    fn record_location_from_record(&self, record: &ObjectRecord) -> ObjectRecordLocation {
        match &record.storage {
            ObjectRecordStorage::Volatile { location, .. }
            | ObjectRecordStorage::PersistentMapped { location, .. } => *location,
        }
    }

    fn region(&self) -> Result<&ObjectHeapRegion> {
        Ok(&self.region)
    }

    #[cfg(test)]
    pub(crate) fn record_offset_for_test(&self, handle: TxRecordHandle) -> Result<usize> {
        match &self.record(handle)?.storage {
            ObjectRecordStorage::Volatile { offset, .. } => Ok(*offset),
            ObjectRecordStorage::PersistentMapped { .. } => {
                bail!("persistent mapped object records do not have a volatile heap offset")
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn record_bytes_for_test(&self, handle: TxRecordHandle) -> Result<Vec<u8>> {
        self.record_bytes(handle)
    }

    #[cfg(test)]
    pub(crate) fn record_location_for_test(
        &self,
        handle: TxRecordHandle,
    ) -> Result<ObjectRecordLocation> {
        self.record_location(handle)
    }

    #[cfg(test)]
    pub(crate) fn block_region_block_size_for_test(&self) -> usize {
        BLOCK_SIZE
    }

    #[cfg(test)]
    pub(crate) fn immix_line_size_for_test(&self) -> usize {
        IMMIX_LINE_SIZE
    }

    #[cfg(test)]
    pub(crate) fn line_mark_for_record_for_test(&self, handle: TxRecordHandle) -> Result<bool> {
        let offset = self.record_offset_for_test(handle)?;
        self.region()?.line_mark_for_offset(offset)
    }

    #[cfg(test)]
    pub(crate) fn is_persistent_mapped_for_test(&self, handle: TxRecordHandle) -> Result<bool> {
        Ok(matches!(
            &self.record(handle)?.storage,
            ObjectRecordStorage::PersistentMapped { .. }
        ))
    }
}

#[cfg(test)]
pub(crate) fn reset_decode_record_calls_for_test() {
    DECODE_RECORD_CALLS_FOR_TEST.set(0);
}

#[cfg(test)]
pub(crate) fn decode_record_calls_for_test() -> usize {
    DECODE_RECORD_CALLS_FOR_TEST.get()
}

pub(crate) fn encode_object_record(
    object_id: u64,
    version: u32,
    kind: u16,
    type_layout_id: u32,
    payload: &ObjectPayload,
) -> Result<Vec<u8>> {
    let array_length = match payload {
        ObjectPayload::Array(elements) => {
            Some(u32::try_from(elements.len()).context("array payload length does not fit u32")?)
        }
        _ => None,
    };
    let record_len = logical_record_len(payload, array_length)?;
    let header = TxObjectHeader {
        record_len,
        object_id,
        version,
        kind,
        flags: 0,
        type_layout_id,
    };

    serialize_record(&header, array_length, payload)
}

#[cfg(test)]
pub(crate) fn encode_object_record_for_test(
    object_id: u64,
    version: u32,
    type_layout_id: u32,
    payload: &ObjectPayload,
) -> Result<Vec<u8>> {
    encode_object_record(
        object_id,
        version,
        payload.kind() as u16,
        type_layout_id,
        payload,
    )
}

/// Fixed framing cached only after the retained source's physical/provenance
/// preparation. The caller keeps that immutable source protected for all slots.
#[derive(Debug)]
pub(crate) struct RetainedRecordFrame {
    header: TxObjectHeader,
    array_length: Option<u32>,
    record_start: usize,
}

impl RetainedRecordFrame {
    pub(crate) fn read_bytes(winner: &crate::runtime::vm::RecoveredObjectWinner) -> Result<u64> {
        Ok(match winner.kind {
            kind if kind == ObjectKind::Struct as u16 => size_of::<TxObjectHeader>(),
            kind if kind == ObjectKind::Array as u16 => size_of::<TxArrayHeader>(),
            _ => bail!("retained trace source is not a persistent object"),
        } as u64)
    }

    /// Read only the 32/40-byte frame. No array element, heap record cell, or
    /// whole-payload decode is admitted here. Caller preflights read_bytes.
    pub(crate) fn read(
        winner: &crate::runtime::vm::RecoveredObjectWinner,
        source: &dyn crate::runtime::vm::block_region::MappedRegionSource,
    ) -> Result<Self> {
        let header_len = usize::try_from(Self::read_bytes(winner)?)?;
        ensure!(
            winner.record_len >= header_len as u64,
            "retained record is shorter than its header"
        );
        let expected_offset = usize::try_from(winner.data_block)?
            .checked_mul(BLOCK_SIZE)
            .and_then(|base| base.checked_add(usize::try_from(winner.data_offset).ok()?))
            .context("retained source address overflow")?;
        ensure!(
            usize::try_from(winner.data_offset)? < BLOCK_SIZE
                && expected_offset == winner.data_record_offset,
            "retained record physical address mismatch"
        );
        let record_start = winner
            .data_record_offset
            .checked_add(size_of::<TxDataRecordHeader>())
            .context("retained record offset overflow")?;
        let (header, array_length) = mapped_value(source, record_start, header_len, |bytes| {
            let header = TxObjectHeader::read_from_prefix(bytes)?;
            #[cfg(feature = "transaction-address-offset")]
            ensure!(
                header.flags
                    & (super::direct_address::DIRECT_OBJECT_RECORD_FLAG
                        | super::persist::direct_chain_format::CHAIN_RECORD_FLAG)
                    == (super::direct_address::DIRECT_OBJECT_RECORD_FLAG
                        | super::persist::direct_chain_format::CHAIN_RECORD_FLAG),
                "retained native offset object lacks version-chain metadata"
            );
            ensure!(
                header.object_id == winner.object_id
                    && header.version == winner.version
                    && header.kind == winner.kind
                    && header.type_layout_id == winner.type_layout_id
                    && header.record_len == winner.record_len,
                "retained object header differs from selected committed record"
            );
            let length = if winner.kind == ObjectKind::Array as u16 {
                Some(u32::from_le_bytes(
                    bytes[TxObjectHeader::BYTE_LEN..TxObjectHeader::BYTE_LEN + 4].try_into()?,
                ))
            } else {
                None
            };
            Ok((header, length))
        })?;
        // The common planner checks complete shape arithmetically without
        // reading values. With zero byte budget it cannot invoke this closure.
        trace_record_slot(header, array_length, None, 0, 0, |_| unreachable!())?;
        Ok(Self {
            header,
            array_length,
            record_start,
        })
    }

    /// Region offset of byte 0 of the object record (after the data record
    /// header): where an in-memory E version of the record is based.
    pub(crate) fn record_start(&self) -> usize {
        self.record_start
    }

    pub(crate) fn trace_slot(
        &self,
        source: &dyn crate::runtime::vm::block_region::MappedRegionSource,
        layout: Option<&PersistentTypeLayout>,
        cursor: u64,
        read_budget: u64,
    ) -> Result<PersistentTraceSlot> {
        trace_record_slot(
            self.header,
            self.array_length,
            layout,
            cursor,
            read_budget,
            |offset| {
                let start = self
                    .record_start
                    .checked_add(offset)
                    .context("retained slot offset overflow")?;
                mapped_value(source, start, OBJECT_VALUE_RECORD_LEN, |bytes| {
                    decode_trace_slot(bytes, layout.is_some())
                })
            },
        )
    }
}

fn mapped_value<T>(
    source: &dyn crate::runtime::vm::block_region::MappedRegionSource,
    offset: usize,
    len: usize,
    mut decode: impl FnMut(&[u8]) -> Result<T>,
) -> Result<T> {
    let mut value = None;
    source.with_mapped_slice(offset, len, &mut |bytes| {
        ensure!(
            value.is_none(),
            "retained mapped callback used more than once"
        );
        ensure!(bytes.len() == len, "retained mapped read length mismatch");
        value = Some(decode(bytes)?);
        Ok(())
    })?;
    value.context("retained mapped source did not provide bytes")
}

// Shared cursor/slot planning for live heap and immutable retained sources.
fn trace_record_slot(
    header: TxObjectHeader,
    array_length: Option<u32>,
    layout: Option<&PersistentTypeLayout>,
    cursor: u64,
    read_budget: u64,
    read_slot: impl FnOnce(usize) -> Result<Option<ObjectId>>,
) -> Result<PersistentTraceSlot> {
    let payload_start = payload_offset(array_length);
    let payload_len = usize::try_from(header.record_len)?
        .checked_sub(payload_start)
        .context("persistent trace record is shorter than its header")?;
    ensure!(
        payload_len % OBJECT_VALUE_RECORD_LEN == 0,
        "persistent trace payload length is not a multiple of object ABI size"
    );
    let payload_slots = payload_len / OBJECT_VALUE_RECORD_LEN;
    if let Some(length) = array_length {
        ensure!(
            usize::try_from(length)? == payload_slots,
            "persistent trace array payload length does not match array length"
        );
    }
    let slot_count = match layout {
        Some(PersistentTypeLayout::Struct { fields, .. }) => fields.len(),
        Some(PersistentTypeLayout::Scalar { .. }) => 0,
        Some(PersistentTypeLayout::Array {
            element_size,
            element_kind,
            ..
        }) => {
            if *element_kind == TraceSlotKind::ObjectRef {
                ensure!(
                    usize::try_from(*element_size)? == OBJECT_VALUE_RECORD_LEN,
                    "persistent object-ref array elements must use object value ABI size"
                );
            }
            payload_slots
        }
        None => payload_slots,
    };
    let slot_count = u64::try_from(slot_count)?;
    ensure!(
        cursor <= slot_count,
        "persistent trace cursor is out of bounds"
    );
    let mut result = PersistentTraceSlot {
        child: None,
        inspected_slots: 0,
        bytes_read: 0,
        next_cursor: cursor,
        done: cursor == slot_count,
    };
    if result.done {
        return Ok(result);
    }
    let index = usize::try_from(cursor)?;
    let (offset, kind) = match layout {
        Some(PersistentTypeLayout::Struct { fields, .. }) => {
            let field = &fields[index];
            let offset = usize::try_from(field.field_offset)?;
            let end = offset
                .checked_add(usize::try_from(field.value_size)?)
                .context("persistent struct trace field range overflow")?;
            ensure!(
                end <= payload_len,
                "persistent struct trace field range exceeds payload length"
            );
            if field.kind == TraceSlotKind::ObjectRef {
                ensure!(
                    usize::try_from(field.value_size)? == OBJECT_VALUE_RECORD_LEN,
                    "persistent struct object-ref field must use object value ABI size"
                );
            }
            (offset, field.kind)
        }
        Some(PersistentTypeLayout::Array { element_kind, .. }) => {
            (index * OBJECT_VALUE_RECORD_LEN, *element_kind)
        }
        None => (index * OBJECT_VALUE_RECORD_LEN, TraceSlotKind::ObjectRef),
        Some(PersistentTypeLayout::Scalar { .. }) => unreachable!(),
    };
    if kind == TraceSlotKind::ObjectRef {
        if read_budget < OBJECT_VALUE_RECORD_LEN as u64 {
            return Ok(result);
        }
        let offset = payload_start
            .checked_add(offset)
            .context("persistent trace slot offset overflow")?;
        result.child = read_slot(offset)?;
        result.bytes_read = OBJECT_VALUE_RECORD_LEN as u64;
    }
    result.inspected_slots = 1;
    result.next_cursor = cursor + 1;
    result.done = result.next_cursor == slot_count;
    Ok(result)
}

impl ObjectRecordLocation {
    fn absolute_offset(self) -> Result<usize> {
        let data_block =
            usize::try_from(self.data_block).context("object data block index overflow")?;
        let data_offset =
            usize::try_from(self.data_offset).context("object data offset overflow")?;
        data_block
            .checked_mul(BLOCK_SIZE)
            .and_then(|offset| offset.checked_add(data_offset))
            .context("object record absolute offset overflow")
    }
}

fn payload_values(payload: &ObjectPayload) -> &Vec<ObjectValue> {
    match payload {
        ObjectPayload::Struct(values) | ObjectPayload::Array(values) => values,
    }
}

fn payload_capacity_bytes(payload: &ObjectPayload) -> usize {
    payload_values(payload).capacity() * size_of::<ObjectValue>()
}

fn clone_payload(payload: &ObjectPayload) -> Result<ObjectPayload> {
    let source = payload_values(payload);
    let mut values = Vec::new();
    values.try_reserve_exact(source.len())?;
    ensure!(
        values.capacity() == source.len(),
        "payload allocator exceeded reserved capacity"
    );
    values.extend_from_slice(source);
    #[cfg(test)]
    super::object_value::record_payload_clone_for_test(&values);
    Ok(match payload {
        ObjectPayload::Struct(_) => ObjectPayload::Struct(values),
        ObjectPayload::Array(_) => ObjectPayload::Array(values),
    })
}

fn record_payload_elements(record: &ObjectRecord) -> Result<usize> {
    let bytes = usize::try_from(record.header.record_len)?
        .checked_sub(payload_offset(record.array_length))
        .context("payload length underflow")?;
    ensure!(
        bytes % OBJECT_VALUE_RECORD_LEN == 0,
        "invalid object payload size"
    );
    Ok(bytes / OBJECT_VALUE_RECORD_LEN)
}

pub(crate) fn payload_offset_for_recovery(array_length: Option<u32>) -> usize {
    payload_offset(array_length)
}

fn payload_offset(array_length: Option<u32>) -> usize {
    match array_length {
        Some(_) => size_of::<TxArrayHeader>(),
        None => size_of::<TxObjectHeader>(),
    }
}

fn logical_record_len(payload: &ObjectPayload, array_length: Option<u32>) -> Result<u64> {
    let header_len = payload_offset(array_length);
    let payload_len = match payload {
        ObjectPayload::Struct(fields) | ObjectPayload::Array(fields) => u64::try_from(fields.len())
            .context("object payload field count overflow")?
            .checked_mul(OBJECT_VALUE_RECORD_LEN as u64)
            .context("object payload length overflow")?,
    };
    let header_len = u64::try_from(header_len).context("record header length overflow")?;
    header_len
        .checked_add(payload_len)
        .context("record length overflow")
}

fn decode_record(bytes: &[u8]) -> Result<(TxObjectHeader, Option<u32>, ObjectPayload)> {
    #[cfg(test)]
    DECODE_RECORD_CALLS_FOR_TEST.set(DECODE_RECORD_CALLS_FOR_TEST.get() + 1);

    let (header, array_length) = decode_record_metadata(bytes)?;
    let payload = decode_payload_bytes(header, array_length, bytes)?;
    Ok((header, array_length, payload))
}

fn decode_record_metadata(bytes: &[u8]) -> Result<(TxObjectHeader, Option<u32>)> {
    let header = TxObjectHeader::read_from_prefix(bytes)?;
    let record_len =
        usize::try_from(header.record_len).context("record length does not fit usize")?;
    ensure!(
        record_len == bytes.len(),
        "serialized object record length does not match header"
    );
    let array_length = if header.kind == ObjectKind::Array as u16 {
        ensure!(
            bytes.len() >= size_of::<TxArrayHeader>(),
            "serialized array record is shorter than expected"
        );
        Some(u32::from_le_bytes(
            bytes[TxObjectHeader::BYTE_LEN..TxObjectHeader::BYTE_LEN + size_of::<u32>()]
                .try_into()
                .unwrap(),
        ))
    } else {
        None
    };
    validate_payload_shape(header, array_length, bytes)?;
    Ok((header, array_length))
}

fn validate_payload_shape(
    header: TxObjectHeader,
    array_length: Option<u32>,
    bytes: &[u8],
) -> Result<()> {
    let payload_start = payload_offset(array_length);
    ensure!(
        bytes.len() >= payload_start,
        "serialized object record is shorter than expected"
    );
    let payload_bytes = &bytes[payload_start..];
    match header.kind {
        x if x == ObjectKind::Struct as u16 => {
            ensure!(
                payload_bytes.len() % OBJECT_VALUE_RECORD_LEN == 0,
                "serialized struct payload length is not a multiple of object ABI size"
            );
            Ok(())
        }
        x if x == ObjectKind::Array as u16 => {
            let length =
                usize::try_from(array_length.context("serialized array record is missing length")?)
                    .context("serialized array length does not fit usize")?;
            let expected_len = length
                .checked_mul(OBJECT_VALUE_RECORD_LEN)
                .context("serialized array payload length overflow")?;
            ensure!(
                payload_bytes.len() == expected_len,
                "serialized array payload length does not match array length"
            );
            Ok(())
        }
        x if x == ObjectKind::I31 as u16 => {
            bail!("i31 values are encoded inline, not as object-table records")
        }
        x if x == ObjectKind::Extern as u16 || x == ObjectKind::Func as u16 => {
            bail!("function and external references are durable values, not object-table records")
        }
        _ => bail!(
            "unknown object kind tag in persistent record header: {}",
            header.kind
        ),
    }
}

fn serialize_record(
    header: &TxObjectHeader,
    array_length: Option<u32>,
    payload: &ObjectPayload,
) -> Result<Vec<u8>> {
    let record_len =
        usize::try_from(header.record_len).context("record length does not fit usize")?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(record_len)?;
    ensure!(
        bytes.capacity() == record_len,
        "serialization allocator exceeded reserved capacity"
    );
    bytes.extend_from_slice(&header.as_bytes());
    if let Some(length) = array_length {
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.resize(size_of::<TxArrayHeader>(), 0);
    } else {
        bytes.resize(size_of::<TxObjectHeader>(), 0);
    }
    append_payload_bytes(&mut bytes, payload)?;
    ensure!(
        bytes.len() == record_len,
        "serialized object record length mismatch"
    );
    Ok(bytes)
}

fn append_payload_bytes(bytes: &mut Vec<u8>, payload: &ObjectPayload) -> Result<()> {
    match payload {
        ObjectPayload::Struct(fields) | ObjectPayload::Array(fields) => {
            for field in fields {
                append_object_value_bytes(bytes, field)?;
            }
        }
    }
    Ok(())
}

fn append_object_value_bytes(bytes: &mut Vec<u8>, value: &ObjectValue) -> Result<()> {
    let abi = ObjectValueAbi::from_object_value(value)?;
    let (tag, low, high) = abi.as_parts();
    bytes.extend_from_slice(&tag.to_le_bytes());
    bytes.extend_from_slice(&low.to_le_bytes());
    bytes.extend_from_slice(&high.to_le_bytes());
    Ok(())
}

fn decode_payload_bytes(
    header: TxObjectHeader,
    array_length: Option<u32>,
    bytes: &[u8],
) -> Result<ObjectPayload> {
    let payload_start = payload_offset(array_length);
    ensure!(
        bytes.len() >= payload_start,
        "serialized object record is shorter than expected"
    );
    let payload_bytes = &bytes[payload_start..];
    Ok(match header.kind {
        x if x == ObjectKind::Struct as u16 => {
            ensure!(
                payload_bytes.len() % OBJECT_VALUE_RECORD_LEN == 0,
                "serialized struct payload length is not a multiple of object ABI size"
            );
            ObjectPayload::Struct(decode_object_values(payload_bytes)?)
        }
        x if x == ObjectKind::Array as u16 => {
            let length =
                usize::try_from(array_length.context("serialized array record is missing length")?)
                    .context("serialized array length does not fit usize")?;
            let expected_len = length
                .checked_mul(OBJECT_VALUE_RECORD_LEN)
                .context("serialized array payload length overflow")?;
            ensure!(
                payload_bytes.len() == expected_len,
                "serialized array payload length does not match array length"
            );
            ObjectPayload::Array(decode_object_values(payload_bytes)?)
        }
        x if x == ObjectKind::I31 as u16 => {
            bail!("i31 values are encoded inline, not as object-table records")
        }
        x if x == ObjectKind::Extern as u16 || x == ObjectKind::Func as u16 => {
            bail!("function and external references are durable values, not object-table records")
        }
        _ => bail!(
            "unknown object kind tag in persistent record header: {}",
            header.kind
        ),
    })
}

/// Decode a complete object record (header and payload), as held by a
/// `HomeBody::Bytes` entry of the home version store, into its payload.
pub(crate) fn decode_record_bytes(bytes: &[u8]) -> Result<ObjectPayload> {
    decode_record(bytes).map(|(_, _, payload)| payload)
}

pub(crate) fn decode_payload_bytes_for_recovery(
    header: TxObjectHeader,
    array_length: Option<u32>,
    bytes: &[u8],
) -> Result<ObjectPayload> {
    decode_payload_bytes(header, array_length, bytes)
}

fn decode_object_values(bytes: &[u8]) -> Result<Vec<ObjectValue>> {
    let abi_size = OBJECT_VALUE_RECORD_LEN;
    ensure!(
        bytes.len() % abi_size == 0,
        "serialized object value payload length is not a multiple of object ABI size"
    );
    let elements = bytes.len() / abi_size;
    let mut values = Vec::new();
    values.try_reserve_exact(elements)?;
    ensure!(
        values.capacity() == elements,
        "decode allocator exceeded reserved capacity"
    );
    #[cfg(test)]
    super::object_value::update_object_read_counters_for_test(|c| {
        c.payload_decode_allocations += usize::from(values.capacity() != 0);
        c.payload_decode_capacity_bytes += values.capacity() * size_of::<ObjectValue>();
    });
    for bytes in bytes.chunks_exact(abi_size) {
        values.push(decode_object_value(bytes)?);
        #[cfg(test)]
        super::object_value::update_object_read_counters_for_test(|c| {
            c.payload_decoded_values += 1
        });
    }
    Ok(values)
}

fn decode_trace_slot(bytes: &[u8], strict_ref: bool) -> Result<Option<ObjectId>> {
    if strict_ref {
        decode_object_ref_slot(bytes)
    } else {
        Ok(match decode_object_value(bytes)? {
            ObjectValue::Ref(child) => child,
            _ => None,
        })
    }
}

#[cfg(feature = "transaction-read-cost")]
pub(crate) fn read_cost_decode(bytes: &[u8]) -> Result<u64> {
    match decode_object_value(bytes)? {
        ObjectValue::I64(value) => Ok(value as u64),
        _ => bail!("read-cost table kernel got a non-scalar"),
    }
}

/// Plain numeric slots only. Their validated stored ABI is bit-identical to
/// the live ABI that `ObjectValueAbi::from_object_value` would rebuild from the
/// decoded value, so a reader may return it without that round trip. Every
/// other tag (references, i31, durable identities, unknown) yields `None` and
/// keeps the general decoder with its own validation and errors.
fn decode_object_numeric_abi(bytes: &[u8]) -> Result<Option<ObjectValueAbi>> {
    use super::object_value::{
        OBJECT_VALUE_ABI_TAG_F32, OBJECT_VALUE_ABI_TAG_F64, OBJECT_VALUE_ABI_TAG_I32,
        OBJECT_VALUE_ABI_TAG_I64, OBJECT_VALUE_ABI_TAG_V128,
    };
    ensure!(
        bytes.len() == OBJECT_VALUE_RECORD_LEN,
        "persistent object value slot length mismatch"
    );
    let tag = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    if !matches!(
        tag,
        OBJECT_VALUE_ABI_TAG_I32
            | OBJECT_VALUE_ABI_TAG_I64
            | OBJECT_VALUE_ABI_TAG_F32
            | OBJECT_VALUE_ABI_TAG_F64
            | OBJECT_VALUE_ABI_TAG_V128
    ) {
        return Ok(None);
    }
    let low = u64::from_le_bytes(bytes[4..12].try_into().unwrap());
    let high = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
    Ok(Some(ObjectValueAbi::from_parts(tag, low, high)?))
}

#[cfg(all(test, not(feature = "transaction-address-offset")))]
mod numeric_abi_tests {
    use super::*;
    use crate::runtime::transaction::object_value::{
        OBJECT_VALUE_ABI_TAG_EXTERNREF, OBJECT_VALUE_ABI_TAG_F32, OBJECT_VALUE_ABI_TAG_F64,
        OBJECT_VALUE_ABI_TAG_FUNCREF, OBJECT_VALUE_ABI_TAG_I31, OBJECT_VALUE_ABI_TAG_I32,
        OBJECT_VALUE_ABI_TAG_I64, OBJECT_VALUE_ABI_TAG_REF, OBJECT_VALUE_ABI_TAG_V128,
    };

    fn slot(tag: u32, low: u64, high: u64) -> [u8; 20] {
        let mut bytes = [0; 20];
        bytes[..4].copy_from_slice(&tag.to_le_bytes());
        bytes[4..12].copy_from_slice(&low.to_le_bytes());
        bytes[12..].copy_from_slice(&high.to_le_bytes());
        bytes
    }

    /// The shortcut must equal the decode-then-rebuild round trip it replaces,
    /// and must decline every tag whose live ABI differs from its stored one.
    #[test]
    fn numeric_abi_equals_value_round_trip_and_declines_other_tags() -> Result<()> {
        for (tag, low, high, value) in [
            (OBJECT_VALUE_ABI_TAG_I32, u64::from(u32::MAX), 0, ObjectValue::I32(-1)),
            (OBJECT_VALUE_ABI_TAG_I64, u64::MAX - 6, 0, ObjectValue::I64(-7)),
            (OBJECT_VALUE_ABI_TAG_F32, 0x7fc0_0001, 0, ObjectValue::F32(0x7fc0_0001)),
            (OBJECT_VALUE_ABI_TAG_F64, 1 << 63, 0, ObjectValue::F64(1 << 63)),
            (OBJECT_VALUE_ABI_TAG_V128, 3, u64::MAX, {
                let mut bytes = [0xff; 16];
                bytes[..8].copy_from_slice(&3u64.to_le_bytes());
                ObjectValue::V128(bytes)
            }),
        ] {
            let abi = decode_object_numeric_abi(&slot(tag, low, high))?.expect("numeric tag takes the shortcut");
            assert_eq!(abi, ObjectValueAbi::from_object_value(&value)?);
            assert_eq!(abi.to_object_value()?, value);
        }
        // Non-canonical numeric payloads keep the general decoder's rejection.
        assert!(decode_object_numeric_abi(&slot(OBJECT_VALUE_ABI_TAG_I32, 1 << 32, 0)).is_err());
        assert!(decode_object_numeric_abi(&slot(OBJECT_VALUE_ABI_TAG_I64, 1, 1)).is_err());
        for tag in [
            OBJECT_VALUE_ABI_TAG_REF,
            OBJECT_VALUE_ABI_TAG_FUNCREF,
            OBJECT_VALUE_ABI_TAG_EXTERNREF,
            OBJECT_VALUE_ABI_TAG_I31,
            9,
            u32::MAX,
        ] {
            assert!(decode_object_numeric_abi(&slot(tag, 0, 0))?.is_none());
        }
        assert!(decode_object_numeric_abi(&[0; 19]).is_err());
        Ok(())
    }
}

fn decode_object_value(bytes: &[u8]) -> Result<ObjectValue> {
    ensure!(
        bytes.len() == OBJECT_VALUE_RECORD_LEN,
        "persistent object value slot length mismatch"
    );
    let tag = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    let low = u64::from_le_bytes(bytes[4..12].try_into().unwrap());
    let high = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
    ObjectValueAbi::from_parts(tag, low, high)?.to_object_value()
}

pub(crate) fn trace_object_refs_with_layout(
    layout: &PersistentTypeLayout,
    payload: &[u8],
    out: &mut Vec<ObjectId>,
) -> Result<()> {
    match layout {
        PersistentTypeLayout::Struct { fields, .. } => {
            for field in fields {
                if field.kind != TraceSlotKind::ObjectRef {
                    continue;
                }
                ensure!(
                    field.value_size == OBJECT_VALUE_RECORD_LEN as u32,
                    "persistent struct object-ref field must use object value ABI size"
                );
                let field_offset = usize::try_from(field.field_offset)
                    .context("persistent struct trace field offset does not fit usize")?;
                let bytes = object_ref_slot_bytes(
                    payload,
                    field_offset,
                    "persistent struct trace field range exceeds payload length",
                )?;
                if let Some(object_id) = decode_object_ref_slot(bytes)? {
                    out.push(object_id);
                }
            }
            Ok(())
        }
        PersistentTypeLayout::Array {
            element_size,
            element_kind,
            ..
        } => {
            if *element_kind == TraceSlotKind::Scalar {
                return Ok(());
            }
            let element_size = usize::try_from(*element_size)
                .context("persistent object-ref array element size does not fit usize")?;
            ensure!(
                element_size == OBJECT_VALUE_RECORD_LEN,
                "persistent object-ref array elements must use object value ABI size"
            );
            ensure!(
                payload.len() % element_size == 0,
                "persistent object-ref array payload length is not divisible by element size"
            );
            for element_offset in (0..payload.len()).step_by(element_size) {
                let bytes = object_ref_slot_bytes(
                    payload,
                    element_offset,
                    "persistent object-ref array element range exceeds payload length",
                )?;
                if let Some(object_id) = decode_object_ref_slot(bytes)? {
                    out.push(object_id);
                }
            }
            Ok(())
        }
        PersistentTypeLayout::Scalar { .. } => Ok(()),
    }
}

fn object_ref_slot_bytes<'a>(
    payload: &'a [u8],
    offset: usize,
    err: &'static str,
) -> Result<&'a [u8]> {
    let end = offset
        .checked_add(OBJECT_VALUE_RECORD_LEN)
        .context("persistent object reference trace range overflow")?;
    ensure!(end <= payload.len(), "{}", err);
    Ok(&payload[offset..end])
}

fn decode_object_ref_slot(bytes: &[u8]) -> Result<Option<ObjectId>> {
    ensure!(
        bytes.len() == OBJECT_VALUE_RECORD_LEN,
        "persistent object reference trace slot length mismatch"
    );
    match decode_object_value(bytes)? {
        ObjectValue::Ref(object_id) => Ok(object_id),
        ObjectValue::I31(_) | ObjectValue::FuncRef(_) | ObjectValue::ExternRef(_) => Ok(None),
        _ => bail!(
            "persistent object reference slot is not encoded as a ref, i31, funcref, or externref ABI value"
        ),
    }
}

fn trace_value_kind(value: &ObjectValue) -> TraceValueKind {
    match value {
        ObjectValue::Ref(_) => TraceValueKind::ObjectIdRef,
        ObjectValue::I31(_)
        | ObjectValue::I32(_)
        | ObjectValue::I64(_)
        | ObjectValue::F32(_)
        | ObjectValue::F64(_)
        | ObjectValue::V128(_)
        | ObjectValue::FuncRef(_)
        | ObjectValue::ExternRef(_) => TraceValueKind::Scalar,
    }
}

fn trace_array_element_kind(elements: &[ObjectValue]) -> TraceValueKind {
    if elements
        .iter()
        .any(|element| matches!(element, ObjectValue::Ref(_)))
    {
        TraceValueKind::ObjectIdRef
    } else {
        TraceValueKind::Scalar
    }
}

fn align_up(value: usize, align: usize) -> Result<usize> {
    debug_assert!(align.is_power_of_two());
    let mask = align - 1;
    value
        .checked_add(mask)
        .map(|value| value & !mask)
        .context("object heap alignment overflow")
}

fn required_object_chunk_blocks(bytes_len: usize) -> Result<usize> {
    ensure!(
        bytes_len > 0,
        "object heap cannot allocate an empty record chunk"
    );
    bytes_len
        .checked_add(BLOCK_SIZE - 1)
        .map(|bytes| bytes / BLOCK_SIZE)
        .context("object heap chunk size overflow")
}

fn object_value_offset(values: &[ObjectValue], field_index: usize) -> Result<u32> {
    let offset = values
        .iter()
        .take(field_index)
        .map(logical_object_value_len)
        .sum::<Result<u64>>()?;
    u32::try_from(offset).context("field offset does not fit u32")
}

fn logical_object_value_len(_value: &ObjectValue) -> Result<u64> {
    u64::try_from(OBJECT_VALUE_RECORD_LEN).context("object value record length overflow")
}

#[cfg(test)]
mod tests {
    use super::{
        OBJECT_VALUE_RECORD_LEN, ObjectHeap, ObjectId, ObjectKind, ObjectPayload, ObjectValue,
        TxObjectHeader, encode_object_record, trace_object_refs_with_layout,
    };
    use crate::prelude::*;
    use crate::runtime::transaction::type_layout::{
        PersistentTypeLayout, StructTraceField, TraceSlotKind, TypeLayoutId,
    };
    use crate::runtime::transaction::{DurableExternIdentity, DurableFuncIdentity};
    use crate::runtime::vm::block_region::MappedRegionSource;
    use alloc::string::ToString;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::mem::size_of;
    use std::sync::Mutex;

    #[derive(Debug)]
    struct SlotReadSource {
        bytes: Vec<u8>,
        reads: Mutex<Vec<(usize, usize)>>,
    }

    impl MappedRegionSource for SlotReadSource {
        fn with_mapped_slice(
            &self,
            offset: usize,
            len: usize,
            f: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            ensure!(
                len <= OBJECT_VALUE_RECORD_LEN,
                "unbounded object record read"
            );
            self.reads.lock().unwrap().push((offset, len));
            f(self
                .bytes
                .get(offset..offset + len)
                .context("test source read out of bounds")?)
        }
    }

    fn mapped_slot_heap(record: &[u8]) -> (ObjectHeap, super::TxRecordHandle, Arc<SlotReadSource>) {
        mapped_slot_heap_with_source(record, record)
    }

    // A different source image simulates corruption after trusted admission.
    fn mapped_slot_heap_with_source(
        record: &[u8],
        source_record: &[u8],
    ) -> (ObjectHeap, super::TxRecordHandle, Arc<SlotReadSource>) {
        let header = TxObjectHeader::read_from_prefix(record).unwrap();
        let mut bytes = vec![0; size_of::<crate::runtime::vm::TxDataRecordHeader>()];
        bytes.extend_from_slice(source_record);
        let source = Arc::new(SlotReadSource {
            bytes,
            reads: Mutex::new(Vec::new()),
        });
        let mut heap = ObjectHeap::default();
        let winner = crate::runtime::vm::RecoveredObjectWinner {
            object_id: header.object_id,
            version: header.version,
            kind: header.kind,
            type_layout_id: header.type_layout_id,
            data_block: 1,
            data_offset: 0,
            data_record_offset: 0,
            record_len: record.len() as u64,
        };
        let handle = heap
            .install_mapped_persistent_record(&winner, source.clone(), record)
            .unwrap();
        (heap, handle, source)
    }

    #[test]
    fn bounded_trace_mapped_array_reads_only_selected_slots() {
        let values = (0..4096)
            .map(|index| {
                ObjectValue::Ref((index % 3 != 0).then_some(ObjectId {
                    object_index: index % 7,
                }))
            })
            .collect::<Vec<_>>();
        let layout = PersistentTypeLayout::Array {
            id: TypeLayoutId::new(100).unwrap(),
            fingerprint: 100,
            element_size: 20,
            element_kind: TraceSlotKind::ObjectRef,
        };
        let record = encode_object_record(
            7,
            1,
            ObjectKind::Array as u16,
            100,
            &ObjectPayload::Array(values),
        )
        .unwrap();
        let (heap, handle, source) = mapped_slot_heap(&record);
        let payload_start = super::payload_offset(Some(4096));
        let mut expected = Vec::new();
        trace_object_refs_with_layout(&layout, &record[payload_start..], &mut expected).unwrap();
        super::reset_decode_record_calls_for_test();
        let stalled = heap.trace_slot(handle, Some(&layout), 2048, 19).unwrap();
        assert_eq!(
            (
                stalled.inspected_slots,
                stalled.bytes_read,
                stalled.next_cursor
            ),
            (0, 0, 2048)
        );
        assert!(source.reads.lock().unwrap().is_empty());
        let step = heap.trace_slot(handle, Some(&layout), 2048, 20).unwrap();
        assert_eq!(step.bytes_read, 20);
        assert_eq!(
            *source.reads.lock().unwrap(),
            vec![(
                size_of::<crate::runtime::vm::TxDataRecordHeader>() + payload_start + 2048 * 20,
                20,
            )]
        );
        source.reads.lock().unwrap().clear();
        let mut actual = Vec::new();
        for cursor in 0..4096 {
            let step = heap.trace_slot(handle, Some(&layout), cursor, 20).unwrap();
            assert_eq!(
                (step.inspected_slots, step.bytes_read, step.next_cursor),
                (1, 20, cursor + 1)
            );
            assert_eq!(step.done, cursor == 4095);
            actual.extend(step.child);
        }
        assert_eq!(actual, expected);
        assert_eq!(source.reads.lock().unwrap().len(), 4096);
        assert_eq!(super::decode_record_calls_for_test(), 0);
        let end = heap.trace_slot(handle, Some(&layout), 4096, 0).unwrap();
        assert!(end.done);
        assert_eq!(source.reads.lock().unwrap().len(), 4096);
    }

    #[test]
    fn bounded_trace_mapped_rejects_bad_ref_encoding() {
        let layout = layout_test_struct(vec![object_ref_slot(0)]);
        for (offset, corrupt) in [
            (0, u32::MAX.to_le_bytes().to_vec()),
            (12, 1u64.to_le_bytes().to_vec()),
        ] {
            let mut record = encode_object_record(
                7,
                1,
                ObjectKind::Struct as u16,
                99,
                &ObjectPayload::Struct(vec![ObjectValue::Ref(None)]),
            )
            .unwrap();
            let admitted = record.clone();
            let start = super::payload_offset(None) + offset;
            record[start..start + corrupt.len()].copy_from_slice(&corrupt);
            let (heap, handle, source) = mapped_slot_heap_with_source(&admitted, &record);
            assert!(heap.trace_slot(handle, Some(&layout), 0, 20).is_err());
            assert_eq!(source.reads.lock().unwrap().len(), 1);
            assert!(heap.trace_slot(handle, None, 0, 20).is_err());
        }
    }

    #[test]
    fn bounded_trace_rejects_bad_record_shape_without_payload_reads() {
        let record = encode_object_record(
            7,
            1,
            ObjectKind::Array as u16,
            2,
            &ObjectPayload::Array(vec![ObjectValue::Ref(None)]),
        )
        .unwrap();
        let (mut heap, handle, source) = mapped_slot_heap(&record);
        heap.records.get_mut(handle).unwrap().array_length = Some(2);
        assert!(heap.trace_slot(handle, None, 0, 20).is_err());
        heap.records.get_mut(handle).unwrap().array_length = Some(1);
        heap.records.get_mut(handle).unwrap().header.record_len -= 1;
        assert!(heap.trace_slot(handle, None, 0, 20).is_err());
        heap.records.get_mut(handle).unwrap().header.record_len = 0;
        assert!(heap.trace_slot(handle, None, 0, 20).is_err());
        assert!(source.reads.lock().unwrap().is_empty());
    }

    fn layout_test_struct(fields: Vec<StructTraceField>) -> PersistentTypeLayout {
        PersistentTypeLayout::Struct {
            id: TypeLayoutId::new(99).unwrap(),
            fingerprint: 0x5354_5255_4354_0099,
            body_size: 0,
            fields,
        }
    }

    fn object_ref_slot(offset: u32) -> StructTraceField {
        StructTraceField {
            field_index: offset / u32::try_from(OBJECT_VALUE_RECORD_LEN).unwrap(),
            field_offset: offset,
            value_size: OBJECT_VALUE_RECORD_LEN as u32,
            kind: TraceSlotKind::ObjectRef,
        }
    }

    fn scalar_slot(offset: u32) -> StructTraceField {
        StructTraceField {
            field_index: offset / u32::try_from(OBJECT_VALUE_RECORD_LEN).unwrap(),
            field_offset: offset,
            value_size: 8,
            kind: TraceSlotKind::Scalar,
        }
    }

    fn encode_payload(values: &[ObjectValue]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for value in values {
            super::append_object_value_bytes(&mut bytes, value).unwrap();
        }
        bytes
    }

    fn durable_func_identity(layout_id: u32) -> DurableFuncIdentity {
        DurableFuncIdentity {
            module_fingerprint: 0x10_20_30_40_50_60_70_80,
            function_index: 7,
            type_layout_id: TypeLayoutId::new(layout_id).unwrap(),
        }
    }

    fn durable_extern_identity(layout_id: u32) -> DurableExternIdentity {
        DurableExternIdentity {
            namespace: 9,
            handle: 0xab_cd_ef,
            type_layout_id: TypeLayoutId::new(layout_id).unwrap(),
        }
    }

    #[test]
    fn object_record_header_uses_type_layout_id() {
        let record = encode_object_record(
            7,
            11,
            ObjectKind::Struct as u16,
            23,
            &ObjectPayload::Struct(vec![]),
        )
        .unwrap();
        let header = TxObjectHeader::read_from_prefix(record.as_slice()).unwrap();

        assert_eq!(header.type_layout_id, 23);
    }

    #[test]
    fn durable_func_value_round_trips_inside_struct_payload() {
        let value = ObjectValue::FuncRef(durable_func_identity(5));
        let record = encode_object_record(
            7,
            1,
            ObjectKind::Struct as u16,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            &ObjectPayload::Struct(vec![value.clone()]),
        )
        .unwrap();

        let mut heap = ObjectHeap::default();
        let handle = heap.install_record_bytes(&record).unwrap();

        assert_eq!(
            heap.payload(handle).unwrap(),
            ObjectPayload::Struct(vec![value])
        );
    }

    #[test]
    fn durable_extern_value_round_trips_inside_struct_payload() {
        let value = ObjectValue::ExternRef(durable_extern_identity(6));
        let record = encode_object_record(
            8,
            1,
            ObjectKind::Struct as u16,
            TypeLayoutId::DEFAULT_STRUCT.get(),
            &ObjectPayload::Struct(vec![value.clone()]),
        )
        .unwrap();

        let mut heap = ObjectHeap::default();
        let handle = heap.install_record_bytes(&record).unwrap();

        assert_eq!(
            heap.payload(handle).unwrap(),
            ObjectPayload::Struct(vec![value])
        );
    }

    #[test]
    fn trace_object_refs_with_layout_struct_finds_object_refs() {
        let layout = layout_test_struct(vec![
            scalar_slot(0),
            object_ref_slot(OBJECT_VALUE_RECORD_LEN as u32),
            scalar_slot((OBJECT_VALUE_RECORD_LEN * 2) as u32),
            object_ref_slot((OBJECT_VALUE_RECORD_LEN * 3) as u32),
        ]);
        let payload = encode_payload(&[
            ObjectValue::I32(7),
            ObjectValue::Ref(Some(ObjectId { object_index: 11 })),
            ObjectValue::V128([0; 16]),
            ObjectValue::Ref(Some(ObjectId { object_index: 12 })),
        ]);

        let mut out = Vec::new();
        trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap();

        assert_eq!(
            out,
            vec![ObjectId { object_index: 11 }, ObjectId { object_index: 12 }]
        );
    }

    #[test]
    fn trace_object_refs_with_layout_struct_ignores_scalar_slots() {
        let layout = layout_test_struct(vec![
            scalar_slot(0),
            object_ref_slot(OBJECT_VALUE_RECORD_LEN as u32),
        ]);
        let payload = encode_payload(&[
            ObjectValue::Ref(Some(ObjectId { object_index: 1 })),
            ObjectValue::Ref(Some(ObjectId { object_index: 2 })),
        ]);

        let mut out = Vec::new();
        trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap();

        assert_eq!(out, vec![ObjectId { object_index: 2 }]);
    }

    #[test]
    fn trace_object_refs_with_layout_array_finds_object_refs() {
        let layout = PersistentTypeLayout::Array {
            id: TypeLayoutId::new(100).unwrap(),
            fingerprint: 0x4152_5241_5900_0100,
            element_size: OBJECT_VALUE_RECORD_LEN as u32,
            element_kind: TraceSlotKind::ObjectRef,
        };
        let payload = encode_payload(&[
            ObjectValue::Ref(None),
            ObjectValue::Ref(Some(ObjectId { object_index: 21 })),
            ObjectValue::Ref(Some(ObjectId { object_index: 22 })),
        ]);

        let mut out = Vec::new();
        trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap();

        assert_eq!(
            out,
            vec![ObjectId { object_index: 21 }, ObjectId { object_index: 22 }]
        );
    }

    #[test]
    fn trace_object_refs_with_layout_ref_slot_ignores_inline_i31_leaf() {
        let layout = layout_test_struct(vec![
            object_ref_slot(0),
            object_ref_slot(OBJECT_VALUE_RECORD_LEN as u32),
        ]);
        let payload = encode_payload(&[
            ObjectValue::I31(7),
            ObjectValue::Ref(Some(ObjectId { object_index: 12 })),
        ]);

        let mut out = Vec::new();
        trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap();

        assert_eq!(out, vec![ObjectId { object_index: 12 }]);
    }

    #[test]
    fn trace_object_refs_with_layout_ref_slot_ignores_inline_func_and_extern_leaves() {
        let layout = PersistentTypeLayout::Array {
            id: TypeLayoutId::new(103).unwrap(),
            fingerprint: 0x4152_5241_5900_0103,
            element_size: OBJECT_VALUE_RECORD_LEN as u32,
            element_kind: TraceSlotKind::ObjectRef,
        };
        let payload = encode_payload(&[
            ObjectValue::FuncRef(durable_func_identity(5)),
            ObjectValue::ExternRef(durable_extern_identity(6)),
            ObjectValue::Ref(Some(ObjectId { object_index: 12 })),
        ]);

        let mut out = Vec::new();
        trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap();

        assert_eq!(out, vec![ObjectId { object_index: 12 }]);
    }

    #[test]
    fn trace_object_refs_with_layout_rejects_bad_struct_field_offset() {
        let layout = layout_test_struct(vec![object_ref_slot(1)]);
        let payload = encode_payload(&[ObjectValue::Ref(Some(ObjectId { object_index: 11 }))]);
        let mut out = Vec::new();

        let err = trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap_err();

        assert!(
            err.to_string()
                .contains("persistent struct trace field range exceeds payload length")
        );
    }

    #[test]
    fn trace_object_refs_with_layout_rejects_bad_array_payload_length() {
        let layout = PersistentTypeLayout::Array {
            id: TypeLayoutId::new(101).unwrap(),
            fingerprint: 0x4152_5241_5900_0101,
            element_size: OBJECT_VALUE_RECORD_LEN as u32,
            element_kind: TraceSlotKind::ObjectRef,
        };
        let mut payload = encode_payload(&[ObjectValue::Ref(Some(ObjectId { object_index: 21 }))]);
        payload.push(0);
        let mut out = Vec::new();

        let err = trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap_err();

        assert!(err.to_string().contains(
            "persistent object-ref array payload length is not divisible by element size"
        ));
    }

    #[test]
    fn trace_object_refs_with_layout_rejects_non_abi_sized_struct_ref_field() {
        let layout = layout_test_struct(vec![StructTraceField {
            field_index: 0,
            field_offset: 0,
            value_size: 8,
            kind: TraceSlotKind::ObjectRef,
        }]);
        let payload = encode_payload(&[ObjectValue::Ref(Some(ObjectId { object_index: 11 }))]);
        let mut out = Vec::new();

        let err = trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap_err();

        assert!(
            err.to_string()
                .contains("persistent struct object-ref field must use object value ABI size")
        );
    }

    #[test]
    fn trace_object_refs_with_layout_rejects_non_abi_sized_array_elements() {
        let layout = PersistentTypeLayout::Array {
            id: TypeLayoutId::new(102).unwrap(),
            fingerprint: 0x4152_5241_5900_0102,
            element_size: 8,
            element_kind: TraceSlotKind::ObjectRef,
        };
        let payload = encode_payload(&[ObjectValue::Ref(Some(ObjectId { object_index: 21 }))]);
        let mut out = Vec::new();

        let err = trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap_err();

        assert!(
            err.to_string()
                .contains("persistent object-ref array elements must use object value ABI size")
        );
    }

    #[test]
    fn trace_object_refs_with_layout_rejects_non_ref_abi_tag() {
        let layout = layout_test_struct(vec![StructTraceField {
            field_index: 0,
            field_offset: 0,
            value_size: OBJECT_VALUE_RECORD_LEN as u32,
            kind: TraceSlotKind::ObjectRef,
        }]);
        let payload = encode_payload(&[ObjectValue::I32(7)]);
        let mut out = Vec::new();

        let err = trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap_err();

        assert!(
            err.to_string().contains(
                "persistent object reference slot is not encoded as a ref, i31, funcref, or externref ABI value"
            )
        );
    }

    #[test]
    fn trace_object_refs_with_layout_rejects_noncanonical_ref_abi_payload() {
        let layout = layout_test_struct(vec![StructTraceField {
            field_index: 0,
            field_offset: 0,
            value_size: OBJECT_VALUE_RECORD_LEN as u32,
            kind: TraceSlotKind::ObjectRef,
        }]);
        let mut payload = encode_payload(&[ObjectValue::Ref(Some(ObjectId { object_index: 11 }))]);
        payload[12..20].copy_from_slice(&1u64.to_le_bytes());
        let mut out = Vec::new();

        let err = trace_object_refs_with_layout(&layout, &payload, &mut out).unwrap_err();

        assert!(
            err.to_string()
                .contains("non-canonical ref object value ABI payload")
        );
    }
}

#[cfg(test)]
#[path = "object_heap/projection_tests.rs"]
mod projection_tests;

#[cfg(test)]
#[path = "object_heap/volatile_gc_tests.rs"]
mod volatile_gc_tests;
