use super::*;
use std::sync::Barrier;

fn key(chunk: u32, span_blocks: u32, generation: u32) -> SourceKey {
    SourceKey {
        incarnation_high: 1,
        incarnation_low: 2,
        region: 0,
        chunk,
        span_blocks,
        generation,
    }
}

#[test]
fn try_retirement_backpressure_is_atomic_and_never_consumes_an_intent_or_serial() {
    let registry = SourceLeaseRegistry::new(1, 1).unwrap();
    let lease = registry.acquire(key(10, 2, 7)).unwrap();
    let serial = registry.lock().unwrap().next_serial;
    assert!(
        registry
            .try_begin_retirement(key(11, 1, 8))
            .unwrap()
            .is_none()
    );
    assert_eq!(registry.lock().unwrap().next_serial, serial);
    assert_eq!(registry.usage().unwrap().live_intents, 0);
    drop(lease);
    let intent = registry
        .try_begin_retirement(key(10, 2, 7))
        .unwrap()
        .unwrap();
    let serial = registry.lock().unwrap().next_serial;
    assert!(
        registry
            .try_begin_retirement(key(20, 1, 0))
            .unwrap()
            .is_none()
    );
    assert!(
        registry
            .try_begin_retirement(key(11, 1, 8))
            .unwrap()
            .is_none()
    );
    assert_eq!(registry.lock().unwrap().next_serial, serial);
    assert_eq!(registry.usage().unwrap().live_intents, 1);
    intent.finish_rejected().unwrap();
    let intent = registry
        .try_begin_retirement(key(20, 1, 0))
        .unwrap()
        .unwrap();
    drop(intent);
    assert!(
        registry
            .try_begin_retirement(key(20, 1, 1))
            .unwrap()
            .is_none()
    );
    assert_eq!(registry.usage().unwrap().quarantined_intents, 1);
    assert!(registry.try_begin_retirement(key(20, 0, 1)).is_err());
}

fn directory_source() -> ObjectSourceRef {
    ObjectSourceRef {
        incarnation_high: 1,
        incarnation_low: 2,
        region: 3,
        chunk: 8,
        block: 9,
        generation: 7,
        offset: 28,
        record_len: 32,
        object: 42,
        version: 11,
        layout: 1,
        kind: 6,
    }
}

#[test]
fn directory_source_span_includes_outer_header_and_chunk_prefix() {
    let source = directory_source();
    assert_eq!(
        SourceKey::from_object_source(source, 4096).unwrap(),
        SourceKey {
            region: source.region,
            ..key(source.chunk, 2, source.generation)
        }
    );
    // Offset 8 + outer header 24 + payload 32 ends exactly at byte 64.
    let boundary = ObjectSourceRef {
        offset: 8,
        ..source
    };
    assert_eq!(
        SourceKey::from_object_source(boundary, 64)
            .unwrap()
            .span_blocks,
        2
    );
    let cross = ObjectSourceRef {
        offset: 9,
        ..source
    };
    assert_eq!(
        SourceKey::from_object_source(cross, 64)
            .unwrap()
            .span_blocks,
        3
    );
    // The payload alone fits, but its outer publication header crosses a block.
    let header_cross = ObjectSourceRef {
        offset: 32,
        ..source
    };
    assert_eq!(
        SourceKey::from_object_source(header_cross, 64)
            .unwrap()
            .span_blocks,
        3
    );
    for block_size in [1, 16, 64, 4096] {
        for offset in [0, block_size / 2, block_size - 1] {
            for record_len in [32, 65_537, u64::from(u32::MAX)] {
                let source = ObjectSourceRef {
                    offset: offset as u32,
                    record_len,
                    ..source
                };
                let expected_end = u128::from(source.block) * block_size as u128
                    + offset as u128
                    + 24
                    + u128::from(record_len);
                let expected_exclusive = expected_end.div_ceil(block_size as u128);
                let result = SourceKey::from_object_source(source, block_size);
                if expected_exclusive <= u128::from(u32::MAX) + 1 {
                    assert_eq!(
                        u128::from(result.unwrap().span_blocks),
                        expected_exclusive - u128::from(source.chunk)
                    );
                } else {
                    assert!(result.is_err());
                }
            }
        }
    }
}

