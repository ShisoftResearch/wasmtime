use super::*;
use crate::runtime::transaction::object_heap::{
    RetainedRecordFrame, TxArrayHeader, TxObjectHeader, encode_object_record_for_test,
};
use crate::runtime::transaction::type_layout::{PersistentTypeLayout, TraceSlotKind, TypeLayoutId};
use crate::runtime::transaction::{ObjectId, ObjectKind, ObjectPayload, ObjectValue};
use crate::runtime::vm::block_region::{BLOCK_SIZE, MappedRegionSource};
use crate::runtime::vm::{
    PackedGranuleDomain, RecoveredObjectWinner, TxDataRecordHeader, pack_object_granule_id,
};
use alloc::sync::Arc;
use core::mem::size_of;
use std::sync::Mutex;

#[derive(Debug)]
struct BoundedSource {
    bytes: Vec<u8>,
    reads: Mutex<Vec<(usize, usize)>>,
}

impl MappedRegionSource for BoundedSource {
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            len <= size_of::<TxArrayHeader>(),
            "unexpected full object read"
        );
        self.reads.lock().unwrap().push((offset, len));
        let end = offset.checked_add(len).context("test read overflow")?;
        f(self
            .bytes
            .get(offset..end)
            .context("test read outside source")?)
    }
}

fn source(
    object: u64,
    version: u32,
    payload: ObjectPayload,
) -> (RecoveredObjectWinner, Arc<BoundedSource>) {
    let kind = payload.kind();
    let layout = if kind == ObjectKind::Array { 102 } else { 101 };
    let body = encode_object_record_for_test(object, version, layout, &payload).unwrap();
    let domain = if kind == ObjectKind::Array {
        PackedGranuleDomain::TArray
    } else {
        PackedGranuleDomain::TStruct
    };
    let data = TxDataRecordHeader {
        logical_id: pack_object_granule_id(domain, object).unwrap(),
        version,
        kind: domain as u16,
        role: 0,
        payload_len: body.len() as u32,
        type_info: layout,
    };
    let winner = RecoveredObjectWinner {
        object_id: object,
        version,
        kind: kind as u16,
        type_layout_id: layout,
        data_block: 1,
        data_offset: 0,
        data_record_offset: BLOCK_SIZE,
        record_len: body.len() as u64,
    };
    #[cfg(feature = "transaction-address-offset")]
    let record = {
        use crate::runtime::transaction::direct_address::PersistentDirectRef;
        use crate::runtime::transaction::direct_chain::DirectPublicationKey;
        use crate::runtime::transaction::persist::direct_chain_format::{
            VersionMetadata, encode_version_record,
        };
        use crate::runtime::transaction::persist::{
            DurableDataRecordPointer, PendingPublication, direct_graph,
        };

        let draft =
            PendingPublication::persistent_object(domain, object, version, layout, body).unwrap();
        let pointer = DurableDataRecordPointer {
            chunk_start_block: 1,
            data_block: 1,
            data_offset: 0,
            data_block_generation: 1,
            durable_region_index: 0,
        };
        // This bounded-reader fixture traces cached child identities only.
        // Give every child a distinct physical reference without claiming
        // that this synthetic byte source authenticates or pins child records.
        let serialized = direct_graph::serialize_reserved_graph(&[draft], &[pointer], |id| {
            PersistentDirectRef::new((id.object_index + 2) * BLOCK_SIZE as u64, 1)
        })
        .unwrap();
        let object = [data.as_bytes().as_slice(), serialized[0].payload.as_slice()].concat();
        encode_version_record(
            object,
            VersionMetadata {
                predecessor: 0,
                timestamp: u64::from(version).max(1),
                publication: DirectPublicationKey {
                    stream: 7,
                    transaction: version,
                },
            },
        )
        .unwrap()
    };
    #[cfg(not(feature = "transaction-address-offset"))]
    let record = [data.as_bytes().as_slice(), body.as_slice()].concat();
    let mut bytes = vec![0; BLOCK_SIZE];
    bytes.extend_from_slice(&record);
    (
        winner,
        Arc::new(BoundedSource {
            bytes,
            reads: Mutex::new(Vec::new()),
        }),
    )
}

fn ref_array() -> PersistentTypeLayout {
    PersistentTypeLayout::Array {
        id: TypeLayoutId::new(102).unwrap(),
        fingerprint: 102,
        element_size: 20,
        element_kind: TraceSlotKind::ObjectRef,
    }
}

fn oid(id: u64) -> ObjectValue {
    ObjectValue::Ref(Some(ObjectId { object_index: id }))
}

#[test]
fn changed_versions_include_updated_promoted_and_fresh_ids() {
    let e = BTreeMap::from([(1, 0), (2, 7), (3, 2), (5, 1)]);
    let current = BTreeMap::from([(1, 1), (2, 7), (3, 2), (4, 1), (5, 1), (6, 0)]);
    assert_eq!(
        changed_record_versions(&e, &current).unwrap(),
        BTreeSet::from([1, 4, 6])
    );
    assert!(changed_record_versions(&e, &e).unwrap().is_empty());
}

