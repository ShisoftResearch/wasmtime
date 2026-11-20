use super::object_value::{ObjectRead, ObjectReadResult};
use crate::prelude::*;
use crate::runtime::store::InstanceId;
use crate::runtime::vm::block_region::{BLOCK_SIZE, MappedRegionSource};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::{Bound, Index, IndexMut};
use core::sync::atomic::{AtomicU64, Ordering};
use std::path::Path;

use super::object_value::{
    FIRST_TRANSACTION_OBJECT_REF_HANDLE, TRANSACTION_OBJECT_REF_HANDLE_STEP,
    VOLATILE_GC_REF_PROMOTION_UNIMPLEMENTED, object_kind_from_u16,
};
use super::type_layout::{
    PersistentTypeKind, PersistentTypeLayout, TraceSlotKind, TypeLayoutId, TypeLayoutRegistry,
};
use super::wasmtime_layout::PERSISTENT_OBJECT_ABI_SLOT_SIZE;
use super::wasmtime_layout::{
    WasmtimePersistentFieldLayout, persistent_layout_for_wasmtime_struct_type,
    validate_wasmtime_array_element_layout, validate_wasmtime_struct_field_layouts,
    wasmtime_array_layout_fingerprint, wasmtime_array_layout_from_element_layout,
    wasmtime_struct_layout_fingerprint, wasmtime_type_layout_namespace,
};
use super::{
    DanglingObjectRef, DanglingObjectRefKind, GranuleId, OBJECT_VALUE_ABI_LIVE_REF_KIND_GC,
    OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT, ObjectId, ObjectKind, ObjectPayload,
    ObjectValue, PersistentMarkSweepReport, PersistentObjectDirectoryEntry,
    PersistentObjectMarkReport, PersistentObjectMarker, PersistentObjectRecordLocation,
    PersistentObjectRecordSource, PersistentObjectRefRaw, PersistentRecoveryGcReport,
    PersistentRootError, PersistentRootErrorKind, PersistentVolatileSweepReport,
    TransactionObjectRefRaw, TransactionRegionRuntime, TxObjectHeader, object_gc, object_heap,
    persist,
};
use wasmtime_environ::VMSharedTypeIndex;

pub(crate) use super::object_heap::PersistentTraceSlot;
mod chunk_cleanup;
mod record_cleanup;
pub(crate) use chunk_cleanup::MappedChunkScope;
#[cfg(test)]
mod chunk_cleanup_tests;

#[cfg(test)]
use super::wasmtime_layout::wasmtime_struct_field_layouts_from_values;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ObjectTableSlot {
    pub(crate) kind: ObjectKind,
    pub(crate) version: u64,
    pub(crate) type_layout_id: u32,
    pub(crate) runtime_type_index: Option<VMSharedTypeIndex>,
    pub(crate) persistent: bool,
    /// This volatile object has escaped a transaction-local workspace into
    /// the shared transactional heap. Its `ObjectId` and concurrency granule
    /// are stable if the same object is later published persistently.
    pub(crate) workspace_shared: bool,
    pub(crate) current_record: object_heap::TxRecordHandle,
    /// Process-local quiescent bridge traversal mark; never serialized.
    gc_visit_epoch: u64,
    gc_scanned_epoch: u64,
}

#[cfg(feature = "transaction-gc-offset-moving")]
#[derive(Debug)]
pub(crate) struct PreparedDirectMoveObjects {
    owner: u64,
    moved: Vec<(ObjectId, Option<ObjectTableSlot>)>,
    current: BTreeSet<object_heap::TxRecordHandle>,
}

/// Sparse materialization with a separate logical allocation high-water mark.
/// Missing and cleared IDs consume no entries. The allocation frontier includes
/// those IDs and never regresses when resident metadata is removed.
#[derive(Debug, Default)]
pub(crate) struct ObjectTableSlots {
    entries: BTreeMap<usize, Option<ObjectTableSlot>>,
    high_water: usize,
}

impl ObjectTableSlots {
    pub(crate) fn len(&self) -> usize {
        self.high_water
    }
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.high_water = 0;
    }
    fn resize_with(&mut self, len: usize, _empty: impl FnMut() -> Option<ObjectTableSlot>) {
        assert!(len >= self.high_water);
        self.high_water = len;
    }
    fn resize(&mut self, len: usize, empty: Option<ObjectTableSlot>) {
        assert!(empty.is_none());
        self.resize_with(len, || None);
    }
    fn get(&self, index: usize) -> Option<&Option<ObjectTableSlot>> {
        (index < self.high_water).then(|| self.entries.get(&index).unwrap_or(&None))
    }
    fn indexed(&self) -> impl Iterator<Item = (usize, &Option<ObjectTableSlot>)> {
        self.entries.iter().map(|(&index, slot)| (index, slot))
    }
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut Option<ObjectTableSlot>> {
        self.entries.values_mut()
    }
}

