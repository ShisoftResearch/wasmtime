use super::*;

#[test]
fn volatile_gc_trace_borrows_payload_preserves_order_and_bounds_child_scratch() {
    let a = ObjectId { object_index: 11 };
    let b = ObjectId { object_index: 22 };
    let values = vec![
        ObjectValue::Ref(Some(b)),
        ObjectValue::I32(7),
        ObjectValue::Ref(None),
        ObjectValue::Ref(Some(a)),
        ObjectValue::Ref(Some(b)),
    ];
    for payload in [
        ObjectPayload::Struct(values.clone()),
        ObjectPayload::Array(values.clone()),
    ] {
        let mut heap = ObjectHeap::default();
        let handle = heap
            .allocate_record(a, 1, payload.kind(), 0, 17, &payload)
            .unwrap();
        // Shrink scratch after admission: enough for the worst-case child-ID
        // vector, insufficient for cloning the authoritative payload as well.
        let bytes = values.len() * size_of::<ObjectId>();
        Arc::get_mut(&mut heap.transient).unwrap().limit = bytes;
        assert_eq!(heap.trace_object_ids(handle).unwrap(), vec![b, a, b]);
        assert_eq!(heap.usage().transient_reserved_bytes, 0);
        Arc::get_mut(&mut heap.transient).unwrap().limit = bytes - 1;
        let before = heap.usage();
        assert!(heap.trace_object_ids(handle).is_err());
        assert_eq!(heap.usage(), before);
        // The failure neither consumes the record nor changes its payload.
        Arc::get_mut(&mut heap.transient).unwrap().limit = usize::MAX;
        assert_eq!(heap.payload(handle).unwrap(), payload);
    }
}