#[test]
fn changed_versions_reject_missing_and_backward_committed_versions() {
    let e = BTreeMap::from([(0, 0), (7, 4)]);
    assert!(changed_record_versions(&e, &BTreeMap::from([(0, 0), (7, 3)])).is_err());
    assert!(changed_record_versions(&e, &BTreeMap::from([(0, 0)])).is_err());
}

#[test]
fn bounded_array_cursor_stays_on_old_source_and_version() {
    let layout = ref_array();
    let (old, old_source) = source(1, 1, ObjectPayload::Array(vec![oid(3), oid(4)]));
    let (new, new_source) = source(1, 2, ObjectPayload::Array(vec![ObjectValue::Ref(None); 2]));
    let old_frame = RetainedRecordFrame::read(&old, old_source.as_ref()).unwrap();
    let new_frame = RetainedRecordFrame::read(&new, new_source.as_ref()).unwrap();
    let first = old_frame
        .trace_slot(old_source.as_ref(), Some(&layout), 0, 20)
        .unwrap();
    assert_eq!(first.child, Some(ObjectId { object_index: 3 }));
    let current = new_frame
        .trace_slot(new_source.as_ref(), Some(&layout), 1, 20)
        .unwrap();
    assert_eq!(current.child, None);
    let second = old_frame
        .trace_slot(old_source.as_ref(), Some(&layout), first.next_cursor, 20)
        .unwrap();
    assert_eq!(second.child, Some(ObjectId { object_index: 4 }));
    assert_eq!(
        (second.next_cursor, second.done, second.bytes_read),
        (2, true, 20)
    );
    let mut wrong_version = old.clone();
    wrong_version.version = 2;
    assert!(RetainedRecordFrame::read(&wrong_version, old_source.as_ref()).is_err());
}

#[test]
fn bounded_array_read_never_admits_or_decodes_the_full_array() {
    let layout = ref_array();
    let (record, source) = source(1, 8, ObjectPayload::Array(vec![oid(3); 4096]));
    let frame = RetainedRecordFrame::read(&record, source.as_ref()).unwrap();
    source.reads.lock().unwrap().clear();
    let stalled = frame
        .trace_slot(source.as_ref(), Some(&layout), 2048, 19)
        .unwrap();
    assert_eq!((stalled.inspected_slots, stalled.bytes_read), (0, 0));
    assert!(source.reads.lock().unwrap().is_empty());
    let read = frame
        .trace_slot(source.as_ref(), Some(&layout), 2048, 20)
        .unwrap();
    assert_eq!(
        (read.inspected_slots, read.bytes_read, read.next_cursor),
        (1, 20, 2049)
    );
    assert_eq!(
        *source.reads.lock().unwrap(),
        vec![(BLOCK_SIZE + 24 + size_of::<TxArrayHeader>() + 2048 * 20, 20),]
    );
    source.reads.lock().unwrap().clear();
    let end = frame
        .trace_slot(source.as_ref(), Some(&layout), 4096, 0)
        .unwrap();
    assert!(end.done);
    assert_eq!((end.inspected_slots, end.bytes_read), (0, 0));
    assert!(source.reads.lock().unwrap().is_empty());
}

#[test]
fn bounded_reader_validates_only_the_selected_slot_and_checks_cursor_bounds() {
    let layout = ref_array();
    let (record, mut source) = source(1, 1, ObjectPayload::Array(vec![oid(3); 8]));
    let start = BLOCK_SIZE + size_of::<TxDataRecordHeader>() + size_of::<TxArrayHeader>();
    Arc::get_mut(&mut source).unwrap().bytes[start + 7 * 20..start + 7 * 20 + 4]
        .copy_from_slice(&u32::MAX.to_le_bytes());
    let frame = RetainedRecordFrame::read(&record, source.as_ref()).unwrap();
    assert!(
        frame
            .trace_slot(source.as_ref(), Some(&layout), 0, 20)
            .is_ok()
    );
    assert!(
        frame
            .trace_slot(source.as_ref(), Some(&layout), 7, 20)
            .is_err()
    );
    assert!(
        frame
            .trace_slot(source.as_ref(), Some(&layout), 9, 20)
            .is_err()
    );
}

#[test]
fn bounded_reader_rejects_truncated_and_mismatched_framing() {
    let (mut record, source) = source(1, 1, ObjectPayload::Struct(vec![oid(2)]));
    record.record_len += 20;
    assert!(RetainedRecordFrame::read(&record, source.as_ref()).is_err());
    record.record_len = (size_of::<TxObjectHeader>() - 1) as u64;
    assert!(RetainedRecordFrame::read(&record, source.as_ref()).is_err());
}
