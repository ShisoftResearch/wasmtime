use super::super::object_heap::{ObjectHeap, ObjectHeapLimits, TxRecordHandle};
use super::*;
use crate::runtime::vm::{RecoveredObjectWinner, TxDataRecordHeader};
use core::sync::atomic::AtomicUsize;

#[derive(Debug)]
struct Source {
    bytes: Vec<u8>,
    reads: AtomicUsize,
}
impl MappedRegionSource for Source {
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        f(self
            .bytes
            .get(offset..offset + len)
            .context("mapped test range")?)
    }
}

fn mapped(
    table: &mut ObjectTable,
    object: u64,
    version: u32,
) -> (TxRecordHandle, RecoveredObjectWinner, Arc<Source>) {
    let bytes = object_heap::encode_object_record_for_test(
        object,
        version,
        TypeLayoutId::DEFAULT_STRUCT.get(),
        &ObjectPayload::Struct(vec![ObjectValue::I32(version as i32)]),
    )
    .unwrap();
    #[cfg(feature = "transaction-address-offset")]
    let bytes = {
        let mut bytes = bytes;
        let mut header = TxObjectHeader::read_from_prefix(&bytes).unwrap();
        header.flags |= super::super::direct_address::DIRECT_OBJECT_RECORD_FLAG;
        let prefix = header.as_bytes();
        bytes[..prefix.len()].copy_from_slice(&prefix);
        bytes
    };
    let domain = crate::runtime::vm::PackedGranuleDomain::TStruct;
    let header = TxDataRecordHeader {
        logical_id: crate::runtime::vm::pack_object_granule_id(domain, object).unwrap(),
        version,
        kind: domain as u16,
        role: 0,
        payload_len: bytes.len() as u32,
        type_info: TypeLayoutId::DEFAULT_STRUCT.get(),
    };
    let mut backing = header.as_bytes().to_vec();
    backing.extend_from_slice(&bytes);
    let source = Arc::new(Source {
        bytes: backing,
        reads: AtomicUsize::new(0),
    });
    let winner = RecoveredObjectWinner {
        object_id: object,
        version,
        kind: ObjectKind::Struct as u16,
        type_layout_id: TypeLayoutId::DEFAULT_STRUCT.get(),
        data_block: 0,
        data_offset: 0,
        data_record_offset: 0,
        record_len: bytes.len() as u64,
    };
    let handle = table
        .heap
        .install_mapped_persistent_record(&winner, source.clone(), &bytes)
        .unwrap();
    (handle, winner, source)
}

fn current(table: &ObjectTable, object: ObjectId) -> TxRecordHandle {
    table.live_slot(object).unwrap().current_record
}

#[test]
fn volatile_gc_nonmoving_cycle_preserves_current_cells_and_duplicate_aliases() {
    let mut table = ObjectTable::default();
    let a = table.allocate_struct(vec![]).unwrap();
    let obsolete = current(&table, a);
    let b = table
        .allocate_struct(vec![ObjectValue::Ref(Some(a))])
        .unwrap();
    table
        .update_payload(
            a,
            ObjectPayload::Struct(vec![ObjectValue::Ref(Some(b)), ObjectValue::Ref(Some(b))]),
        )
        .unwrap();
    let alias = table.transaction_ref_handle_for_object_id(a).unwrap();
    assert_eq!(
        table.transaction_ref_handle_for_object_id(a).unwrap(),
        alias
    );
    let handles = [current(&table, a), current(&table, b)];
    let bytes = handles.map(|h| table.heap.record_bytes_for_test(h).unwrap());
    let before = table.heap.usage();
    let report = table.collect_volatile_objects([a, a]).unwrap();
    assert_eq!(
        (
            report.live_objects,
            report.reclaimed_objects,
            report.reclaimed_records
        ),
        (2, 0, 1)
    );
    assert_eq!([current(&table, a), current(&table, b)], handles);
    for (handle, bytes) in handles.into_iter().zip(bytes) {
        assert_eq!(table.heap.record_bytes_for_test(handle).unwrap(), bytes);
    }
    assert!(table.heap.header(obsolete).is_err());
    assert_eq!(table.trace_object_ids(a).unwrap(), vec![b, b]);
    assert_eq!(
        table.object_id_for_transaction_ref_handle(alias).unwrap(),
        a
    );
    assert_eq!(
        table.heap.usage().arena_payload_copied_bytes,
        before.arena_payload_copied_bytes
    );
}