#[test]
fn directory_source_giant_and_max_end_spans_require_no_backend_or_record_buffer() {
    let source = ObjectSourceRef {
        record_len: u64::from(u32::MAX),
        ..directory_source()
    };
    let key = SourceKey::from_object_source(source, 4096).unwrap();
    assert_eq!(key.span_blocks, 1_048_578);
    let last = ObjectSourceRef {
        chunk: u32::MAX,
        block: u32::MAX,
        offset: 8,
        record_len: 32,
        ..directory_source()
    };
    assert_eq!(
        SourceKey::from_object_source(last, 64).unwrap().span_blocks,
        1
    );
    let crosses_address_space = ObjectSourceRef { offset: 9, ..last };
    assert!(SourceKey::from_object_source(crosses_address_space, 64).is_err());
    // Last block is addressable, but a chunk starting at zero cannot encode
    // the resulting 2^32-block span in SourceKey's u32 span field.
    assert!(SourceKey::from_object_source(ObjectSourceRef { chunk: 0, ..last }, 64).is_err());
    let max_span = ObjectSourceRef {
        chunk: 0,
        block: u32::MAX - 1,
        ..last
    };
    assert_eq!(
        SourceKey::from_object_source(max_span, 64)
            .unwrap()
            .span_blocks,
        u32::MAX
    );
}

#[test]
fn directory_source_invalid_bounds_are_rejected_before_any_io() {
    let source = directory_source();
    assert!(SourceKey::from_object_source(source, 0).is_err());
    assert!(SourceKey::from_object_source(source, source.offset as usize).is_err());
    assert!(
        SourceKey::from_object_source(
            ObjectSourceRef {
                offset: u32::MAX,
                ..source
            },
            4096
        )
        .is_err()
    );
    for bad in [
        ObjectSourceRef {
            record_len: 0,
            ..source
        },
        ObjectSourceRef {
            record_len: u64::MAX,
            ..source
        },
        ObjectSourceRef {
            block: source.chunk - 1,
            ..source
        },
        ObjectSourceRef {
            layout: 0,
            ..source
        },
        ObjectSourceRef { kind: 0, ..source },
        ObjectSourceRef {
            incarnation_high: 0,
            incarnation_low: 0,
            ..source
        },
    ] {
        let source_error = bad.validate().unwrap_err().to_string();
        // Even with an invalid block size, source validation is first.
        assert_eq!(
            SourceKey::from_object_source(bad, 0)
                .unwrap_err()
                .to_string(),
            source_error
        );
        assert!(SourceKey::from_object_source(bad, 4096).is_err());
    }
}

#[test]
fn checked_half_open_ranges_include_last_block_and_reject_overflow() {
    assert!(key(10, 4, 1).overlaps(key(12, 1, 99)).unwrap());
    assert!(key(10, 4, 1).overlaps(key(9, 2, 99)).unwrap());
    assert!(key(10, 4, 1).overlaps(key(11, 2, 1)).unwrap());
    assert!(!key(10, 4, 1).overlaps(key(14, 4, 1)).unwrap());
    assert!(!key(10, 4, 1).overlaps(key(8, 2, 1)).unwrap());
    assert!(key(u32::MAX, 1, 0).validate().is_ok());
    assert!(key(u32::MAX, 2, 0).validate().is_err());
    assert!(key(0, 0, 1).validate().is_err());
    let no_incarnation = SourceKey {
        incarnation_high: 0,
        incarnation_low: 0,
        ..key(10, 1, 1)
    };
    assert!(no_incarnation.validate().is_err());
    assert!(key(10, 1, 1).overlaps(no_incarnation).is_err());
    let registry = SourceLeaseRegistry::new(1, 1).unwrap();
    for invalid in [no_incarnation, key(0, 0, 1), key(u32::MAX, 2, 0)] {
        assert!(registry.acquire(invalid).is_err());
        assert!(registry.begin_retirement(invalid).is_err());
    }
    assert_eq!(registry.usage().unwrap().live_leases, 0);
    assert_eq!(registry.usage().unwrap().live_intents, 0);
}

#[test]
fn regions_and_both_incarnation_words_partition_physical_addresses() {
    let registry = SourceLeaseRegistry::new(1, 3).unwrap();
    let source = key(20, 8, 1);
    let lease = registry.acquire(source).unwrap();
    for separate in [
        SourceKey {
            region: 1,
            ..source
        },
        SourceKey {
            incarnation_high: 9,
            ..source
        },
        SourceKey {
            incarnation_low: 9,
            ..source
        },
    ] {
        assert!(!source.overlaps(separate).unwrap());
        let intent = registry.begin_retirement(separate).unwrap();
        assert_eq!(intent.key(), separate);
        intent.finish_committed().unwrap();
    }
    assert!(registry.begin_retirement(source).is_err());
    assert_eq!(lease.key(), source);
    drop(lease);
    registry
        .begin_retirement(source)
        .unwrap()
        .finish_rejected()
        .unwrap();
}

