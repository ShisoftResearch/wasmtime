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
fn volatile_arena_heap_seeded_mixed_size_churn_preserves_all_survivors() {
    // Keep an independent payload/location oracle while differently sized
    // holes split, coalesce, and get reused around long-lived neighbors.
    for seed in [1u64, 0x5eed, 0xdead_beef] {
        let mut random = seed;
        let mut heap = ObjectHeap::with_limits(ObjectHeapLimits {
            max_record_cells: 32,
            max_volatile_bytes: 16 * BLOCK_SIZE,
            ..Default::default()
        })
        .unwrap();
        let mut live = (0..32).map(|_| None).collect::<Vec<_>>();
        for round in 0..4096 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let slot = random as usize % live.len();
            let previous = live[slot].take();
            if let Some((handle, _, _, _)) = previous {
                assert!(heap.discard_unreferenced_record(handle).unwrap());
            }
            let length = [0, 1, 55, 56, 57, 65, 127, 255, 511, 1024][(random >> 32) as usize % 10];
            let value = round + 1;
            let handle = allocate(&mut heap, value, length);
            let location = heap.record_location(handle).unwrap();
            live[slot] = Some((handle, value, length, location));
            if let Some((stale, _, _, _)) = previous {
                let before = heap.usage();
                assert!(heap.record_bytes(stale).is_err());
                assert!(!heap.discard_unreferenced_record(stale).unwrap());
                assert_eq!(heap.usage(), before);
            }
            if round % 64 == 0 || round == 4095 {
                for &(handle, value, length, location) in live.iter().flatten() {
                    assert_eq!(heap.record_location(handle).unwrap(), location);
                    assert_eq!(heap.header(handle).unwrap().object_id, value as u64);
                    assert_eq!(
                        heap.payload(handle).unwrap(),
                        ObjectPayload::Array(vec![ObjectValue::I32(value); length]),
                        "seed {seed}, round {round}"
                    );
                }
            }
        }
        for (handle, _, _, _) in live.into_iter().flatten() {
            assert!(heap.discard_unreferenced_record(handle).unwrap());
        }
        let usage = heap.usage();
        assert_eq!(usage.arena_occupied_bytes, 0);
        assert_eq!(usage.arena_internal_slack_bytes, 0);
        assert_eq!(usage.arena_reclamation_debt_bytes, 0);
        assert!(usage.arena_reused_line_bytes > heap.volatile_capacity_bytes() as u64);
    }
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

/// N3: an array length is admitted against the heap's limits before any
/// element exists. The boundary is exact (header 40 bytes, 20 per element),
/// and the default limits refuse every length over the persistent record
/// limit, `u32::MAX` included. Arithmetic only: nothing large is allocated.
#[test]
fn array_record_admission_refuses_a_length_the_heap_cannot_hold() {
    let small = ObjectHeapLimits {
        max_volatile_bytes: size_of::<TxArrayHeader>() + 100 * OBJECT_VALUE_RECORD_LEN,
        ..Default::default()
    };
    small.admit_array_record(0).unwrap();
    small.admit_array_record(100).unwrap();
    let error = small.admit_array_record(101).unwrap_err().to_string();
    assert!(
        error.contains("object heap array record limit reached"),
        "{error}"
    );

    let defaults = ObjectHeapLimits::default();
    assert_eq!(
        MAX_PERSISTENT_OBJECT_RECORD_BYTES,
        u32::MAX as usize - 24 - 80
    );
    defaults.admit_array_record(214_748_357).unwrap();
    assert!(defaults.admit_array_record(214_748_358).is_err());
    assert!(defaults.admit_array_record(u32::MAX as usize).is_err());
    assert!(defaults.admit_array_record(usize::MAX).is_err());

    let owned = ObjectHeapLimits {
        max_owned_payload_bytes: 10 * size_of::<ObjectValue>(),
        ..Default::default()
    };
    owned.admit_array_record(10).unwrap();
    assert!(owned.admit_array_record(11).is_err());
    let scratch = ObjectHeapLimits {
        max_transient_bytes: 10 * size_of::<ObjectValue>()
            + size_of::<TxArrayHeader>()
            + 10 * OBJECT_VALUE_RECORD_LEN,
        ..Default::default()
    };
    scratch.admit_array_record(10).unwrap();
    assert!(scratch.admit_array_record(11).is_err());
}