#[test]
fn volatile_gc_unreachable_aliases_retire_before_record_cell_reuse() {
    let mut table = ObjectTable::default();
    let dead = table.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    let live = table.allocate_struct(vec![ObjectValue::I32(2)]).unwrap();
    let stale = current(&table, dead);
    let alias = table.transaction_ref_handle_for_object_id(dead).unwrap();
    let unused = table
        .reserve_transaction_ref_handle_avoiding(|_| false)
        .unwrap();
    let report = table.collect_volatile_objects([live]).unwrap();
    assert_eq!((report.reclaimed_objects, report.reclaimed_records), (1, 1));
    assert!(table.live_slot(dead).is_err());
    assert!(table.object_id_for_transaction_ref_handle(alias).is_err());
    assert!(table.reserved_transaction_ref_handles.is_empty());
    assert!(table.transaction_ref_handle_is_reserved(unused));
    let cells = table.heap.usage().record_cells;
    let fresh = table.allocate_struct(vec![ObjectValue::I32(3)]).unwrap();
    assert_eq!(table.heap.usage().record_cells, cells);
    assert_ne!(current(&table, fresh), stale);
    assert!(table.heap.header(stale).is_err());
    assert!(!table.heap.discard_unreferenced_record(stale).unwrap());
    assert_eq!(
        table.payload(live).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(2)])
    );
}

#[test]
fn volatile_gc_nonempty_arena_reuses_free_pool_without_copying_survivors() {
    let mut table = ObjectTable::default();
    let anchor = table.allocate_struct(vec![ObjectValue::I32(42)]).unwrap();
    let changing = table
        .allocate_struct(vec![ObjectValue::I32(0); 64])
        .unwrap();
    let anchor_handle = current(&table, anchor);
    let capacity = table.heap.volatile_capacity_bytes();
    for value in 1..33 {
        let obsolete = current(&table, changing);
        table
            .update_payload(
                changing,
                ObjectPayload::Struct(vec![ObjectValue::I32(value); 64]),
            )
            .unwrap();
        let survivor = current(&table, changing);
        let copied = table.heap.usage().arena_payload_copied_bytes;
        let report = table.collect_volatile_objects([anchor, changing]).unwrap();
        assert_eq!((report.reclaimed_records, report.retained_records), (1, 2));
        assert_eq!(report.volatile_capacity_bytes, capacity);
        assert_eq!(table.heap.usage().record_cells, 3);
        assert_eq!(current(&table, anchor), anchor_handle);
        assert_eq!(current(&table, changing), survivor);
        assert_eq!(table.heap.usage().arena_payload_copied_bytes, copied);
        assert!(table.heap.header(obsolete).is_err());
        assert_eq!(table.heap.usage().volatile_records, 2);
    }
    assert!(table.heap.usage().arena_reused_line_bytes > 0);
    assert_eq!(
        table.payload(anchor).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(42)])
    );
}

