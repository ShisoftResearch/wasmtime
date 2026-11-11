use super::*;
use crate::runtime::vm::block_region::MappedRegionSource;

fn limits(cells: usize) -> ObjectHeapLimits {
    ObjectHeapLimits {
        max_record_cells: cells,
        max_volatile_bytes: BLOCK_SIZE,
        ..Default::default()
    }
}

fn allocate(heap: &mut ObjectHeap, value: i32) -> Result<TxRecordHandle> {
    heap.allocate_record(
        ObjectId {
            object_index: value as u64,
        },
        1,
        ObjectKind::Struct,
        0,
        17,
        &ObjectPayload::Struct(vec![ObjectValue::I32(value)]),
    )
}

#[derive(Debug)]
struct Source {
    bytes: Vec<u8>,
    reads: AtomicUsize,
    fail_after_callback: usize,
}

impl MappedRegionSource for Source {
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let call = self.reads.fetch_add(1, Ordering::Relaxed) + 1;
        let end = offset.checked_add(len).context("test range overflow")?;
        f(self.bytes.get(offset..end).context("test source bounds")?)?;
        ensure!(
            call != self.fail_after_callback,
            "injected source failure after callback"
        );
        Ok(())
    }
}

fn mapped_fixture(
    fail_after_callback: usize,
) -> (
    Arc<Source>,
    crate::runtime::vm::RecoveredObjectWinner,
    Vec<u8>,
    PersistentObjectRecordLocation,
) {
    let bytes = encode_object_record(
        7,
        1,
        ObjectKind::Struct as u16,
        17,
        &ObjectPayload::Struct(vec![ObjectValue::I32(7)]),
    )
    .unwrap();
    let domain = crate::runtime::vm::PackedGranuleDomain::TStruct;
    let data = TxDataRecordHeader {
        logical_id: crate::runtime::vm::pack_object_granule_id(domain, 7).unwrap(),
        version: 1,
        kind: domain as u16,
        role: 0,
        payload_len: bytes.len() as u32,
        type_info: 17,
    };
    let mut mapped = data.as_bytes().to_vec();
    mapped.extend_from_slice(&bytes);
    let source = Arc::new(Source {
        bytes: mapped,
        reads: AtomicUsize::new(0),
        fail_after_callback,
    });
    let winner = crate::runtime::vm::RecoveredObjectWinner {
        object_id: 7,
        version: 1,
        kind: ObjectKind::Struct as u16,
        type_layout_id: 17,
        data_block: 0,
        data_offset: 0,
        data_record_offset: 0,
        record_len: bytes.len() as u64,
    };
    let location = PersistentObjectRecordLocation {
        data_block: 0,
        data_offset: 0,
        data_record_offset: 0,
        record_len: bytes.len() as u64,
    };
    (source, winner, bytes, location)
}

#[test]
fn bounded_heap_churn_reuses_cells_one_hundred_times_without_stale_aba() {
    let mut heap = ObjectHeap::with_limits(limits(3)).unwrap();
    assert_eq!(heap.usage().cell_bytes, 0);
    let mut stale = Vec::new();
    for turn in 0..100 {
        let handles: Vec<_> = (0..3)
            .map(|i| allocate(&mut heap, turn * 3 + i).unwrap())
            .collect();
        for &old in &stale {
            assert!(heap.header(old).is_err());
            assert!(heap.record_bytes(old).is_err());
            assert!(!heap.discard_unreferenced_record(old).unwrap());
        }
        assert_eq!(heap.record_count(), 3);
        assert_eq!(heap.usage().record_cells, 3);
        assert_eq!(heap.published_records().count(), 3);
        assert!(heap.record_candidate(3).is_none());
        for handle in handles {
            assert!(heap.discard_unreferenced_record(handle).unwrap());
            stale.push(handle);
        }
        let usage = heap.usage();
        assert_eq!(
            (
                usage.occupied_cells,
                usage.free_cells,
                usage.owned_payload_bytes
            ),
            (0, 3, 0)
        );
        assert_eq!(usage.transient_reserved_bytes, 0);
        assert!(usage.cell_bytes <= heap.limits().max_cell_bytes);
        assert!(usage.transient_peak_reserved_bytes <= heap.limits().max_transient_bytes);
    }
}

