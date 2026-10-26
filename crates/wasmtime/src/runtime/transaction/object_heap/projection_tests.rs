use super::super::object_value::{
    object_read_counters_for_test, reset_object_read_counters_for_test,
};
use super::*;
use crate::runtime::vm::block_region::MappedRegionSource;
use std::sync::Mutex;

#[derive(Debug)]
struct Source {
    bytes: Vec<u8>,
    ranges: Mutex<Vec<(usize, usize)>>,
    reject: core::sync::atomic::AtomicBool,
}

impl MappedRegionSource for Source {
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            !self.reject.load(Ordering::Relaxed),
            "test source incarnation is stale"
        );
        self.ranges.lock().unwrap().push((offset, len));
        f(self
            .bytes
            .get(offset..offset.checked_add(len).context("range overflow")?)
            .context("source range")?)
    }
}

fn fixture(payload: &ObjectPayload) -> (ObjectHeap, TxRecordHandle, Arc<Source>) {
    let bytes = encode_object_record(7, 1, payload.kind() as u16, 1, payload).unwrap();
    let mut image = vec![0; size_of::<TxDataRecordHeader>()];
    image.extend_from_slice(&bytes);
    let source = Arc::new(Source {
        bytes: image,
        ranges: Mutex::new(Vec::new()),
        reject: false.into(),
    });
    let winner = crate::runtime::vm::RecoveredObjectWinner {
        object_id: 7,
        version: 1,
        kind: payload.kind() as u16,
        type_layout_id: 1,
        data_block: 0,
        data_offset: 0,
        data_record_offset: 0,
        record_len: bytes.len() as u64,
    };
    let mut heap = ObjectHeap::default();
    let handle = heap
        .install_mapped_persistent_record(&winner, source.clone(), &bytes)
        .unwrap();
    (heap, handle, source)
}

#[test]
fn object_read_projection_mapped_array_reads_one_slot_and_no_payload_vec() {
    let payload = ObjectPayload::Array((0..8192).map(ObjectValue::I32).collect());
    reset_object_read_counters_for_test();
    let (heap, handle, source) = fixture(&payload);
    assert_eq!(
        object_read_counters_for_test().admission_validated_values,
        8192
    );
    reset_object_read_counters_for_test();
    for index in [0, 4095, 8191] {
        assert_eq!(
            heap.read(handle, ObjectRead::ArrayElement(index)).unwrap(),
            ObjectReadResult::Value(ObjectValue::I32(index as i32))
        );
    }
    assert_eq!(
        heap.read(handle, ObjectRead::ArrayLen).unwrap(),
        ObjectReadResult::Len(8192)
    );
    let counts = object_read_counters_for_test();
    assert_eq!(
        (
            counts.payload_clone_calls,
            counts.payload_decode_allocations,
            counts.payload_decoded_values
        ),
        (0, 0, 0)
    );
    assert_eq!(
        (counts.projected_mapped_slots, counts.projected_mapped_bytes),
        (3, 64)
    );
    let ranges = source.ranges.lock().unwrap();
    assert_eq!(
        ranges.iter().map(|(_, len)| *len).collect::<Vec<_>>(),
        vec![20, 20, 20, 4]
    );
    drop(ranges);
    // Establish that the counters see the real full-payload decode path too.
    assert_eq!(heap.payload(handle).unwrap(), payload);
    let counts = object_read_counters_for_test();
    assert_eq!(counts.payload_decode_allocations, 1);
    assert_eq!(counts.payload_decoded_values, 8192);
    assert_eq!(
        counts.payload_decode_capacity_bytes,
        8192 * size_of::<ObjectValue>()
    );
}

#[test]
fn object_read_projection_struct_bounds_kind_and_stale_cell() {
    let payload = ObjectPayload::Struct(vec![
        ObjectValue::I32(17),
        ObjectValue::Ref(Some(ObjectId { object_index: 41 })),
    ]);
    let (mut heap, handle, _) = fixture(&payload);
    assert_eq!(
        heap.read(handle, ObjectRead::StructField(1)).unwrap(),
        ObjectReadResult::Value(ObjectValue::Ref(Some(ObjectId { object_index: 41 })))
    );
    assert!(
        heap.read(handle, ObjectRead::StructField(2))
            .unwrap_err()
            .to_string()
            .contains("out of bounds struct")
    );
    assert!(
        heap.read(handle, ObjectRead::ArrayElement(0))
            .unwrap_err()
            .to_string()
            .contains("not an array")
    );
    assert!(
        heap.read(handle, ObjectRead::StructField(usize::MAX))
            .is_err()
    );
    assert!(heap.discard_unreferenced_record(handle).unwrap());
    let replacement = heap
        .install_record_bytes(
            &encode_object_record(8, 1, ObjectKind::Struct as u16, 1, &payload).unwrap(),
        )
        .unwrap();
    assert_ne!(handle, replacement);
    assert!(heap.read(handle, ObjectRead::StructField(0)).is_err());
    assert!(!heap.discard_unreferenced_record(handle).unwrap());
    assert_eq!(
        heap.read(replacement, ObjectRead::StructField(0)).unwrap(),
        ObjectReadResult::Value(ObjectValue::I32(17))
    );
}

#[test]
fn object_read_projection_length_and_element_keep_source_guard() {
    let (heap, handle, source) = fixture(&ObjectPayload::Array(vec![ObjectValue::I32(1)]));
    source.reject.store(true, Ordering::Relaxed);
    for request in [ObjectRead::ArrayLen, ObjectRead::ArrayElement(0)] {
        assert!(
            heap.read(handle, request)
                .unwrap_err()
                .to_string()
                .contains("incarnation is stale")
        );
    }
}

#[test]
fn object_read_projection_admission_rejects_malformed_unselected_value() {
    for payload in [
        ObjectPayload::Array(vec![ObjectValue::I32(1), ObjectValue::I32(2)]),
        ObjectPayload::Struct(vec![ObjectValue::I32(1), ObjectValue::I32(2)]),
    ] {
        let mut bytes = encode_object_record(7, 1, payload.kind() as u16, 1, &payload).unwrap();
        let header = TxObjectHeader::read_from_prefix(&bytes).unwrap();
        let offset = payload_offset(matches!(payload, ObjectPayload::Array(_)).then_some(2))
            + OBJECT_VALUE_RECORD_LEN;
        bytes[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let winner = crate::runtime::vm::RecoveredObjectWinner {
            object_id: 7,
            version: 1,
            kind: header.kind,
            type_layout_id: 1,
            data_block: 0,
            data_offset: 0,
            data_record_offset: 0,
            record_len: bytes.len() as u64,
        };
        let source = Arc::new(Source {
            bytes: Vec::new(),
            ranges: Mutex::new(Vec::new()),
            reject: false.into(),
        });
        let mut heap = ObjectHeap::default();
        let before = heap.usage();
        assert!(
            heap.install_mapped_persistent_record(&winner, source, &bytes)
                .is_err()
        );
        let after = heap.usage();
        assert_eq!(
            (
                after.occupied_cells,
                after.mapped_records,
                after.volatile_records
            ),
            (
                before.occupied_cells,
                before.mapped_records,
                before.volatile_records
            )
        );
    }
}
