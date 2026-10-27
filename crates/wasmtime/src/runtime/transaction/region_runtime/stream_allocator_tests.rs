use super::*;
use crate::runtime::vm::block_region::selected_known_fixture;

#[derive(Debug, Eq, PartialEq)]
struct Snapshot {
    next: u32,
    selected: Option<u32>,
    assigned: Vec<(u32, AssignedDurableSegment)>,
    retired: BTreeSet<u32>,
    completed: BTreeSet<u32>,
}

fn snapshot(runtime: &TransactionRegionRuntime) -> Snapshot {
    let state = runtime.lock_log_segments().unwrap();
    Snapshot {
        next: state.next_log_segment_stream_id,
        selected: state.selected_birth_floor,
        assigned: state
            .assigned_log_segment_stream_ids
            .iter()
            .map(|(&name, &lease)| (name, lease))
            .collect(),
        retired: state.retired_log_segment_stream_ids.clone(),
        completed: state.reclaim_on_release_stream_ids.clone(),
    }
}

// Model fixture names 6/7 are below the fresh allocator's configured base.
// Only the lease assignment is arranged here; Known authority always comes
// from a real committed carrier/seal semantic fixture, never a bool.
fn assigned_name(
    runtime: &TransactionRegionRuntime,
    name: u32,
    scope: Option<ControlScope>,
) -> DurableLogSegment {
    let issued = runtime.acquire_log_segment().unwrap();
    let mut registry = runtime.lock_log_segments().unwrap();
    let mut state = registry
        .assigned_log_segment_stream_ids
        .remove(&issued.stream_id)
        .unwrap();
    state.scope = scope;
    assert!(
        registry
            .assigned_log_segment_stream_ids
            .insert(name, state)
            .is_none()
    );
    DurableLogSegment {
        stream_id: name,
        lease_id: issued.lease_id,
    }
}

#[test]
fn stream_allocator_fresh_names_never_recycle_release_or_cleanup() {
    let runtime = TransactionRegionRuntime::default();
    let first = runtime.acquire_log_segment().unwrap();
    runtime.release_log_segment_reusable(first).unwrap();
    let second = runtime.acquire_log_segment().unwrap();
    assert!(second.stream_id > first.stream_id);
    runtime.retire_log_segment_pending_cleanup(second).unwrap();
    assert!(snapshot(&runtime).retired.contains(&second.stream_id));
    runtime
        .reclaim_retired_log_segment(second.stream_id)
        .unwrap();
    assert!(!snapshot(&runtime).retired.contains(&second.stream_id));
    let third = runtime.acquire_log_segment().unwrap();
    assert!(third.stream_id > second.stream_id);
    runtime.release_log_segment_reusable(third).unwrap();
    assert_eq!(
        runtime.next_durable_stream_id_for_test().unwrap(),
        third.stream_id + 1
    );
}

#[test]
fn stream_allocator_restore_validates_entire_input_before_mutation() {
    let runtime = TransactionRegionRuntime::default();
    let lease = runtime.acquire_log_segment().unwrap();
    let before = snapshot(&runtime);
    for observed in [
        vec![lease.stream_id + 100, super::super::PAGED_GC_STREAM],
        vec![lease.stream_id + 200, u32::MAX],
    ] {
        assert!(
            runtime
                .restore_durable_stream_allocator(Some(lease.stream_id + 50), observed)
                .is_err()
        );
        assert_eq!(snapshot(&runtime), before);
    }
    assert!(
        runtime
            .restore_durable_stream_allocator(Some(u32::MAX), [])
            .is_err()
    );
    assert_eq!(snapshot(&runtime), before);
}

#[test]
fn stream_allocator_restore_global_observed_max_and_selected_floor_are_separate() {
    let runtime = TransactionRegionRuntime::default();
    let base = FIRST_DURABLE_LOG_SEGMENT_STREAM_ID;
    // Flattened, authenticated ordinary names from multiple region inventories.
    assert_eq!(
        runtime
            .restore_durable_stream_allocator(Some(base + 100), [base + 3, base + 700, base + 40])
            .unwrap(),
        base + 701
    );
    assert_eq!(snapshot(&runtime).selected, Some(base + 100));
    let issued = runtime.acquire_log_segment().unwrap();
    assert_eq!(issued.stream_id, base + 701);
    runtime
        .restore_durable_stream_allocator(Some(base + 50), [7])
        .unwrap();
    runtime.restore_durable_stream_allocator(None, []).unwrap();
    assert_eq!(snapshot(&runtime).selected, Some(base + 100));
    assert_eq!(snapshot(&runtime).next, base + 702);
}