#[test]
fn bounded_heap_all_four_install_paths_fail_before_payload_or_source_when_full() {
    let (source, winner, bytes, location) = mapped_fixture(usize::MAX);
    let erased: Arc<dyn MappedRegionSource> = source.clone();
    let mut heap = ObjectHeap::with_limits(limits(0)).unwrap();
    let before = heap.usage();
    assert!(allocate(&mut heap, 1).is_err());
    assert!(heap.install_record_bytes(&bytes).is_err());
    assert!(
        heap.install_mapped_persistent_record(&winner, erased.clone(), &bytes)
            .is_err()
    );
    assert!(
        heap.install_mapped_persistent_record_from_source(
            ObjectId { object_index: 7 },
            ObjectKind::Struct,
            1,
            17,
            &erased,
            &location
        )
        .is_err()
    );
    assert_eq!(source.reads.load(Ordering::Relaxed), 0);
    assert_eq!(heap.usage(), before);
}

#[test]
fn bounded_heap_owned_transient_and_backing_caps_reject_without_installing() {
    let payload = ObjectPayload::Array(vec![ObjectValue::I32(7); 128]);
    let bytes = encode_object_record(7, 1, ObjectKind::Array as u16, 17, &payload).unwrap();
    let owned = 128 * size_of::<ObjectValue>();
    for configured in [
        ObjectHeapLimits {
            max_owned_payload_bytes: owned - 1,
            ..limits(1)
        },
        ObjectHeapLimits {
            max_transient_bytes: owned + bytes.len() - 1,
            ..limits(1)
        },
        ObjectHeapLimits {
            max_volatile_bytes: 0,
            ..limits(1)
        },
    ] {
        let mut heap = ObjectHeap::with_limits(configured).unwrap();
        assert!(
            heap.allocate_record(
                ObjectId { object_index: 7 },
                1,
                ObjectKind::Array,
                0,
                17,
                &payload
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
        assert_eq!(usage.transient_reserved_bytes, 0);
        assert!(usage.transient_peak_reserved_bytes <= configured.max_transient_bytes);
    }
    let mut heap = ObjectHeap::with_limits(ObjectHeapLimits {
        max_transient_bytes: owned - 1,
        ..limits(1)
    })
    .unwrap();
    assert!(heap.install_record_bytes(&bytes).is_err());
    assert_eq!(heap.record_count(), 0);
    assert_eq!(heap.usage().volatile_backing_bytes, 0);
    assert_eq!(heap.usage().transient_reserved_bytes, 0);
}

#[test]
fn bounded_heap_usage_charges_clone_capacity_not_callers_spare_capacity() {
    let mut fields = Vec::with_capacity(1024);
    fields.push(ObjectValue::I32(7));
    let mut heap = ObjectHeap::with_limits(limits(1)).unwrap();
    let handle = heap
        .allocate_record(
            ObjectId { object_index: 7 },
            1,
            ObjectKind::Struct,
            0,
            17,
            &ObjectPayload::Struct(fields),
        )
        .unwrap();
    let usage = heap.usage();
    assert_eq!(usage.owned_payload_bytes, size_of::<ObjectValue>());
    assert_eq!(
        usage.volatile_encoded_bytes,
        size_of::<TxObjectHeader>() as u64 + 20
    );
    assert_eq!(usage.volatile_backing_bytes, BLOCK_SIZE);
    assert_eq!(usage.volatile_records, 1);
    assert!(heap.discard_unreferenced_record(handle).unwrap());
    assert_eq!(heap.usage().owned_payload_bytes, 0);
    assert_eq!(heap.usage().volatile_encoded_bytes, 0);
    // The volatile arena is retained, not silently remapped as a cache fallback.
    assert_eq!(heap.usage().volatile_backing_bytes, BLOCK_SIZE);
}

#[test]
fn bounded_heap_mapped_and_volatile_cells_are_distinct_and_reusable() {
    let (source, winner, bytes, _) = mapped_fixture(usize::MAX);
    let erased: Arc<dyn MappedRegionSource> = source.clone();
    let before_refs = Arc::strong_count(&source);
    let mut heap = ObjectHeap::with_limits(limits(2)).unwrap();
    let volatile = allocate(&mut heap, 1).unwrap();
    let mapped = heap
        .install_mapped_persistent_record(&winner, erased.clone(), &bytes)
        .unwrap();
    assert_eq!(Arc::strong_count(&source), before_refs + 1);
    assert_eq!(
        (heap.usage().volatile_records, heap.usage().mapped_records),
        (1, 1)
    );
    assert!(heap.is_persistent_mapped_for_test(mapped).unwrap());
    assert!(heap.discard_unreferenced_record(mapped).unwrap());
    assert_eq!(Arc::strong_count(&source), before_refs);
    assert!(heap.record_candidate(1).unwrap().is_none());
    let replacement = allocate(&mut heap, 2).unwrap();
    assert!(!heap.discard_unreferenced_record(mapped).unwrap());
    assert_eq!(
        heap.payload(replacement).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(2)])
    );
    assert_eq!(
        heap.payload(volatile).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(1)])
    );
    assert_eq!(heap.usage().record_cells, 2);
}