#[test]
fn clone_is_independent_capacity_is_reserved_and_drop_releases_exactly_one() {
    let registry = SourceLeaseRegistry::new(2, 1).unwrap();
    let source = key(7, 4, 10);
    let initial = registry.usage().unwrap();
    let first = registry.acquire(source).unwrap();
    let second = first.try_clone().unwrap();
    assert_eq!(second.key(), first.key());
    assert_eq!(registry.usage().unwrap().live_leases, 2);
    assert!(first.try_clone().is_err());
    assert!(registry.acquire(key(90, 1, 1)).is_err());
    assert!(registry.begin_retirement(source).is_err());
    drop(first);
    assert_eq!(registry.usage().unwrap().live_leases, 1);
    assert!(registry.begin_retirement(source).is_err());
    let third = second.try_clone().unwrap();
    drop(second);
    assert_eq!(registry.usage().unwrap().live_leases, 1);
    drop(third);
    registry
        .begin_retirement(source)
        .unwrap()
        .finish_committed()
        .unwrap();
    assert_eq!(registry.usage().unwrap(), initial);
}

#[test]
fn physical_overlap_blocks_old_generation_aba_and_differently_based_spans() {
    let registry = SourceLeaseRegistry::new(3, 2).unwrap();
    let old = registry.acquire(key(10, 4, 1)).unwrap();
    // Different starts and generations still overlap the same physical blocks.
    for target in [key(9, 2, 2), key(12, 6, 2), key(11, 1, 1)] {
        assert!(registry.begin_retirement(target).is_err());
    }
    registry
        .begin_retirement(key(14, 1, 2))
        .unwrap()
        .finish_rejected()
        .unwrap();
    drop(old);
    let next = registry.begin_retirement(key(9, 2, 2)).unwrap();
    for source in [key(10, 4, 1), key(10, 1, 2), key(9, 2, 0)] {
        assert!(registry.acquire(source).is_err());
        assert!(registry.begin_retirement(source).is_err());
    }
    // Disjoint ranges are legal while this transition is in flight.
    let unrelated = registry.acquire(key(11, 1, 2)).unwrap();
    next.finish_committed().unwrap();
    drop(unrelated);
    let provisional = registry.acquire(key(10, 4, 1)).unwrap();
    // Registry does not invent backend generation authority. Parent must reject
    // this old-generation provisional guard after backend validation, before
    // exposing bytes, and then release it.
    drop(provisional);
    assert_eq!(registry.usage().unwrap().live_leases, 0);
}

#[test]
fn dropped_or_backend_error_intents_quarantine_until_explicit_resolution() {
    let registry = SourceLeaseRegistry::new(2, 1).unwrap();
    let source = key(30, 4, 1);
    let token = registry.begin_retirement(source).unwrap();
    let id = token.id();
    assert!(registry.quarantined_at(0).unwrap().is_none());
    // An ID cannot resolve a still-owned pending backend transition.
    assert!(
        registry
            .resolve_quarantined(id, RetirementOutcome::Rejected)
            .is_err()
    );
    drop(token);
    assert_eq!(registry.quarantined_at(0).unwrap(), Some((id, source)));
    assert!(registry.quarantined_at(1).is_err());
    let usage = registry.usage().unwrap();
    assert_eq!(usage.live_intents, 1);
    assert_eq!(usage.quarantined_intents, 1);
    assert!(registry.acquire(source).is_err());
    assert!(registry.acquire(key(32, 1, 2)).is_err());
    assert!(registry.begin_retirement(key(99, 1, 1)).is_err()); // intent capacity
    // Unrelated source access does not require an intent cell.
    drop(registry.acquire(key(99, 1, 1)).unwrap());
    registry
        .resolve_quarantined(id, RetirementOutcome::Rejected)
        .unwrap();
    assert!(registry.quarantined_at(0).unwrap().is_none());
    assert!(
        registry
            .resolve_quarantined(id, RetirementOutcome::Rejected)
            .is_err()
    );
    let mut failed_id = None;
    let attempt = (|| -> Result<()> {
        let token = registry.begin_retirement(source)?;
        failed_id = Some(token.id());
        bail!("backend lost acknowledgement after changing bytes")
    })();
    assert!(attempt.is_err());
    assert_eq!(registry.usage().unwrap().quarantined_intents, 1);
    assert!(registry.acquire(source).is_err());
    registry
        .resolve_quarantined(failed_id.unwrap(), RetirementOutcome::Committed)
        .unwrap();
    assert_eq!(registry.usage().unwrap().live_intents, 0);
    drop(registry.acquire(source).unwrap());
}

#[test]
fn stale_or_foreign_intent_ids_cannot_clear_reused_cells() {
    let registry = SourceLeaseRegistry::new(1, 1).unwrap();
    let foreign = SourceLeaseRegistry::new(1, 1).unwrap();
    let source = key(50, 2, 1);
    let first = registry.begin_retirement(source).unwrap();
    let stale = first.id();
    first.finish_committed().unwrap();
    let next = registry.begin_retirement(key(50, 2, 2)).unwrap();
    let current = next.id();
    assert_ne!(stale, current);
    drop(next);
    let other = foreign.begin_retirement(source).unwrap();
    let other_id = other.id();
    drop(other);
    assert_eq!(current.slot, other_id.slot);
    assert_eq!(current.slot, stale.slot);
    for wrong in [stale, other_id] {
        assert!(
            registry
                .resolve_quarantined(wrong, RetirementOutcome::Committed)
                .is_err()
        );
        assert_eq!(registry.usage().unwrap().quarantined_intents, 1);
        assert!(registry.acquire(source).is_err());
    }
    registry
        .resolve_quarantined(current, RetirementOutcome::Committed)
        .unwrap();
    foreign
        .resolve_quarantined(other_id, RetirementOutcome::Rejected)
        .unwrap();
}