#[test]
fn stream_allocator_checked_exhaustion_is_failure_atomic() {
    let runtime = TransactionRegionRuntime::default();
    runtime
        .restore_durable_stream_allocator(None, [MAX_DURABLE_LOG_SEGMENT_STREAM_ID - 1])
        .unwrap();
    let last = runtime.acquire_log_segment().unwrap();
    assert_eq!(last.stream_id, MAX_DURABLE_LOG_SEGMENT_STREAM_ID);
    assert_eq!(
        snapshot(&runtime).next,
        EXHAUSTED_DURABLE_LOG_SEGMENT_STREAM_ID
    );
    let before = snapshot(&runtime);
    assert!(runtime.acquire_log_segment().is_err());
    assert_eq!(snapshot(&runtime), before);
    runtime.release_log_segment_reusable(last).unwrap();
    let before = snapshot(&runtime);
    assert!(runtime.acquire_log_segment().is_err());
    assert_eq!(snapshot(&runtime), before);
}

#[test]
fn stream_allocator_capture_requires_real_foreign_checked_gc_permit() {
    let runtime = TransactionRegionRuntime::default();
    let assigned = runtime.acquire_log_segment().unwrap();
    let released = runtime.acquire_log_segment().unwrap();
    runtime.release_log_segment_reusable(released).unwrap();
    let gc = runtime.begin_persistent_gc_with_policy().unwrap();
    let capture = runtime
        .capture_durable_stream_allocator(&gc._permit)
        .unwrap();
    assert_eq!(capture.next_stream_id, released.stream_id + 1);
    assert_eq!(capture.assigned, vec![(assigned, None)]);
    let before = snapshot(&runtime);
    assert!(runtime.acquire_log_segment().is_err());
    assert_eq!(snapshot(&runtime), before);
    let foreign = TransactionRegionRuntime::default();
    assert!(
        foreign
            .capture_durable_stream_allocator(&gc._permit)
            .is_err()
    );
    drop(gc);
    assert!(runtime.acquire_log_segment().unwrap().stream_id >= capture.next_stream_id);
}

#[test]
fn stream_allocator_known_receipt_preserves_exact_scoped_name() {
    let (_directory, _region, bundle) = selected_known_fixture();
    let scope = bundle.contract().regions[0];
    let runtime = TransactionRegionRuntime::default();
    let old = assigned_name(&runtime, 7, None);
    runtime
        .restore_durable_stream_allocator(Some(bundle.birth_floor()), [])
        .unwrap();
    let before = snapshot(&runtime).next;
    let binding = runtime
        .bind_log_segment_for_scope(old, scope, &bundle)
        .unwrap();
    match binding {
        DurableStreamBinding::Known { segment, replay } => {
            assert_eq!(segment, old);
            assert_eq!(replay.scope(), scope);
            assert_eq!(replay.stream(), 7);
            assert_eq!(replay.batch(), bundle.id());
            assert_eq!(replay.kind(), StreamReplayKind::Known);
        }
        _ => panic!("captured stream was treated as a birth"),
    }
    assert_eq!(snapshot(&runtime).next, before);
}

#[test]
fn stream_allocator_unused_preseal_rebind_preserves_retirement_and_stale_drop_safety() {
    let (_directory, _region, bundle) = selected_known_fixture();
    let scope = bundle.contract().regions[0];
    let runtime = TransactionRegionRuntime::default();
    let old = assigned_name(&runtime, 6, None);
    runtime
        .restore_durable_stream_allocator(Some(bundle.birth_floor()), [])
        .unwrap();
    let binding = runtime
        .bind_log_segment_for_scope(old, scope, &bundle)
        .unwrap();
    let replacement = binding.segment();
    assert!(matches!(
        binding,
        DurableStreamBinding::BornUntrimmed { replay: None, .. }
    ));
    assert!(replacement.stream_id >= bundle.birth_floor());
    assert_ne!(replacement, old);
    assert!(snapshot(&runtime).retired.contains(&old.stream_id));
    let before = snapshot(&runtime);
    runtime.release_log_segment_reusable(old).unwrap();
    assert_eq!(snapshot(&runtime), before);
    runtime.reclaim_retired_log_segment(old.stream_id).unwrap();
    assert!(runtime.lock_log_segments().unwrap().owns(replacement));
}