#[test]
fn volatile_gc_empty_arena_releases_backing_and_preserves_mapped_current_cell() {
    let mut table = ObjectTable::default();
    let (handle, winner, _source) = mapped(&mut table, 0, 7);
    table
        .rebuild_slots_for_recovered_winners(core::slice::from_ref(&winner))
        .unwrap();
    table
        .install_recovered_slot_from_handle(&winner, handle)
        .unwrap();
    let dead = table.allocate_struct(vec![ObjectValue::I32(9)]).unwrap();
    let stale = current(&table, dead);
    let encoded = table.heap.record_bytes_for_test(handle).unwrap();
    let report = table.collect_volatile_objects([]).unwrap();
    assert_eq!((report.reclaimed_objects, report.retained_records), (1, 1));
    assert_eq!(
        (report.volatile_capacity_bytes, report.volatile_record_bytes),
        (0, 0)
    );
    let usage = table.heap.usage();
    assert_eq!(
        (
            usage.owned_payload_bytes,
            usage.volatile_records,
            usage.mapped_records
        ),
        (0, 0, 1)
    );
    assert_eq!(current(&table, ObjectId { object_index: 0 }), handle);
    assert_eq!(table.heap.record_bytes_for_test(handle).unwrap(), encoded);
    assert!(table.heap.header(stale).is_err());
    let fresh = table.allocate_struct(vec![ObjectValue::I32(11)]).unwrap();
    assert_ne!(current(&table, fresh), stale);
    assert_eq!(table.heap.record_bytes_for_test(handle).unwrap(), encoded);
}

#[test]
fn volatile_gc_discards_obsolete_mapped_and_volatile_versions_without_source_reads() {
    let mut table = ObjectTable::default();
    let object = table.allocate_struct(vec![ObjectValue::I32(0)]).unwrap();
    let volatile = current(&table, object);
    let (obsolete, _, source) = mapped(&mut table, object.object_index, 1);
    let (live, _, _) = mapped(&mut table, object.object_index, 2);
    let slot = table.slots[object.object_index as usize].as_mut().unwrap();
    slot.current_record = live;
    slot.persistent = true;
    let report = table.collect_volatile_objects([]).unwrap();
    assert_eq!((report.retained_records, report.reclaimed_records), (1, 2));
    assert_eq!(report.volatile_capacity_bytes, 0);
    assert!(table.heap.header(volatile).is_err());
    assert!(table.heap.header(obsolete).is_err());
    assert_eq!(current(&table, object), live);
    assert_eq!(source.reads.load(Ordering::Relaxed), 0);
    assert_eq!(Arc::strong_count(&source), 1);
    assert_eq!(
        table.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(2)])
    );
}

#[test]
fn volatile_gc_rejected_free_preserves_charges_and_current_records_after_partial_sweep() {
    let mut table = ObjectTable::default();
    table.heap = ObjectHeap::with_limits(ObjectHeapLimits {
        max_arena_work: 55,
        max_volatile_bytes: BLOCK_SIZE,
        ..Default::default()
    })
    .unwrap();
    let (obsolete, _, _) = mapped(&mut table, 99, 1);
    let (live, winner, _) = mapped(&mut table, 0, 2);
    table
        .rebuild_slots_for_recovered_winners(core::slice::from_ref(&winner))
        .unwrap();
    table
        .install_recovered_slot_from_handle(&winner, live)
        .unwrap();
    let dead = table.allocate_struct(vec![ObjectValue::I32(7)]).unwrap();
    let rejected = current(&table, dead);
    let alias = table.transaction_ref_handle_for_object_id(dead).unwrap();
    let before = table.heap.usage();
    assert!(table.collect_volatile_objects([]).is_err());
    assert!(table.heap.header(obsolete).is_err(), "no successful prefix");
    assert!(table.heap.header(rejected).is_ok());
    assert_eq!(
        table.heap.usage().volatile_encoded_bytes,
        before.volatile_encoded_bytes
    );
    assert_eq!(
        table.heap.usage().owned_payload_bytes,
        before.owned_payload_bytes
    );
    assert_eq!(
        table.heap.usage().arena_occupied_bytes,
        before.arena_occupied_bytes
    );
    assert_eq!(table.heap.usage().occupied_cells, 2);
    assert!(table.live_slot(dead).is_err());
    assert!(table.object_id_for_transaction_ref_handle(alias).is_err());
    assert_eq!(current(&table, ObjectId { object_index: 0 }), live);
    assert_eq!(
        table.payload(ObjectId { object_index: 0 }).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(2)])
    );
    assert!(table.collect_volatile_objects([]).is_err());
    assert!(table.heap.header(rejected).is_ok());
}