#[test]
fn bounded_heap_source_failure_after_callback_does_not_publish_a_cell() {
    let (source, _, _, location) = mapped_fixture(3);
    let erased: Arc<dyn MappedRegionSource> = source.clone();
    let mut heap = ObjectHeap::with_limits(limits(1)).unwrap();
    assert!(
        heap.install_mapped_persistent_record_from_source(
            ObjectId { object_index: 7 },
            ObjectKind::Struct,
            1,
            17,
            &erased,
            &location
        )
        .is_err()
    );
    assert_eq!(source.reads.load(Ordering::Relaxed), 3);
    assert_eq!(heap.record_count(), 0);
    assert_eq!(heap.usage().record_cells, 0);
    assert_eq!(heap.usage().transient_reserved_bytes, 0);
    assert_eq!(Arc::strong_count(&source), 2);
}

#[test]
fn bounded_heap_source_install_is_lazy_and_full_cap_preserves_occupant() {
    let (source, winner, bytes, location) = mapped_fixture(usize::MAX);
    let erased: Arc<dyn MappedRegionSource> = source.clone();
    let mut heap = ObjectHeap::with_limits(limits(1)).unwrap();
    let handle = heap
        .install_mapped_persistent_record_from_source(
            ObjectId { object_index: 7 },
            ObjectKind::Struct,
            1,
            17,
            &erased,
            &location,
        )
        .unwrap();
    assert_eq!(heap.header(handle).unwrap().object_id, 7);
    assert_eq!(
        (
            heap.usage().owned_payload_bytes,
            heap.usage().volatile_backing_bytes
        ),
        (0, 0)
    );
    let before = heap.usage();
    let reads = source.reads.load(Ordering::Relaxed);
    assert!(allocate(&mut heap, 8).is_err());
    assert!(heap.install_record_bytes(&bytes).is_err());
    assert!(
        heap.install_mapped_persistent_record(&winner, erased.clone(), &bytes)
            .is_err()
    );
    assert!(
        heap.install_mapped_persistent_record_from_source(
            ObjectId { object_index: 7 },
            ObjectKind::Struct,
            1,
            17,
            &erased,
            &location
        )
        .is_err()
    );
    assert_eq!(source.reads.load(Ordering::Relaxed), reads);
    assert_eq!(heap.usage(), before);
    assert_eq!(
        heap.payload(handle).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(7)])
    );
}

#[test]
fn bounded_heap_source_range_is_preflighted_before_mapping() {
    let (source, _, _, mut location) = mapped_fixture(usize::MAX);
    let erased: Arc<dyn MappedRegionSource> = source.clone();
    let configured = ObjectHeapLimits {
        max_transient_bytes: 4096,
        ..limits(1)
    };
    location.record_len = 4097;
    let mut heap = ObjectHeap::with_limits(configured).unwrap();
    assert!(
        heap.install_mapped_persistent_record_from_source(
            ObjectId { object_index: 7 },
            ObjectKind::Struct,
            1,
            17,
            &erased,
            &location
        )
        .is_err()
    );
    assert_eq!(source.reads.load(Ordering::Relaxed), 0);
    assert_eq!(heap.record_count(), 0);
    assert_eq!(heap.usage().transient_reserved_bytes, 0);
}