#[test]
fn stream_allocator_cross_scope_rebind_keeps_old_history_for_cleanup() {
    let (_directory, _region, bundle) = selected_known_fixture();
    let target = bundle.contract().regions[0];
    let runtime = TransactionRegionRuntime::default();
    runtime
        .restore_durable_stream_allocator(Some(bundle.birth_floor()), [])
        .unwrap();
    let old = runtime.acquire_log_segment().unwrap();
    let previous_scope = ControlScope {
        region: target.region + 1,
        ..target
    };
    runtime
        .lock_log_segments()
        .unwrap()
        .assigned_log_segment_stream_ids
        .get_mut(&old.stream_id)
        .unwrap()
        .scope = Some(previous_scope);
    let new = runtime
        .bind_log_segment_for_scope(old, target, &bundle)
        .unwrap()
        .segment();
    assert!(new.stream_id > old.stream_id);
    assert!(snapshot(&runtime).retired.contains(&old.stream_id));
    runtime.retire_log_segment(old).unwrap();
    assert!(runtime.lock_log_segments().unwrap().owns(new));
    assert!(snapshot(&runtime).retired.contains(&old.stream_id));
}

#[test]
fn stream_allocator_binding_rejects_unknown_scope_and_foreign_or_stale_lease_atomically() {
    let (_directory, _region, bundle) = selected_known_fixture();
    let scope = bundle.contract().regions[0];
    let runtime = TransactionRegionRuntime::default();
    runtime
        .restore_durable_stream_allocator(Some(bundle.birth_floor()), [])
        .unwrap();
    let lease = runtime.acquire_log_segment().unwrap();
    let before = snapshot(&runtime);
    for unknown in [
        ControlScope {
            region: scope.region + 1,
            ..scope
        },
        ControlScope {
            incarnation_low: scope.incarnation_low ^ 1,
            ..scope
        },
    ] {
        assert!(
            runtime
                .bind_log_segment_for_scope(lease, unknown, &bundle)
                .is_err()
        );
        assert_eq!(snapshot(&runtime), before);
    }
    let foreign = TransactionRegionRuntime::default();
    foreign
        .restore_durable_stream_allocator(Some(bundle.birth_floor()), [])
        .unwrap();
    let foreign_lease = foreign.acquire_log_segment().unwrap();
    assert_eq!(foreign_lease.stream_id, lease.stream_id);
    assert_ne!(foreign_lease.lease_id, lease.lease_id);
    foreign.release_log_segment_reusable(lease).unwrap();
    assert!(foreign.lock_log_segments().unwrap().owns(foreign_lease));
    assert!(
        foreign
            .bind_log_segment_for_scope(lease, scope, &bundle)
            .is_err()
    );
    assert_eq!(snapshot(&runtime), before);
}

#[test]
fn stream_allocator_failed_rebind_retains_original_assignment() {
    let (_directory, _region, bundle) = selected_known_fixture();
    let scope = bundle.contract().regions[0];
    let runtime = TransactionRegionRuntime::default();
    let old = assigned_name(&runtime, 6, None);
    runtime
        .restore_durable_stream_allocator(
            Some(bundle.birth_floor()),
            [MAX_DURABLE_LOG_SEGMENT_STREAM_ID],
        )
        .unwrap();
    let before = snapshot(&runtime);
    assert!(
        runtime
            .bind_log_segment_for_scope(old, scope, &bundle)
            .is_err()
    );
    assert_eq!(snapshot(&runtime), before);
}

#[test]
fn stream_allocator_postseal_same_scope_keeps_fresh_name_without_known_authority() {
    let (_directory, _region, bundle) = selected_known_fixture();
    let scope = bundle.contract().regions[0];
    let runtime = TransactionRegionRuntime::default();
    runtime
        .restore_durable_stream_allocator(Some(bundle.birth_floor()), [])
        .unwrap();
    let fresh = runtime.acquire_log_segment().unwrap();
    let expected_next = snapshot(&runtime).next;
    for _ in 0..2 {
        let binding = runtime
            .bind_log_segment_for_scope(fresh, scope, &bundle)
            .unwrap();
        assert!(matches!(
            binding,
            DurableStreamBinding::BornUntrimmed { replay: None, .. }
        ));
        assert_eq!(binding.segment(), fresh);
    }
    assert_eq!(snapshot(&runtime).next, expected_next);
}

