use super::*;

fn limits() -> ObjectHeapLimits {
    ObjectHeapLimits {
        max_record_cells: 3,
        max_volatile_bytes: BLOCK_SIZE,
        ..Default::default()
    }
}

fn allocate(heap: &mut ObjectHeap, value: i32, length: usize) -> TxRecordHandle {
    heap.allocate_record(
        ObjectId {
            object_index: value as u64,
        },
        1,
        ObjectKind::Array,
        0,
        17,
        &ObjectPayload::Array(vec![ObjectValue::I32(value); length]),
    )
    .unwrap()
}

#[test]
fn volatile_arena_heap_churn_exceeds_cap_without_growth_and_preserves_generations() {
    let mut heap = ObjectHeap::with_limits(limits()).unwrap();
    let anchor = allocate(&mut heap, 1, 1);
    let anchor_location = heap.record_location(anchor).unwrap();
    let mut old = None;
    let mut reused_offset = None;
    for _ in 0..1024 {
        let current = allocate(&mut heap, 2, 65);
        let location = heap.record_location(current).unwrap();
        if let Some(offset) = reused_offset {
            assert_eq!(location.absolute_offset().unwrap(), offset);
        }
        if let Some(stale) = old {
            let before = heap.usage();
            assert!(heap.record_bytes(stale).is_err());
            assert!(!heap.discard_unreferenced_record(stale).unwrap());
            assert_eq!(heap.usage(), before);
        }
        assert_eq!(
            heap.payload(current).unwrap(),
            ObjectPayload::Array(vec![ObjectValue::I32(2); 65])
        );
        assert_eq!(heap.record_location(anchor).unwrap(), anchor_location);
        assert_eq!(
            heap.payload(anchor).unwrap(),
            ObjectPayload::Array(vec![ObjectValue::I32(1)])
        );
        assert_eq!(heap.volatile_capacity_bytes(), BLOCK_SIZE);
        assert!(heap.discard_unreferenced_record(current).unwrap());
        assert!(!heap.discard_unreferenced_record(current).unwrap());
        reused_offset = Some(location.absolute_offset().unwrap());
        old = Some(current);
    }
    let usage = heap.usage();
    assert!(usage.arena_payload_copied_bytes > BLOCK_SIZE as u64);
    assert!(usage.arena_reused_line_bytes > BLOCK_SIZE as u64);
    assert_eq!(usage.arena_occupied_bytes, 256);
    assert_eq!(
        usage.arena_internal_slack_bytes,
        256 - heap.record_len(anchor).unwrap() as usize
    );
    assert_eq!(usage.record_cells, 2);
    assert_eq!(usage.arena_reclamation_debt_bytes, 0);
    assert!(usage.arena_metadata_bytes <= heap.limits().max_arena_metadata_bytes);
    assert!(usage.transient_peak_reserved_bytes <= heap.limits().max_transient_bytes);
}

#[test]
fn volatile_arena_heap_body_crosses_lines_with_aligned_live_neighbors() {
    let mut heap = ObjectHeap::with_limits(limits()).unwrap();
    let first = allocate(&mut heap, 1, 1);
    let cross_line = allocate(&mut heap, 2, 65);
    let final_live = allocate(&mut heap, 3, 1);
    let location = heap.record_location(cross_line).unwrap();
    assert_eq!(location.absolute_offset().unwrap() % OBJECT_RECORD_ALIGN, 0);
    let bytes = heap.record_bytes(cross_line).unwrap();
    assert!(bytes.len() > IMMIX_LINE_SIZE);
    assert!(heap.line_mark_for_record_for_test(cross_line).unwrap());
    heap.discard_unreferenced_record(cross_line).unwrap();
    let replacement = allocate(&mut heap, 4, 65);
    assert_eq!(heap.record_location(replacement).unwrap(), location);
    assert_eq!(
        heap.payload(first).unwrap(),
        ObjectPayload::Array(vec![ObjectValue::I32(1)])
    );
    assert_eq!(
        heap.payload(final_live).unwrap(),
        ObjectPayload::Array(vec![ObjectValue::I32(3)])
    );
}

#[test]
fn volatile_arena_heap_rejected_free_retains_record_and_payload_charge() {
    let mut heap = ObjectHeap::with_limits(ObjectHeapLimits {
        max_arena_work: 55,
        ..limits()
    })
    .unwrap();
    let record = allocate(&mut heap, 7, 1);
    let before = heap.usage();
    assert!(heap.discard_unreferenced_record(record).is_err());
    assert_eq!(heap.usage(), before);
    assert_eq!(heap.header(record).unwrap().object_id, 7);
    assert_eq!(
        heap.payload(record).unwrap(),
        ObjectPayload::Array(vec![ObjectValue::I32(7)])
    );
}

#[test]
fn volatile_arena_heap_admission_overlap_is_reserved_before_clone_or_backing() {
    let mut heap = ObjectHeap::with_limits(ObjectHeapLimits {
        max_transient_bytes: 4096,
        ..limits()
    })
    .unwrap();
    assert!(
        heap.allocate_record(
            ObjectId { object_index: 1 },
            1,
            ObjectKind::Struct,
            0,
            17,
            &ObjectPayload::Struct(vec![ObjectValue::I32(1)])
        )
        .is_err()
    );
    let usage = heap.usage();
    assert_eq!(
        (
            usage.occupied_cells,
            usage.owned_payload_bytes,
            usage.volatile_backing_bytes
        ),
        (0, 0, 0)
    );
    assert_eq!(usage.arena_occupied_bytes, 0);
    assert_eq!(usage.transient_reserved_bytes, 0);
}