#[test]
fn acquire_and_retirement_race_never_both_win() {
    for _ in 0..64 {
        let registry = SourceLeaseRegistry::new(1, 1).unwrap();
        let start = Arc::new(Barrier::new(2));
        let held = Arc::new(Barrier::new(2));
        let reader = {
            let registry = registry.clone();
            let start = start.clone();
            let held = held.clone();
            std::thread::spawn(move || {
                start.wait();
                let result = registry.acquire(key(11, 2, 1));
                held.wait(); // retain any successful lease until both tried
                result
            })
        };
        let retire = std::thread::spawn(move || {
            start.wait();
            let result = registry.begin_retirement(key(10, 2, 2));
            held.wait(); // retain any successful intent until both tried
            result
        });
        let lease = reader.join().unwrap();
        let intent = retire.join().unwrap();
        assert_ne!(lease.is_ok(), intent.is_ok());
        if let Ok(token) = intent {
            token.finish_rejected().unwrap();
        }
        drop(lease);
    }
}

#[test]
fn serial_exhaustion_and_invalid_capacities_never_grow_or_alias_cells() {
    assert!(SourceLeaseRegistry::new(0, 1).is_err());
    assert!(SourceLeaseRegistry::new(1, 0).is_err());
    assert!(SourceLeaseRegistry::new(MAX_SOURCE_LEASES + 1, 1).is_err());
    assert!(SourceLeaseRegistry::new(1, MAX_RETIREMENT_INTENTS + 1).is_err());
    let registry = SourceLeaseRegistry::new(1, 1).unwrap();
    assert_eq!(registry.usage().unwrap().max_scan_cells, 2);
    registry.0.state.lock().unwrap().next_serial = u64::MAX - 1;
    let lease = registry.acquire(key(0, 1, 1)).unwrap();
    assert_eq!(lease.serial, u64::MAX);
    drop(lease);
    let initial = registry.usage().unwrap();
    assert!(registry.acquire(key(0, 1, 1)).is_err());
    assert!(registry.begin_retirement(key(0, 1, 1)).is_err());
    assert_eq!(registry.usage().unwrap(), initial);
}

#[test]
fn repeated_churn_uses_constant_backing_and_intent_capacity_is_independent() {
    let registry = SourceLeaseRegistry::new(2, 2).unwrap();
    let initial = registry.usage().unwrap();
    for generation in 0..128 {
        let a = registry.acquire(key(5, 3, generation)).unwrap();
        let b = a.try_clone().unwrap();
        let x = registry.begin_retirement(key(10, 2, generation)).unwrap();
        let y = registry.begin_retirement(key(12, 2, generation)).unwrap();
        assert!(registry.begin_retirement(key(14, 2, generation)).is_err());
        assert_eq!(registry.usage().unwrap().max_scan_cells, 4);
        assert_eq!(registry.usage().unwrap().cell_bytes, initial.cell_bytes);
        x.finish_committed().unwrap();
        y.finish_rejected().unwrap();
        drop(a);
        drop(b);
        assert_eq!(registry.usage().unwrap(), initial);
    }
}

#[test]
fn poison_fails_closed_but_guard_drops_release_or_quarantine_without_panicking() {
    let registry = SourceLeaseRegistry::new(1, 1).unwrap();
    let lease = registry.acquire(key(0, 1, 1)).unwrap();
    let intent = registry.begin_retirement(key(2, 1, 1)).unwrap();
    let id = intent.id();
    let result = std::panic::catch_unwind(|| {
        let _guard = registry.0.state.lock().unwrap();
        panic!("injected owner panic");
    });
    assert!(result.is_err());
    assert!(registry.acquire(key(4, 1, 1)).is_err());
    assert!(registry.begin_retirement(key(4, 1, 1)).is_err());
    drop(lease);
    // finish cannot succeed through poison; unwinding its Result quarantines.
    assert!(intent.finish_committed().is_err());
    assert!(
        registry
            .resolve_quarantined(id, RetirementOutcome::Committed)
            .is_err()
    );
    let state = registry.0.state.lock().unwrap_err().into_inner();
    assert_eq!(state.live_leases, 0);
    assert_eq!(state.live_intents, 1);
    assert_eq!(state.quarantined_intents, 1);
}