#[test]
fn stream_allocator_test_thread_cache_drops_registry_lock_before_acquisition() {
    let runtime = TransactionRegionRuntime::default();
    let first = runtime.current_thread_log_segment_for_test().unwrap();
    assert_eq!(
        runtime.current_thread_log_segment_for_test().unwrap(),
        first
    );
    runtime
        .release_current_thread_log_segment_for_test()
        .unwrap();
    assert!(
        runtime
            .current_thread_log_segment_for_test()
            .unwrap()
            .stream_id
            > first.stream_id
    );
    runtime
        .release_current_thread_log_segment_for_test()
        .unwrap();
}

#[test]
fn stream_allocator_explicit_cleanup_completion_survives_rebinding() {
    let (_directory, _region, bundle) = selected_known_fixture();
    let scope = bundle.contract().regions[0];
    let runtime = TransactionRegionRuntime::default();
    let old = assigned_name(&runtime, 6, None);
    runtime
        .restore_durable_stream_allocator(Some(bundle.birth_floor()), [])
        .unwrap();
    runtime.reclaim_retired_log_segment(old.stream_id).unwrap();
    assert!(snapshot(&runtime).completed.contains(&old.stream_id));
    let new = runtime
        .bind_log_segment_for_scope(old, scope, &bundle)
        .unwrap()
        .segment();
    assert!(!snapshot(&runtime).retired.contains(&old.stream_id));
    assert!(!snapshot(&runtime).completed.contains(&old.stream_id));
    runtime.retire_log_segment(old).unwrap();
    assert!(runtime.lock_log_segments().unwrap().owns(new));
}

#[test]
fn stream_allocator_concurrent_fresh_issuance_is_unique() {
    let runtime = TransactionRegionRuntime::default();
    let threads = (0..4)
        .map(|_| {
            let runtime = runtime.clone();
            std::thread::spawn(move || {
                let mut issued = Vec::new();
                for _ in 0..16 {
                    let segment = runtime.acquire_log_segment().unwrap();
                    issued.push(segment.stream_id);
                    runtime.release_log_segment_reusable(segment).unwrap();
                }
                issued
            })
        })
        .collect::<Vec<_>>();
    let mut names = threads
        .into_iter()
        .flat_map(|thread| thread.join().unwrap())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(
        names,
        (FIRST_DURABLE_LOG_SEGMENT_STREAM_ID..FIRST_DURABLE_LOG_SEGMENT_STREAM_ID + 64)
            .collect::<Vec<_>>()
    );
    assert!(snapshot(&runtime).assigned.is_empty());
}

#[test]
fn stream_allocator_unsealed_binding_requires_admission_and_preserves_scoped_history() {
    let runtime = TransactionRegionRuntime::default();
    let scope = ControlScope {
        incarnation_high: 1,
        incarnation_low: 2,
        region: 0,
    };
    let old = runtime.acquire_log_segment().unwrap();
    let before = snapshot(&runtime);
    assert!(
        runtime
            .bind_unsealed_log_segment_for_scope(old, scope)
            .is_err()
    );
    assert_eq!(snapshot(&runtime), before);
    let _user = runtime.begin_user_transaction_region().unwrap();
    assert_eq!(
        runtime
            .bind_unsealed_log_segment_for_scope(old, scope)
            .unwrap(),
        old
    );
    let bound = snapshot(&runtime);
    assert_eq!(
        runtime
            .bind_unsealed_log_segment_for_scope(old, scope)
            .unwrap(),
        old
    );
    assert_eq!(snapshot(&runtime), bound);
    let replacement = runtime
        .bind_unsealed_log_segment_for_scope(old, ControlScope { region: 1, ..scope })
        .unwrap();
    assert!(replacement.stream_id > old.stream_id);
    assert!(snapshot(&runtime).retired.contains(&old.stream_id));
    let after = snapshot(&runtime);
    runtime.release_log_segment_reusable(old).unwrap();
    assert_eq!(snapshot(&runtime), after);
    assert!(
        runtime
            .bind_unsealed_log_segment_for_scope(old, scope)
            .is_err()
    );
    assert_eq!(snapshot(&runtime), after);
}