#[test]
fn bounded_heap_large_mapped_payload_decode_rejects_before_read_but_slot_trace_fits() {
    let payload = ObjectPayload::Array(vec![ObjectValue::I32(7); 4096]);
    let bytes = encode_object_record(7, 1, ObjectKind::Array as u16, 17, &payload).unwrap();
    let mut mapped = vec![0; size_of::<TxDataRecordHeader>()];
    mapped.extend_from_slice(&bytes);
    let source = Arc::new(Source {
        bytes: mapped,
        reads: AtomicUsize::new(0),
        fail_after_callback: usize::MAX,
    });
    let winner = crate::runtime::vm::RecoveredObjectWinner {
        object_id: 7,
        version: 1,
        kind: ObjectKind::Array as u16,
        type_layout_id: 17,
        data_block: 0,
        data_offset: 0,
        data_record_offset: 0,
        record_len: bytes.len() as u64,
    };
    let mut heap = ObjectHeap::with_limits(ObjectHeapLimits {
        max_owned_payload_bytes: 0,
        max_transient_bytes: 4096,
        ..limits(1)
    })
    .unwrap();
    let handle = heap
        .install_mapped_persistent_record(&winner, source.clone(), &bytes)
        .unwrap();
    assert!(heap.payload(handle).is_err());
    assert_eq!(source.reads.load(Ordering::Relaxed), 0);
    assert_eq!(heap.trace_slot(handle, None, 0, 20).unwrap().bytes_read, 20);
    assert_eq!(source.reads.load(Ordering::Relaxed), 1);
    assert_eq!(heap.usage().owned_payload_bytes, 0);
    assert_eq!(heap.usage().transient_reserved_bytes, 0);
}

#[test]
fn bounded_heap_nonmoving_reclamation_preserves_caps_and_current_generations() {
    let mut heap = ObjectHeap::with_limits(limits(3)).unwrap();
    let hole = allocate(&mut heap, 1).unwrap();
    let live = allocate(&mut heap, 2).unwrap();
    let location = heap.record_location(live).unwrap();
    heap.discard_unreferenced_record(hole).unwrap();
    assert_eq!(heap.limits(), limits(3));
    assert_eq!(heap.record_location(live).unwrap(), location);
    assert!(heap.header(hole).is_err());
    assert!(!heap.discard_unreferenced_record(hole).unwrap());
    assert_eq!(
        heap.payload(live).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(2)])
    );
    let replacement = allocate(&mut heap, 3).unwrap();
    assert_ne!(replacement, hole);
    assert_eq!(heap.record_location(live).unwrap(), location);
    heap.discard_unreferenced_record(replacement).unwrap();
    heap.discard_unreferenced_record(live).unwrap();
    heap.release_empty_volatile_arena().unwrap();
    assert_eq!(heap.volatile_capacity_bytes(), 0);
    let newest = allocate(&mut heap, 4).unwrap();
    assert_ne!(newest, replacement);
    assert!(heap.header(replacement).is_err());
    assert!(heap.header(live).is_err());
}

#[test]
fn bounded_heap_generation_exhaustion_never_grows_replacements_or_wraps() {
    let mut heap = ObjectHeap::with_generation_floor(limits(2), u32::MAX - 1).unwrap();
    let old = allocate(&mut heap, 1).unwrap();
    heap.discard_unreferenced_record(old).unwrap();
    let final_handle = allocate(&mut heap, 2).unwrap();
    heap.discard_unreferenced_record(final_handle).unwrap();
    assert!(allocate(&mut heap, 3).is_err());
    assert_eq!(
        (heap.usage().record_cells, heap.usage().disabled_cells),
        (1, 1)
    );
    assert!(heap.header(old).is_err());
    assert!(heap.header(final_handle).is_err());
    heap.release_empty_volatile_arena().unwrap();
    assert_eq!(heap.volatile_capacity_bytes(), 0);
    assert!(allocate(&mut heap, 4).is_err());
}

#[test]
fn bounded_heap_transient_reservations_sum_and_release_on_failure() {
    let budget = Arc::new(TransientBudget {
        limit: 64,
        current: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
    });
    let first = budget.reserve(32).unwrap();
    assert!(budget.reserve(33).is_err());
    let second = budget.reserve(16).unwrap();
    assert_eq!(budget.current.load(Ordering::Relaxed), 48);
    drop(first);
    drop(second);
    assert_eq!(budget.current.load(Ordering::Relaxed), 0);
    assert_eq!(budget.peak.load(Ordering::Relaxed), 48);
}