impl Index<usize> for ObjectTableSlots {
    type Output = Option<ObjectTableSlot>;
    fn index(&self, index: usize) -> &Self::Output {
        self.get(index)
            .expect("object slot index exceeds high water")
    }
}
impl IndexMut<usize> for ObjectTableSlots {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        assert!(index < self.high_water);
        #[cfg(all(test, target_os = "linux"))]
        let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
        self.entries.entry(index).or_insert(None)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ObjectSlotCursor {
    pub(crate) after: Option<ObjectId>,
    pub(crate) done: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ObjectSlotCleanup {
    pub(crate) inspected: usize,
    /// At most the supplied work budget; not a heap-wide dead-ID set.
    pub(crate) removed: Vec<ObjectId>,
    pub(crate) done: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ObsoleteRecordCleanup {
    pub(crate) work: usize,
    pub(crate) discarded: usize,
    pub(crate) referenced: usize,
    pub(crate) done: bool,
}

/// One committed persistent object overwritten in place (Undo/Redo logging).
#[derive(Clone, Debug)]
pub(crate) struct ObjectHomeUpdate {
    pub(crate) object_id: ObjectId,
    /// Packed object granule id, as in the home's publication entry.
    pub(crate) logical_id: u64,
    /// `PackedGranuleDomain` of the object (TStruct or TArray).
    pub(crate) kind: u16,
    pub(crate) type_layout_id: u32,
    /// Version of the home record; never changes after the first commit.
    pub(crate) home_version: u32,
    /// Byte offset of the home's data record header in the mapped region.
    pub(crate) data_record_offset: u64,
    /// Current object record bytes (the undo image).
    pub(crate) before: Vec<u8>,
    /// New object record bytes (the redo image and the home's new contents).
    pub(crate) after: Vec<u8>,
}

#[derive(Clone, Debug)]
pub(crate) struct InstalledPersistentObjectPublication {
    pub(crate) object_id: ObjectId,
    pub(crate) directory_entry: PersistentObjectDirectoryEntry,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct WasmtimeTypeLayoutKey {
    namespace: u32,
    type_index: u32,
    kind: PersistentTypeKind,
    fingerprint: u64,
}

#[derive(Debug)]
pub(crate) struct ObjectTable {
    pub(crate) slots: ObjectTableSlots,
    pub(crate) free_list: Vec<ObjectId>,
    pub(crate) transaction_ref_handles_to_objects: BTreeMap<u32, ObjectId>,
    pub(crate) objects_to_transaction_ref_handles: BTreeMap<ObjectId, u32>,
    pub(crate) reserved_transaction_ref_handles: BTreeSet<u32>,
    retired_transaction_ref_ranges: BTreeMap<u32, u32>,
    pub(crate) next_transaction_ref_handle: u32,
    // Process-local live transaction-reference bridge. Persistent object
    // records use ObjectId and must not call this helper.
    pub(crate) live_bridge_gc_refs_to_objects: BTreeMap<u32, ObjectId>,
    pub(crate) object_to_live_bridge_gc_ref: BTreeMap<ObjectId, u32>,
    pub(crate) type_layouts: TypeLayoutRegistry,
    pub(crate) wasmtime_type_layout_ids: BTreeMap<WasmtimeTypeLayoutKey, TypeLayoutId>,
    pub(crate) next_dynamic_type_layout_id: Option<u32>,
    pub(crate) checked_module_layouts: BTreeMap<VMSharedTypeIndex, TypeLayoutId>,
    pub(crate) checked_module_type_indices: BTreeMap<(u32, u32), TypeLayoutId>,
    pub(crate) next_version: u64,
    pub(crate) next_record_version: u32,
    pub(crate) live_count: usize,
    pub(crate) heap: object_heap::ObjectHeap,
    shared_region_runtime: Option<TransactionRegionRuntime>,
    // Process-local only: disambiguates volatile ObjectIds between stores that
    // share concurrency authority. Persistent objects retain their global ID.
    volatile_granule_domain: u64,
    next_gc_visit_epoch: u64,
    pending_gc_visits: usize,
}

static NEXT_VOLATILE_GRANULE_DOMAIN: AtomicU64 = AtomicU64::new(1);

impl Default for ObjectTable {
    fn default() -> Self {
        let mut table = Self {
            slots: ObjectTableSlots::default(),
            free_list: Vec::new(),
            transaction_ref_handles_to_objects: BTreeMap::new(),
            objects_to_transaction_ref_handles: BTreeMap::new(),
            reserved_transaction_ref_handles: BTreeSet::new(),
            retired_transaction_ref_ranges: BTreeMap::new(),
            next_transaction_ref_handle: FIRST_TRANSACTION_OBJECT_REF_HANDLE,
            live_bridge_gc_refs_to_objects: BTreeMap::new(),
            object_to_live_bridge_gc_ref: BTreeMap::new(),
            type_layouts: TypeLayoutRegistry::default(),
            wasmtime_type_layout_ids: BTreeMap::new(),
            next_dynamic_type_layout_id: Some(TypeLayoutId::BUILTIN_FUNC.get() + 1),
            checked_module_layouts: BTreeMap::new(),
            checked_module_type_indices: BTreeMap::new(),
            next_version: 0,
            next_record_version: 0,
            live_count: 0,
            heap: object_heap::ObjectHeap::default(),
            shared_region_runtime: None,
            volatile_granule_domain: NEXT_VOLATILE_GRANULE_DOMAIN.fetch_add(1, Ordering::Relaxed),
            next_gc_visit_epoch: 0,
            pending_gc_visits: 0,
        };
        assert_ne!(
            table.volatile_granule_domain, 0,
            "volatile object granule domain overflow"
        );
        for layout in builtin_type_layouts() {
            table
                .register_type_layout(layout)
                .expect("built-in type layouts must register");
        }
        table
    }
}

impl ObjectTable {
    pub(crate) fn collect_volatile_objects(
        &mut self,
        roots: impl IntoIterator<Item = ObjectId>,
    ) -> Result<super::TransactionGcReport> {
        let mut pending = roots.into_iter().collect::<Vec<_>>();
        pending.extend(self.persistent_object_ids()?);
        pending.extend(self.live_bridge_gc_refs_to_objects.values().copied());
        let mut reachable = BTreeSet::new();
        while let Some(object) = pending.pop() {
            if !reachable.insert(object) {
                continue;
            }
            self.refresh_persistent_object_from_shared_directory(object)?;
            pending.extend(self.trace_object_ids(object)?);
        }
        let garbage = self
            .slots
            .indexed()
            .filter_map(|(index, slot)| {
                let slot = slot.as_ref()?;
                let object = ObjectId {
                    object_index: index as u64,
                };
                (!slot.persistent && !reachable.contains(&object)).then_some(object)
            })
            .collect::<Vec<_>>();
        let old_records = self.heap.record_count();
        // Retire unreachable aliases before any fallible free. If an arena
        // rejects a later span, surviving slots still reference the same live
        // cells and failed records remain charged for a future collection.
        for object in &garbage {
            self.clear_live_slot_for_volatile_gc(*object)?;
        }
        self.rebuild_free_list_holes()?;
        let unused = core::mem::take(&mut self.reserved_transaction_ref_handles);
        for handle in unused {
            self.retire_transaction_ref_handle(handle);
        }
        let mut cursor = 0;
        while let Some(candidate) = self.heap.record_candidate(cursor) {
            if let Some((handle, header, _)) = candidate {
                let current = self
                    .live_slot(ObjectId {
                        object_index: header.object_id,
                    })
                    .is_ok_and(|slot| slot.current_record == handle);
                if !current {
                    self.heap.discard_unreferenced_record(handle)?;
                }
            }
            cursor += 1;
        }
        self.heap.release_empty_volatile_arena()?;
        Ok(super::TransactionGcReport {
            deferred: false,
            live_objects: self.live_count,
            reclaimed_objects: garbage.len(),
            retained_records: self.heap.record_count(),
            reclaimed_records: old_records - self.heap.record_count(),
            volatile_record_bytes: self.heap.volatile_record_bytes(),
            volatile_capacity_bytes: self.heap.volatile_capacity_bytes(),
            retired_handle_ranges: self.retired_transaction_ref_ranges.len(),
        })
    }

    fn ensure_transaction_ref_handle_not_reserved_for_gc_ref(&self, gc_ref: u32) -> Result<()> {
        ensure!(
            !self.transaction_ref_handle_is_reserved(gc_ref),
            "transactional object GC ref collides with reserved transaction object handle"
        );
        Ok(())
    }

    fn transaction_ref_handle_is_reserved(&self, handle: u32) -> bool {
        self.reserved_transaction_ref_handles.contains(&handle)
            || (handle & 1 == 0
                && self
                    .retired_transaction_ref_ranges
                    .range(..=handle)
                    .next_back()
                    .is_some_and(|(_, end)| handle <= *end))
    }

    fn retire_transaction_ref_handle(&mut self, handle: u32) {
        if handle & 1 != 0 {
            self.reserved_transaction_ref_handles.insert(handle);
            return;
        }
        let mut start = handle;
        let mut end = handle;
        if let Some((&previous_start, &previous_end)) = self
            .retired_transaction_ref_ranges
            .range(..=handle)
            .next_back()
        {
            if handle <= previous_end {
                return;
            }
            if previous_end.checked_add(TRANSACTION_OBJECT_REF_HANDLE_STEP) == Some(handle) {
                start = previous_start;
                self.retired_transaction_ref_ranges.remove(&previous_start);
            }
        }
        if let Some(next) = handle.checked_add(TRANSACTION_OBJECT_REF_HANDLE_STEP) {
            if let Some(next_end) = self.retired_transaction_ref_ranges.remove(&next) {
                end = next_end;
            }
        }
        self.retired_transaction_ref_ranges.insert(start, end);
    }

    pub(crate) fn is_raw_i31_ref(raw_ref: u64) -> bool {
        raw_ref <= u64::from(u32::MAX) && (raw_ref & 1) == 1
    }

    pub(crate) fn decode_raw_i31_ref(raw_ref: u64) -> Result<i32> {
        ensure!(
            Self::is_raw_i31_ref(raw_ref),
            "raw ref is not an i31 immediate"
        );
        Ok((raw_ref as u32 as i32) >> 1)
    }

    pub(crate) fn encode_raw_i31_ref(value: i32) -> u64 {
        u64::from(((value as u32) << 1) | 1)
    }

    pub(crate) fn install_recovered_type_layouts(
        &mut self,
        recovered_type_layouts: &TypeLayoutRegistry,
    ) -> Result<()> {
        self.type_layouts = TypeLayoutRegistry::default();
        self.wasmtime_type_layout_ids.clear();
        self.next_dynamic_type_layout_id = Some(TypeLayoutId::BUILTIN_FUNC.get() + 1);
        for layout in builtin_type_layouts() {
            self.register_type_layout(layout)?;
        }
        self.merge_recovered_type_layouts(recovered_type_layouts)
    }

    pub(crate) fn merge_recovered_type_layouts(
        &mut self,
        recovered_type_layouts: &TypeLayoutRegistry,
    ) -> Result<()> {
        for layout in recovered_type_layouts.iter().cloned() {
            if is_builtin_type_layout_id(layout.id()) {
                continue;
            }
            self.register_type_layout(layout)?;
        }
        Ok(())
    }

    pub(crate) fn persistent_type_layout_id_for_wasmtime_key(
        &mut self,
        namespace: u32,
        type_index: u32,
        kind: PersistentTypeKind,
        fingerprint: u64,
    ) -> Result<TypeLayoutId> {
        let key = WasmtimeTypeLayoutKey {
            namespace,
            type_index,
            kind,
            fingerprint,
        };
        if !self.checked_module_layouts.is_empty() {
            let id = self
                .checked_module_type_indices
                .get(&(namespace, type_index))
                .copied()
                .context("persistent type is outside the checked module")?;
            let layout = self.require_type_layout(id)?;
            ensure!(
                layout.kind() == kind && layout.fingerprint() == fingerprint,
                "checked module persistent type layout mismatch"
            );
            return Ok(id);
        }
        if let Some(id) = self.wasmtime_type_layout_ids.get(&key).copied() {
            return Ok(id);
        }

        if let Some(id) = self
            .type_layouts
            .ids_for_fingerprint(fingerprint)
            .find(|id| {
                self.type_layouts
                    .get(*id)
                    .is_some_and(|layout| layout.kind() == kind)
            })
        {
            self.wasmtime_type_layout_ids.insert(key, id);
            return Ok(id);
        }

        let id = self.allocate_dynamic_type_layout_id()?;
        self.wasmtime_type_layout_ids.insert(key, id);
        Ok(id)
    }

    fn checked_struct_field_layouts(
        &self,
        mut fields: Vec<WasmtimePersistentFieldLayout>,
    ) -> Result<Vec<WasmtimePersistentFieldLayout>> {
        if !self.checked_module_layouts.is_empty() {
            for field in &mut fields {
                field.field_offset = field
                    .field_index
                    .checked_mul(PERSISTENT_OBJECT_ABI_SLOT_SIZE)
                    .context("checked struct field offset overflow")?;
                field.value_size = PERSISTENT_OBJECT_ABI_SLOT_SIZE;
            }
        }
        Ok(fields)
    }

    pub(crate) fn allocate_dynamic_type_layout_id(&mut self) -> Result<TypeLayoutId> {
        loop {
            let raw = self
                .next_dynamic_type_layout_id
                .context("transactional persistent type layout id space is exhausted")?;
            let next = raw.checked_add(1);
            self.next_dynamic_type_layout_id = next;
            let id = TypeLayoutId::new(raw)
                .context("dynamic persistent type layout id cannot be zero")?;
            if !self.type_layouts.contains(id) {
                return Ok(id);
            }
        }
    }

    pub(crate) fn observe_type_layout_id(&mut self, id: TypeLayoutId) {
        self.next_dynamic_type_layout_id = match self.next_dynamic_type_layout_id {
            None => None,
            Some(next) => match id.get().checked_add(1) {
                Some(candidate) => Some(next.max(candidate)),
                None => None,
            },
        };
    }

    pub(crate) fn allocate(&mut self, kind: ObjectKind) -> Result<ObjectId> {
        self.allocate_payload(ObjectPayload::default_for_kind(kind)?)
    }

    pub(crate) fn allocate_struct(&mut self, fields: Vec<ObjectValue>) -> Result<ObjectId> {
        self.allocate_payload(ObjectPayload::Struct(fields))
    }

    pub(crate) fn allocate_persistent_struct_for_gc_ref_with_wasmtime_type_layout(
        &mut self,
        gc_ref: u32,
        owner_instance: Option<InstanceId>,
        type_index: u32,
        field_layouts: Vec<WasmtimePersistentFieldLayout>,
        fields: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        let namespace = wasmtime_type_layout_namespace(owner_instance)?;
        self.allocate_persistent_struct_for_gc_ref_with_wasmtime_type_layout_namespace(
            gc_ref,
            namespace,
            type_index,
            field_layouts,
            fields,
        )
    }

    pub(crate) fn allocate_persistent_struct_for_gc_ref_with_wasmtime_type_layout_namespace(
        &mut self,
        gc_ref: u32,
        type_namespace: u32,
        type_index: u32,
        field_layouts: Vec<WasmtimePersistentFieldLayout>,
        fields: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        let field_layouts = self.checked_struct_field_layouts(field_layouts)?;
        ensure!(
            field_layouts.len() == fields.len(),
            "transactional persistent struct layout field count does not match payload field count"
        );
        let body_size = validate_wasmtime_struct_field_layouts(&field_layouts)?;
        let fingerprint = wasmtime_struct_layout_fingerprint(body_size, &field_layouts)?;
        let type_layout_id = self.persistent_type_layout_id_for_wasmtime_key(
            type_namespace,
            type_index,
            PersistentTypeKind::Struct,
            fingerprint,
        )?;
        let layout =
            persistent_layout_for_wasmtime_struct_type(type_layout_id, body_size, &field_layouts)?;
        self.register_type_layout(layout.clone())?;
        self.allocate_persistent_struct_for_gc_ref_with_type_layout_id(gc_ref, fields, layout.id())
    }

    pub(crate) fn allocate_persistent_struct_with_wasmtime_type_layout(
        &mut self,
        owner_instance: Option<InstanceId>,
        type_index: u32,
        field_layouts: Vec<WasmtimePersistentFieldLayout>,
        fields: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        let namespace = wasmtime_type_layout_namespace(owner_instance)?;
        self.allocate_persistent_struct_with_wasmtime_type_layout_namespace(
            namespace,
            type_index,
            field_layouts,
            fields,
        )
    }

    pub(crate) fn allocate_persistent_struct_with_wasmtime_type_layout_namespace(
        &mut self,
        type_namespace: u32,
        type_index: u32,
        field_layouts: Vec<WasmtimePersistentFieldLayout>,
        fields: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        let field_layouts = self.checked_struct_field_layouts(field_layouts)?;
        ensure!(
            field_layouts.len() == fields.len(),
            "transactional persistent struct layout field count does not match payload field count"
        );
        let body_size = validate_wasmtime_struct_field_layouts(&field_layouts)?;
        let fingerprint = wasmtime_struct_layout_fingerprint(body_size, &field_layouts)?;
        let type_layout_id = self.persistent_type_layout_id_for_wasmtime_key(
            type_namespace,
            type_index,
            PersistentTypeKind::Struct,
            fingerprint,
        )?;
        let layout =
            persistent_layout_for_wasmtime_struct_type(type_layout_id, body_size, &field_layouts)?;
        self.register_type_layout(layout.clone())?;
        self.allocate_persistent_struct_with_type_layout_id(fields, layout.id())
    }

    pub(crate) fn ensure_persistent_struct_layout_for_wasmtime_type_layout_namespace(
        &mut self,
        type_namespace: u32,
        type_index: u32,
        field_layouts: Vec<WasmtimePersistentFieldLayout>,
    ) -> Result<TypeLayoutId> {
        let field_layouts = self.checked_struct_field_layouts(field_layouts)?;
        let body_size = validate_wasmtime_struct_field_layouts(&field_layouts)?;
        let fingerprint = wasmtime_struct_layout_fingerprint(body_size, &field_layouts)?;
        let type_layout_id = self.persistent_type_layout_id_for_wasmtime_key(
            type_namespace,
            type_index,
            PersistentTypeKind::Struct,
            fingerprint,
        )?;
        let layout =
            persistent_layout_for_wasmtime_struct_type(type_layout_id, body_size, &field_layouts)?;
        self.register_type_layout(layout.clone())?;
        Ok(layout.id())
    }

    #[cfg(test)]
    pub(crate) fn allocate_persistent_struct_for_gc_ref_with_wasmtime_type_namespace(
        &mut self,
        gc_ref: u32,
        type_namespace: u32,
        type_index: u32,
        fields: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        let (body_size, field_layouts) = wasmtime_struct_field_layouts_from_values(&fields)?;
        let fingerprint = wasmtime_struct_layout_fingerprint(body_size, &field_layouts)?;
        let type_layout_id = self.persistent_type_layout_id_for_wasmtime_key(
            type_namespace,
            type_index,
            PersistentTypeKind::Struct,
            fingerprint,
        )?;
        let layout =
            persistent_layout_for_wasmtime_struct_type(type_layout_id, body_size, &field_layouts)?;
        self.register_type_layout(layout.clone())?;
        self.allocate_persistent_struct_for_gc_ref_with_type_layout_id(gc_ref, fields, layout.id())
    }

    #[cfg(test)]
    pub(crate) fn allocate_persistent_struct_for_gc_ref(
        &mut self,
        gc_ref: u32,
        fields: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        self.allocate_persistent_struct_for_gc_ref_with_type_layout_id(
            gc_ref,
            fields,
            TypeLayoutId::DEFAULT_STRUCT,
        )
    }

    pub(crate) fn allocate_persistent_struct_for_gc_ref_with_type_layout_id(
        &mut self,
        gc_ref: u32,
        fields: Vec<ObjectValue>,
        type_layout_id: TypeLayoutId,
    ) -> Result<ObjectId> {
        self.ensure_live_gc_ref_bridge_available(gc_ref, "struct")?;
        let object_id = self.allocate_payload_with_type_layout_id(
            ObjectPayload::Struct(fields),
            type_layout_id,
            true,
        )?;
        self.associate_live_gc_ref_for_transaction_bridge(gc_ref, object_id)?;
        Ok(object_id)
    }

    pub(crate) fn allocate_persistent_struct_with_type_layout_id(
        &mut self,
        fields: Vec<ObjectValue>,
        type_layout_id: TypeLayoutId,
    ) -> Result<ObjectId> {
        self.allocate_payload_with_type_layout_id(
            ObjectPayload::Struct(fields),
            type_layout_id,
            true,
        )
    }

    pub(crate) fn allocate_struct_for_gc_ref(
        &mut self,
        gc_ref: u32,
        fields: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        self.ensure_live_gc_ref_bridge_available(gc_ref, "struct")?;
        let object_id = self.allocate_struct(fields)?;
        self.associate_live_gc_ref_for_transaction_bridge(gc_ref, object_id)?;
        Ok(object_id)
    }

    pub(crate) fn allocate_array(&mut self, elements: Vec<ObjectValue>) -> Result<ObjectId> {
        self.allocate_payload(ObjectPayload::Array(elements))
    }

    #[cfg(test)]
    pub(crate) fn allocate_persistent_array_for_gc_ref_with_wasmtime_type(
        &mut self,
        gc_ref: u32,
        owner_instance: Option<InstanceId>,
        type_index: u32,
        elements: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        let namespace = wasmtime_type_layout_namespace(owner_instance)?;
        self.allocate_persistent_array_for_gc_ref_with_wasmtime_type_namespace(
            gc_ref, namespace, type_index, elements,
        )
    }

    pub(crate) fn allocate_persistent_array_for_gc_ref_with_wasmtime_element_layout_and_initializer(
        &mut self,
        gc_ref: u32,
        owner_instance: Option<InstanceId>,
        type_index: u32,
        element_size: u32,
        element_is_object_ref: bool,
        initializer: ObjectValue,
        len: usize,
    ) -> Result<ObjectId> {
        let namespace = wasmtime_type_layout_namespace(owner_instance)?;
        self.allocate_persistent_array_for_gc_ref_with_wasmtime_element_layout_and_initializer_namespace(
            gc_ref,
            namespace,
            type_index,
            element_size,
            element_is_object_ref,
            initializer,
            len,
        )
    }

    pub(crate) fn allocate_persistent_array_with_wasmtime_element_layout_and_initializer(
        &mut self,
        owner_instance: Option<InstanceId>,
        type_index: u32,
        element_size: u32,
        element_is_object_ref: bool,
        initializer: ObjectValue,
        len: usize,
    ) -> Result<ObjectId> {
        let namespace = wasmtime_type_layout_namespace(owner_instance)?;
        self.allocate_persistent_array_with_wasmtime_element_layout_and_initializer_namespace(
            namespace,
            type_index,
            element_size,
            element_is_object_ref,
            initializer,
            len,
        )
    }

    #[cfg(test)]
    pub(crate) fn allocate_persistent_array_for_gc_ref_with_wasmtime_type_and_initializer(
        &mut self,
        gc_ref: u32,
        owner_instance: Option<InstanceId>,
        type_index: u32,
        initializer: ObjectValue,
        len: usize,
    ) -> Result<ObjectId> {
        let element_is_object_ref = matches!(initializer, ObjectValue::Ref(_));
        self.allocate_persistent_array_for_gc_ref_with_wasmtime_element_layout_and_initializer(
            gc_ref,
            owner_instance,
            type_index,
            PERSISTENT_OBJECT_ABI_SLOT_SIZE,
            element_is_object_ref,
            initializer,
            len,
        )
    }

    #[cfg(test)]
    pub(crate) fn allocate_persistent_array_for_gc_ref_with_wasmtime_type_namespace(
        &mut self,
        gc_ref: u32,
        type_namespace: u32,
        type_index: u32,
        elements: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        let element_is_object_ref = elements
            .iter()
            .any(|value| matches!(value, ObjectValue::Ref(_)));
        self.allocate_persistent_array_for_gc_ref_with_wasmtime_fixed_type_namespace(
            gc_ref,
            type_namespace,
            type_index,
            PERSISTENT_OBJECT_ABI_SLOT_SIZE,
            element_is_object_ref,
            elements,
        )
    }

    pub(crate) fn allocate_persistent_array_for_gc_ref_with_wasmtime_fixed_type_namespace(
        &mut self,
        gc_ref: u32,
        type_namespace: u32,
        type_index: u32,
        element_size: u32,
        element_is_object_ref: bool,
        elements: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        let element_size = if self.checked_module_layouts.is_empty() {
            element_size
        } else {
            PERSISTENT_OBJECT_ABI_SLOT_SIZE
        };
        let element_size =
            validate_wasmtime_array_element_layout(element_size, element_is_object_ref)?;
        let fingerprint = wasmtime_array_layout_fingerprint(element_size, element_is_object_ref);
        let type_layout_id = self.persistent_type_layout_id_for_wasmtime_key(
            type_namespace,
            type_index,
            PersistentTypeKind::Array,
            fingerprint,
        )?;
        let layout = wasmtime_array_layout_from_element_layout(
            type_layout_id,
            element_size,
            element_is_object_ref,
        )?;
        self.register_type_layout(layout.clone())?;
        self.allocate_persistent_array_for_gc_ref_with_type_layout_id(gc_ref, elements, layout.id())
    }

    pub(crate) fn allocate_persistent_array_with_wasmtime_fixed_type_namespace(
        &mut self,
        type_namespace: u32,
        type_index: u32,
        element_size: u32,
        element_is_object_ref: bool,
        elements: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        let element_size = if self.checked_module_layouts.is_empty() {
            element_size
        } else {
            PERSISTENT_OBJECT_ABI_SLOT_SIZE
        };
        let element_size =
            validate_wasmtime_array_element_layout(element_size, element_is_object_ref)?;
        let fingerprint = wasmtime_array_layout_fingerprint(element_size, element_is_object_ref);
        let type_layout_id = self.persistent_type_layout_id_for_wasmtime_key(
            type_namespace,
            type_index,
            PersistentTypeKind::Array,
            fingerprint,
        )?;
        let layout = wasmtime_array_layout_from_element_layout(
            type_layout_id,
            element_size,
            element_is_object_ref,
        )?;
        self.register_type_layout(layout.clone())?;
        self.allocate_persistent_array_with_type_layout_id(elements, layout.id())
    }

    pub(crate) fn ensure_persistent_array_layout_for_wasmtime_type_layout_namespace(
        &mut self,
        type_namespace: u32,
        type_index: u32,
        element_size: u32,
        element_is_object_ref: bool,
    ) -> Result<TypeLayoutId> {
        let element_size = if self.checked_module_layouts.is_empty() {
            element_size
        } else {
            PERSISTENT_OBJECT_ABI_SLOT_SIZE
        };
        let element_size =
            validate_wasmtime_array_element_layout(element_size, element_is_object_ref)?;
        let fingerprint = wasmtime_array_layout_fingerprint(element_size, element_is_object_ref);
        let type_layout_id = self.persistent_type_layout_id_for_wasmtime_key(
            type_namespace,
            type_index,
            PersistentTypeKind::Array,
            fingerprint,
        )?;
        let layout = wasmtime_array_layout_from_element_layout(
            type_layout_id,
            element_size,
            element_is_object_ref,
        )?;
        self.register_type_layout(layout.clone())?;
        Ok(layout.id())
    }

    pub(crate) fn allocate_persistent_array_for_gc_ref_with_wasmtime_element_layout_and_initializer_namespace(
        &mut self,
        gc_ref: u32,
        type_namespace: u32,
        type_index: u32,
        element_size: u32,
        element_is_object_ref: bool,
        initializer: ObjectValue,
        len: usize,
    ) -> Result<ObjectId> {
        let element_size = if self.checked_module_layouts.is_empty() {
            element_size
        } else {
            PERSISTENT_OBJECT_ABI_SLOT_SIZE
        };
        let element_size =
            validate_wasmtime_array_element_layout(element_size, element_is_object_ref)?;
        let fingerprint = wasmtime_array_layout_fingerprint(element_size, element_is_object_ref);
        let type_layout_id = self.persistent_type_layout_id_for_wasmtime_key(
            type_namespace,
            type_index,
            PersistentTypeKind::Array,
            fingerprint,
        )?;
        let layout = wasmtime_array_layout_from_element_layout(
            type_layout_id,
            element_size,
            element_is_object_ref,
        )?;
        self.register_type_layout(layout.clone())?;
        self.allocate_persistent_array_for_gc_ref_with_type_layout_id(
            gc_ref,
            vec![initializer; len],
            layout.id(),
        )
    }

    pub(crate) fn allocate_persistent_array_with_wasmtime_element_layout_and_initializer_namespace(
        &mut self,
        type_namespace: u32,
        type_index: u32,
        element_size: u32,
        element_is_object_ref: bool,
        initializer: ObjectValue,
        len: usize,
    ) -> Result<ObjectId> {
        let element_size = if self.checked_module_layouts.is_empty() {
            element_size
        } else {
            PERSISTENT_OBJECT_ABI_SLOT_SIZE
        };
        let element_size =
            validate_wasmtime_array_element_layout(element_size, element_is_object_ref)?;
        let fingerprint = wasmtime_array_layout_fingerprint(element_size, element_is_object_ref);
        let type_layout_id = self.persistent_type_layout_id_for_wasmtime_key(
            type_namespace,
            type_index,
            PersistentTypeKind::Array,
            fingerprint,
        )?;
        let layout = wasmtime_array_layout_from_element_layout(
            type_layout_id,
            element_size,
            element_is_object_ref,
        )?;
        self.register_type_layout(layout.clone())?;
        self.allocate_persistent_array_with_type_layout_id(vec![initializer; len], layout.id())
    }

    #[cfg(test)]
    pub(crate) fn allocate_persistent_array_for_gc_ref_with_wasmtime_type_and_initializer_namespace(
        &mut self,
        gc_ref: u32,
        type_namespace: u32,
        type_index: u32,
        initializer: ObjectValue,
        len: usize,
    ) -> Result<ObjectId> {
        let element_is_object_ref = matches!(initializer, ObjectValue::Ref(_));
        self.allocate_persistent_array_for_gc_ref_with_wasmtime_element_layout_and_initializer_namespace(
            gc_ref,
            type_namespace,
            type_index,
            PERSISTENT_OBJECT_ABI_SLOT_SIZE,
            element_is_object_ref,
            initializer,
            len,
        )
    }

    #[cfg(test)]
    pub(crate) fn allocate_persistent_array_for_gc_ref(
        &mut self,
        gc_ref: u32,
        elements: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        self.allocate_persistent_array_for_gc_ref_with_type_layout_id(
            gc_ref,
            elements,
            TypeLayoutId::DEFAULT_ARRAY,
        )
    }

    pub(crate) fn allocate_persistent_array_for_gc_ref_with_type_layout_id(
        &mut self,
        gc_ref: u32,
        elements: Vec<ObjectValue>,
        type_layout_id: TypeLayoutId,
    ) -> Result<ObjectId> {
        self.ensure_live_gc_ref_bridge_available(gc_ref, "array")?;
        let object_id = self.allocate_payload_with_type_layout_id(
            ObjectPayload::Array(elements),
            type_layout_id,
            true,
        )?;
        self.associate_live_gc_ref_for_transaction_bridge(gc_ref, object_id)?;
        Ok(object_id)
    }

    pub(crate) fn allocate_persistent_array_with_type_layout_id(
        &mut self,
        elements: Vec<ObjectValue>,
        type_layout_id: TypeLayoutId,
    ) -> Result<ObjectId> {
        self.allocate_payload_with_type_layout_id(
            ObjectPayload::Array(elements),
            type_layout_id,
            true,
        )
    }

    pub(crate) fn allocate_array_for_gc_ref(
        &mut self,
        gc_ref: u32,
        elements: Vec<ObjectValue>,
    ) -> Result<ObjectId> {
        self.ensure_live_gc_ref_bridge_available(gc_ref, "array")?;
        let object_id = self.allocate_array(elements)?;
        self.associate_live_gc_ref_for_transaction_bridge(gc_ref, object_id)?;
        Ok(object_id)
    }

    pub(crate) fn live_bridge_object_id_for_raw_ref_or_func(
        &mut self,
        raw_ref: u64,
    ) -> Result<ObjectId> {
        ensure!(raw_ref != 0, "transactional object cannot use null ref");
        if let Ok(gc_ref) = u32::try_from(raw_ref)
            && let Some(object_id) = self.live_bridge_gc_refs_to_objects.get(&gc_ref).copied()
        {
            return Ok(object_id);
        }
        if let Some(object_id) = self.persistent_object_id_for_raw_ref(raw_ref)? {
            return Ok(object_id);
        }
        if Self::is_raw_i31_ref(raw_ref) {
            bail!("raw i31 refs are inline durable values, not object-table payloads");
        }
        bail!("transactional function reference promotion requires durable function identity")
    }

    pub(crate) fn allocate_payload(&mut self, payload: ObjectPayload) -> Result<ObjectId> {
        self.allocate_payload_with_persistence(payload, false)
    }

    pub(crate) fn allocate_payload_with_persistence(
        &mut self,
        payload: ObjectPayload,
        persistent: bool,
    ) -> Result<ObjectId> {
        let type_layout_id = default_type_layout_id_for_kind(payload.kind());
        self.allocate_payload_with_type_layout_id(payload, type_layout_id, persistent)
    }

    pub(crate) fn allocate_payload_with_type_layout_id(
        &mut self,
        payload: ObjectPayload,
        type_layout_id: TypeLayoutId,
        persistent: bool,
    ) -> Result<ObjectId> {
        self.allocate_payload_with_type_layout_id_inner(payload, type_layout_id, persistent, false)
    }

    pub(crate) fn allocate_workspace_shared_payload_with_type_layout_id(
        &mut self,
        payload: ObjectPayload,
        type_layout_id: TypeLayoutId,
    ) -> Result<ObjectId> {
        self.allocate_payload_with_type_layout_id_inner(payload, type_layout_id, false, true)
    }

    fn allocate_payload_with_type_layout_id_inner(
        &mut self,
        payload: ObjectPayload,
        type_layout_id: TypeLayoutId,
        persistent: bool,
        workspace_shared: bool,
    ) -> Result<ObjectId> {
        self.validate_type_layout_for_object_kind(payload.kind(), type_layout_id)?;

        let globally_allocated =
            (persistent || workspace_shared) && self.shared_region_runtime.is_some();
        let reused_slot = (!globally_allocated)
            .then(|| self.free_list.last().copied())
            .flatten();
        let object_id = match reused_slot {
            Some(object_id) => object_id,
            None => {
                if persistent || workspace_shared {
                    if let Some(runtime) = &self.shared_region_runtime {
                        runtime.allocate_persistent_object_id_at_least(
                            u64::try_from(self.slots.len())
                                .context("object table slot count does not fit u64")?,
                        )?
                    } else {
                        ObjectId {
                            object_index: u64::try_from(self.slots.len())
                                .context("object table slot count does not fit u64")?,
                        }
                    }
                } else {
                    ObjectId {
                        object_index: u64::try_from(self.slots.len())
                            .context("object table slot count does not fit u64")?,
                    }
                }
            }
        };
        let index = object_slot_index(object_id)?;
        if index >= self.slots.len() {
            self.slots.resize_with(index + 1, || None);
        }
        ensure!(
            index < self.slots.len(),
            "object table freelist entry is outside slot range"
        );
        ensure!(
            self.slots[index].is_none(),
            "object table freelist entry points at a live slot"
        );
        let kind = payload.kind();
        if persistent {
            if let Some(runtime) = &self.shared_region_runtime {
                runtime.reserve_persistent_object_metadata(
                    object_id,
                    kind,
                    type_layout_id.get(),
                )?;
            }
        }
        let record_version = self.bump_record_version()?;
        let record = self.heap.allocate_record(
            object_id,
            record_version,
            kind,
            0,
            type_layout_id.get(),
            &payload,
        )?;
        let version = self.bump_object_version()?;
        if reused_slot.is_some() {
            let _ = self.free_list.pop();
        }
        self.slots[index] = Some(ObjectTableSlot {
            kind,
            version,
            type_layout_id: type_layout_id.get(),
            runtime_type_index: None,
            persistent,
            workspace_shared,
            current_record: record,
            gc_visit_epoch: 0,
            gc_scanned_epoch: 0,
        });
        self.live_count = self
            .live_count
            .checked_add(1)
            .context("object table live count overflow")?;
        Ok(object_id)
    }

    pub(crate) fn reserve_persistent_object_id_for_promotion(
        &mut self,
        kind: ObjectKind,
        type_layout_id: TypeLayoutId,
    ) -> Result<ObjectId> {
        self.allocate_payload_with_type_layout_id(
            ObjectPayload::default_for_kind(kind)?,
            type_layout_id,
            true,
        )
    }

    pub(crate) fn fill_reserved_persistent_object_for_promotion(
        &mut self,
        object_id: ObjectId,
        payload: ObjectPayload,
    ) -> Result<()> {
        ensure!(
            self.is_persistent(object_id)?,
            "promotion target object must be persistent"
        );
        ensure!(
            self.kind(object_id)? == payload.kind(),
            "promotion target object kind does not match promoted payload"
        );
        self.validate_persistent_payload_refs(&payload)?;
        self.update_payload(object_id, payload)
    }

    pub(crate) fn register_type_layout(&mut self, layout: PersistentTypeLayout) -> Result<()> {
        let id = layout.id();
        self.type_layouts.insert(layout)?;
        self.observe_type_layout_id(id);
        Ok(())
    }

    pub(crate) fn type_layouts(&self) -> &TypeLayoutRegistry {
        &self.type_layouts
    }

    pub(crate) fn require_type_layout(&self, id: TypeLayoutId) -> Result<&PersistentTypeLayout> {
        self.type_layouts
            .get(id)
            .with_context(|| format!("unknown persistent type layout id: {}", id.get()))
    }

    pub(crate) fn live_count(&self) -> usize {
        self.live_count
    }

    pub(crate) fn set_shared_region_runtime(&mut self, runtime: Option<TransactionRegionRuntime>) {
        self.heap.set_home_overlay(
            runtime
                .as_ref()
                .and_then(|runtime| runtime.home_versions())
                .cloned(),
        );
        self.shared_region_runtime = runtime;
    }

    pub(crate) fn refresh_persistent_object_from_shared_directory(
        &mut self,
        object_id: ObjectId,
    ) -> Result<bool> {
        let Some(runtime) = &self.shared_region_runtime else {
            return Ok(false);
        };
        let Some(entry) = runtime.persistent_object_directory_entry(object_id)? else {
            return Ok(false);
        };

        if let Ok(slot) = self.live_slot(object_id) {
            let same_source = match entry.record_source.as_ref() {
                Some(source) => self
                    .heap
                    .record_matches_mapped_source(slot.current_record, source)?,
                None => true,
            };
            if !slot.persistent
                || slot.version > entry.directory_version
                || (slot.version == entry.directory_version && same_source)
            {
                return Ok(false);
            }
        }

        let layout = TypeLayoutId::new(entry.type_layout_id)
            .context("persistent object directory entry type layout id cannot be zero")?;
        if !is_builtin_type_layout_id(layout) {
            // An existing local ID is not evidence that its schema matches the
            // authoritative recovered schema. Register even when present: the
            // registry checks exact equality before any slot/source is changed.
            // Fetch only this bounded schema, not a full registry clone.
            if let Some(recovered) = runtime.recovered_type_layout(layout)? {
                self.register_type_layout(recovered)?;
            }
        }

        self.install_persistent_object_directory_entry(entry)?;
        Ok(true)
    }

    pub(crate) fn persistent_object_needs_publication(&self, object_id: ObjectId) -> Result<bool> {
        if !self.is_persistent(object_id)? {
            return Ok(false);
        }
        let Some(runtime) = self.shared_region_runtime.as_ref() else {
            return Ok(false);
        };
        Ok(runtime
            .persistent_object_directory_entry(object_id)?
            .is_none_or(|entry| entry.record_source.is_none()))
    }

    #[cfg(test)]
    pub(crate) fn live_object_ids_for_test(&self) -> Vec<ObjectId> {
        self.slots
            .indexed()
            .filter_map(|(index, slot)| {
                slot.as_ref().map(|_| ObjectId {
                    object_index: u64::try_from(index).unwrap(),
                })
            })
            .collect()
    }

    pub(crate) fn ensure_live_gc_ref_bridge_available(
        &self,
        gc_ref: u32,
        object_kind: &str,
    ) -> Result<()> {
        ensure!(
            gc_ref != 0,
            "transactional {object_kind} object cannot use null GC ref"
        );
        ensure!(
            !self.live_bridge_gc_refs_to_objects.contains_key(&gc_ref),
            "transactional object GC ref is already associated"
        );
        ensure!(
            !self
                .transaction_ref_handles_to_objects
                .contains_key(&gc_ref),
            "transactional object GC ref collides with transaction object handle"
        );
        self.ensure_transaction_ref_handle_not_reserved_for_gc_ref(gc_ref)?;
        Ok(())
    }

    pub(crate) fn associate_live_gc_ref_for_transaction_bridge(
        &mut self,
        gc_ref: u32,
        object_id: ObjectId,
    ) -> Result<()> {
        ensure!(gc_ref != 0, "transactional object cannot use null GC ref");
        self.live_slot(object_id)?;
        ensure!(
            !self
                .transaction_ref_handles_to_objects
                .contains_key(&gc_ref),
            "transactional object GC ref collides with transaction object handle"
        );
        self.ensure_transaction_ref_handle_not_reserved_for_gc_ref(gc_ref)?;
        if let Some(existing) = self.live_bridge_gc_refs_to_objects.get(&gc_ref).copied() {
            ensure!(
                existing == object_id,
                "transactional object GC ref is already associated"
            );
        }
        if let Some(existing) = self.object_to_live_bridge_gc_ref.get(&object_id).copied() {
            ensure!(
                existing == gc_ref,
                "transactional object id is already associated with another GC ref"
            );
        }
        #[cfg(all(test, target_os = "linux"))]
        let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
        self.live_bridge_gc_refs_to_objects
            .insert(gc_ref, object_id);
        self.object_to_live_bridge_gc_ref.insert(object_id, gc_ref);
        Ok(())
    }

    pub(crate) fn object_id_for_live_gc_ref_bridge(&self, gc_ref: u32) -> Result<ObjectId> {
        ensure!(gc_ref != 0, "transactional object cannot use null GC ref");
        self.live_bridge_gc_refs_to_objects
            .get(&gc_ref)
            .copied()
            .with_context(|| format!("unknown transactional object GC ref: {gc_ref:#x}"))
    }

    pub(crate) fn transaction_ref_handle_for_object_id(
        &mut self,
        object_id: ObjectId,
    ) -> Result<u32> {
        self.transaction_ref_handle_for_object_id_avoiding(object_id, |_| false)
    }

    pub(crate) fn reserve_transaction_ref_handle_avoiding<F>(
        &mut self,
        is_reserved_live_ref_raw: F,
    ) -> Result<u32>
    where
        F: Fn(u32) -> bool,
    {
        let start = if self.next_transaction_ref_handle == 0 {
            FIRST_TRANSACTION_OBJECT_REF_HANDLE
        } else {
            self.next_transaction_ref_handle
        };
        let mut candidate = start;
        loop {
            if !self
                .transaction_ref_handles_to_objects
                .contains_key(&candidate)
                && !self.transaction_ref_handle_is_reserved(candidate)
                && !self.live_bridge_gc_refs_to_objects.contains_key(&candidate)
                && !is_reserved_live_ref_raw(candidate)
            {
                self.reserved_transaction_ref_handles.insert(candidate);
                self.next_transaction_ref_handle = candidate
                    .checked_add(TRANSACTION_OBJECT_REF_HANDLE_STEP)
                    .unwrap_or(TRANSACTION_OBJECT_REF_HANDLE_STEP);
                return Ok(candidate);
            }
            candidate = candidate
                .checked_add(TRANSACTION_OBJECT_REF_HANDLE_STEP)
                .unwrap_or(TRANSACTION_OBJECT_REF_HANDLE_STEP);
            ensure!(
                candidate != start,
                "transaction object ref handle space is exhausted"
            );
        }
    }

    pub(crate) fn transaction_ref_handle_for_object_id_avoiding<F>(
        &mut self,
        object_id: ObjectId,
        is_reserved_live_ref_raw: F,
    ) -> Result<u32>
    where
        F: Fn(u32) -> bool,
    {
        self.refresh_persistent_object_from_shared_directory(object_id)?;
        self.live_slot(object_id)?;
        if let Some(handle) = self
            .objects_to_transaction_ref_handles
            .get(&object_id)
            .copied()
        {
            ensure!(
                !is_reserved_live_ref_raw(handle),
                "transaction object ref handle collides with registered live ref"
            );
            return Ok(handle);
        }

        let handle = self.reserve_transaction_ref_handle_avoiding(is_reserved_live_ref_raw)?;
        self.associate_transaction_ref_handle_for_object_id(handle, object_id)?;
        Ok(handle)
    }

    pub(crate) fn associate_transaction_ref_handle_for_object_id(
        &mut self,
        handle: u32,
        object_id: ObjectId,
    ) -> Result<()> {
        let handle = TransactionObjectRefRaw::from_handle(handle)?.as_raw();
        self.live_slot(object_id)?;
        ensure!(
            !self.live_bridge_gc_refs_to_objects.contains_key(&handle),
            "transaction object ref handle collides with live GC ref bridge"
        );
        if let Some(existing) = self
            .transaction_ref_handles_to_objects
            .get(&handle)
            .copied()
        {
            ensure!(
                existing == object_id,
                "transaction object ref handle is already associated"
            );
        }
        if let Some(existing) = self
            .objects_to_transaction_ref_handles
            .get(&object_id)
            .copied()
        {
            ensure!(
                existing == handle,
                "transaction object id is already associated with another ref handle"
            );
        }
        #[cfg(all(test, target_os = "linux"))]
        let _resident = crate::runtime::transaction::allocation_measurement::resident_scope();
        self.transaction_ref_handles_to_objects
            .insert(handle, object_id);
        self.objects_to_transaction_ref_handles
            .insert(object_id, handle);
        self.reserved_transaction_ref_handles.remove(&handle);
        Ok(())
    }

    pub(crate) fn object_id_for_transaction_ref_handle(&self, handle: u32) -> Result<ObjectId> {
        let handle = TransactionObjectRefRaw::from_handle(handle)?.as_raw();
        let object_id = self
            .transaction_ref_handles_to_objects
            .get(&handle)
            .copied()
            .with_context(|| format!("unknown transaction object ref handle: {handle:#x}"))?;
        self.live_slot(object_id)?;
        Ok(object_id)
    }

    pub(crate) fn known_persistent_object_id_for_transaction_ref_handle(
        &self,
        handle: u32,
    ) -> Result<Option<ObjectId>> {
        let Some(object_id) = self.known_object_id_for_transaction_ref_handle(handle) else {
            return Ok(None);
        };
        if self.is_persistent(object_id)? {
            Ok(Some(object_id))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn known_object_id_for_transaction_ref_handle(
        &self,
        handle: u32,
    ) -> Option<ObjectId> {
        let handle = TransactionObjectRefRaw::from_raw(handle).decode()?;
        let object_id = self
            .transaction_ref_handles_to_objects
            .get(&handle)
            .copied()?;
        self.live_slot(object_id).ok()?;
        Some(object_id)
    }

    pub(crate) fn object_id_for_live_bridge_transaction_ref_raw(
        &self,
        raw_ref: u32,
    ) -> Result<ObjectId> {
        ensure!(raw_ref != 0, "transactional object cannot use null ref");
        if let Some(object_id) = self.known_object_id_for_transaction_ref_handle(raw_ref) {
            return Ok(object_id);
        }
        if let Some(object_id) = self.known_object_id_for_live_gc_ref_bridge(raw_ref) {
            return Ok(object_id);
        }
        if let Some(object_id) = self.persistent_object_id_for_raw_ref(u64::from(raw_ref))? {
            return Ok(object_id);
        }
        self.object_id_for_live_gc_ref_bridge(raw_ref)
    }

    pub(crate) fn known_object_id_for_live_gc_ref_bridge(&self, gc_ref: u32) -> Option<ObjectId> {
        if gc_ref == 0 {
            return None;
        }
        self.live_bridge_gc_refs_to_objects.get(&gc_ref).copied()
    }

    pub(crate) fn known_persistent_object_id_for_live_gc_ref_bridge(
        &self,
        gc_ref: u32,
    ) -> Result<Option<ObjectId>> {
        let Some(object_id) = self.known_object_id_for_live_gc_ref_bridge(gc_ref) else {
            return Ok(None);
        };
        if self.is_persistent(object_id)? {
            Ok(Some(object_id))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn known_persistent_object_id_for_live_bridge_transaction_ref_raw(
        &self,
        raw_ref: u32,
    ) -> Result<Option<ObjectId>> {
        if let Some(object_id) =
            self.known_persistent_object_id_for_transaction_ref_handle(raw_ref)?
        {
            return Ok(Some(object_id));
        }
        if let Some(object_id) = self.known_persistent_object_id_for_live_gc_ref_bridge(raw_ref)? {
            return Ok(Some(object_id));
        }
        self.persistent_object_id_for_raw_ref(u64::from(raw_ref))
    }

    pub(crate) fn persistent_object_id_for_live_bridge_or_promotion_required(
        &self,
        gc_ref: u32,
    ) -> Result<Option<ObjectId>> {
        if gc_ref == 0 {
            return Ok(None);
        }
        let Some(object_id) = self.known_object_id_for_live_gc_ref_bridge(gc_ref) else {
            bail!(VOLATILE_GC_REF_PROMOTION_UNIMPLEMENTED);
        };
        ensure!(
            self.is_persistent(object_id)?,
            VOLATILE_GC_REF_PROMOTION_UNIMPLEMENTED
        );
        Ok(Some(object_id))
    }

    pub(crate) fn live_bridge_gc_ref_lookup_for_object_id(
        &self,
        object_id: ObjectId,
    ) -> Result<u32> {
        self.live_slot(object_id)?;
        self.object_to_live_bridge_gc_ref
            .get(&object_id)
            .copied()
            .with_context(|| {
                format!("transactional object has no GC ref association: {object_id:?}")
            })
    }

    pub(crate) fn raw_ref_for_object_id(&self, object_id: ObjectId) -> Result<u64> {
        Ok(self.persistent_ref_abi_for_object_id(object_id)?.0)
    }

    pub(crate) fn persistent_ref_abi_for_object_id(
        &self,
        object_id: ObjectId,
    ) -> Result<(u64, u64)> {
        self.live_slot(object_id)?;
        ensure!(
            self.is_persistent(object_id)?,
            "persistent ref ABI requires a persistent object: {object_id:?}"
        );
        Ok((
            PersistentObjectRefRaw::from_optional_object_id(Some(object_id))?.as_raw(),
            OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
        ))
    }

    pub(crate) fn persistent_ref_raw_for_live_bridge(object_id: ObjectId) -> Result<u64> {
        let raw = PersistentObjectRefRaw::from_optional_object_id(Some(object_id))?.as_raw();
        ensure!(
            u32::try_from(raw).is_ok(),
            "persistent object ref does not fit live transaction ref bridge"
        );
        Ok(raw)
    }

    pub(crate) fn live_bridge_ref_abi_for_object_id(
        &self,
        object_id: ObjectId,
    ) -> Result<(u64, u64)> {
        self.live_slot(object_id)?;
        if let Some(gc_ref) = self.object_to_live_bridge_gc_ref.get(&object_id).copied() {
            return Ok((u64::from(gc_ref), OBJECT_VALUE_ABI_LIVE_REF_KIND_GC));
        }
        self.persistent_ref_abi_for_object_id(object_id)?;
        Ok((
            Self::persistent_ref_raw_for_live_bridge(object_id)?,
            OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
        ))
    }

    pub(crate) fn persistent_object_id_for_raw_ref(
        &self,
        raw_ref: u64,
    ) -> Result<Option<ObjectId>> {
        let Some(object_id) = PersistentObjectRefRaw::from_raw(raw_ref).decode() else {
            return Ok(None);
        };
        let Ok(slot) = self.live_slot(object_id) else {
            return Ok(None);
        };
        if slot.persistent {
            Ok(Some(object_id))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn slot_count(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    pub(crate) fn metadata_entry_count_for_test(&self) -> usize {
        self.slots.entries.len()
    }

    /// Restore the durable allocation frontier even when the highest historical
    /// IDs have no surviving winner. Advancing sparse metadata allocates no slots.
    pub(crate) fn observe_object_allocation_frontier(&mut self, frontier: u64) -> Result<()> {
        let len =
            usize::try_from(frontier).context("object allocation frontier exceeds host usize")?;
        if len > self.slots.len() {
            self.slots.resize(len, None);
        }
        Ok(())
    }

    /// Resident slot lookup, without building a set of persistent identities.
    pub(crate) fn contains_persistent_object(&self, object: ObjectId) -> bool {
        self.live_slot(object).is_ok_and(|slot| slot.persistent)
    }

    /// One ordered candidate, including explicit tombstones and volatile slots.
    /// Unmaterialized ID gaps are skipped by a tree seek, not a high-ID scan.
    /// The caller must charge one work unit even when `persistent` is false.
    pub(crate) fn next_gc_slot(&self, after: Option<ObjectId>) -> Option<(ObjectId, bool)> {
        let bound = match after {
            Some(id) => Bound::Excluded(usize::try_from(id.object_index).ok()?),
            None => Bound::Unbounded,
        };
        self.slots
            .entries
            .range((bound, Bound::Unbounded))
            .next()
            .map(|(&index, slot)| {
                (
                    ObjectId {
                        object_index: index as u64,
                    },
                    slot.as_ref().is_some_and(|slot| slot.persistent),
                )
            })
    }

    /// Convenience iterator seek. Filtering can inspect multiple candidates;
    /// budgeted callers must use `next_gc_slot` instead.
    pub(crate) fn next_persistent_object(&self, mut after: Option<ObjectId>) -> Option<ObjectId> {
        while let Some((object, persistent)) = self.next_gc_slot(after) {
            if persistent {
                return Some(object);
            }
            after = Some(object);
        }
        None
    }

    pub(crate) fn next_live_bridge_object(&self, after: Option<u32>) -> Option<(u32, ObjectId)> {
        let bound = after.map_or(Bound::Unbounded, Bound::Excluded);
        self.live_bridge_gc_refs_to_objects
            .range((bound, Bound::Unbounded))
            .next()
            .map(|(&handle, &object)| (handle, object))
    }

    /// An epoch mark in each existing slot replaces an extra full visited set.
    /// Only one quiescent traversal may own the marks; no online protocol.
    pub(crate) fn begin_gc_visit_epoch(&mut self) -> Result<u64> {
        self.next_gc_visit_epoch = self
            .next_gc_visit_epoch
            .checked_add(1)
            .context("object GC visit epoch overflow")?;
        self.pending_gc_visits = 0;
        Ok(self.next_gc_visit_epoch)
    }

    pub(crate) fn mark_gc_visited(&mut self, object: ObjectId, epoch: u64) -> Result<bool> {
        ensure!(
            epoch != 0 && epoch == self.next_gc_visit_epoch,
            "inactive object GC visit epoch"
        );
        let index = object_slot_index(object)?;
        let slot = self
            .slots
            .entries
            .get_mut(&index)
            .and_then(Option::as_mut)
            .context("GC visit target is not a live object")?;
        if slot.gc_visit_epoch == epoch {
            return Ok(false);
        }
        self.pending_gc_visits = self
            .pending_gc_visits
            .checked_add(1)
            .context("pending GC visit count overflow")?;
        slot.gc_visit_epoch = epoch;
        Ok(true)
    }

    pub(crate) fn mark_gc_scanned(&mut self, object: ObjectId, epoch: u64) -> Result<bool> {
        ensure!(
            epoch != 0 && epoch == self.next_gc_visit_epoch,
            "inactive object GC visit epoch"
        );
        let index = object_slot_index(object)?;
        let slot = self
            .slots
            .entries
            .get_mut(&index)
            .and_then(Option::as_mut)
            .context("GC scan target is not a live object")?;
        ensure!(
            slot.gc_visit_epoch == epoch,
            "GC scan target was not discovered"
        );
        if slot.gc_scanned_epoch == epoch {
            return Ok(false);
        }
        self.pending_gc_visits = self
            .pending_gc_visits
            .checked_sub(1)
            .context("pending GC visit count underflow")?;
        slot.gc_scanned_epoch = epoch;
        Ok(true)
    }

    pub(crate) fn has_pending_gc_visits(&self, epoch: u64) -> Result<bool> {
        ensure!(
            epoch != 0 && epoch == self.next_gc_visit_epoch,
            "inactive object GC visit epoch"
        );
        Ok(self.pending_gc_visits != 0)
    }

    /// One candidate, not an unbounded search for the next gray object. Charge
    /// work for false candidates too, and wrap at EOF if pending visits remain.
    pub(crate) fn next_gc_visit_candidate(
        &self,
        epoch: u64,
        after: Option<ObjectId>,
    ) -> Result<Option<(ObjectId, bool)>> {
        ensure!(
            epoch != 0 && epoch == self.next_gc_visit_epoch,
            "inactive object GC visit epoch"
        );
        Ok(self.next_gc_slot(after).map(|(object, _)| {
            let pending = self
                .live_slot(object)
                .is_ok_and(|slot| slot.gc_visit_epoch == epoch && slot.gc_scanned_epoch != epoch);
            (object, pending)
        }))
    }

    /// The caller retains quiescence and supplies authoritative live membership.
    /// Charges tombstones/nonpersistent slots, retires dead handles, and never
    /// constructs a full live/dead set. Physical storage is not reclaimed here.
    /// On membership error the failing candidate remains at the cursor.
    pub(crate) fn persistent_gc_cleanup_step(
        &mut self,
        cursor: &mut ObjectSlotCursor,
        budget: usize,
        mut is_live: impl FnMut(ObjectId) -> Result<bool>,
    ) -> Result<ObjectSlotCleanup> {
        let mut result = ObjectSlotCleanup {
            done: cursor.done,
            ..Default::default()
        };
        while !cursor.done && result.inspected < budget {
            let Some((object, persistent)) = self.next_gc_slot(cursor.after) else {
                cursor.done = true;
                result.done = true;
                break;
            };
            if persistent && !is_live(object)? {
                self.clear_live_slot_for_volatile_gc(object)?;
                result.removed.push(object);
            }
            result.inspected += 1;
            cursor.after = Some(object);
        }
        Ok(result)
    }

    /// Release obsolete heap-record backing only AFTER current mappings have
    /// been conditionally redirected and refreshed. Current slots are checked
    /// individually; aliases continue to resolve through those stable slots.
    /// Holes and unrelated records consume work too. This cannot discharge
    /// independent backend recovery, layout, or view dependencies. Matching
    /// source leases retain obsolete records; this probe grants no retirement
    /// permission. A scope must name the current mapped chunk generation.
    pub(crate) fn discard_obsolete_chunk_records_step(
        &mut self,
        cursor: &mut usize,
        budget: usize,
        scope: &MappedChunkScope,
    ) -> Result<ObsoleteRecordCleanup> {
        self.shared_region_runtime
            .as_ref()
            .context("mixed cleaner has no shared runtime")?
            .ensure_quiescent_cleaner_admission()?;
        ensure!(budget > 0, "chunk cleanup requires a positive work budget");
        scope.validate_current()?;
        let pinned = self
            .shared_region_runtime
            .as_ref()
            .unwrap()
            .source_span_is_pinned(scope.source_key())?;
        let mut result = ObsoleteRecordCleanup::default();
        while result.work < budget {
            let Some(candidate) = self.heap.record_candidate(*cursor) else {
                result.done = true;
                break;
            };
            if let Some((handle, header, Some(_))) = candidate {
                let source = self
                    .heap
                    .mapped_record_source(handle)?
                    .context("mapped cleanup candidate lost its source")?;
                if scope.contains_source(&source)? {
                    let object = ObjectId {
                        object_index: header.object_id,
                    };
                    if pinned
                        || self
                            .live_slot(object)
                            .is_ok_and(|slot| slot.current_record == handle)
                    {
                        result.referenced += 1;
                    } else {
                        self.heap.discard_unreferenced_record(handle)?;
                        result.discarded += 1;
                    }
                }
            }
            *cursor = cursor
                .checked_add(1)
                .context("heap cleanup cursor overflow")?;
            result.work += 1;
        }
        Ok(result)
    }

    pub(crate) fn kind(&self, object_id: ObjectId) -> Result<ObjectKind> {
        Ok(self.live_slot(object_id)?.kind)
    }

    pub(crate) fn runtime_type_index(
        &self,
        object_id: ObjectId,
    ) -> Result<Option<VMSharedTypeIndex>> {
        Ok(self.live_slot(object_id)?.runtime_type_index)
    }

    pub(crate) fn set_runtime_type_index(
        &mut self,
        object_id: ObjectId,
        runtime_type_index: VMSharedTypeIndex,
    ) -> Result<()> {
        let index = object_slot_index(object_id)?;
        let slot = self.live_slot(object_id)?.clone();
        self.slots[index] = Some(ObjectTableSlot {
            runtime_type_index: Some(runtime_type_index),
            ..slot
        });
        Ok(())
    }

    pub(crate) fn version(&self, object_id: ObjectId) -> Result<u64> {
        Ok(self.live_slot(object_id)?.version)
    }

    pub(crate) fn refreshed_version(&mut self, object_id: ObjectId) -> Result<u64> {
        self.refresh_persistent_object_from_shared_directory(object_id)?;
        self.version(object_id)
    }

    pub(crate) fn is_persistent(&self, object_id: ObjectId) -> Result<bool> {
        Ok(self.live_slot(object_id)?.persistent)
    }

    pub(crate) fn payload(&self, object_id: ObjectId) -> Result<ObjectPayload> {
        self.read(object_id, ObjectRead::Payload)?.into_payload()
    }

    pub(crate) fn read(
        &self,
        object_id: ObjectId,
        request: ObjectRead,
    ) -> Result<ObjectReadResult> {
        let slot = self.live_slot(object_id)?;
        self.heap.read(slot.current_record, request)
    }

    pub(crate) fn borrow_current_table_record(
        &self,
        object_id: ObjectId,
    ) -> Result<Option<object_heap::TableBorrowedRecord>> {
        let slot = self.live_slot(object_id)?;
        if !slot.persistent {
            return Ok(None);
        }
        self.heap.borrow_current_table_record(slot.current_record)
    }

    pub(crate) fn refreshed_payload(&mut self, object_id: ObjectId) -> Result<ObjectPayload> {
        self.refresh_persistent_object_from_shared_directory(object_id)?;
        self.payload(object_id)
    }

    pub(crate) fn current_payload_snapshot(
        &mut self,
        object_id: ObjectId,
    ) -> Result<Option<ObjectPayload>> {
        self.current_read_snapshot(object_id, ObjectRead::Payload)?
            .map(ObjectReadResult::into_payload)
            .transpose()
    }

    pub(crate) fn current_read_snapshot(
        &mut self,
        object_id: ObjectId,
        request: ObjectRead,
    ) -> Result<Option<ObjectReadResult>> {
        self.refresh_persistent_object_from_shared_directory(object_id)?;
        let index = object_slot_index(object_id)?;
        let Some(slot) = self.slots.get(index).and_then(Option::as_ref) else {
            return Ok(None);
        };
        self.heap.read(slot.current_record, request).map(Some)
    }

    pub(crate) fn install_current_payload_snapshot(
        &mut self,
        object_id: ObjectId,
        payload: &ObjectPayload,
    ) -> Result<()> {
        let shared_persistent =
            self.shared_region_runtime.is_some() && self.live_slot(object_id)?.persistent;
        ensure!(
            !shared_persistent,
            "shared persistent object current payload must be installed through the shared directory"
        );
        self.update_payload(object_id, payload.clone())
    }

    pub(crate) fn trace_persistent_slot(
        &self,
        object_id: ObjectId,
        cursor: u64,
        read_budget: u64,
    ) -> Result<PersistentTraceSlot> {
        let slot = self.live_slot(object_id)?;
        ensure!(
            slot.persistent,
            "persistent trace source object is not durable"
        );
        let type_layout_id = TypeLayoutId::new(slot.type_layout_id)
            .context("persistent object table slot type layout id cannot be zero")?;
        self.validate_type_layout_for_object_kind(slot.kind, type_layout_id)?;
        let header = self.heap.header(slot.current_record)?;
        ensure!(
            header.object_id == object_id.object_index
                && header.kind == slot.kind as u16
                && header.type_layout_id == slot.type_layout_id,
            "persistent trace record does not match object table slot"
        );
        let layout = if uses_placeholder_persistent_trace_fallback(type_layout_id) {
            None
        } else {
            Some(self.require_type_layout(type_layout_id)?)
        };
        let result = self
            .heap
            .trace_slot(slot.current_record, layout, cursor, read_budget)?;
        if let Some(child) = result.child {
            ensure!(
                self.live_slot(child)?.persistent,
                "persistent trace target object is not durable"
            );
        }
        Ok(result)
    }

    /// Bounded edge access for runtime-only bridge traversal. Volatile fields
    /// use their actual ABI tags, while persistent fields retain layout checks.
    pub(crate) fn trace_runtime_slot(
        &self,
        object_id: ObjectId,
        cursor: u64,
        read_budget: u64,
    ) -> Result<PersistentTraceSlot> {
        let slot = self.live_slot(object_id)?;
        if slot.persistent {
            self.trace_persistent_slot(object_id, cursor, read_budget)
        } else {
            self.heap
                .trace_slot(slot.current_record, None, cursor, read_budget)
        }
    }

    pub(crate) fn trace_object_ids(&self, object_id: ObjectId) -> Result<Vec<ObjectId>> {
        let slot = self.live_slot(object_id)?;
        if !slot.persistent {
            return self.heap.trace_object_ids(slot.current_record);
        }

        let type_layout_id = TypeLayoutId::new(slot.type_layout_id)
            .context("persistent object table slot type layout id cannot be zero")?;
        let layout = self.require_type_layout(type_layout_id)?;
        // Wave 7 still allocates persistent structs/arrays through builtin
        // placeholder layouts with no durable ref-slot metadata. Keep the
        // payload-derived path for those placeholders until Wave 8 starts
        // assigning real per-shape layouts during persistent allocation.
        if uses_placeholder_persistent_trace_fallback(type_layout_id) {
            return self.heap.trace_object_ids(slot.current_record);
        }
        self.heap
            .with_payload_bytes(slot.current_record, |payload| {
                let mut out = Vec::new();
                object_heap::trace_object_refs_with_layout(layout, payload, &mut out)?;
                Ok(out)
            })
    }

    pub(crate) fn trace_persistent_publication_object_ids(
        &self,
        publication: &persist::PendingPublication,
    ) -> Result<Vec<ObjectId>> {
        let (domain, object_index) =
            crate::runtime::vm::unpack_object_granule_id(publication.logical_id)?;
        ensure!(
            publication.kind == domain as u16,
            "persistent publication kind does not match logical id domain"
        );
        let header = TxObjectHeader::read_from_prefix(&publication.payload)?;
        let kind = object_kind_from_u16(header.kind)?;
        let type_layout_id = TypeLayoutId::new(header.type_layout_id)
            .context("persistent publication object record type layout id cannot be zero")?;
        ensure!(
            header.object_id == object_index,
            "persistent publication object record id does not match logical id"
        );
        ensure!(
            header.version == publication.version,
            "persistent publication object record version does not match publication"
        );
        ensure!(
            header.type_layout_id == publication.type_layout_id,
            "persistent publication object record type layout id does not match publication"
        );
        ensure!(
            match domain {
                crate::runtime::vm::PackedGranuleDomain::TStruct => {
                    header.kind == ObjectKind::Struct as u16
                }
                crate::runtime::vm::PackedGranuleDomain::TArray => {
                    header.kind == ObjectKind::Array as u16
                }
                _ => false,
            },
            "persistent publication object record kind does not match logical id domain"
        );
        self.validate_type_layout_for_object_kind(kind, type_layout_id)?;
        self.trace_persistent_object_record_bytes(header, type_layout_id, &publication.payload)
    }

    fn trace_persistent_object_record_bytes(
        &self,
        header: TxObjectHeader,
        type_layout_id: TypeLayoutId,
        record_bytes: &[u8],
    ) -> Result<Vec<ObjectId>> {
        let array_length = if header.kind == ObjectKind::Array as u16 {
            ensure!(
                record_bytes.len() >= core::mem::size_of::<object_heap::TxArrayHeader>(),
                "serialized array record is shorter than expected"
            );
            Some(u32::from_le_bytes(
                record_bytes[core::mem::size_of::<TxObjectHeader>()
                    ..core::mem::size_of::<TxObjectHeader>() + core::mem::size_of::<u32>()]
                    .try_into()
                    .unwrap(),
            ))
        } else {
            None
        };
        let payload_start = object_heap::payload_offset_for_recovery(array_length);
        let payload = record_bytes
            .get(payload_start..)
            .context("persistent object record payload is out of bounds")?;
        let mut out = Vec::new();
        if uses_placeholder_persistent_trace_fallback(type_layout_id) {
            let decoded =
                object_heap::decode_payload_bytes_for_recovery(header, array_length, record_bytes)?;
            match decoded {
                ObjectPayload::Struct(fields) | ObjectPayload::Array(fields) => {
                    out.extend(fields.into_iter().filter_map(|value| match value {
                        ObjectValue::Ref(Some(object_id)) => Some(object_id),
                        _ => None,
                    }));
                }
            }
        } else {
            let layout = self.require_type_layout(type_layout_id)?;
            object_heap::trace_object_refs_with_layout(layout, payload, &mut out)?;
        }
        Ok(out)
    }

    pub(crate) fn update_payload(
        &mut self,
        object_id: ObjectId,
        payload: ObjectPayload,
    ) -> Result<()> {
        let index = object_slot_index(object_id)?;
        let kind = self.live_slot(object_id)?.kind;
        ensure!(
            kind == payload.kind(),
            "object payload kind does not match object table slot kind"
        );
        let type_layout_id = self.live_slot(object_id)?.type_layout_id;
        let runtime_type_index = self.live_slot(object_id)?.runtime_type_index;
        let persistent = self.live_slot(object_id)?.persistent;
        let workspace_shared = self.live_slot(object_id)?.workspace_shared;
        let record_version = self.bump_record_version()?;
        let record = self.heap.allocate_record(
            object_id,
            record_version,
            kind,
            0,
            type_layout_id,
            &payload,
        )?;
        let version = self.bump_object_version()?;
        self.slots[index] = Some(ObjectTableSlot {
            kind,
            version,
            type_layout_id,
            runtime_type_index,
            persistent,
            workspace_shared,
            current_record: record,
            gc_visit_epoch: 0,
            gc_scanned_epoch: 0,
        });
        Ok(())
    }

    pub(crate) fn granule_id(&self, object_id: ObjectId) -> Result<GranuleId> {
        match self.kind(object_id)? {
            ObjectKind::Struct | ObjectKind::Array => {
                let slot = self.live_slot(object_id)?;
                if slot.persistent || slot.workspace_shared {
                    Ok(GranuleId::Object { object_id })
                } else {
                    Ok(GranuleId::VolatileObject {
                        object_table_domain: self.volatile_granule_domain,
                        object_id,
                    })
                }
            }
            ObjectKind::I31 | ObjectKind::Extern | ObjectKind::Func => {
                bail!(
                    "object kind is encoded as an inline durable value, not a transactional granule"
                )
            }
        }
    }

    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn persistent_record_source(
        &self,
        object: ObjectId,
    ) -> Result<Option<super::PersistentObjectRecordSource>> {
        let slot = self.live_slot(object)?;
        if !slot.persistent {
            return Ok(None);
        }
        self.heap.mapped_record_source(slot.current_record)
    }

    pub(crate) fn object_pending_publication(
        &self,
        object_id: ObjectId,
    ) -> Result<persist::PendingPublication> {
        let handle = self.live_slot(object_id)?.current_record;
        let payload = self.heap.payload(handle)?;
        self.validate_persistent_payload_refs(&payload)?;
        let (header, payload) = self.heap.publication_record(handle)?;
        let domain = match object_kind_from_u16(header.kind)? {
            ObjectKind::Struct => crate::runtime::vm::PackedGranuleDomain::TStruct,
            ObjectKind::Array => crate::runtime::vm::PackedGranuleDomain::TArray,
            other => bail!("object kind {other:?} is not a persistent object granule"),
        };
        persist::PendingPublication::persistent_object(
            domain,
            header.object_id,
            header.version,
            header.type_layout_id,
            payload,
        )
    }

    pub(crate) fn persistent_object_pending_publication_from_payload(
        &mut self,
        object_id: ObjectId,
        payload: &ObjectPayload,
    ) -> Result<persist::PendingPublication> {
        let record_version = self.bump_record_version()?;
        self.persistent_object_pending_publication_from_payload_with_record_version(
            object_id,
            payload,
            record_version,
        )
    }

    pub(crate) fn persistent_object_pending_publication_from_payload_with_record_version(
        &mut self,
        object_id: ObjectId,
        payload: &ObjectPayload,
        record_version: u32,
    ) -> Result<persist::PendingPublication> {
        self.persistent_object_pending_publication_from_payload_with_record_version_inner(
            object_id,
            payload,
            record_version,
            &BTreeSet::new(),
        )
    }

    pub(crate) fn workspace_shared_object_pending_publication_from_payload_with_record_version(
        &mut self,
        object_id: ObjectId,
        payload: &ObjectPayload,
        record_version: u32,
        pending_in_place: &BTreeSet<ObjectId>,
    ) -> Result<persist::PendingPublication> {
        self.persistent_object_pending_publication_from_payload_with_record_version_inner(
            object_id,
            payload,
            record_version,
            pending_in_place,
        )
    }

    pub(crate) fn workspace_shared_object_pending_publication_from_payload(
        &mut self,
        object_id: ObjectId,
        payload: &ObjectPayload,
        pending_in_place: &BTreeSet<ObjectId>,
    ) -> Result<persist::PendingPublication> {
        let record_version = self.bump_record_version()?;
        self.persistent_object_pending_publication_from_payload_with_record_version_inner(
            object_id,
            payload,
            record_version,
            pending_in_place,
        )
    }

    fn persistent_object_pending_publication_from_payload_with_record_version_inner(
        &mut self,
        object_id: ObjectId,
        payload: &ObjectPayload,
        record_version: u32,
        pending_in_place: &BTreeSet<ObjectId>,
    ) -> Result<persist::PendingPublication> {
        let slot = self.live_slot(object_id)?.clone();
        ensure!(
            slot.persistent || (slot.workspace_shared && pending_in_place.contains(&object_id)),
            "persistent object publication requires a persistent or pending in-place object: {object_id:?}"
        );
        ensure!(
            slot.kind == payload.kind(),
            "object payload kind does not match object table slot kind"
        );
        self.validate_persistent_payload_refs_with_pending(payload, pending_in_place)?;
        self.next_record_version = self.next_record_version.max(record_version);
        let record = object_heap::encode_object_record(
            object_id.object_index,
            record_version,
            slot.kind as u16,
            slot.type_layout_id,
            payload,
        )?;
        let domain = match slot.kind {
            ObjectKind::Struct => crate::runtime::vm::PackedGranuleDomain::TStruct,
            ObjectKind::Array => crate::runtime::vm::PackedGranuleDomain::TArray,
            other => bail!("object kind {other:?} is not a persistent object granule"),
        };
        persist::PendingPublication::persistent_object(
            domain,
            object_id.object_index,
            record_version,
            slot.type_layout_id,
            record,
        )
    }

    /// Undo/Redo logging: the in-place update of a committed persistent
    /// object, or `None` if the object has no mapped durable home (it was never
    /// committed, or the store is volatile), in which case the caller publishes
    /// a new version as Zero does.
    ///
    /// The new bytes are encoded with the home record's own version, so the
    /// header and length stay identical and only the values change. The home's
    /// original log entry therefore keeps describing it exactly.
    /// `pending_in_place`: objects the same commit promotes, which the new
    /// payload may reference (only under an addressing whose home
    /// after-images name them once they are published,
    /// `HomeAddressing::finalize_home_updates`; empty otherwise).
    pub(crate) fn object_home_update(
        &self,
        object_id: ObjectId,
        payload: &ObjectPayload,
        pending_in_place: &BTreeSet<ObjectId>,
    ) -> Result<Option<ObjectHomeUpdate>> {
        let slot = self.live_slot(object_id)?;
        if !slot.persistent {
            return Ok(None);
        }
        ensure!(
            slot.kind == payload.kind(),
            "object payload kind does not match object table slot kind"
        );
        let Some(source) = self.heap.mapped_record_source(slot.current_record)? else {
            return Ok(None);
        };
        self.validate_persistent_payload_refs_with_pending(payload, pending_in_place)?;
        let header = self.heap.header(slot.current_record)?;
        let after = object_heap::encode_object_record(
            object_id.object_index,
            header.version,
            slot.kind as u16,
            slot.type_layout_id,
            payload,
        )?;
        let before = self.heap.record_bytes(slot.current_record)?;
        ensure!(
            u64::try_from(after.len())? == source.location.record_len && before.len() == after.len(),
            "an in-place object update must keep the record size"
        );
        let domain = match slot.kind {
            ObjectKind::Struct => crate::runtime::vm::PackedGranuleDomain::TStruct,
            ObjectKind::Array => crate::runtime::vm::PackedGranuleDomain::TArray,
            other => bail!("object kind {other:?} is not a persistent object granule"),
        };
        Ok(Some(ObjectHomeUpdate {
            object_id,
            logical_id: crate::runtime::vm::pack_object_granule_id(domain, object_id.object_index)?,
            kind: domain as u16,
            type_layout_id: slot.type_layout_id,
            home_version: header.version,
            data_record_offset: source.location.data_record_offset,
            before,
            after,
        }))
    }

    /// Undo + MVCC: where a persistent object's current mapped record is and
    /// the bytes it holds, or `None` if it has no mapped record.
    pub(crate) fn current_home_record(
        &self,
        object_id: ObjectId,
    ) -> Result<Option<(super::home_versions::HomeLoc, Vec<u8>)>> {
        let slot = self.live_slot(object_id)?;
        if !slot.persistent {
            return Ok(None);
        }
        let Some(source) = self.heap.mapped_record_source(slot.current_record)? else {
            return Ok(None);
        };
        let header = self.heap.header(slot.current_record)?;
        let bytes = self.heap.record_bytes(slot.current_record)?;
        let domain = match slot.kind {
            ObjectKind::Struct => crate::runtime::vm::PackedGranuleDomain::TStruct,
            ObjectKind::Array => crate::runtime::vm::PackedGranuleDomain::TArray,
            other => bail!("object kind {other:?} is not a persistent object granule"),
        };
        let home = super::home_versions::HomeLoc {
            data_record_offset: source.location.data_record_offset,
            logical_id: crate::runtime::vm::pack_object_granule_id(domain, object_id.object_index)?,
            home_version: header.version,
            record_len: u32::try_from(bytes.len())?,
        };
        Ok(Some((home, bytes)))
    }

    pub(crate) fn persistent_gc_copy_publication(
        &mut self,
        object_id: ObjectId,
    ) -> Result<persist::PendingPublication> {
        let record_version = self.bump_record_version()?;
        self.persistent_gc_copy_publication_with_record_version(object_id, record_version)
    }

    pub(crate) fn persistent_gc_copy_publication_with_record_version(
        &mut self,
        object_id: ObjectId,
        record_version: u32,
    ) -> Result<persist::PendingPublication> {
        let slot = self.live_slot(object_id)?.clone();
        ensure!(
            slot.persistent,
            "persistent GC copy requires a persistent object: {object_id:?}"
        );
        let payload = self.heap.payload(slot.current_record)?;
        self.validate_persistent_payload_refs(&payload)?;
        self.next_record_version = self.next_record_version.max(record_version);
        let record = object_heap::encode_object_record(
            object_id.object_index,
            record_version,
            slot.kind as u16,
            slot.type_layout_id,
            &payload,
        )?;
        let domain = match slot.kind {
            ObjectKind::Struct => crate::runtime::vm::PackedGranuleDomain::TStruct,
            ObjectKind::Array => crate::runtime::vm::PackedGranuleDomain::TArray,
            other => bail!("object kind {other:?} is not a persistent object granule"),
        };
        persist::PendingPublication::persistent_object(
            domain,
            object_id.object_index,
            record_version,
            slot.type_layout_id,
            record,
        )
    }

    pub(crate) fn install_committed_mapped_persistent_publications(
        &mut self,
        publications: &[persist::PendingPublication],
        markers: &[persist::PendingCommitLogEntry],
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<Vec<ObjectId>> {
        ensure!(
            publications.len() == markers.len(),
            "committed publication marker count does not match publication count"
        );
        let mut installed = Vec::new();
        for (publication, marker) in publications.iter().zip(markers) {
            if let Some(object_id) = self.install_committed_mapped_persistent_publication(
                publication,
                *marker,
                mapped_source.clone(),
            )? {
                installed.push(object_id);
            }
        }
        Ok(installed)
    }

    pub(crate) fn committed_mapped_persistent_publication_entries(
        &self,
        publications: &[persist::PendingPublication],
        markers: &[persist::PendingCommitLogEntry],
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<Vec<InstalledPersistentObjectPublication>> {
        ensure!(
            publications.len() == markers.len(),
            "committed publication marker count does not match publication count"
        );
        let mut installed = Vec::new();
        for (publication, marker) in publications.iter().zip(markers) {
            if let Some(entry) = self.committed_mapped_persistent_publication_entry(
                publication,
                *marker,
                mapped_source.clone(),
            )? {
                installed.push(entry);
            }
        }
        Ok(installed)
    }

    pub(crate) fn install_persistent_object_directory_entry(
        &mut self,
        entry: PersistentObjectDirectoryEntry,
    ) -> Result<()> {
        let index = object_slot_index(entry.object_id)?;
        if index >= self.slots.len() {
            self.slots.resize_with(index + 1, || None);
        }
        let type_layout_id = TypeLayoutId::new(entry.type_layout_id)
            .context("persistent object directory entry type layout id cannot be zero")?;
        self.validate_type_layout_for_object_kind(entry.kind, type_layout_id)?;
        if let Some(slot) = self.slots[index].as_ref() {
            ensure!(
                slot.persistent || slot.workspace_shared,
                "persistent object directory entry collides with live volatile slot"
            );
            ensure!(
                slot.kind == entry.kind && slot.type_layout_id == entry.type_layout_id,
                "persistent object directory entry conflicts with workspace-shared object metadata"
            );
        }

        let record = match &entry.record_source {
            Some(source) => {
                let current = self.slots[index].as_ref().map(|slot| slot.current_record);
                let reuse = if let Some(current) = current {
                    let header = self.heap.header(current)?;
                    header.object_id == entry.object_id.object_index
                        && header.version == entry.record_version
                        && self.heap.record_matches_mapped_source(current, source)?
                } else {
                    false
                };
                if reuse {
                    // The source still passes ordinary admission validation.
                    // Repeated refresh/certificate reuse must not allocate a
                    // second cell for the same immutable physical record.
                    self.heap
                        .validate_reused_mapped_record(current.unwrap(), source)?;
                    current.unwrap()
                } else {
                    self.heap.install_mapped_persistent_record_from_source(
                        entry.object_id,
                        entry.kind,
                        entry.record_version,
                        entry.type_layout_id,
                        &source.mapped_source,
                        &source.location,
                    )?
                }
            }
            None => {
                bail!("persistent object directory entry has no mapped record source")
            }
        };

        let was_live = self.slots[index].is_some();
        self.next_version = self.next_version.max(entry.directory_version);
        self.next_record_version = self.next_record_version.max(entry.record_version);
        let runtime_type_index = entry.runtime_type_index.or_else(|| {
            self.slots[index]
                .as_ref()
                .and_then(|slot| slot.runtime_type_index)
        });
        self.slots[index] = Some(ObjectTableSlot {
            kind: entry.kind,
            version: entry.directory_version,
            type_layout_id: entry.type_layout_id,
            runtime_type_index,
            persistent: true,
            workspace_shared: false,
            current_record: record,
            gc_visit_epoch: 0,
            gc_scanned_epoch: 0,
        });
        if !was_live {
            self.free_list.retain(|free| *free != entry.object_id);
            self.live_count = self
                .live_count
                .checked_add(1)
                .context("object table live count overflow")?;
        }
        Ok(())
    }

    /// Stage current mapped-cell replacements without materializing missing
    /// slots. Application/directory versions and record handles do not change.
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(super) fn prepare_direct_move_objects(
        &self,
        mappings: &[super::direct_move_install::DirectMoveMapping],
    ) -> Result<(
        PreparedDirectMoveObjects,
        object_heap::PreparedDirectMoveHeap,
    )> {
        let current = self
            .slots
            .indexed()
            .filter_map(|(_, slot)| slot.as_ref().map(|slot| slot.current_record))
            .collect::<BTreeSet<_>>();
        let mut grouped = BTreeMap::<ObjectId, Vec<_>>::new();
        for mapping in mappings {
            grouped
                .entry(ObjectId {
                    object_index: mapping.expected.object,
                })
                .or_default()
                .push(mapping);
        }
        let mut moved = Vec::new();
        moved.try_reserve_exact(grouped.len())?;
        let mut resident = BTreeMap::new();
        for (id, group) in grouped {
            let slot = self
                .slots
                .get(object_slot_index(id)?)
                .and_then(Option::as_ref);
            if let Some(slot) = slot {
                let mut matched = false;
                if slot.persistent && !slot.workspace_shared {
                    let header = self.heap.header(slot.current_record)?;
                    if let Some(source) = self.heap.mapped_record_source(slot.current_record)? {
                        for mapping in group {
                            // Several historical versions/copies can share an
                            // ObjectId. Only the exact physical current source
                            // is an installation target; the others stay distinct.
                            if !super::direct_move_install::same_physical_source(
                                &source,
                                &mapping.expected_source,
                            )? {
                                continue;
                            }
                            ensure!(
                                header.object_id == id.object_index
                                    && header.version == mapping.expected.version
                                    && slot.kind == mapping.kind
                                    && slot.type_layout_id == mapping.expected.layout
                                    && header.type_layout_id == mapping.expected.layout,
                                "moving RAM current source has different logical metadata"
                            );
                            ensure!(
                                resident
                                    .insert(mapping.expected, slot.current_record)
                                    .is_none(),
                                "moving RAM plan repeats an exact current source"
                            );
                            matched = true;
                        }
                    }
                }
                ensure!(
                    matched,
                    "moving RAM plan omits the exact resident current source"
                );
            }
            moved.push((id, slot.cloned()));
        }
        let heap = self
            .heap
            .prepare_direct_move_heap(mappings, &resident, &current)?;
        Ok((
            PreparedDirectMoveObjects {
                owner: self.volatile_granule_domain,
                moved,
                current,
            },
            heap,
        ))
    }

    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(super) fn validate_direct_move_objects(
        &self,
        plan: &PreparedDirectMoveObjects,
    ) -> Result<()> {
        ensure!(
            self.volatile_granule_domain == plan.owner,
            "moving RAM plan belongs to another ObjectTable"
        );
        for (id, expected) in &plan.moved {
            let current = self
                .slots
                .get(object_slot_index(*id)?)
                .and_then(Option::as_ref);
            ensure!(
                current == expected.as_ref(),
                "moving RAM object slot changed after preparation"
            );
        }
        for (_, slot) in self.slots.indexed() {
            if let Some(slot) = slot {
                ensure!(
                    plan.current.contains(&slot.current_record),
                    "moving RAM current record set changed after preparation"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn validate_persistent_object_directory_entry_source(
        &self,
        entry: &PersistentObjectDirectoryEntry,
    ) -> Result<()> {
        let source = entry
            .record_source
            .as_ref()
            .context("persistent object directory entry has no mapped record source")?;
        object_heap::ObjectHeap::validate_mapped_persistent_record_from_source(
            entry.object_id,
            entry.kind,
            entry.record_version,
            entry.type_layout_id,
            &source.mapped_source,
            &source.location,
        )?;
        Ok(())
    }

    pub(crate) fn install_committed_mapped_persistent_publication(
        &mut self,
        publication: &persist::PendingPublication,
        marker: persist::PendingCommitLogEntry,
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<Option<ObjectId>> {
        let Some(mut installed) =
            self.committed_mapped_persistent_publication_entry(publication, marker, mapped_source)?
        else {
            return Ok(None);
        };
        installed.directory_entry.directory_version = self.bump_object_version()?;
        self.install_persistent_object_directory_entry(installed.directory_entry)?;
        Ok(Some(installed.object_id))
    }

    fn committed_mapped_persistent_publication_entry(
        &self,
        publication: &persist::PendingPublication,
        marker: persist::PendingCommitLogEntry,
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<Option<InstalledPersistentObjectPublication>> {
        let Some(type_layout_id) = publication.persistent_object_type_layout_id()? else {
            return Ok(None);
        };
        ensure!(
            marker.role == crate::runtime::vm::TxLogEntryRole::TObjectPub,
            "committed persistent object marker must reference an object publication"
        );
        ensure!(
            marker.logical_id == publication.logical_id && marker.version == publication.version,
            "committed persistent object marker does not match publication"
        );
        let (domain, object_index) = crate::runtime::vm::unpack_object_granule_id(
            publication.logical_id,
        )
        .context("committed persistent object publication logical id is not an object granule")?;
        ensure!(
            publication.kind == domain as u16,
            "committed persistent object publication kind does not match logical id domain"
        );
        let object_id = ObjectId { object_index };
        let slot = self.live_slot(object_id)?.clone();
        ensure!(
            slot.persistent || slot.workspace_shared,
            "committed persistent object install requires a persistent or workspace-shared object: {object_id:?}"
        );

        let object_header = TxObjectHeader::read_from_prefix(&publication.payload)?;
        let kind = object_kind_from_u16(object_header.kind)?;
        let expected_kind = match domain {
            crate::runtime::vm::PackedGranuleDomain::TStruct => ObjectKind::Struct,
            crate::runtime::vm::PackedGranuleDomain::TArray => ObjectKind::Array,
            _ => unreachable!("unpack_object_granule_id only returns durable object domains"),
        };
        ensure!(
            kind == expected_kind,
            "committed persistent object record kind does not match publication domain"
        );
        ensure!(
            slot.kind == kind,
            "committed persistent object record kind does not match object slot kind"
        );
        ensure!(
            object_header.object_id == object_id.object_index,
            "committed persistent object record id does not match publication"
        );
        ensure!(
            object_header.version == publication.version,
            "committed persistent object record version does not match publication"
        );
        ensure!(
            object_header.type_layout_id == publication.type_layout_id,
            "committed persistent object record type layout id does not match publication"
        );
        ensure!(
            object_header.type_layout_id == type_layout_id.get(),
            "committed persistent object record type layout id is not registered"
        );
        let publication_payload_len = u64::try_from(publication.payload.len())
            .context("committed persistent object payload length overflow")?;
        ensure!(
            publication_payload_len == object_header.record_len,
            "committed persistent object publication payload length does not match object record length"
        );
        self.validate_type_layout_for_object_kind(kind, type_layout_id)?;

        let data_record_offset = durable_data_record_offset(marker.data_block, marker.data_offset)?;
        let location = PersistentObjectRecordLocation {
            data_block: marker.data_block,
            data_offset: marker.data_offset,
            data_record_offset: u64::try_from(data_record_offset)
                .context("committed persistent object data record offset overflow")?,
            record_len: object_header.record_len,
        };
        Ok(Some(InstalledPersistentObjectPublication {
            object_id,
            directory_entry: PersistentObjectDirectoryEntry {
                object_id,
                kind,
                directory_version: 0,
                record_version: object_header.version,
                type_layout_id: object_header.type_layout_id,
                runtime_type_index: slot.runtime_type_index,
                record_source: Some(PersistentObjectRecordSource {
                    mapped_source,
                    location,
                }),
            },
        }))
    }

    pub(crate) fn install_committed_serialized_persistent_publications(
        &mut self,
        publications: &[persist::PendingPublication],
    ) -> Result<Vec<ObjectId>> {
        let mut installed = Vec::new();
        for publication in publications {
            if publication.persistent_object_type_layout_id()?.is_none() {
                continue;
            }
            installed.push(self.install_persistent_gc_copied_publication(publication)?);
        }
        Ok(installed)
    }

    pub(crate) fn install_persistent_gc_copied_publication(
        &mut self,
        publication: &persist::PendingPublication,
    ) -> Result<ObjectId> {
        let (domain, object_index) =
            crate::runtime::vm::unpack_object_granule_id(publication.logical_id)
                .context("persistent GC copy publication logical id is not an object granule")?;
        ensure!(
            matches!(
                domain,
                crate::runtime::vm::PackedGranuleDomain::TStruct
                    | crate::runtime::vm::PackedGranuleDomain::TArray
            ),
            "persistent GC copy publication domain must be a durable object domain"
        );
        let object_id = ObjectId { object_index };
        let index = object_slot_index(object_id)?;
        let slot = self.live_slot(object_id)?.clone();
        ensure!(
            slot.persistent || slot.workspace_shared,
            "persistent GC copy install requires a persistent or workspace-shared object: {object_id:?}"
        );

        let record = self.heap.install_record_bytes(&publication.payload)?;
        let header = self.heap.header(record)?;
        let kind = object_kind_from_u16(header.kind)?;
        let expected_kind = match domain {
            crate::runtime::vm::PackedGranuleDomain::TStruct => ObjectKind::Struct,
            crate::runtime::vm::PackedGranuleDomain::TArray => ObjectKind::Array,
            _ => unreachable!("domain was checked above"),
        };
        ensure!(
            header.object_id == object_id.object_index,
            "persistent GC copied record id does not match publication"
        );
        ensure!(
            header.version == publication.version,
            "persistent GC copied record version does not match publication"
        );
        ensure!(
            kind == expected_kind,
            "persistent GC copied record kind does not match publication domain"
        );
        ensure!(
            header.type_layout_id == publication.type_layout_id,
            "persistent GC copied record type layout id does not match publication"
        );
        ensure!(
            slot.kind == kind,
            "persistent GC copied record kind does not match object slot kind"
        );
        self.validate_type_layout_for_object_kind(
            kind,
            TypeLayoutId::new(header.type_layout_id)
                .context("persistent GC copied record type layout id cannot be zero")?,
        )?;
        self.next_record_version = self.next_record_version.max(header.version);
        let version = if publication.bumps_object_granule_version {
            self.bump_object_version()?
        } else {
            slot.version
        };
        self.slots[index] = Some(ObjectTableSlot {
            kind,
            version,
            type_layout_id: header.type_layout_id,
            runtime_type_index: slot.runtime_type_index,
            persistent: true,
            workspace_shared: false,
            current_record: record,
            gc_visit_epoch: 0,
            gc_scanned_epoch: 0,
        });
        Ok(object_id)
    }

    #[cfg(test)]
    pub(crate) fn persistent_gc_copy_publication_for_test(
        &mut self,
        object_id: ObjectId,
    ) -> Result<persist::PendingPublication> {
        self.persistent_gc_copy_publication(object_id)
    }

    #[cfg(test)]
    pub(crate) fn install_persistent_gc_copied_publication_for_test(
        &mut self,
        publication: &persist::PendingPublication,
    ) -> Result<ObjectId> {
        self.install_persistent_gc_copied_publication(publication)
    }

    pub(crate) fn validate_persistent_payload_refs(&self, payload: &ObjectPayload) -> Result<()> {
        self.validate_persistent_payload_refs_with_pending(payload, &BTreeSet::new())
    }

    pub(crate) fn validate_persistent_payload_refs_with_pending(
        &self,
        payload: &ObjectPayload,
        pending_in_place: &BTreeSet<ObjectId>,
    ) -> Result<()> {
        let values = match payload {
            ObjectPayload::Struct(fields) => fields.as_slice(),
            ObjectPayload::Array(elements) => elements.as_slice(),
        };
        for value in values {
            let ObjectValue::Ref(Some(object_id)) = value else {
                continue;
            };
            let Ok(slot) = self.live_slot(*object_id) else {
                bail!(VOLATILE_GC_REF_PROMOTION_UNIMPLEMENTED);
            };
            ensure!(
                slot.persistent || (slot.workspace_shared && pending_in_place.contains(object_id)),
                VOLATILE_GC_REF_PROMOTION_UNIMPLEMENTED
            );
        }
        Ok(())
    }

    pub(crate) fn is_workspace_shared_volatile(&self, object_id: ObjectId) -> Result<bool> {
        let slot = self.live_slot(object_id)?;
        Ok(slot.workspace_shared && !slot.persistent)
    }

    pub(crate) fn free(&mut self, object_id: ObjectId) -> Result<bool> {
        let shared_persistent = self.shared_region_runtime.is_some()
            && self
                .live_slot(object_id)
                .map(|slot| slot.persistent)
                .unwrap_or(false);
        if !self.clear_live_slot_for_volatile_gc(object_id)? {
            return Ok(false);
        }
        self.bump_object_version()?;
        if !shared_persistent {
            self.free_list.push(object_id);
        }
        Ok(true)
    }

    pub(crate) fn live_slot(&self, object_id: ObjectId) -> Result<&ObjectTableSlot> {
        let index = object_slot_index(object_id)?;
        self.slots
            .get(index)
            .and_then(Option::as_ref)
            .with_context(|| format!("object table slot is not live: {object_id:?}"))
    }

    pub(crate) fn clear_live_slot_for_volatile_gc(&mut self, object_id: ObjectId) -> Result<bool> {
        let index = object_slot_index(object_id)?;
        if index >= self.slots.len() {
            return Ok(false);
        }
        if self.slots[index].is_none() {
            return Ok(false);
        }
        self.slots.entries.remove(&index);
        if let Some(handle) = self.objects_to_transaction_ref_handles.remove(&object_id) {
            self.retire_transaction_ref_handle(handle);
            self.transaction_ref_handles_to_objects.remove(&handle);
        }
        if let Some(gc_ref) = self.object_to_live_bridge_gc_ref.remove(&object_id) {
            self.live_bridge_gc_refs_to_objects.remove(&gc_ref);
        }
        self.live_count = self
            .live_count
            .checked_sub(1)
            .context("object table live count underflow")?;
        Ok(true)
    }

    /// After an in-place home update, advance the slot's own version the way a
    /// publication install does, for stores without a shared runtime.
    pub(crate) fn note_home_updated(&mut self, object_id: ObjectId) -> Result<()> {
        let version = self.bump_object_version()?;
        self.live_slot(object_id)?;
        let index = object_slot_index(object_id)?;
        self.slots[index]
            .as_mut()
            .with_context(|| format!("object table slot is not live: {object_id:?}"))?
            .version = version;
        Ok(())
    }

    pub(crate) fn bump_object_version(&mut self) -> Result<u64> {
        self.next_version = self
            .next_version
            .checked_add(1)
            .context("object table version overflow")?;
        Ok(self.next_version)
    }

    pub(crate) fn bump_record_version(&mut self) -> Result<u32> {
        self.next_record_version = self
            .next_record_version
            .checked_add(1)
            .context("object record version overflow")?;
        Ok(self.next_record_version)
    }

    pub(crate) fn clear_volatile_index(&mut self) {
        self.slots.clear();
        self.free_list.clear();
        self.transaction_ref_handles_to_objects.clear();
        self.objects_to_transaction_ref_handles.clear();
        self.reserved_transaction_ref_handles.clear();
        self.retired_transaction_ref_ranges.clear();
        self.next_transaction_ref_handle = FIRST_TRANSACTION_OBJECT_REF_HANDLE;
        self.live_bridge_gc_refs_to_objects.clear();
        self.object_to_live_bridge_gc_ref.clear();
        self.next_version = 0;
        self.next_record_version = 0;
        self.live_count = 0;
        self.pending_gc_visits = 0;
    }

    pub(crate) fn rebuild_free_list_holes(&mut self) -> Result<()> {
        self.free_list.clear();
        if self.shared_region_runtime.is_some() {
            return Ok(());
        }
        // Only explicit tombstones are reusable. Unmaterialized gaps below the
        // high-water mark are not allocated into a max-ID-sized free list.
        for (index, slot) in self.slots.indexed() {
            if slot.is_none() {
                self.free_list.push(ObjectId {
                    object_index: u64::try_from(index).context("slot index does not fit u64")?,
                });
            }
        }
        Ok(())
    }

    pub(crate) fn rebuild_volatile_index_from_heap(&mut self) -> Result<()> {
        let allocation_frontier = self.slots.len();
        self.clear_volatile_index();
        self.slots.resize(allocation_frontier, None);

        let mut latest_by_object =
            BTreeMap::<ObjectId, (object_heap::TxRecordHandle, object_heap::TxObjectHeader)>::new();
        for (handle, header) in self.heap.published_records() {
            let object_id = ObjectId {
                object_index: header.object_id,
            };
            self.next_record_version = self.next_record_version.max(header.version);
            match latest_by_object.get(&object_id) {
                Some((_, current)) if current.version >= header.version => {}
                _ => {
                    latest_by_object.insert(object_id, (handle, header));
                }
            }
        }

        if let Some(max_object_id) = latest_by_object.keys().map(|id| id.object_index).max() {
            let slot_len = usize::try_from(
                max_object_id
                    .checked_add(1)
                    .context("object slot range overflow")?,
            )
            .context("object slot range does not fit usize")?;
            self.slots.resize(slot_len.max(allocation_frontier), None);
        }

        for (object_id, (handle, header)) in latest_by_object {
            let index = object_slot_index(object_id)?;
            let kind = object_kind_from_u16(header.kind)?;
            let version = self.bump_object_version()?;
            self.slots[index] = Some(ObjectTableSlot {
                kind,
                version,
                type_layout_id: header.type_layout_id,
                runtime_type_index: None,
                persistent: true,
                workspace_shared: false,
                current_record: handle,
                gc_visit_epoch: 0,
                gc_scanned_epoch: 0,
            });
            self.live_count = self
                .live_count
                .checked_add(1)
                .context("object table live count overflow during rebuild")?;
        }

        self.rebuild_free_list_holes()?;
        Ok(())
    }

    fn rebuild_slots_for_recovered_winners(
        &mut self,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
    ) -> Result<()> {
        if let Some(slot_len) = rebuild_recovered_slots_len(winners)? {
            self.slots.resize(slot_len, None);
        }
        Ok(())
    }

    fn install_recovered_slot_from_handle(
        &mut self,
        winner: &crate::runtime::vm::RecoveredObjectWinner,
        handle: object_heap::TxRecordHandle,
    ) -> Result<()> {
        let object_id = ObjectId {
            object_index: winner.object_id,
        };
        let index = object_slot_index(object_id)?;
        ensure!(
            self.slots.get(index).is_some(),
            "recovered object slot is outside slot range"
        );
        ensure!(
            self.slots[index].is_none(),
            "recovered object slot is already occupied"
        );

        let header = self.heap.header(handle)?;
        let kind = object_kind_from_u16(header.kind)?;
        let type_layout_id = TypeLayoutId::new(header.type_layout_id)
            .context("recovered object record type layout id cannot be zero")?;

        ensure!(
            header.object_id == winner.object_id,
            "recovered object record id does not match winner"
        );
        ensure!(
            header.version == winner.version,
            "recovered object record version does not match winner"
        );
        ensure!(
            header.kind == winner.kind,
            "recovered object record kind does not match winner"
        );
        ensure!(
            header.type_layout_id == winner.type_layout_id,
            "recovered object record type layout id does not match winner"
        );
        self.validate_type_layout_for_object_kind(kind, type_layout_id)?;

        self.next_record_version = self.next_record_version.max(header.version);
        let version = self.bump_object_version()?;
        self.slots[index] = Some(ObjectTableSlot {
            kind,
            version,
            type_layout_id: header.type_layout_id,
            runtime_type_index: None,
            persistent: true,
            workspace_shared: false,
            current_record: handle,
            gc_visit_epoch: 0,
            gc_scanned_epoch: 0,
        });
        self.live_count = self
            .live_count
            .checked_add(1)
            .context("object table live count overflow during recovery rebuild")?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn rebuild_from_recovered_object_winners(
        &mut self,
        recovered_type_layouts: &TypeLayoutRegistry,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        source: &dyn MappedRegionSource,
    ) -> Result<()> {
        self.clear_volatile_index();
        self.heap = self.heap.replacement();
        self.install_recovered_type_layouts(recovered_type_layouts)?;
        self.rebuild_slots_for_recovered_winners(winners)?;

        for winner in winners {
            let record_bytes = copied_recovered_winner_record_bytes(winner, source)?;
            let handle = self.heap.install_record_bytes(&record_bytes)?;
            self.install_recovered_slot_from_handle(winner, handle)?;
        }

        self.rebuild_free_list_holes()?;
        Ok(())
    }

    pub(crate) fn rebuild_from_mapped_recovered_object_winners(
        &mut self,
        recovered_type_layouts: &TypeLayoutRegistry,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<()> {
        self.rebuild_from_mapped_recovered_object_winners_selected(
            recovered_type_layouts,
            winners,
            mapped_source,
            |_| Ok(true),
        )
    }

    /// Select without allocating another winner vector or live-identity set.
    /// The input winner slice and the resident heap index are still unbounded.
    pub(crate) fn rebuild_from_mapped_recovered_object_winners_selected(
        &mut self,
        recovered_type_layouts: &TypeLayoutRegistry,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
        mut selected: impl FnMut(ObjectId) -> Result<bool>,
    ) -> Result<()> {
        self.clear_volatile_index();
        self.heap = self.heap.replacement();
        self.install_recovered_type_layouts(recovered_type_layouts)?;
        self.rebuild_slots_for_recovered_winners(winners)?;

        for winner in winners {
            if !selected(ObjectId {
                object_index: winner.object_id,
            })? {
                continue;
            }
            let mut handle = None;
            winner.with_source_record_bytes(&*mapped_source, &mut |record_bytes| {
                handle = Some(self.heap.install_mapped_persistent_record(
                    winner,
                    mapped_source.clone(),
                    record_bytes,
                )?);
                Ok(())
            })?;
            let handle = handle.context("mapped recovered object was not installed")?;
            self.install_recovered_slot_from_handle(winner, handle)?;
        }

        self.rebuild_free_list_holes()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn rebuild_reachable_from_recovered_object_winners(
        &mut self,
        recovered_type_layouts: &TypeLayoutRegistry,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        root_object_ids: &[u64],
        source: &dyn MappedRegionSource,
    ) -> Result<PersistentRecoveryGcReport> {
        let report = Self::persistent_recovery_gc_report(
            recovered_type_layouts,
            winners,
            root_object_ids,
            source,
        )?;
        let reachable_winners = winners
            .iter()
            .filter(|winner| {
                report.mark.reachable.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut rebuilt = ObjectTable::default();
        rebuilt.rebuild_from_recovered_object_winners(
            recovered_type_layouts,
            &reachable_winners,
            source,
        )?;
        *self = rebuilt;
        Ok(report)
    }

    pub(crate) fn rebuild_reachable_from_mapped_recovered_object_winners(
        &mut self,
        recovered_type_layouts: &TypeLayoutRegistry,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        root_object_ids: &[u64],
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<PersistentRecoveryGcReport> {
        let report = Self::persistent_recovery_gc_report_mapped(
            recovered_type_layouts,
            winners,
            root_object_ids,
            mapped_source.clone(),
        )?;
        let reachable_winners = winners
            .iter()
            .filter(|winner| {
                report.mark.reachable.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut rebuilt = ObjectTable::default();
        rebuilt.rebuild_from_mapped_recovered_object_winners(
            recovered_type_layouts,
            &reachable_winners,
            mapped_source,
        )?;
        *self = rebuilt;
        Ok(report)
    }

    #[cfg(test)]
    pub(crate) fn persistent_recovery_gc_report(
        recovered_type_layouts: &TypeLayoutRegistry,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        root_object_ids: &[u64],
        source: &dyn MappedRegionSource,
    ) -> Result<PersistentRecoveryGcReport> {
        let winner_map = winners.iter().try_fold(
            BTreeMap::<u64, &crate::runtime::vm::RecoveredObjectWinner>::new(),
            |mut winners_by_id, winner| {
                ensure!(
                    winners_by_id.insert(winner.object_id, winner).is_none(),
                    "duplicate recovered object winner for object id {}",
                    winner.object_id
                );
                Ok(winners_by_id)
            },
        )?;
        let mut layout_table = ObjectTable::default();
        layout_table.install_recovered_type_layouts(recovered_type_layouts)?;

        let mut reachable = BTreeSet::new();
        let mut grey = Vec::new();
        let mut dangling_refs = Vec::new();
        let mut invalid_roots = Vec::new();

        for &object_index in root_object_ids {
            let root = ObjectId { object_index };
            if winner_map.contains_key(&object_index) {
                if reachable.insert(root) {
                    grey.push(root);
                }
            } else {
                invalid_roots.push(PersistentRootError {
                    root,
                    kind: PersistentRootErrorKind::Missing,
                });
            }
        }

        while let Some(object) = grey.pop() {
            let winner = winner_map
                .get(&object.object_index)
                .copied()
                .context("reachable recovered object winner disappeared")?;
            for child in Self::trace_recovered_winner_object_ids(&layout_table, winner, source)? {
                if winner_map.contains_key(&child.object_index) {
                    if reachable.insert(child) {
                        grey.push(child);
                    }
                } else {
                    dangling_refs.push(DanglingObjectRef {
                        from: object,
                        to: child,
                        kind: DanglingObjectRefKind::Missing,
                    });
                }
            }
        }

        let unreachable_persistent = winner_map
            .keys()
            .map(|&object_index| ObjectId { object_index })
            .filter(|object_id| !reachable.contains(object_id))
            .collect::<BTreeSet<_>>();
        let mark = PersistentObjectMarkReport {
            reachable,
            unreachable_persistent,
            dangling_refs,
            invalid_roots,
        };
        let installed_winners = winners
            .iter()
            .filter(|winner| {
                mark.reachable.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .map(|winner| winner.object_id)
            .collect::<Vec<_>>();
        let skipped_unreachable_winners = winners
            .iter()
            .filter(|winner| {
                mark.unreachable_persistent.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .map(|winner| winner.object_id)
            .collect::<Vec<_>>();
        let reachable_record_locations = winners
            .iter()
            .filter(|winner| {
                mark.reachable.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .map(recovered_record_location_from_winner)
            .collect::<Vec<_>>();
        let unreachable_record_locations = winners
            .iter()
            .filter(|winner| {
                mark.unreachable_persistent.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .map(recovered_record_location_from_winner)
            .collect::<Vec<_>>();
        Ok(PersistentRecoveryGcReport {
            mark,
            installed_winners,
            skipped_unreachable_winners,
            reachable_record_locations,
            unreachable_record_locations,
        })
    }

    pub(crate) fn persistent_recovery_gc_report_mapped(
        recovered_type_layouts: &TypeLayoutRegistry,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        root_object_ids: &[u64],
        mapped_source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<PersistentRecoveryGcReport> {
        let winner_map = winners.iter().try_fold(
            BTreeMap::<u64, &crate::runtime::vm::RecoveredObjectWinner>::new(),
            |mut winners_by_id, winner| {
                ensure!(
                    winners_by_id.insert(winner.object_id, winner).is_none(),
                    "duplicate recovered object winner for object id {}",
                    winner.object_id
                );
                Ok(winners_by_id)
            },
        )?;
        let mut layout_table = ObjectTable::default();
        layout_table.install_recovered_type_layouts(recovered_type_layouts)?;

        let mut reachable = BTreeSet::new();
        let mut grey = Vec::new();
        let mut dangling_refs = Vec::new();
        let mut invalid_roots = Vec::new();

        for &object_index in root_object_ids {
            let root = ObjectId { object_index };
            if winner_map.contains_key(&object_index) {
                if reachable.insert(root) {
                    grey.push(root);
                }
            } else {
                invalid_roots.push(PersistentRootError {
                    root,
                    kind: PersistentRootErrorKind::Missing,
                });
            }
        }

        while let Some(object) = grey.pop() {
            let winner = winner_map
                .get(&object.object_index)
                .copied()
                .context("reachable recovered object winner disappeared")?;
            for child in Self::trace_recovered_winner_object_ids_mapped(
                &layout_table,
                winner,
                &*mapped_source,
            )? {
                if winner_map.contains_key(&child.object_index) {
                    if reachable.insert(child) {
                        grey.push(child);
                    }
                } else {
                    dangling_refs.push(DanglingObjectRef {
                        from: object,
                        to: child,
                        kind: DanglingObjectRefKind::Missing,
                    });
                }
            }
        }

        let unreachable_persistent = winner_map
            .keys()
            .map(|&object_index| ObjectId { object_index })
            .filter(|object_id| !reachable.contains(object_id))
            .collect::<BTreeSet<_>>();
        let mark = PersistentObjectMarkReport {
            reachable,
            unreachable_persistent,
            dangling_refs,
            invalid_roots,
        };
        let installed_winners = winners
            .iter()
            .filter(|winner| {
                mark.reachable.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .map(|winner| winner.object_id)
            .collect::<Vec<_>>();
        let skipped_unreachable_winners = winners
            .iter()
            .filter(|winner| {
                mark.unreachable_persistent.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .map(|winner| winner.object_id)
            .collect::<Vec<_>>();
        let reachable_record_locations = winners
            .iter()
            .filter(|winner| {
                mark.reachable.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .map(recovered_record_location_from_winner)
            .collect::<Vec<_>>();
        let unreachable_record_locations = winners
            .iter()
            .filter(|winner| {
                mark.unreachable_persistent.contains(&ObjectId {
                    object_index: winner.object_id,
                })
            })
            .map(recovered_record_location_from_winner)
            .collect::<Vec<_>>();
        Ok(PersistentRecoveryGcReport {
            mark,
            installed_winners,
            skipped_unreachable_winners,
            reachable_record_locations,
            unreachable_record_locations,
        })
    }

    #[cfg(test)]
    pub(crate) fn trace_recovered_winner_object_ids(
        layouts: &ObjectTable,
        winner: &crate::runtime::vm::RecoveredObjectWinner,
        source: &dyn MappedRegionSource,
    ) -> Result<Vec<ObjectId>> {
        let record_bytes = copied_recovered_winner_record_bytes(winner, source)?;
        let header = TxObjectHeader::read_from_prefix(&record_bytes)?;
        let kind = object_kind_from_u16(header.kind)?;
        let type_layout_id = TypeLayoutId::new(header.type_layout_id)
            .context("recovered object record type layout id cannot be zero")?;

        ensure!(
            header.object_id == winner.object_id,
            "recovered object record id does not match winner"
        );
        ensure!(
            header.version == winner.version,
            "recovered object record version does not match winner"
        );
        ensure!(
            header.kind == winner.kind,
            "recovered object record kind does not match winner"
        );
        ensure!(
            header.type_layout_id == winner.type_layout_id,
            "recovered object record type layout id does not match winner"
        );
        layouts.validate_type_layout_for_object_kind(kind, type_layout_id)?;

        let mut heap = object_heap::ObjectHeap::default();
        let handle = heap.install_record_bytes(&record_bytes)?;
        if uses_placeholder_persistent_trace_fallback(type_layout_id) {
            return heap.trace_object_ids(handle);
        }
        let layout = layouts.require_type_layout(type_layout_id)?;
        let payload = heap.payload_bytes(handle)?;
        let mut out = Vec::new();
        object_heap::trace_object_refs_with_layout(layout, &payload, &mut out)?;
        Ok(out)
    }

    pub(crate) fn trace_recovered_winner_object_ids_mapped(
        layouts: &ObjectTable,
        winner: &crate::runtime::vm::RecoveredObjectWinner,
        mapped_source: &dyn MappedRegionSource,
    ) -> Result<Vec<ObjectId>> {
        let mut traced = None;
        winner.with_source_record_bytes(mapped_source, &mut |record_bytes| {
            let header = TxObjectHeader::read_from_prefix(record_bytes)?;
            let kind = object_kind_from_u16(header.kind)?;
            let type_layout_id = TypeLayoutId::new(header.type_layout_id)
                .context("recovered object record type layout id cannot be zero")?;

            ensure!(
                header.object_id == winner.object_id,
                "recovered object record id does not match winner"
            );
            ensure!(
                header.version == winner.version,
                "recovered object record version does not match winner"
            );
            ensure!(
                header.kind == winner.kind,
                "recovered object record kind does not match winner"
            );
            ensure!(
                header.type_layout_id == winner.type_layout_id,
                "recovered object record type layout id does not match winner"
            );
            layouts.validate_type_layout_for_object_kind(kind, type_layout_id)?;

            let array_length = if header.kind == ObjectKind::Array as u16 {
                ensure!(
                    record_bytes.len() >= core::mem::size_of::<object_heap::TxArrayHeader>(),
                    "serialized array record is shorter than expected"
                );
                Some(u32::from_le_bytes(
                    record_bytes[core::mem::size_of::<TxObjectHeader>()
                        ..core::mem::size_of::<TxObjectHeader>() + core::mem::size_of::<u32>()]
                        .try_into()
                        .unwrap(),
                ))
            } else {
                None
            };
            let payload_start = object_heap::payload_offset_for_recovery(array_length);
            let payload = record_bytes
                .get(payload_start..)
                .context("mapped recovered object payload is out of bounds")?;
            let mut out = Vec::new();
            if uses_placeholder_persistent_trace_fallback(type_layout_id) {
                let decoded = object_heap::decode_payload_bytes_for_recovery(
                    header,
                    array_length,
                    record_bytes,
                )?;
                match decoded {
                    ObjectPayload::Struct(fields) | ObjectPayload::Array(fields) => {
                        out.extend(fields.into_iter().filter_map(|value| match value {
                            ObjectValue::Ref(Some(object_id)) => Some(object_id),
                            _ => None,
                        }));
                    }
                }
            } else {
                let layout = layouts.require_type_layout(type_layout_id)?;
                object_heap::trace_object_refs_with_layout(layout, payload, &mut out)?;
            }
            traced = Some(out);
            Ok(())
        })?;
        traced.context("mapped recovered object was not traced")
    }

    #[cfg(test)]
    pub(crate) fn current_record_handle_for_test(
        &self,
        object_id: ObjectId,
    ) -> Result<object_heap::TxRecordHandle> {
        Ok(self.live_slot(object_id)?.current_record)
    }

    /// Byte offset of a persistent object's current mapped record, if any.
    #[cfg(test)]
    pub(crate) fn mapped_record_offset_for_test(&self, object_id: ObjectId) -> Result<Option<u64>> {
        let slot = self.live_slot(object_id)?;
        Ok(self
            .heap
            .mapped_record_source(slot.current_record)?
            .map(|source| source.location.data_record_offset))
    }

    #[cfg(test)]
    pub(crate) fn pending_publication_for_test(
        &self,
        object_id: ObjectId,
    ) -> Result<persist::PendingPublication> {
        self.object_pending_publication(object_id)
    }

    #[cfg(test)]
    pub(crate) fn rebuild_from_recovery_with_source_for_test(
        &mut self,
        recovered_type_layouts: &TypeLayoutRegistry,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<()> {
        self.rebuild_from_mapped_recovered_object_winners(recovered_type_layouts, winners, source)
    }

    #[cfg(test)]
    pub(crate) fn rebuild_reachable_from_recovery_with_source_for_test(
        &mut self,
        recovered_type_layouts: &TypeLayoutRegistry,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
        root_object_ids: &[u64],
        source: Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
    ) -> Result<PersistentRecoveryGcReport> {
        self.rebuild_reachable_from_mapped_recovered_object_winners(
            recovered_type_layouts,
            winners,
            root_object_ids,
            source,
        )
    }

    #[cfg(test)]
    pub(crate) fn allocate_payload_with_type_layout_id_for_test(
        &mut self,
        payload: ObjectPayload,
        type_layout_id: TypeLayoutId,
    ) -> Result<ObjectId> {
        self.allocate_payload_with_type_layout_id(payload, type_layout_id, false)
    }

    pub(crate) fn validate_type_layout_for_object_kind(
        &self,
        kind: ObjectKind,
        type_layout_id: TypeLayoutId,
    ) -> Result<()> {
        let layout = self.require_type_layout(type_layout_id)?;
        ensure!(
            persistent_type_kind_matches_object_kind(layout.kind(), kind),
            "persistent type layout kind {:?} does not match object kind {:?}",
            layout.kind(),
            kind
        );
        Ok(())
    }

    pub(crate) fn persistent_object_ids(&self) -> Result<BTreeSet<ObjectId>> {
        let mut objects = BTreeSet::new();
        for (index, slot) in self.slots.indexed() {
            if slot.as_ref().is_some_and(|slot| slot.persistent) {
                objects.insert(ObjectId {
                    object_index: u64::try_from(index)
                        .context("object table slot index does not fit u64")?,
                });
            }
        }
        Ok(objects)
    }

    pub(super) fn apply_volatile_persistent_sweep_uncoordinated(
        &mut self,
        mark: &PersistentObjectMarkReport,
    ) -> Result<PersistentVolatileSweepReport> {
        mark.ensure_sweepable()?;
        let mut report = PersistentVolatileSweepReport::default();
        for object_id in self.persistent_object_ids()? {
            if mark.reachable.contains(&object_id) {
                report.retained_objects.push(object_id);
            } else {
                self.clear_live_slot_for_volatile_gc(object_id)?;
                report.removed_objects.push(object_id);
            }
        }
        self.rebuild_free_list_holes()?;
        Ok(report)
    }

    pub(super) fn persistent_mark_sweep_from_roots_uncoordinated<I>(
        &mut self,
        roots: I,
    ) -> Result<PersistentMarkSweepReport>
    where
        I: IntoIterator<Item = ObjectId>,
    {
        let mark = PersistentObjectMarker::mark(self, roots)?;
        let sweep = self.apply_volatile_persistent_sweep_uncoordinated(&mark)?;
        Ok(PersistentMarkSweepReport { mark, sweep })
    }

    #[cfg(test)]
    pub(super) fn persistent_mark_sweep_from_roots_uncoordinated_for_test<I>(
        &mut self,
        roots: I,
    ) -> Result<PersistentMarkSweepReport>
    where
        I: IntoIterator<Item = ObjectId>,
    {
        self.persistent_mark_sweep_from_roots_uncoordinated(roots)
    }

    #[cfg(test)]
    pub(crate) fn current_record_is_persistent_mapped_for_test(
        &self,
        object_id: ObjectId,
    ) -> Result<bool> {
        let handle = self.live_slot(object_id)?.current_record;
        self.heap.is_persistent_mapped_for_test(handle)
    }
}

pub(super) fn recovered_record_location_from_winner(
    winner: &crate::runtime::vm::RecoveredObjectWinner,
) -> object_gc::PersistentRecoveredRecordLocation {
    let durable_record_len = winner
        .durable_data_record_len()
        .expect("persistent recovered record length overflow");
    object_gc::PersistentRecoveredRecordLocation {
        object_id: ObjectId {
            object_index: winner.object_id,
        },
        version: winner.version,
        data_block: winner.data_block,
        data_offset: winner.data_offset,
        record_len: durable_record_len,
    }
}

#[cfg(test)]
fn copied_recovered_winner_record_bytes(
    winner: &crate::runtime::vm::RecoveredObjectWinner,
    source: &dyn MappedRegionSource,
) -> Result<Vec<u8>> {
    let mut record_bytes = Vec::new();
    winner.with_source_record_bytes(source, &mut |bytes| {
        record_bytes.extend_from_slice(bytes);
        Ok(())
    })?;
    Ok(record_bytes)
}

fn rebuild_recovered_slots_len(
    winners: &[crate::runtime::vm::RecoveredObjectWinner],
) -> Result<Option<usize>> {
    winners
        .iter()
        .map(|winner| winner.object_id)
        .max()
        .map(|max_object_id| {
            usize::try_from(
                max_object_id
                    .checked_add(1)
                    .context("object slot range overflow")?,
            )
            .context("object slot range does not fit usize")
        })
        .transpose()
}

fn durable_data_record_offset(data_block: u32, data_offset: u32) -> Result<usize> {
    let block = usize::try_from(data_block).context("durable data block overflow")?;
    let offset = usize::try_from(data_offset).context("durable data offset overflow")?;
    ensure!(
        offset < BLOCK_SIZE,
        "durable data offset exceeds block size"
    );
    block
        .checked_mul(BLOCK_SIZE)
        .and_then(|base| base.checked_add(offset))
        .context("durable data record offset overflow")
}

/// Retires whole-dead object-data chunks in a recovered file-backed region image.
pub fn retire_unreachable_object_chunks_for_test(
    path: &Path,
    unreachable_object_ids: &[u64],
) -> Result<Vec<u32>> {
    let recovered =
        crate::runtime::vm::block_region::reopen_and_recover_file_backed_region_for_runtime(path)?;
    let unreachable_object_ids = unreachable_object_ids
        .iter()
        .copied()
        .collect::<BTreeSet<_>>();
    let mut reachable = Vec::new();
    let mut unreachable = Vec::new();

    // This explicit test operation partitions the committed record inventory
    // supplied by the caller, including unrooted records. Normal recovery only
    // materializes the closure of durable and required GC-resume roots.
    let (_, versions) = recovered.committed_object_floors()?;
    let candidates = versions.into_keys().collect::<Vec<_>>();
    for winner in recovered.materialize_selected_object_records(&candidates)? {
        let location = recovered_record_location_from_winner(&winner);
        if unreachable_object_ids.contains(&winner.object_id) {
            unreachable.push(location);
        } else {
            reachable.push(location);
        }
    }

    let mut region =
        crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_for_test(path)?;
    let retired = region.retire_whole_dead_object_chunks(&reachable, &unreachable)?;
    region.fence()?;
    Ok(retired)
}

pub(super) fn default_type_layout_id_for_kind(kind: ObjectKind) -> TypeLayoutId {
    match kind {
        ObjectKind::Struct => TypeLayoutId::DEFAULT_STRUCT,
        ObjectKind::Array => TypeLayoutId::DEFAULT_ARRAY,
        ObjectKind::I31 => TypeLayoutId::BUILTIN_I31,
        ObjectKind::Extern => TypeLayoutId::BUILTIN_EXTERN,
        ObjectKind::Func => TypeLayoutId::BUILTIN_FUNC,
    }
}

fn persistent_type_kind_matches_object_kind(
    type_kind: PersistentTypeKind,
    object_kind: ObjectKind,
) -> bool {
    matches!(
        (type_kind, object_kind),
        (PersistentTypeKind::Struct, ObjectKind::Struct)
            | (PersistentTypeKind::Array, ObjectKind::Array)
            | (PersistentTypeKind::I31, ObjectKind::I31)
            | (PersistentTypeKind::Extern, ObjectKind::Extern)
            | (PersistentTypeKind::Func, ObjectKind::Func)
    )
}

fn uses_placeholder_persistent_trace_fallback(type_layout_id: TypeLayoutId) -> bool {
    matches!(
        type_layout_id,
        TypeLayoutId::DEFAULT_STRUCT | TypeLayoutId::DEFAULT_ARRAY
    )
}

fn is_builtin_type_layout_id(type_layout_id: TypeLayoutId) -> bool {
    matches!(
        type_layout_id,
        TypeLayoutId::DEFAULT_STRUCT
            | TypeLayoutId::DEFAULT_ARRAY
            | TypeLayoutId::BUILTIN_I31
            | TypeLayoutId::BUILTIN_EXTERN
            | TypeLayoutId::BUILTIN_FUNC
    )
}

fn builtin_type_layouts() -> [PersistentTypeLayout; 5] {
    [
        PersistentTypeLayout::Struct {
            id: TypeLayoutId::DEFAULT_STRUCT,
            fingerprint: 0x5354_5255_4354_0001,
            body_size: 0,
            fields: Vec::new(),
        },
        PersistentTypeLayout::Array {
            id: TypeLayoutId::DEFAULT_ARRAY,
            fingerprint: 0x4152_5241_5900_0001,
            element_size: 0,
            element_kind: TraceSlotKind::Scalar,
        },
        PersistentTypeLayout::Scalar {
            id: TypeLayoutId::BUILTIN_I31,
            fingerprint: 0x4933_3100_0000_0001,
            kind: PersistentTypeKind::I31,
        },
        PersistentTypeLayout::Scalar {
            id: TypeLayoutId::BUILTIN_EXTERN,
            fingerprint: 0x4558_5445_524e_0001,
            kind: PersistentTypeKind::Extern,
        },
        PersistentTypeLayout::Scalar {
            id: TypeLayoutId::BUILTIN_FUNC,
            fingerprint: 0x4655_4e43_0000_0001,
            kind: PersistentTypeKind::Func,
        },
    ]
}

fn object_slot_index(object_id: ObjectId) -> Result<usize> {
    let index =
        usize::try_from(object_id.object_index).context("object id does not fit host usize")?;
    ensure!(index < usize::MAX, "object slot high water overflow");
    Ok(index)
}

#[cfg(test)]
mod sparse_gc_access_tests {
    use super::*;

    fn persistent(table: &mut ObjectTable) -> ObjectId {
        table
            .allocate_payload_with_type_layout_id(
                ObjectPayload::Struct(vec![]),
                TypeLayoutId::DEFAULT_STRUCT,
                true,
            )
            .unwrap()
    }

    #[test]
    fn sparse_gc_high_ids_keep_aliases_and_allocation_frontier() {
        let runtime = TransactionRegionRuntime::default();
        let high = (usize::MAX as u64 / 4).min(1 << 40);
        runtime
            .observe_persistent_object_allocation_frontier(high)
            .unwrap();
        let mut table = ObjectTable::default();
        table.set_shared_region_runtime(Some(runtime));
        let object = persistent(&mut table);
        assert_eq!(object.object_index, high);
        assert_eq!(table.slot_count(), high as usize + 1);
        assert_eq!(table.slots.entries.len(), 1);
        assert!(table.free_list.is_empty());
        let handle = table.transaction_ref_handle_for_object_id(object).unwrap();
        assert_eq!(
            table.transaction_ref_handle_for_object_id(object).unwrap(),
            handle
        );
        assert_eq!(
            table.object_id_for_transaction_ref_handle(handle).unwrap(),
            object
        );
        assert_eq!(table.next_gc_slot(None), Some((object, true)));
        assert_eq!(table.next_persistent_object(None), Some(object));
        assert!(table.free(object).unwrap());
        assert!(table.object_id_for_transaction_ref_handle(handle).is_err());
        let replacement = persistent(&mut table);
        assert_eq!(replacement.object_index, high + 1);
        assert_ne!(
            table
                .transaction_ref_handle_for_object_id(replacement)
                .unwrap(),
            handle
        );
        assert_eq!(table.slots.entries.len(), 1);
    }

    #[test]
    fn sparse_gc_extreme_ids_fail_without_allocation_or_highwater_wrap() {
        assert!(
            object_slot_index(ObjectId {
                object_index: u64::MAX
            })
            .is_err()
        );
        let runtime = TransactionRegionRuntime::default();
        runtime
            .observe_persistent_object_allocation_frontier(u64::MAX)
            .unwrap();
        let mut table = ObjectTable::default();
        table.set_shared_region_runtime(Some(runtime));
        assert!(
            table
                .allocate_payload_with_type_layout_id(
                    ObjectPayload::Struct(vec![]),
                    TypeLayoutId::DEFAULT_STRUCT,
                    true,
                )
                .is_err()
        );
        assert_eq!(table.slot_count(), 0);
        assert!(table.slots.entries.is_empty());
        // The largest representable high-water mark is metadata, not RAM.
        table.slots.resize(usize::MAX, None);
        assert_eq!(table.slot_count(), usize::MAX);
        assert_eq!(table.next_gc_slot(None), None);
    }

    #[test]
    fn sparse_gc_cleanup_skips_cleared_ids_and_charges_volatile_candidates() {
        let mut table = ObjectTable::default();
        let tombstone = persistent(&mut table);
        let volatile = table.allocate_struct(vec![]).unwrap();
        let dead = persistent(&mut table);
        table.clear_live_slot_for_volatile_gc(tombstone).unwrap();
        assert_eq!(table.metadata_entry_count_for_test(), 2);
        assert_eq!(table.next_gc_slot(None), Some((volatile, false)));
        let runtime = TransactionRegionRuntime::default();
        let high = (usize::MAX as u64 / 4).min(1 << 40);
        runtime
            .observe_persistent_object_allocation_frontier(high)
            .unwrap();
        table.set_shared_region_runtime(Some(runtime));
        let live = persistent(&mut table);
        let handle = table.transaction_ref_handle_for_object_id(live).unwrap();
        let mut cursor = ObjectSlotCursor::default();
        let zero = table
            .persistent_gc_cleanup_step(&mut cursor, 0, |_| panic!())
            .unwrap();
        assert_eq!(zero.inspected, 0);
        assert_eq!(cursor.after, None);
        let mut membership_checks = Vec::new();
        for expected in [volatile, dead, live] {
            let step = table
                .persistent_gc_cleanup_step(&mut cursor, 1, |id| {
                    membership_checks.push(id);
                    Ok(id == live)
                })
                .unwrap();
            assert_eq!(step.inspected, 1);
            assert_eq!(cursor.after, Some(expected));
            assert_eq!(
                step.removed,
                if expected == dead { vec![dead] } else { vec![] }
            );
        }
        let end = table
            .persistent_gc_cleanup_step(&mut cursor, 1, |_| panic!())
            .unwrap();
        assert!(end.done);
        assert_eq!(membership_checks, vec![dead, live]);
        assert_eq!(
            table.object_id_for_transaction_ref_handle(handle).unwrap(),
            live
        );
        assert!(table.live_slot(volatile).is_ok());
        assert!(!table.contains_persistent_object(dead));
        assert_eq!(table.metadata_entry_count_for_test(), 2);
        assert_eq!(table.slot_count(), high as usize + 1);
    }

    #[test]
    fn sparse_gc_membership_errors_do_not_become_dead_objects() {
        let mut table = ObjectTable::default();
        let object = persistent(&mut table);
        let mut cursor = ObjectSlotCursor::default();
        assert!(
            table
                .persistent_gc_cleanup_step(&mut cursor, 1, |_| {
                    bail!("missing authoritative live page")
                })
                .is_err()
        );
        assert_eq!(cursor.after, None);
        assert!(!cursor.done);
        assert!(table.contains_persistent_object(object));
    }

    #[test]
    fn sparse_gc_runtime_cycle_uses_slot_marks_and_bounded_edges() {
        let mut table = ObjectTable::default();
        let a = table.allocate_struct(vec![]).unwrap();
        let b = table
            .allocate_struct(vec![ObjectValue::Ref(Some(a))])
            .unwrap();
        table
            .update_payload(
                a,
                ObjectPayload::Struct(vec![ObjectValue::Ref(Some(b)), ObjectValue::Ref(Some(b))]),
            )
            .unwrap();
        let epoch = table.begin_gc_visit_epoch().unwrap();
        assert!(table.mark_gc_visited(a, epoch).unwrap());
        assert!(!table.mark_gc_visited(a, epoch).unwrap());
        let stalled = table.trace_runtime_slot(a, 0, 19).unwrap();
        assert_eq!(stalled.inspected_slots, 0);
        for cursor in 0..2 {
            let edge = table.trace_runtime_slot(a, cursor, 20).unwrap();
            assert_eq!(edge.child, Some(b));
            assert_eq!(edge.inspected_slots, 1);
            assert_eq!(table.mark_gc_visited(b, epoch).unwrap(), cursor == 0);
        }
        assert!(table.mark_gc_scanned(a, epoch).unwrap());
        assert!(!table.mark_gc_scanned(a, epoch).unwrap());
        assert_eq!(
            table.next_gc_visit_candidate(epoch, None).unwrap(),
            Some((a, false))
        );
        assert_eq!(
            table.next_gc_visit_candidate(epoch, Some(a)).unwrap(),
            Some((b, true))
        );
        assert_eq!(table.trace_runtime_slot(b, 0, 20).unwrap().child, Some(a));
        assert!(!table.mark_gc_visited(a, epoch).unwrap());
        table.mark_gc_scanned(b, epoch).unwrap();
        assert!(!table.has_pending_gc_visits(epoch).unwrap());
        let next_epoch = table.begin_gc_visit_epoch().unwrap();
        assert!(table.mark_gc_visited(a, next_epoch).unwrap());
        assert!(table.mark_gc_visited(a, epoch).is_err());
        // Existing volatile collection still retains alias cycles from a root.
        let report = table.collect_volatile_objects([a]).unwrap();
        assert_eq!(report.reclaimed_objects, 0);
        assert_eq!(table.trace_runtime_slot(a, 0, 20).unwrap().child, Some(b));
    }
}

#[cfg(test)]
mod bounded_trace_tests {
    use super::super::type_layout::StructTraceField;
    use super::super::{DurableExternIdentity, DurableFuncIdentity};
    use super::*;

    fn struct_layout(id: u32, kinds: &[TraceSlotKind]) -> PersistentTypeLayout {
        PersistentTypeLayout::Struct {
            id: TypeLayoutId::new(id).unwrap(),
            fingerprint: u64::from(id),
            body_size: kinds.len() as u32 * 20,
            fields: kinds
                .iter()
                .enumerate()
                .map(|(index, kind)| StructTraceField {
                    field_index: index as u32,
                    field_offset: index as u32 * 20,
                    value_size: 20,
                    kind: *kind,
                })
                .collect(),
        }
    }

    fn allocate(
        table: &mut ObjectTable,
        layout: PersistentTypeLayout,
        payload: ObjectPayload,
    ) -> ObjectId {
        let id = layout.id();
        table.register_type_layout(layout).unwrap();
        table
            .allocate_payload_with_type_layout_id(payload, id, true)
            .unwrap()
    }

    fn scan(table: &ObjectTable, object: ObjectId) -> (Vec<ObjectId>, u64, u64) {
        let mut children = Vec::new();
        let mut cursor = 0;
        let mut bytes = 0;
        loop {
            let step = table.trace_persistent_slot(object, cursor, 20).unwrap();
            assert!(step.inspected_slots <= 1);
            assert!(step.bytes_read <= 20);
            assert_eq!(step.next_cursor, cursor + step.inspected_slots);
            children.extend(step.child);
            bytes += step.bytes_read;
            cursor = step.next_cursor;
            if step.done {
                break;
            }
            assert_eq!(step.inspected_slots, 1);
        }
        assert_eq!(children, table.trace_object_ids(object).unwrap());
        (children, cursor, bytes)
    }

    #[test]
    fn bounded_trace_struct_nulls_cycles_and_inline_leaves() {
        let mut table = ObjectTable::default();
        let kinds = [
            TraceSlotKind::Scalar,
            TraceSlotKind::ObjectRef,
            TraceSlotKind::ObjectRef,
            TraceSlotKind::ObjectRef,
            TraceSlotKind::ObjectRef,
            TraceSlotKind::ObjectRef,
        ];
        let a = allocate(
            &mut table,
            struct_layout(100, &kinds),
            ObjectPayload::Struct(vec![
                ObjectValue::I64(123),
                ObjectValue::Ref(None),
                ObjectValue::Ref(None),
                ObjectValue::I31(7),
                ObjectValue::FuncRef(DurableFuncIdentity {
                    module_fingerprint: 42,
                    function_index: 3,
                    type_layout_id: TypeLayoutId::BUILTIN_FUNC,
                }),
                ObjectValue::ExternRef(DurableExternIdentity {
                    namespace: 1,
                    handle: 2,
                    type_layout_id: TypeLayoutId::BUILTIN_EXTERN,
                }),
            ]),
        );
        let b = allocate(
            &mut table,
            struct_layout(101, &[TraceSlotKind::ObjectRef]),
            ObjectPayload::Struct(vec![ObjectValue::Ref(Some(a))]),
        );
        let mut fields = match table.payload(a).unwrap() {
            ObjectPayload::Struct(fields) => fields,
            _ => unreachable!(),
        };
        fields[1] = ObjectValue::Ref(Some(b));
        table
            .update_payload(a, ObjectPayload::Struct(fields))
            .unwrap();
        let handle = table.live_slot(a).unwrap().current_record;
        assert_eq!(scan(&table, a), (vec![b], 6, 100));
        assert_eq!(scan(&table, b), (vec![a], 1, 20));
        assert_eq!(table.live_slot(a).unwrap().current_record, handle);
    }

    #[test]
    fn bounded_trace_arrays_scalars_and_placeholders() {
        let mut table = ObjectTable::default();
        let leaf = table
            .allocate_payload_with_persistence(ObjectPayload::Struct(vec![]), true)
            .unwrap();
        for (id, kind, values, expected_bytes) in [
            (
                100,
                TraceSlotKind::ObjectRef,
                vec![
                    ObjectValue::Ref(None),
                    ObjectValue::I31(9),
                    ObjectValue::Ref(Some(leaf)),
                    ObjectValue::Ref(Some(leaf)),
                ],
                80,
            ),
            (
                101,
                TraceSlotKind::Scalar,
                vec![ObjectValue::I32(7), ObjectValue::I32(8)],
                0,
            ),
            (102, TraceSlotKind::ObjectRef, vec![], 0),
        ] {
            let object = allocate(
                &mut table,
                PersistentTypeLayout::Array {
                    id: TypeLayoutId::new(id).unwrap(),
                    fingerprint: id as u64,
                    element_size: if kind == TraceSlotKind::Scalar { 4 } else { 20 },
                    element_kind: kind,
                },
                ObjectPayload::Array(values),
            );
            assert_eq!(scan(&table, object).2, expected_bytes);
        }
        for payload in [
            ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(Some(leaf))]),
            ObjectPayload::Array(vec![ObjectValue::Ref(None), ObjectValue::Ref(Some(leaf))]),
        ] {
            let object = table
                .allocate_payload_with_persistence(payload, true)
                .unwrap();
            assert_eq!(scan(&table, object), (vec![leaf], 2, 40));
        }
        assert_eq!(scan(&table, leaf), (vec![], 0, 0));
    }

    #[test]
    fn bounded_trace_budget_cursor_and_scalar_progress() {
        let mut table = ObjectTable::default();
        let object = allocate(
            &mut table,
            struct_layout(100, &[TraceSlotKind::Scalar, TraceSlotKind::ObjectRef]),
            ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::Ref(None)]),
        );
        let scalar = table.trace_persistent_slot(object, 0, 0).unwrap();
        assert_eq!(
            (
                scalar.inspected_slots,
                scalar.bytes_read,
                scalar.next_cursor,
                scalar.done
            ),
            (1, 0, 1, false)
        );
        for budget in [0, 1, 19] {
            let stalled = table.trace_persistent_slot(object, 1, budget).unwrap();
            assert_eq!(
                (
                    stalled.inspected_slots,
                    stalled.bytes_read,
                    stalled.next_cursor,
                    stalled.done
                ),
                (0, 0, 1, false)
            );
        }
        let last = table.trace_persistent_slot(object, 1, 20).unwrap();
        assert_eq!(
            (
                last.inspected_slots,
                last.bytes_read,
                last.next_cursor,
                last.done
            ),
            (1, 20, 2, true)
        );
        let end = table.trace_persistent_slot(object, 2, 0).unwrap();
        assert_eq!(
            (
                end.inspected_slots,
                end.bytes_read,
                end.next_cursor,
                end.done
            ),
            (0, 0, 2, true)
        );
        assert!(table.trace_persistent_slot(object, 3, 20).is_err());
        assert!(table.trace_persistent_slot(object, u64::MAX, 20).is_err());
    }

    #[test]
    fn bounded_trace_rejects_invalid_and_volatile_targets() {
        let mut table = ObjectTable::default();
        let object = allocate(
            &mut table,
            struct_layout(100, &[TraceSlotKind::ObjectRef]),
            ObjectPayload::Struct(vec![ObjectValue::Ref(None)]),
        );
        let volatile = table
            .allocate_payload(ObjectPayload::Struct(vec![]))
            .unwrap();
        let dead = table
            .allocate_payload_with_persistence(ObjectPayload::Struct(vec![]), true)
            .unwrap();
        table.free(dead).unwrap();
        for target in [
            volatile,
            dead,
            ObjectId {
                object_index: u64::MAX - 1,
            },
        ] {
            table
                .update_payload(
                    object,
                    ObjectPayload::Struct(vec![ObjectValue::Ref(Some(target))]),
                )
                .unwrap();
            assert!(table.trace_persistent_slot(object, 0, 20).is_err());
        }
        table
            .update_payload(object, ObjectPayload::Struct(vec![ObjectValue::I32(7)]))
            .unwrap();
        assert!(table.trace_object_ids(object).is_err());
        assert!(table.trace_persistent_slot(object, 0, 20).is_err());
        assert!(table.trace_persistent_slot(volatile, 0, 20).is_err());
        assert!(table.trace_persistent_slot(dead, 0, 20).is_err());
    }

    #[test]
    fn bounded_trace_rejects_bad_layout_ranges_and_sizes() {
        for (offset, size, kind) in [
            (1, 20, TraceSlotKind::ObjectRef),
            (0, 8, TraceSlotKind::ObjectRef),
            (u32::MAX, 20, TraceSlotKind::ObjectRef),
            (20, 4, TraceSlotKind::Scalar),
        ] {
            let mut table = ObjectTable::default();
            let mut layout = struct_layout(100, &[kind]);
            if let PersistentTypeLayout::Struct { fields, .. } = &mut layout {
                fields[0].field_offset = offset;
                fields[0].value_size = size;
            }
            let object = allocate(
                &mut table,
                layout,
                ObjectPayload::Struct(vec![ObjectValue::Ref(None)]),
            );
            assert!(table.trace_persistent_slot(object, 0, 20).is_err());
        }
        let mut table = ObjectTable::default();
        let object = allocate(
            &mut table,
            PersistentTypeLayout::Array {
                id: TypeLayoutId::new(100).unwrap(),
                fingerprint: 100,
                element_size: 8,
                element_kind: TraceSlotKind::ObjectRef,
            },
            ObjectPayload::Array(vec![ObjectValue::Ref(None)]),
        );
        assert!(table.trace_object_ids(object).is_err());
        assert!(table.trace_persistent_slot(object, 0, 20).is_err());
        table.slots[object.object_index as usize]
            .as_mut()
            .unwrap()
            .type_layout_id = 999;
        assert!(table.trace_persistent_slot(object, 0, 20).is_err());
    }
}

#[cfg(test)]
mod volatile_gc_tests;