#[test]
fn stream_allocator_unsealed_rejects_selected_floor_and_failed_rebind_is_atomic() {
    let runtime = TransactionRegionRuntime::default();
    let scope = ControlScope {
        incarnation_high: 1,
        incarnation_low: 2,
        region: 0,
    };
    let old = runtime.acquire_log_segment().unwrap();
    runtime
        .restore_durable_stream_allocator(None, [MAX_DURABLE_LOG_SEGMENT_STREAM_ID])
        .unwrap();
    {
        let _user = runtime.begin_user_transaction_region().unwrap();
        runtime
            .bind_unsealed_log_segment_for_scope(old, scope)
            .unwrap();
        let before = snapshot(&runtime);
        assert!(
            runtime
                .bind_unsealed_log_segment_for_scope(old, ControlScope { region: 1, ..scope })
                .is_err()
        );
        assert_eq!(snapshot(&runtime), before);
        assert!(
            runtime
                .bind_unsealed_log_segment_for_scope(
                    old,
                    ControlScope {
                        incarnation_high: 0,
                        incarnation_low: 0,
                        ..scope
                    }
                )
                .is_err()
        );
        assert_eq!(snapshot(&runtime), before);
    }
    runtime
        .restore_durable_stream_allocator(Some(MAX_DURABLE_LOG_SEGMENT_STREAM_ID), [])
        .unwrap();
    let _user = runtime.begin_user_transaction_region().unwrap();
    let before = snapshot(&runtime);
    assert!(
        runtime
            .bind_unsealed_log_segment_for_scope(old, scope)
            .is_err()
    );
    assert_eq!(snapshot(&runtime), before);
}

#[test]
fn stream_allocator_gc_issuance_authenticates_permit_and_assigns_fresh_scoped_names() {
    let runtime = TransactionRegionRuntime::default();
    let scope = ControlScope {
        incarnation_high: 3,
        incarnation_low: 4,
        region: 1,
    };
    let other = TransactionRegionRuntime::default();
    let foreign = other.begin_persistent_gc().unwrap();
    let before = snapshot(&runtime);
    assert!(
        runtime
            .acquire_gc_log_segment(&foreign, scope, None)
            .is_err()
    );
    assert_eq!(snapshot(&runtime), before);
    let permit = runtime.begin_persistent_gc().unwrap();
    let a = runtime
        .acquire_gc_log_segment(&permit, scope, None)
        .unwrap();
    runtime.retire_log_segment_pending_cleanup(a).unwrap();
    let b = runtime
        .acquire_gc_log_segment(&permit, scope, None)
        .unwrap();
    assert!(b.stream_id > a.stream_id);
    assert_eq!(
        runtime
            .lock_log_segments()
            .unwrap()
            .assigned_log_segment_stream_ids[&b.stream_id]
            .scope,
        Some(scope)
    );
    assert!(snapshot(&runtime).retired.contains(&a.stream_id));
}

#[test]
fn stream_allocator_gc_issuance_requires_installed_selected_floor_and_never_bypasses_it() {
    let (_directory, _region, bundle) = selected_known_fixture();
    let scope = bundle.contract().regions[0];
    let runtime = TransactionRegionRuntime::default();
    {
        let permit = runtime.begin_persistent_gc().unwrap();
        let before = snapshot(&runtime);
        assert!(
            runtime
                .acquire_gc_log_segment(&permit, scope, Some(&bundle))
                .is_err()
        );
        assert_eq!(snapshot(&runtime), before);
    }
    runtime
        .restore_durable_stream_allocator(Some(bundle.birth_floor()), [])
        .unwrap();
    let permit = runtime.begin_persistent_gc().unwrap();
    let before = snapshot(&runtime);
    assert!(
        runtime
            .acquire_gc_log_segment(&permit, scope, None)
            .is_err()
    );
    assert_eq!(snapshot(&runtime), before);
    let stream = runtime
        .acquire_gc_log_segment(&permit, scope, Some(&bundle))
        .unwrap();
    assert!(stream.stream_id >= bundle.birth_floor());
}
