use super::*;

use super::super::concurrency::CertificationMode;
use super::super::concurrency::MvccCertificationAuthority;
use super::super::mvcc::{
    CommitRecord, ModelCommitOutcome, ModelOperation, ModelTransaction, MvccPruneBudget,
    MvccRuntime, SerializableMvccModel, SnapshotRegistration, generate_model_schedules,
};
use super::super::mvcc::{CommitState, MvccCommitTestHook};
use super::super::visibility::SelectedVisibility;
use super::super::visibility::Visibility;

#[test]
fn transaction_gc_mvcc_snapshots_and_pending_commits_pin_versions() {
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let object = objects.allocate_struct(vec![ObjectValue::I32(42)]).unwrap();
    let visibility = state.visibility.clone();
    let snapshot = visibility.begin_snapshot().unwrap();
    assert!(
        state
            .collect_volatile_objects(&mut objects, &[])
            .unwrap_err()
            .to_string()
            .contains("MVCC snapshots are active")
    );
    assert_eq!(
        objects.payload(object).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(42)])
    );
    drop(snapshot);
    let (_, mut pending) = visibility.runtime().begin_pending_commit().unwrap();
    assert!(
        state
            .collect_volatile_objects(&mut objects, &[])
            .unwrap_err()
            .to_string()
            .contains("MVCC commits are pending")
    );
    pending.abort().unwrap();
    assert_eq!(
        state
            .collect_volatile_objects(&mut objects, &[])
            .unwrap()
            .reclaimed_objects,
        1
    );
}

fn assert_mvcc_selected_policy_released(
    runtime: &TransactionRegionRuntime,
    transaction: TransactionId,
) {
    assert_eq!(
        runtime
            .selected_policy_read_granules_for_test(transaction)
            .unwrap(),
        Vec::<GranuleId>::new()
    );
    assert_eq!(
        runtime
            .selected_policy_write_granules_for_test(transaction)
            .unwrap(),
        Vec::<GranuleId>::new()
    );
}

#[test]
fn mvcc_snapshot_read_does_not_enter_selected_cc() {
    let runtime = TransactionRegionRuntime::default();
    let mut state = TransactionState::default();
    let transaction = state.begin_with_region_runtime(&runtime).unwrap();
    let granule = global_granule_id(None, 0);

    assert!(state.acquire_granule_read(granule, 0).unwrap());
    assert!(state.owns_granule_read(granule));
    assert_eq!(
        runtime
            .selected_policy_read_granules_for_test(transaction)
            .unwrap(),
        Vec::<GranuleId>::new()
    );
    assert_eq!(
        runtime
            .selected_policy_write_granules_for_test(transaction)
            .unwrap(),
        Vec::<GranuleId>::new()
    );
    state.abort().unwrap();
}

#[test]
fn mvcc_first_write_enters_selected_cc_once() {
    let runtime = TransactionRegionRuntime::default();
    let mut state = TransactionState::default();
    let transaction = state.begin_with_region_runtime(&runtime).unwrap();
    let granule = global_granule_id(None, 0);

    assert!(state.acquire_granule_write(granule, 0).unwrap());
    assert!(state.owns_granule_write(granule));
    assert!(!state.acquire_granule_write(granule, 0).unwrap());
    assert_eq!(
        runtime
            .selected_policy_write_granules_for_test(transaction)
            .unwrap(),
        vec![granule]
    );
    state.abort().unwrap();
    assert_eq!(
        runtime
            .selected_policy_write_granules_for_test(transaction)
            .unwrap(),
        Vec::<GranuleId>::new()
    );
}

#[test]
fn mvcc_gc_policy_modes_receive_only_the_contractual_metadata_view() {
    for (mode, expects_view) in [
        (GcMvccMode::CurrentStateOnly, false),
        (GcMvccMode::MvccCompliant, true),
    ] {
        let observations = Arc::new(std::sync::Mutex::new(Vec::new()));
        let hook_observations = observations.clone();
        let (policy, _) = RecordingPersistentGc::with_hook(
            mode,
            Arc::new(move |_call, mvcc, _state, _objects| {
                hook_observations.lock().unwrap().push(mvcc.map(|view| {
                    (
                        view.oldest_active_snapshot,
                        view.visible_timestamp,
                        view.baseline_timestamp,
                        view.quiescent,
                    )
                }));
                Ok(())
            }),
        );
        let mut state = TransactionState::default();
        state.set_persistent_gc_policy_for_test(policy);
        let mut objects = ObjectTable::default();

        invoke_all_persistent_gc_policy_entries(&mut state, &mut objects);

        let observations = observations.lock().unwrap();
        assert_eq!(observations.len(), all_persistent_gc_policy_calls().len());
        if expects_view {
            assert!(
                observations
                    .iter()
                    .all(|view| *view == Some((None, 0, 0, true)))
            );
        } else {
            assert!(observations.iter().all(Option::is_none));
        }
    }
}

#[test]
fn mvcc_gc_policy_shared_visibility_rejects_snapshot_and_pending_for_all_entries() {
    let (policy, calls) = RecordingPersistentGc::new(GcMvccMode::CurrentStateOnly);
    let runtime = TransactionRegionRuntime::default();
    runtime.set_persistent_gc_policy_for_test(policy).unwrap();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime));
    let mut objects = ObjectTable::default();

    let snapshot = visibility.begin_snapshot().unwrap();
    for call in all_persistent_gc_policy_calls() {
        assert!(
            invoke_persistent_gc_policy_entry(call, &mut state, &mut objects)
                .unwrap_err()
                .to_string()
                .contains("MVCC snapshots are active")
        );
    }
    drop(snapshot);

    let (_, mut pending) = visibility.runtime().begin_pending_commit().unwrap();
    for call in all_persistent_gc_policy_calls() {
        assert!(
            invoke_persistent_gc_policy_entry(call, &mut state, &mut objects)
                .unwrap_err()
                .to_string()
                .contains("MVCC commits are pending")
        );
    }
    pending.abort().unwrap();

    assert!(calls.lock().unwrap().is_empty());
}

#[test]
fn mvcc_gc_policy_callback_runs_while_both_admission_permits_are_live() {
    let runtime = TransactionRegionRuntime::default();
    let hook_runtime = runtime.clone();
    let (policy, calls) = RecordingPersistentGc::with_hook(
        GcMvccMode::MvccCompliant,
        Arc::new(move |_call, mvcc, _state, _objects| {
            let view = mvcc.expect("MVCC-compliant policy must receive metadata");
            assert!(view.quiescent);
            assert_eq!(
                hook_runtime
                    .visibility_for_test()
                    .begin_snapshot()
                    .unwrap_err()
                    .to_string(),
                "persistent GC is active"
            );
            assert_eq!(
                hook_runtime
                    .visibility_for_test()
                    .runtime()
                    .begin_pending_commit()
                    .unwrap_err()
                    .to_string(),
                "persistent GC is active"
            );
            assert_eq!(
                hook_runtime
                    .begin_user_transaction_region()
                    .unwrap_err()
                    .to_string(),
                "persistent GC is active"
            );
            Ok(())
        }),
    );
    runtime.set_persistent_gc_policy_for_test(policy).unwrap();
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime.clone()));
    let mut objects = ObjectTable::default();

    invoke_all_persistent_gc_policy_entries(&mut state, &mut objects);

    assert_eq!(*calls.lock().unwrap(), all_persistent_gc_policy_calls());
    drop(runtime.visibility_for_test().begin_snapshot().unwrap());
    let (_, mut pending) = runtime
        .visibility_for_test()
        .runtime()
        .begin_pending_commit()
        .unwrap();
    pending.abort().unwrap();
    drop(runtime.begin_user_transaction_region().unwrap());
}

#[test]
fn mvcc_gc_policy_callback_errors_release_both_permits_for_all_entries() {
    let runtime = TransactionRegionRuntime::default();
    let (policy, calls) = RecordingPersistentGc::with_hook(
        GcMvccMode::CurrentStateOnly,
        Arc::new(|_call, _mvcc, _state, _objects| {
            Err(crate::format_err!(
                "injected persistent GC callback failure"
            ))
        }),
    );
    runtime.set_persistent_gc_policy_for_test(policy).unwrap();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime.clone()));
    let mut objects = ObjectTable::default();

    for call in all_persistent_gc_policy_calls() {
        let error = invoke_persistent_gc_policy_entry(call, &mut state, &mut objects).unwrap_err();
        assert_eq!(error.to_string(), "injected persistent GC callback failure");

        drop(visibility.begin_snapshot().unwrap());
        let (_, mut pending) = visibility.runtime().begin_pending_commit().unwrap();
        pending.abort().unwrap();
        drop(runtime.begin_user_transaction_region().unwrap());
    }

    assert_eq!(*calls.lock().unwrap(), all_persistent_gc_policy_calls());
}

#[test]
fn mvcc_gc_policy_rebases_before_callback_and_sees_only_current_object_slots() {
    let mut state = TransactionState::default();
    let visibility = state.visibility.clone();
    let runtime = visibility.runtime().clone();
    let mut objects = ObjectTable::default();
    let (timestamp, object) = mvcc_gc_commit_six_domains(&runtime, &mut objects);
    let volatile = objects.allocate_struct(vec![ObjectValue::I32(99)]).unwrap();
    assert_eq!(runtime.total_version_chain_count_for_test().unwrap(), 6);

    let callback_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hook_count = callback_count.clone();
    let (policy, _) = RecordingPersistentGc::with_hook(
        GcMvccMode::MvccCompliant,
        Arc::new(move |_call, mvcc, _state, objects| {
            hook_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let view = mvcc.expect("MVCC-compliant policy must receive metadata");
            assert!(view.quiescent);
            assert_eq!(view.oldest_active_snapshot, None);
            assert_eq!(view.visible_timestamp, timestamp);
            assert_eq!(view.baseline_timestamp, timestamp);
            assert_eq!(runtime.total_version_chain_count_for_test().unwrap(), 0);
            assert_eq!(
                runtime
                    .coordinator_metadata_for_test()
                    .unwrap()
                    .baseline_timestamp,
                timestamp
            );
            assert_eq!(
                objects.persistent_object_ids().unwrap(),
                object_set([object])
            );
            assert_eq!(
                objects.payload(object).unwrap(),
                ObjectPayload::Struct(vec![ObjectValue::I32(2)])
            );
            assert!(!objects.is_persistent(volatile).unwrap());
            Ok(())
        }),
    );
    state.set_persistent_gc_policy_for_test(policy);

    invoke_all_persistent_gc_policy_entries(&mut state, &mut objects);

    assert_eq!(
        callback_count.load(std::sync::atomic::Ordering::Relaxed),
        all_persistent_gc_policy_calls().len()
    );
}

#[test]
fn mvcc_gc_policy_current_state_mode_still_rebases_before_callback() {
    let mut state = TransactionState::default();
    let runtime = state.visibility.runtime().clone();
    let timestamp = mvcc_gc_commit_memory(&runtime, mvcc_certification_granule(0x6c32), 7);
    assert_eq!(runtime.total_version_chain_count_for_test().unwrap(), 1);
    let hook_runtime = runtime.clone();
    let (policy, _) = RecordingPersistentGc::with_hook(
        GcMvccMode::CurrentStateOnly,
        Arc::new(move |_call, mvcc, _state, _objects| {
            assert!(mvcc.is_none());
            assert_eq!(
                hook_runtime.total_version_chain_count_for_test().unwrap(),
                0
            );
            assert_eq!(
                hook_runtime
                    .coordinator_metadata_for_test()
                    .unwrap()
                    .baseline_timestamp,
                timestamp
            );
            Ok(())
        }),
    );
    state.set_persistent_gc_policy_for_test(policy);
    let mut objects = ObjectTable::default();

    state
        .persistent_mark_sweep_collect_for_test(&mut objects)
        .unwrap();
}

#[test]
fn mvcc_is_visibility_not_concurrency_control() {
    assert_eq!(
        TransactionConfig::default().concurrency_control(),
        TransactionConcurrencyPolicy::default_for_build()
    );
    let _visibility = SelectedVisibility::default();
    assert!(<SelectedVisibility as Visibility>::MULTIVERSION);
}

fn mvcc_certification_granule(granule_index: u64) -> GranuleId {
    GranuleId::TMemory {
        instance: Some(1),
        memory_index: 0,
        granule_index,
    }
}

fn mvcc_certification_install_committed_memory_version(
    visibility: &MvccRuntime,
    granule: GranuleId,
    timestamp: u64,
) {
    let commit = Arc::new(CommitRecord::pending());
    let mut prepare = visibility.begin_prepare(commit.clone()).unwrap();
    prepare
        .prepare_memory(granule, || Ok(vec![0]), vec![1])
        .unwrap();
    drop(prepare);
    commit.commit(timestamp).unwrap();
}

fn mvcc_gc_commit_memory(runtime: &MvccRuntime, granule: GranuleId, value: u8) -> u64 {
    let (commit, mut pending) = runtime.begin_pending_commit().unwrap();
    let mut prepare = runtime.begin_prepare(commit).unwrap();
    prepare
        .prepare_memory(granule, || Ok(vec![0]), vec![value])
        .unwrap();
    drop(prepare);
    pending.publish().unwrap()
}

fn mvcc_gc_commit_six_domains(runtime: &MvccRuntime, objects: &mut ObjectTable) -> (u64, ObjectId) {
    let memory = GranuleId::TMemory {
        instance: Some(7),
        memory_index: 0,
        granule_index: 0,
    };
    let memory_size = GranuleId::TMemorySize {
        instance: Some(7),
        memory_index: 0,
    };
    let global = GranuleId::TGlobal {
        volatile_owner: None,
        instance: Some(7),
        global_index: 0,
    };
    let table = GranuleId::TTable {
        instance: Some(7),
        table_index: 0,
        granule_index: 0,
    };
    let table_size = GranuleId::TTableSize {
        instance: Some(7),
        table_index: 0,
    };
    let object_before = ObjectPayload::Struct(vec![ObjectValue::I32(1)]);
    let object_after = ObjectPayload::Struct(vec![ObjectValue::I32(2)]);
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x6c02, vec![ObjectValue::I32(1)])
        .unwrap();
    let table_before = TableGranuleSnapshot::new(vec![TableElementSnapshot::FuncRef(10)]).unwrap();
    let table_after = TableGranuleSnapshot::new(vec![TableElementSnapshot::FuncRef(20)]).unwrap();
    let (commit, mut pending) = runtime.begin_pending_commit().unwrap();
    let mut prepare = runtime.begin_prepare(commit).unwrap();
    prepare
        .prepare_memory(memory, || Ok(vec![1]), vec![2])
        .unwrap();
    prepare
        .prepare_memory_size(memory_size, || Ok(1), 2)
        .unwrap();
    prepare
        .prepare_global(
            global,
            || Ok(GlobalSnapshot::I32(1)),
            GlobalSnapshot::I32(2),
        )
        .unwrap();
    prepare
        .prepare_table(table, || Ok(table_before), table_after)
        .unwrap();
    prepare.prepare_table_size(table_size, || Ok(1), 2).unwrap();
    prepare
        .prepare_object(object, || Ok(Some(object_before)), object_after.clone())
        .unwrap();
    drop(prepare);
    objects
        .install_current_payload_snapshot(object, &object_after)
        .unwrap();
    (pending.publish().unwrap(), object)
}

fn mvcc_gc_commit_object(
    runtime: &MvccRuntime,
    object: ObjectId,
    predecessor: Option<ObjectPayload>,
    value: ObjectPayload,
) -> u64 {
    let (commit, mut pending) = runtime.begin_pending_commit().unwrap();
    let mut prepare = runtime.begin_prepare(commit).unwrap();
    prepare
        .prepare_object(object, || Ok(predecessor), value)
        .unwrap();
    drop(prepare);
    pending.publish().unwrap()
}

#[test]
fn mvcc_gc_admitted_barrier_rejects_snapshots_and_pending_registration() {
    let visibility = SelectedVisibility::default();
    let barrier = visibility.begin_gc_barrier_for_test().unwrap();

    assert_eq!(
        visibility.begin_snapshot().unwrap_err().to_string(),
        "persistent GC is active"
    );
    assert_eq!(
        visibility
            .runtime()
            .begin_pending_commit()
            .unwrap_err()
            .to_string(),
        "persistent GC is active"
    );

    drop(barrier);
    visibility.begin_snapshot().unwrap().finish().unwrap();
    let (_, mut pending) = visibility.runtime().begin_pending_commit().unwrap();
    pending.abort().unwrap();
}

#[test]
fn mvcc_gc_no_active_capture_keeps_snapshot_racing_before_domain_prune() {
    let runtime = Arc::new(MvccRuntime::default());
    let visibility = SelectedVisibility::new(runtime.clone());
    let granule = mvcc_certification_granule(41);
    assert_eq!(mvcc_gc_commit_memory(&runtime, granule, 1), 1);

    let horizon = runtime.prune_horizon_for_test().unwrap();
    let snapshot = visibility.begin_snapshot().unwrap();
    assert_eq!(snapshot.timestamp(), 1);
    assert_eq!(mvcc_gc_commit_memory(&runtime, granule, 2), 2);

    runtime
        .prune_versions_at_horizon_for_test(horizon, MvccPruneBudget::chains(1))
        .unwrap();
    assert_eq!(
        runtime
            .read_memory(snapshot.timestamp(), granule, || {
                panic!("the chain must retain the racing snapshot predecessor")
            })
            .unwrap(),
        vec![1]
    );
    snapshot.finish().unwrap();
}

#[test]
fn mvcc_gc_opportunistic_prune_retains_aborted_object_until_rollback_cleanup() {
    let runtime = Arc::new(MvccRuntime::default());
    let visibility = SelectedVisibility::new(runtime.clone());
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x6c01, vec![ObjectValue::I32(22)])
        .unwrap();
    let aborted_payload = objects.payload(object).unwrap();
    let (commit, mut pending) = runtime.begin_pending_commit().unwrap();
    let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();
    prepare
        .prepare_object(object, || Ok(None), aborted_payload)
        .unwrap();
    drop(prepare);
    pending.abort().unwrap();

    runtime
        .prune_versions_for_test(MvccPruneBudget::chains(1))
        .unwrap();
    assert_eq!(runtime.object_version_count_for_test(object).unwrap(), 1);
    let snapshot = visibility.begin_snapshot().unwrap();
    assert_eq!(
        runtime
            .read_object(snapshot.timestamp(), object, || {
                objects.current_payload_snapshot(object)
            })
            .unwrap(),
        None
    );
    snapshot.finish().unwrap();

    objects.free(object).unwrap();
    runtime.remove_aborted_commit_versions(&commit).unwrap();
    assert_eq!(runtime.object_chain_count_for_test().unwrap(), 0);
}

#[test]
fn mvcc_gc_active_horizon_retains_one_predecessor_and_every_newer_commit() {
    let runtime = Arc::new(MvccRuntime::default());
    let visibility = SelectedVisibility::new(runtime.clone());
    let granule = mvcc_certification_granule(42);
    for value in 1..=3 {
        assert_eq!(
            mvcc_gc_commit_memory(&runtime, granule, value),
            u64::from(value)
        );
    }
    let snapshot = visibility.begin_snapshot().unwrap();
    assert_eq!(snapshot.timestamp(), 3);
    for value in 4..=5 {
        assert_eq!(
            mvcc_gc_commit_memory(&runtime, granule, value),
            u64::from(value)
        );
    }

    let report = runtime
        .prune_versions_for_test(MvccPruneBudget::chains(1))
        .unwrap();

    assert_eq!(report.scanned_chains, 1);
    assert_eq!(report.removed_versions, 3);
    assert_eq!(runtime.granule_version_count_for_test(granule).unwrap(), 3);
    assert_eq!(
        runtime
            .read_memory(snapshot.timestamp(), granule, || {
                panic!("the active snapshot predecessor must remain")
            })
            .unwrap(),
        vec![3]
    );
    snapshot.finish().unwrap();
}

#[test]
fn mvcc_gc_budget_is_bounded_and_round_robin_visits_all_six_tables_then_wraps() {
    let runtime = MvccRuntime::default();
    let mut objects = ObjectTable::default();
    assert_eq!(mvcc_gc_commit_six_domains(&runtime, &mut objects).0, 1);

    // The rotation is shard-major (the chains' shards in ascending order,
    // the six tables within a shard), so the order of the tables depends
    // on the keys' shards; every table is still visited once before any
    // chain is visited again.
    let mut order = Vec::new();
    for _ in 0..6 {
        let report = runtime
            .prune_versions_for_test(MvccPruneBudget::chains(1))
            .unwrap();
        assert_eq!(report.scanned_chains, 1);
        assert_eq!(report.scanned_by_table.iter().sum::<usize>(), 1);
        order.push(report.scanned_by_table.iter().position(|&n| n == 1).unwrap());
    }
    let mut visited = order.clone();
    visited.sort();
    assert_eq!(visited, [0, 1, 2, 3, 4, 5]);
    let wrapped = runtime
        .prune_versions_for_test(MvccPruneBudget::chains(1))
        .unwrap();
    assert_eq!(wrapped.scanned_chains, 1);
    assert_eq!(wrapped.scanned_by_table[order[0]], 1);

    let zero = runtime
        .prune_versions_for_test(MvccPruneBudget::chains(0))
        .unwrap();
    assert_eq!(zero.scanned_chains, 0);
}

#[test]
fn mvcc_gc_budget_larger_than_chain_count_visits_each_chain_once_per_call() {
    let runtime = MvccRuntime::default();
    let mut objects = ObjectTable::default();
    // One chain in each of the six tables: a budget of 8 must not revisit any.
    assert_eq!(mvcc_gc_commit_six_domains(&runtime, &mut objects).0, 1);
    let report = runtime
        .prune_versions_for_test(MvccPruneBudget::chains(8))
        .unwrap();
    assert_eq!(report.scanned_chains, 6);
    assert_eq!(report.scanned_by_table, [1; 6]);
    // A later call starts a fresh visit set and still sees every chain.
    let again = runtime
        .prune_versions_for_test(MvccPruneBudget::chains(8))
        .unwrap();
    assert_eq!(again.scanned_by_table, [1; 6]);

    // With a single memory chain holding prunable history, one call removes
    // exactly what a single first visit removes (the twin, budget 1), then
    // stops instead of rescanning the same chain.
    let granule = mvcc_certification_granule(42);
    let [runtime, twin] = [MvccRuntime::default(), MvccRuntime::default()];
    for value in 1..=4 {
        mvcc_gc_commit_memory(&runtime, granule, value);
        mvcc_gc_commit_memory(&twin, granule, value);
    }
    let single = twin
        .prune_versions_for_test(MvccPruneBudget::chains(1))
        .unwrap();
    let report = runtime
        .prune_versions_for_test(MvccPruneBudget::chains(8))
        .unwrap();
    assert!(single.removed_versions > 0);
    assert_eq!(report.scanned_chains, 1);
    assert_eq!(report.removed_versions, single.removed_versions);
    assert_eq!(
        runtime.granule_version_count_for_test(granule).unwrap(),
        twin.granule_version_count_for_test(granule).unwrap()
    );
}

#[test]
fn mvcc_gc_exact_barrier_rebase_exposes_objects_then_clears_cursors_and_advances_baseline() {
    let visibility = SelectedVisibility::default();
    let runtime = visibility.runtime();
    let mut objects = ObjectTable::default();
    let (timestamp, object) = mvcc_gc_commit_six_domains(runtime, &mut objects);
    assert_eq!(timestamp, 1);
    runtime
        .prune_versions_for_test(MvccPruneBudget::chains(1))
        .unwrap();
    assert_ne!(
        runtime.prune_cursor_state_for_test().unwrap(),
        (0, [None; 6])
    );
    let barrier = visibility.begin_gc_barrier_for_test().unwrap();

    let plan = runtime.prepare_full_rebase(&barrier).unwrap();

    assert_eq!(plan.metadata().oldest_active_snapshot, None);
    assert_eq!(plan.metadata().visible_timestamp, 1);
    assert_eq!(plan.metadata().baseline_timestamp, 0);
    assert!(plan.metadata().quiescent);
    assert_eq!(objects.is_persistent(object).unwrap(), true);
    assert_eq!(runtime.total_version_chain_count_for_test().unwrap(), 6);

    let validated = plan.validate_current_objects(&mut objects).unwrap();
    let metadata = runtime.complete_full_rebase(&barrier, validated).unwrap();

    assert_eq!(metadata.visible_timestamp, 1);
    assert_eq!(metadata.baseline_timestamp, 1);
    assert!(metadata.quiescent);
    assert_eq!(runtime.total_version_chain_count_for_test().unwrap(), 0);
    assert_eq!(
        runtime.prune_cursor_state_for_test().unwrap(),
        (0, [None; 6])
    );
    assert!(runtime.begin_pending_commit().is_err());
    drop(barrier);
    let (_, mut pending) = runtime.begin_pending_commit().unwrap();
    pending.abort().unwrap();
}

#[test]
fn mvcc_gc_barrier_rebase_purges_residual_aborted_only_object_chain() {
    let visibility = SelectedVisibility::default();
    let runtime = visibility.runtime();
    let mut objects = ObjectTable::default();
    let object = ObjectId {
        object_index: 0x6c03,
    };
    let (commit, mut pending) = runtime.begin_pending_commit().unwrap();
    let mut prepare = runtime.begin_prepare(commit).unwrap();
    prepare
        .prepare_object(
            object,
            || Ok(None),
            ObjectPayload::Struct(vec![ObjectValue::I32(33)]),
        )
        .unwrap();
    drop(prepare);
    pending.abort().unwrap();
    let barrier = visibility.begin_gc_barrier_for_test().unwrap();

    let plan = runtime.prepare_full_rebase(&barrier).unwrap();

    let validated = plan.validate_current_objects(&mut objects).unwrap();
    runtime.complete_full_rebase(&barrier, validated).unwrap();
    assert_eq!(runtime.object_chain_count_for_test().unwrap(), 0);
}

#[test]
fn mvcc_gc_object_validation_rejects_payload_equal_volatile_slot() {
    let visibility = SelectedVisibility::default();
    let runtime = visibility.runtime();
    let mut objects = ObjectTable::default();
    let object = objects.allocate_struct(vec![ObjectValue::I32(7)]).unwrap();
    let payload = objects.current_payload_snapshot(object).unwrap().unwrap();
    assert_eq!(
        mvcc_gc_commit_object(runtime, object, Some(payload.clone()), payload),
        1
    );
    let barrier = visibility.begin_gc_barrier_for_test().unwrap();
    let plan = runtime.prepare_full_rebase(&barrier).unwrap();

    let error = plan.validate_current_objects(&mut objects).unwrap_err();

    assert_eq!(
        error.to_string(),
        format!("MVCC GC rebase expected a live persistent object slot: {object:?}")
    );
    assert_eq!(runtime.object_version_count_for_test(object).unwrap(), 2);
    assert_eq!(
        runtime
            .coordinator_metadata_for_test()
            .unwrap()
            .baseline_timestamp,
        0
    );
    drop(barrier);
    visibility.begin_snapshot().unwrap().finish().unwrap();
}

#[test]
fn mvcc_gc_object_validation_rejects_payload_mismatch_without_mutation() {
    let visibility = SelectedVisibility::default();
    let runtime = visibility.runtime();
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x6c04, vec![ObjectValue::I32(8)])
        .unwrap();
    let predecessor = objects.current_payload_snapshot(object).unwrap();
    let expected = ObjectPayload::Struct(vec![ObjectValue::I32(9)]);
    assert_eq!(
        mvcc_gc_commit_object(runtime, object, predecessor, expected.clone()),
        1
    );
    let barrier = visibility.begin_gc_barrier_for_test().unwrap();
    let plan = runtime.prepare_full_rebase(&barrier).unwrap();

    let error = plan.validate_current_objects(&mut objects).unwrap_err();

    assert_eq!(
        error.to_string(),
        format!(
            "MVCC GC rebase current object payload does not match the newest committed version: \
             {object:?}"
        )
    );
    assert_eq!(runtime.object_version_count_for_test(object).unwrap(), 2);
    assert_eq!(
        runtime
            .coordinator_metadata_for_test()
            .unwrap()
            .baseline_timestamp,
        0
    );
    drop(barrier);
    let snapshot = visibility.begin_snapshot().unwrap();
    assert_eq!(
        runtime
            .read_object(snapshot.timestamp(), object, || {
                panic!("validation failure must retain the object version chain")
            })
            .unwrap(),
        Some(expected)
    );
    snapshot.finish().unwrap();
}

#[test]
fn mvcc_gc_object_validation_requires_aborted_only_new_object_to_be_absent() {
    let visibility = SelectedVisibility::default();
    let runtime = visibility.runtime();
    let mut objects = ObjectTable::default();
    let object = objects
        .allocate_persistent_struct_for_gc_ref(0x6c05, vec![ObjectValue::I32(10)])
        .unwrap();
    let payload = objects.current_payload_snapshot(object).unwrap().unwrap();
    let (commit, mut pending) = runtime.begin_pending_commit().unwrap();
    let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();
    prepare
        .prepare_object(object, || Ok(None), payload)
        .unwrap();
    drop(prepare);
    pending.abort().unwrap();
    let barrier = visibility.begin_gc_barrier_for_test().unwrap();
    let plan = runtime.prepare_full_rebase(&barrier).unwrap();

    let error = plan.validate_current_objects(&mut objects).unwrap_err();

    assert_eq!(
        error.to_string(),
        format!("MVCC GC rebase expected the current object slot to be absent: {object:?}")
    );
    assert_eq!(runtime.object_version_count_for_test(object).unwrap(), 1);
    assert_eq!(
        runtime
            .coordinator_metadata_for_test()
            .unwrap()
            .baseline_timestamp,
        0
    );
    drop(barrier);
    objects.free(object).unwrap();
    runtime.remove_aborted_commit_versions(&commit).unwrap();
    visibility.begin_snapshot().unwrap().finish().unwrap();
}

#[test]
fn mvcc_gc_rebase_rejects_validated_token_from_a_prior_barrier_epoch() {
    let visibility = SelectedVisibility::default();
    let runtime = visibility.runtime();
    let granule = mvcc_certification_granule(46);
    assert_eq!(mvcc_gc_commit_memory(runtime, granule, 1), 1);
    let mut objects = ObjectTable::default();
    let first_barrier = visibility.begin_gc_barrier_for_test().unwrap();
    let validated = runtime
        .prepare_full_rebase(&first_barrier)
        .unwrap()
        .validate_current_objects(&mut objects)
        .unwrap();
    drop(first_barrier);
    let second_barrier = visibility.begin_gc_barrier_for_test().unwrap();

    let error = runtime
        .complete_full_rebase(&second_barrier, validated)
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "validated MVCC GC rebase plan belongs to another barrier epoch"
    );
    assert_eq!(runtime.granule_version_count_for_test(granule).unwrap(), 2);
    assert_eq!(
        runtime
            .coordinator_metadata_for_test()
            .unwrap()
            .baseline_timestamp,
        0
    );
    drop(second_barrier);
    let snapshot = visibility.begin_snapshot().unwrap();
    assert_eq!(
        runtime
            .read_memory(snapshot.timestamp(), granule, || {
                panic!("stale validation must not clear the version chain")
            })
            .unwrap(),
        vec![1]
    );
    snapshot.finish().unwrap();
}

#[test]
fn mvcc_gc_rebase_rejects_validated_token_from_another_coordinator() {
    let first = SelectedVisibility::default();
    let second = SelectedVisibility::default();
    let mut objects = ObjectTable::default();
    let first_barrier = first.begin_gc_barrier_for_test().unwrap();
    let validated = first
        .runtime()
        .prepare_full_rebase(&first_barrier)
        .unwrap()
        .validate_current_objects(&mut objects)
        .unwrap();
    let second_barrier = second.begin_gc_barrier_for_test().unwrap();

    let error = second
        .runtime()
        .complete_full_rebase(&second_barrier, validated)
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "validated MVCC GC rebase plan belongs to another coordinator"
    );
    assert_eq!(
        second
            .runtime()
            .coordinator_metadata_for_test()
            .unwrap()
            .baseline_timestamp,
        0
    );
    drop(second_barrier);
    drop(first_barrier);
    second.begin_snapshot().unwrap().finish().unwrap();
}

#[test]
fn mvcc_gc_rebase_revalidates_object_sidecars_after_current_object_validation() {
    let visibility = SelectedVisibility::default();
    let runtime = visibility.runtime();
    let mut objects = ObjectTable::default();
    let barrier = visibility.begin_gc_barrier_for_test().unwrap();
    let validated = runtime
        .prepare_full_rebase(&barrier)
        .unwrap()
        .validate_current_objects(&mut objects)
        .unwrap();
    let object = ObjectId {
        object_index: 0x6c06,
    };
    let late_commit = Arc::new(CommitRecord::pending());
    let mut prepare = runtime.begin_prepare(late_commit.clone()).unwrap();
    prepare
        .prepare_object(
            object,
            || Ok(None),
            ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
        )
        .unwrap();
    drop(prepare);
    late_commit.commit(1).unwrap();

    let error = runtime
        .complete_full_rebase(&barrier, validated)
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "MVCC object version state changed after object validation"
    );
    assert_eq!(runtime.object_version_count_for_test(object).unwrap(), 1);
    assert_eq!(
        runtime
            .coordinator_metadata_for_test()
            .unwrap()
            .baseline_timestamp,
        0
    );
    drop(barrier);
    visibility.begin_snapshot().unwrap().finish().unwrap();
}

#[test]
fn mvcc_gc_rebase_rejects_second_validated_token_after_baseline_changes() {
    let visibility = SelectedVisibility::default();
    let runtime = visibility.runtime();
    let granule = mvcc_certification_granule(47);
    assert_eq!(mvcc_gc_commit_memory(runtime, granule, 1), 1);
    let mut objects = ObjectTable::default();
    let barrier = visibility.begin_gc_barrier_for_test().unwrap();
    let first = runtime
        .prepare_full_rebase(&barrier)
        .unwrap()
        .validate_current_objects(&mut objects)
        .unwrap();
    let second = runtime
        .prepare_full_rebase(&barrier)
        .unwrap()
        .validate_current_objects(&mut objects)
        .unwrap();
    runtime.complete_full_rebase(&barrier, first).unwrap();

    let error = runtime.complete_full_rebase(&barrier, second).unwrap_err();

    assert_eq!(
        error.to_string(),
        "MVCC GC coordinator metadata changed after object validation"
    );
    assert_eq!(runtime.total_version_chain_count_for_test().unwrap(), 0);
    assert_eq!(
        runtime
            .coordinator_metadata_for_test()
            .unwrap()
            .baseline_timestamp,
        1
    );
    drop(barrier);
    visibility.begin_snapshot().unwrap().finish().unwrap();
}

#[test]
fn mvcc_gc_rebase_rejects_barrier_from_another_coordinator() {
    let first = SelectedVisibility::default();
    let second = SelectedVisibility::default();
    let barrier = first.begin_gc_barrier_for_test().unwrap();

    let error = second.runtime().prepare_full_rebase(&barrier).unwrap_err();

    assert_eq!(
        error.to_string(),
        "MVCC GC barrier permit belongs to another coordinator"
    );
    assert_eq!(
        second
            .runtime()
            .coordinator_metadata_for_test()
            .unwrap()
            .baseline_timestamp,
        0
    );
}

#[test]
fn mvcc_gc_metadata_tracks_oldest_active_visible_and_baseline() {
    let runtime = Arc::new(MvccRuntime::default());
    let visibility = SelectedVisibility::new(runtime.clone());
    let granule = mvcc_certification_granule(43);
    assert_eq!(mvcc_gc_commit_memory(&runtime, granule, 1), 1);
    let first = visibility.begin_snapshot().unwrap();
    assert_eq!(mvcc_gc_commit_memory(&runtime, granule, 2), 2);
    let second = visibility.begin_snapshot().unwrap();

    let metadata = runtime.coordinator_metadata_for_test().unwrap();
    assert_eq!(metadata.oldest_active_snapshot, Some(1));
    assert_eq!(metadata.visible_timestamp, 2);
    assert_eq!(metadata.baseline_timestamp, 0);
    assert!(!metadata.quiescent);

    first.finish().unwrap();
    assert_eq!(
        runtime
            .coordinator_metadata_for_test()
            .unwrap()
            .oldest_active_snapshot,
        Some(2)
    );
    second.finish().unwrap();
}

#[test]
fn mvcc_gc_full_rebase_rejects_an_unregistered_pending_chain() {
    let visibility = SelectedVisibility::default();
    let runtime = visibility.runtime();
    let granule = mvcc_certification_granule(44);
    let commit = Arc::new(CommitRecord::pending());
    let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();
    prepare
        .prepare_memory(granule, || Ok(vec![0]), vec![1])
        .unwrap();
    drop(prepare);
    let barrier = visibility.begin_gc_barrier_for_test().unwrap();

    let error = runtime.prepare_full_rebase(&barrier).unwrap_err();

    assert_eq!(
        error.to_string(),
        "MVCC tmemory chain has a pending version during GC rebase"
    );
    drop(barrier);
    commit.abort().unwrap();
    runtime.remove_aborted_commit_versions(&commit).unwrap();
}

#[test]
fn mvcc_gc_successful_finish_runs_best_effort_pruning_but_failed_finish_does_not() {
    let runtime = Arc::new(MvccRuntime::default());
    let visibility = SelectedVisibility::new(runtime.clone());
    let granule = mvcc_certification_granule(45);
    for value in 1..=3 {
        assert_eq!(
            mvcc_gc_commit_memory(&runtime, granule, value),
            u64::from(value)
        );
    }
    let successful = visibility.begin_snapshot().unwrap();
    visibility.finish_snapshot(successful).unwrap();
    assert_eq!(runtime.granule_version_count_for_test(granule).unwrap(), 1);

    for value in 4..=5 {
        assert_eq!(
            mvcc_gc_commit_memory(&runtime, granule, value),
            u64::from(value)
        );
    }
    let failed = visibility.begin_snapshot().unwrap();
    visibility.fail_finish_snapshot_once_for_test().unwrap();
    assert_eq!(
        visibility.finish_snapshot(failed).unwrap_err().to_string(),
        "injected snapshot finish failure"
    );
    assert_eq!(runtime.granule_version_count_for_test(granule).unwrap(), 3);
}

#[test]
fn mvcc_gc_rebase_holds_coordinator_before_waiting_for_domains() {
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::Duration;

    let runtime = Arc::new(MvccRuntime::default());
    let visibility = SelectedVisibility::new(runtime.clone());
    let held_domains = runtime
        .begin_prepare(Arc::new(CommitRecord::pending()))
        .unwrap();
    let barrier = visibility.begin_gc_barrier_for_test().unwrap();
    let before_domains = Arc::new(MvccCommitTestHook::new(1));
    runtime
        .set_gc_rebase_before_domains_hook_for_test(Some(before_domains.clone()))
        .unwrap();
    let (rebase_tx, rebase_rx) = mpsc::channel();
    let rebase_runtime = runtime.clone();
    let rebase = std::thread::spawn(move || {
        let result = rebase_runtime.prepare_full_rebase(&barrier);
        rebase_tx.send((result, barrier)).unwrap();
    });
    assert!(before_domains.wait_until_reached(Duration::from_secs(120)));

    let (snapshot_tx, snapshot_rx) = mpsc::channel();
    let snapshot_visibility = visibility.clone();
    let snapshot = std::thread::spawn(move || {
        snapshot_tx
            .send(snapshot_visibility.begin_snapshot())
            .unwrap();
    });
    assert!(matches!(
        snapshot_rx.recv_timeout(Duration::from_millis(100)),
        Err(RecvTimeoutError::Timeout)
    ));

    before_domains.release();
    assert!(matches!(
        rebase_rx.recv_timeout(Duration::from_millis(100)),
        Err(RecvTimeoutError::Timeout)
    ));
    assert!(matches!(
        snapshot_rx.recv_timeout(Duration::from_millis(100)),
        Err(RecvTimeoutError::Timeout)
    ));
    drop(held_domains);

    let (plan, barrier) = rebase_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap();
    assert!(plan.is_ok());
    assert_eq!(
        snapshot_rx
            .recv_timeout(MVCC_GATE_TIMEOUT)
            .unwrap()
            .unwrap_err()
            .to_string(),
        "persistent GC is active"
    );
    rebase.join().unwrap();
    snapshot.join().unwrap();
    runtime
        .set_gc_rebase_before_domains_hook_for_test(None)
        .unwrap();
    drop(barrier);
}

#[test]
fn mvcc_commit_prepare_read_only_skips_certification_and_pending_record() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    assert_eq!(read.call(&mut store, ()).unwrap(), 0);
    assert_eq!(
        runtime
            .visibility_for_test()
            .runtime()
            .commit_lifecycle_counts_for_test()
            .unwrap(),
        (0, 0, 0)
    );
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (0, 0)
    );
    assert_mvcc_selected_policy_released(&runtime, transaction);
}

#[test]
fn mvcc_commit_fault_pre_lp_memory_install_restores_predecessor_and_aborts_record() {
    use std::time::Duration;

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 7)))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
    let visibility = runtime.visibility_for_test();
    let fail_after_memory_install = Arc::new(MvccCommitTestHook::new_with_timeout_for_test(
        1,
        Duration::from_millis(10),
    ));
    visibility
        .runtime()
        .set_commit_hooks_for_test(None, None, Some(fail_after_memory_install))
        .unwrap();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let memory = GranuleId::TMemory {
        instance: Some(instance.id().as_u32()),
        memory_index: 0,
        granule_index: 0,
    };
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    let error = write.call(&mut store, ()).unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("timed out waiting for MVCC commit test hook release"),
        "{error}"
    );
    let record = visibility
        .runtime()
        .last_commit_for_test()
        .unwrap()
        .unwrap();
    assert_eq!(record.state(), CommitState::Aborted);
    assert_eq!(
        visibility
            .runtime()
            .granule_version_count_for_test(memory)
            .unwrap(),
        1
    );
    let physical = {
        use crate::AsContextMut;

        let context = store.as_context_mut();
        let instance_ref = context.0.instance_mut(instance.id());
        let instance_ref = instance_ref.as_ref();
        let tmemory = instance_ref
            .get_tmemory(wasmtime_environ::TMemoryIndex::from_u32(0))
            .unwrap();
        tmemory.read_committed(0..4).unwrap()
    };
    assert_eq!(physical, 0_i32.to_le_bytes());
    assert_eq!(read.call(&mut store, ()).unwrap(), 0);
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (1, 0)
    );
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 2, 2, 0)
    );
    assert_mvcc_selected_policy_released(&runtime, transaction);
}

#[test]
fn mvcc_commit_fault_post_lp_cleanup_error_force_completes_and_reports_durable_commit() {
    use std::time::Duration;

    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 9)))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
    let visibility = runtime.visibility_for_test();
    let fail_after_record_transition = Arc::new(MvccCommitTestHook::new_with_timeout_for_test(
        1,
        Duration::from_millis(10),
    ));
    visibility
        .runtime()
        .set_commit_hooks_for_test(None, Some(fail_after_record_transition), None)
        .unwrap();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    store
        .transaction_create_file_backed_storage_for_test(tmemory_path, tx_log_path, 64)
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let memory = GranuleId::TMemory {
        instance: None,
        memory_index: 0,
        granule_index: 0,
    };
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    let error = write.call(&mut store, ()).unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("transaction committed durably but completion/cleanup failed"),
        "{error}"
    );
    let record = visibility
        .runtime()
        .newest_commit_record_for_granule_for_test(memory)
        .unwrap()
        .unwrap();
    assert!(matches!(record.state(), CommitState::Committed(_)));
    assert_eq!(read.call(&mut store, ()).unwrap(), 9);
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (1, 0)
    );
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 2, 2, 0)
    );
    assert_mvcc_selected_policy_released(&runtime, transaction);
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_commit_fault_genuine_cleanup_failure_does_not_retain_inactive_terminal_state() {
    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let tmemory_path = dir.path().join("tmemory.bin");
    let tx_log_path = dir.path().join("tx-log.bin");
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 13)))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
    let visibility = runtime.visibility_for_test();
    visibility.fail_finish_snapshot_once_for_test().unwrap();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    store
        .transaction_create_file_backed_storage_for_test(tmemory_path, tx_log_path, 64)
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    let error = format!("{:#}", write.call(&mut store, ()).unwrap_err());
    assert!(error.contains("transaction committed durably"), "{error}");
    assert!(
        error.contains("injected snapshot finish failure"),
        "{error}"
    );
    assert_eq!(store.transaction_state().active_transaction(), None);
    assert!(!store.transaction_state().has_mvcc_terminal_commit());
    assert_mvcc_selected_policy_released(&runtime, transaction);
    assert_eq!(read.call(&mut store, ()).unwrap(), 13);
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_commit_fault_markerless_cleanup_reports_irrevocable_not_durable() {
    use std::time::Duration;

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 17)))
              (tfunc (export "read") (result i32)
                (i32.tload (i32.const 0))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
    let visibility = runtime.visibility_for_test();
    visibility
        .runtime()
        .set_commit_hooks_for_test(
            None,
            Some(Arc::new(MvccCommitTestHook::new_with_timeout_for_test(
                1,
                Duration::from_millis(10),
            ))),
            None,
        )
        .unwrap();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    let error = format!(
        "{:#}",
        instance
            .get_typed_func::<(), ()>(&mut store, "write")
            .unwrap()
            .call(&mut store, ())
            .unwrap_err()
    );
    assert!(
        error.contains("transaction committed irrevocably"),
        "{error}"
    );
    assert!(!error.contains("committed durably"), "{error}");
    assert_mvcc_selected_policy_released(&runtime, transaction);
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "read")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        17
    );
}

#[test]
fn mvcc_commit_fault_markerless_vmemory_record_publication_failure_rolls_back() {
    clear_current_thread_transaction_for_test();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory $m 1)
              (tfunc (export "write")
                (i32.tstore $m (i32.const 0) (i32.const 7)))
              (tfunc (export "read") (result i32)
                (i32.tload $m (i32.const 0))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
    let visibility = runtime.visibility_for_test();
    visibility
        .runtime()
        .fail_commit_once_for_test(MvccCommitFaultPoint::BeforeRecordPublication)
        .unwrap();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    let error = format!(
        "{:#}",
        instance
            .get_typed_func::<(), ()>(&mut store, "write")
            .unwrap()
            .call(&mut store, ())
            .unwrap_err()
    );
    assert!(
        error.contains("injected MVCC commit fault at BeforeRecordPublication"),
        "{error}"
    );
    assert!(!error.contains("committed irrevocably"), "{error}");

    let record = visibility
        .runtime()
        .last_commit_for_test()
        .unwrap()
        .unwrap();
    assert_eq!(record.state(), CommitState::Aborted);
    let certification = runtime.mvcc_last_certification_for_test().unwrap();
    let memory = certification
        .iter()
        .find_map(|(granule, mode)| {
            (*mode == CertificationMode::Exclusive && matches!(granule, GranuleId::TMemory { .. }))
                .then_some(*granule)
        })
        .unwrap();
    assert_eq!(
        visibility
            .runtime()
            .granule_version_count_for_test(memory)
            .unwrap(),
        1
    );
    assert!(
        visibility
            .runtime()
            .newest_commit_record_for_granule_for_test(memory)
            .unwrap()
            .is_some_and(|newest| !Arc::ptr_eq(&newest, &record)),
        "aborted record remained newest for {memory:?}"
    );

    let physical_memory = {
        use crate::AsContextMut;

        let context = store.as_context_mut();
        let instance_ref = context.0.instance_mut(instance.id());
        let instance_ref = instance_ref.as_ref();
        instance_ref
            .get_tmemory(wasmtime_environ::TMemoryIndex::from_u32(0))
            .unwrap()
            .read_committed(0..4)
            .unwrap()
    };
    assert_eq!(physical_memory, 0_i32.to_le_bytes());
    assert!(!store.transaction_state().has_mvcc_terminal_commit());
    assert_eq!(
        visibility
            .runtime()
            .commit_lifecycle_counts_for_test()
            .unwrap(),
        (1, 0, 1)
    );
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (1, 0)
    );
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    assert_mvcc_selected_policy_released(&runtime, transaction);
    drop(visibility.begin_gc_barrier_for_test().unwrap());
    drop(runtime.begin_persistent_gc_for_test().unwrap());

    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "read")
            .unwrap()
            .call(&mut store, ())
            .unwrap(),
        0
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_commit_fault_retained_terminal_freezes_staging_until_retry() {
    clear_current_thread_transaction_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (pglobal $root (mut (tref null $s)) (tref.null $s))
              (tfunc (export "publish")
                (tglobal.set $root (tstruct.new $s (i32.const 23))))
              (tfunc (export "noop")
                (drop (tglobal.get $root))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
    let visibility = runtime.visibility_for_test();
    visibility
        .runtime()
        .fail_commit_once_for_test(MvccCommitFaultPoint::AfterDurableLp)
        .unwrap();
    runtime.fail_apply_persistent_root_delta_once_for_test();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

    let error = format!(
        "{:#}",
        instance
            .get_typed_func::<(), ()>(&mut store, "publish")
            .unwrap()
            .call(&mut store, ())
            .unwrap_err()
    );
    assert!(error.contains("force-completion also failed"), "{error}");
    assert!(store.transaction_state().has_mvcc_terminal_commit());
    assert!(runtime.begin_persistent_gc_for_test().is_err());
    let staging_error = store
        .transaction_state_mut()
        .stage_global(99, GlobalSnapshot::I32(1))
        .unwrap_err()
        .to_string();
    assert!(
        staging_error.contains("MVCC terminal commit retry is pending"),
        "{staging_error}"
    );

    instance
        .get_typed_func::<(), ()>(&mut store, "noop")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    assert!(!store.transaction_state().has_mvcc_terminal_commit());
    assert_mvcc_selected_policy_released(&runtime, transaction);
    assert!(runtime.begin_persistent_gc_for_test().is_ok());
    assert!(matches!(
        visibility
            .runtime()
            .last_commit_for_test()
            .unwrap()
            .unwrap()
            .state(),
        CommitState::Committed(_)
    ));
    clear_current_thread_transaction_for_test();
}

transaction_global_test! {
fn mvcc_commit_fault_rollback_failure_retains_progress_for_explicit_retry(transaction_test_module) {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory $m 1)
              (tglobal $g (export "g") (mut i32) (i32.const 3))
              (func $target)
              (elem declare func $target)
              (ttable $t (export "t") 1 funcref)
              (tfunc (export "write")
                (i32.tstore $m (i32.const 0) (i32.const 7))
                (tglobal.set $g (i32.const 9))
                (ttable.set $t (i32.const 0) (ref.func $target)))
              (tfunc (export "read") (result i32 i32 i32)
                (i32.tload $m (i32.const 0))
                (tglobal.get $g)
                (ref.is_null (ttable.get $t (i32.const 0)))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
    let visibility = runtime.visibility_for_test();
    visibility
        .runtime()
        .fail_commit_once_for_test(MvccCommitFaultPoint::AfterTableInstall)
        .unwrap();
    visibility
        .runtime()
        .fail_commit_once_for_test(MvccCommitFaultPoint::DuringRollback)
        .unwrap();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let read = instance
        .get_typed_func::<(), (i32, i32, i32)>(&mut store, "read")
        .unwrap();

    let error = format!(
        "{:#}",
        instance
            .get_typed_func::<(), ()>(&mut store, "write")
            .unwrap()
            .call(&mut store, ())
            .unwrap_err()
    );
    assert!(
        error.contains("MVCC rollback requires an explicit retry"),
        "{error}"
    );
    assert!(
        error.contains("injected MVCC commit fault at DuringRollback"),
        "{error}"
    );
    assert!(store.transaction_state().has_mvcc_terminal_commit());
    assert!(runtime.begin_persistent_gc_for_test().is_err());
    assert_eq!(
        visibility
            .runtime()
            .last_commit_for_test()
            .unwrap()
            .unwrap()
            .state(),
        CommitState::Aborted
    );
    assert!(
        matches!(
            instance
                .get_transactional_table(&mut store, "t")
                .unwrap()
                .get(&mut store, 0)
                .unwrap(),
            crate::Val::FuncRef(None)
        ),
        "the first rollback step was not retained"
    );
    let physical_memory = {
        use crate::AsContextMut;

        let context = store.as_context_mut();
        let instance_ref = context.0.instance_mut(instance.id());
        let instance_ref = instance_ref.as_ref();
        instance_ref
            .get_tmemory(wasmtime_environ::TMemoryIndex::from_u32(0))
            .unwrap()
            .read_committed(0..4)
            .unwrap()
    };
    assert_eq!(physical_memory, 7_i32.to_le_bytes());
    assert!(matches!(
        instance
            .get_transactional_global(&mut store, "g")
            .unwrap()
            .get(&mut store),
        crate::Val::I32(9)
    ));

    let retry_error = format!("{:#}", read.call(&mut store, ()).unwrap_err());
    assert!(
        retry_error.contains("injected MVCC commit fault at AfterTableInstall"),
        "{retry_error}"
    );
    assert!(!store.transaction_state().has_mvcc_terminal_commit());
    assert_eq!(
        read.call(&mut store, ()).unwrap(),
        (0, 3, 1),
        "explicit retry did not restore every predecessor"
    );
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (1, 0)
    );
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 2, 2, 0)
    );
    assert_mvcc_selected_policy_released(&runtime, transaction);
    drop(visibility.begin_gc_barrier_for_test().unwrap());
    drop(runtime.begin_persistent_gc_for_test().unwrap());
}
}

transaction_global_test! {
fn mvcc_commit_fault_host_selected_commit_drives_retained_retry(transaction_test_module) {
    use core::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "" "commit_selected" (func $commit_selected))
              (tglobal $g (export "g") (mut i32) (i32.const 3))
              (func (export "drive") (call $commit_selected)))
        "#,
    );
    let transaction = Arc::new(AtomicU64::new(0));
    let errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let host_transaction = Arc::clone(&transaction);
    let host_errors = Arc::clone(&errors);
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "",
            "commit_selected",
            move |mut caller: crate::Caller<'_, ()>| -> Result<()> {
                let transaction = host_transaction.load(Ordering::SeqCst);
                match caller.transaction_spectest_commit_tid(transaction) {
                    Ok(true) => {}
                    Ok(false) => host_errors
                        .lock()
                        .unwrap()
                        .push("selected transaction was not open".to_string()),
                    Err(error) => host_errors.lock().unwrap().push(format!("{error:#}")),
                }
                Ok(())
            },
        )
        .unwrap();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = linker.instantiate(&mut store, &module).unwrap();
    let selected = store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    transaction.store(selected.as_raw(), Ordering::SeqCst);
    store
        .transaction_state_mut()
        .stage_global_owned(
            Some(InstanceId::from_u32(instance.id().as_u32())),
            0,
            GlobalSnapshot::I32(9),
        )
        .unwrap();
    store
        .transaction_state_mut()
        .restore_transaction(None)
        .unwrap();
    visibility
        .runtime()
        .fail_commit_once_for_test(MvccCommitFaultPoint::AfterGlobalInstall)
        .unwrap();
    visibility
        .runtime()
        .fail_commit_once_for_test(MvccCommitFaultPoint::DuringRollback)
        .unwrap();
    let drive = instance
        .get_typed_func::<(), ()>(&mut store, "drive")
        .unwrap();

    drive.call(&mut store, ()).unwrap();
    assert!(errors.lock().unwrap()[0].contains("MVCC rollback requires an explicit retry"));
    assert!(store.transaction_state().transaction_is_open(selected));

    drive.call(&mut store, ()).unwrap();
    let errors = errors.lock().unwrap();
    assert_eq!(errors.len(), 2);
    assert!(
        errors[1].contains("injected MVCC commit fault at AfterGlobalInstall"),
        "{errors:?}"
    );
    drop(errors);
    assert!(!store.transaction_state().transaction_is_open(selected));
    assert_mvcc_selected_policy_released(&runtime, selected);
    assert!(matches!(
        instance
            .get_transactional_global(&mut store, "g")
            .unwrap()
            .get(&mut store),
        crate::Val::I32(3)
    ));
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (1, 0)
    );
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
}
}

transaction_global_test! {
fn mvcc_commit_fault_abortable_cut_points_restore_mixed_domain_predecessors(transaction_test_module) {
    for point in [
        MvccCommitFaultPoint::AfterCertification,
        MvccCommitFaultPoint::AfterPreparation,
        MvccCommitFaultPoint::AfterMemoryInstall,
        MvccCommitFaultPoint::AfterGlobalInstall,
        MvccCommitFaultPoint::AfterTableInstall,
    ] {
        clear_current_thread_transaction_for_test();
        let mut config = crate::Config::new();
        config.wasm_gc(true);
        let engine = crate::Engine::new(&config).unwrap();
        let module = transaction_test_module(
            &engine,
            r#"
                (module
                  (type $s (tstruct (field (mut i32))))
                  (tmemory $m 1)
                  (tglobal $g (export "g") (mut i32) (i32.const 3))
                  (pglobal $root (mut (tref null $s)) (tref.null $s))
                  (func $target)
                  (elem declare func $target)
                  (ttable $t (export "t") 1 funcref)
                  (tfunc (export "write")
                    (i32.tstore $m (i32.const 0) (i32.const 7))
                    (tglobal.set $g (i32.const 9))
                    (ttable.set $t (i32.const 0) (ref.func $target))
                    (tglobal.set $root (tstruct.new $s (i32.const 11))))
                  (tfunc (export "read") (result i32 i32 i32 i32)
                    (i32.tload $m (i32.const 0))
                    (tglobal.get $g)
                    (ref.is_null (ttable.get $t (i32.const 0)))
                    (tref.is_null (tglobal.get $root))))
            "#,
        );
        let runtime = TransactionRegionRuntime::new_for_test();
        let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
        let visibility = runtime.visibility_for_test();
        visibility
            .runtime()
            .fail_commit_once_for_test(point)
            .unwrap();
        let mut store = crate::Store::new(&engine, ());
        store.set_transaction_region_runtime_for_test(runtime.clone());
        let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

        let error = format!(
            "{:#}",
            instance
                .get_typed_func::<(), ()>(&mut store, "write")
                .unwrap()
                .call(&mut store, ())
                .unwrap_err()
        );
        assert!(
            error.contains(&format!("injected MVCC commit fault at {point:?}")),
            "{point:?}: {error}"
        );
        let certification = runtime.mvcc_last_certification_for_test().unwrap();
        let memory = certification
            .iter()
            .find_map(|(granule, mode)| {
                (*mode == CertificationMode::Exclusive
                    && matches!(granule, GranuleId::TMemory { .. }))
                .then_some(*granule)
            })
            .unwrap();
        let global = certification
            .iter()
            .find_map(|(granule, mode)| {
                (*mode == CertificationMode::Exclusive
                    && matches!(
                        granule,
                        GranuleId::TGlobal {
                            global_index: 0,
                            ..
                        }
                    ))
                .then_some(*granule)
            })
            .unwrap();
        let table = certification
            .iter()
            .find_map(|(granule, mode)| {
                (*mode == CertificationMode::Exclusive
                    && matches!(granule, GranuleId::TTable { .. }))
                .then_some(*granule)
            })
            .unwrap();
        let record = visibility
            .runtime()
            .last_commit_for_test()
            .unwrap()
            .unwrap();
        assert_eq!(record.state(), CommitState::Aborted, "{point:?}");
        for granule in [memory, global, table] {
            let version_count = visibility
                .runtime()
                .granule_version_count_for_test(granule)
                .unwrap();
            assert_eq!(
                version_count,
                usize::from(point != MvccCommitFaultPoint::AfterCertification),
                "{point:?}: {granule:?}"
            );
            assert!(
                visibility
                    .runtime()
                    .newest_commit_record_for_granule_for_test(granule)
                    .unwrap()
                    .is_none_or(|newest| !Arc::ptr_eq(&newest, &record)),
                "{point:?}: aborted head remained for {granule:?}"
            );
        }
        let physical_memory = {
            use crate::AsContextMut;

            let context = store.as_context_mut();
            let instance_ref = context.0.instance_mut(instance.id());
            let instance_ref = instance_ref.as_ref();
            instance_ref
                .get_tmemory(wasmtime_environ::TMemoryIndex::from_u32(0))
                .unwrap()
                .read_committed(0..4)
                .unwrap()
        };
        assert_eq!(physical_memory, 0_i32.to_le_bytes(), "{point:?}");
        assert!(
            matches!(
                instance
                    .get_transactional_global(&mut store, "g")
                    .unwrap()
                    .get(&mut store),
                crate::Val::I32(3)
            ),
            "{point:?}"
        );
        assert!(
            matches!(
                instance
                    .get_transactional_table(&mut store, "t")
                    .unwrap()
                    .get(&mut store, 0)
                    .unwrap(),
                crate::Val::FuncRef(None)
            ),
            "{point:?}"
        );
        assert_eq!(
            store.transaction_object_table().live_count(),
            0,
            "{point:?}"
        );
        assert_eq!(
            visibility.runtime().object_chain_count_for_test().unwrap(),
            0,
            "{point:?}"
        );
        assert!(
            runtime.persistent_root_ids_for_test().unwrap().is_empty(),
            "{point:?}"
        );
        assert_eq!(
            store.transaction_state().allocated_object_count_for_test(),
            0,
            "{point:?}"
        );
        assert_eq!(
            runtime.mvcc_certification_counts_for_test().unwrap(),
            (1, 0),
            "{point:?}"
        );
        assert_eq!(
            visibility.snapshot_lifecycle_counts_for_test().unwrap(),
            (0, 1, 1, 0),
            "{point:?}"
        );
        assert_mvcc_selected_policy_released(&runtime, transaction);
        drop(visibility.begin_gc_barrier_for_test().unwrap());
        drop(runtime.begin_persistent_gc_for_test().unwrap());
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32, i32, i32)>(&mut store, "read")
                .unwrap()
                .call(&mut store, ())
                .unwrap(),
            (0, 3, 1, 1),
            "{point:?}"
        );
        for granule in [memory, global, table] {
            assert!(
                visibility
                    .runtime()
                    .newest_commit_record_for_granule_for_test(granule)
                    .unwrap()
                    .is_none_or(|newest| !Arc::ptr_eq(&newest, &record)),
                "{point:?}: later barrier/read adopted failed value for {granule:?}"
            );
        }
        clear_current_thread_transaction_for_test();
    }
}
}

#[test]
fn mvcc_commit_fault_durable_pre_lp_cut_points_abort_without_leaking_publications() {
    for point in [Some(MvccCommitFaultPoint::AfterDurablePublication), None] {
        clear_current_thread_transaction_for_test();
        let dir = tempfile::tempdir().unwrap();
        let tmemory_path = dir.path().join("tmemory.bin");
        let tx_log_path = dir.path().join("tx-log.bin");
        let mut config = crate::Config::new();
        config.wasm_gc(true);
        let engine = crate::Engine::new(&config).unwrap();
        let module = transaction_test_module(
            &engine,
            r#"
                (module
                  (type $s (tstruct (field (mut i32))))
                  (tmemory $m 1)
                  (pglobal $root (export "root") (mut (tref null $s)) (tref.null $s))
                  (tfunc (export "write")
                    (i32.tstore $m (i32.const 0) (i32.const 29))
                    (tglobal.set $root (tstruct.new $s (i32.const 31))))
                  (tfunc (export "read") (result i32 i32)
                    (i32.tload $m (i32.const 0))
                    (tref.is_null (tglobal.get $root))))
            "#,
        );
        let runtime = TransactionRegionRuntime::new_for_test();
        let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
        let visibility = runtime.visibility_for_test();
        let mut store = crate::Store::new(&engine, ());
        store.set_transaction_region_runtime_for_test(runtime.clone());
        store
            .transaction_create_file_backed_storage_for_test(tmemory_path, tx_log_path, 64)
            .unwrap();
        let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
        if let Some(point) = point {
            visibility
                .runtime()
                .fail_commit_once_for_test(point)
                .unwrap();
        } else {
            store
                .transaction_state_mut()
                .fail_next_commit_before_lp_for_test();
        }

        let error = format!(
            "{:#}",
            instance
                .get_typed_func::<(), ()>(&mut store, "write")
                .unwrap()
                .call(&mut store, ())
                .unwrap_err()
        );
        match point {
            Some(point) => assert!(
                error.contains(&format!("injected MVCC commit fault at {point:?}")),
                "{error}"
            ),
            None => assert!(
                error.contains("transaction test failure before commit LP"),
                "{error}"
            ),
        }
        let record = visibility
            .runtime()
            .last_commit_for_test()
            .unwrap()
            .unwrap();
        assert_eq!(record.state(), CommitState::Aborted, "{point:?}");
        let memory = runtime
            .mvcc_last_certification_for_test()
            .unwrap()
            .into_iter()
            .find_map(|(granule, _)| {
                matches!(granule, GranuleId::TMemory { .. }).then_some(granule)
            })
            .unwrap();
        assert_eq!(
            visibility
                .runtime()
                .granule_version_count_for_test(memory)
                .unwrap(),
            1,
            "{point:?}"
        );
        assert!(
            !Arc::ptr_eq(
                &visibility
                    .runtime()
                    .newest_commit_record_for_granule_for_test(memory)
                    .unwrap()
                    .unwrap(),
                &record
            ),
            "{point:?}: aborted memory head remained"
        );
        assert_eq!(
            visibility.runtime().object_chain_count_for_test().unwrap(),
            0,
            "{point:?}"
        );
        let physical_memory = {
            use crate::AsContextMut;

            let context = store.as_context_mut();
            let instance_ref = context.0.instance_mut(instance.id());
            let instance_ref = instance_ref.as_ref();
            instance_ref
                .get_tmemory(wasmtime_environ::TMemoryIndex::from_u32(0))
                .unwrap()
                .read_committed(0..4)
                .unwrap()
        };
        assert_eq!(physical_memory, 0_i32.to_le_bytes(), "{point:?}");
        assert!(
            matches!(
                instance
                    .get_transactional_global(&mut store, "root")
                    .unwrap()
                    .get(&mut store),
                crate::Val::TransactionRef(reference) if reference.is_null()
            ),
            "{point:?}"
        );
        assert_eq!(
            store.transaction_object_table().live_count(),
            0,
            "{point:?}"
        );
        assert!(
            runtime.persistent_root_ids_for_test().unwrap().is_empty(),
            "{point:?}"
        );
        assert_eq!(
            store.transaction_state().allocated_object_count_for_test(),
            0,
            "{point:?}"
        );
        assert_eq!(
            runtime.mvcc_certification_counts_for_test().unwrap(),
            (1, 0),
            "{point:?}"
        );
        assert_eq!(
            visibility.snapshot_lifecycle_counts_for_test().unwrap(),
            (0, 1, 1, 0),
            "{point:?}"
        );
        assert_mvcc_selected_policy_released(&runtime, transaction);
        drop(visibility.begin_gc_barrier_for_test().unwrap());
        drop(runtime.begin_persistent_gc_for_test().unwrap());
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32)>(&mut store, "read")
                .unwrap()
                .call(&mut store, ())
                .unwrap(),
            (0, 1),
            "{point:?}"
        );
        clear_current_thread_transaction_for_test();
    }
}

transaction_global_test! {
fn mvcc_commit_fault_post_lp_cut_points_force_complete_all_domains(transaction_test_module) {
    for point in [
        MvccCommitFaultPoint::AfterDurableLp,
        MvccCommitFaultPoint::AfterMemorySizeInstall,
        MvccCommitFaultPoint::AfterTableSizeInstall,
        MvccCommitFaultPoint::BeforeMappedObjectInstall,
        MvccCommitFaultPoint::AfterObjectInstall,
        MvccCommitFaultPoint::DuringRootApply,
        MvccCommitFaultPoint::AfterRecordTransition,
        MvccCommitFaultPoint::DuringCleanup,
    ] {
        clear_current_thread_transaction_for_test();
        let dir = tempfile::tempdir().unwrap();
        let tmemory_path = dir.path().join("tmemory.bin");
        let tx_log_path = dir.path().join("tx-log.bin");
        let mut config = crate::Config::new();
        config.wasm_gc(true);
        let engine = crate::Engine::new(&config).unwrap();
        let module = transaction_test_module(
            &engine,
            r#"
                (module
                  (type $s (tstruct (field (mut i32))))
                  (tmemory $m 1 2)
                  (tglobal $g (export "g") (mut i32) (i32.const 3))
                  (pglobal $root (export "root") (mut (tref null $s)) (tref.null $s))
                  (func $target)
                  (elem declare func $target)
                  (ttable $fixed (export "fixed") 1 funcref)
                  (ttable $grow (export "grow") 1 2 funcref)
                  (tfunc (export "write")
                    (i32.tstore $m (i32.const 0) (i32.const 41))
                    (drop (tmemory.grow $m (i32.const 1)))
                    (i32.tstore $m (i32.const 65536) (i32.const 43))
                    (tglobal.set $g (i32.const 47))
                    (ttable.set $fixed (i32.const 0) (ref.func $target))
                    (drop (ttable.grow $grow (ref.null func) (i32.const 1)))
                    (ttable.set $grow (i32.const 1) (ref.func $target))
                    (tglobal.set $root (tstruct.new $s (i32.const 53))))
                  (tfunc (export "read_memory") (result i32 i32 i32 i32)
                    (i32.tload $m (i32.const 0))
                    (i32.tload $m (i32.const 65536))
                    (tmemory.size $m)
                    (tglobal.get $g))
                  (tfunc (export "read_tables") (result i32 i32 i32 i32)
                    (ref.is_null (ttable.get $fixed (i32.const 0)))
                    (ttable.size $grow)
                    (ref.is_null (ttable.get $grow (i32.const 1)))
                    (tref.is_null (tglobal.get $root))))
            "#,
        );
        let runtime = TransactionRegionRuntime::new_for_test();
        let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
        let visibility = runtime.visibility_for_test();
        visibility
            .runtime()
            .fail_commit_once_for_test(point)
            .unwrap();
        let mut store = crate::Store::new(&engine, ());
        store.set_transaction_region_runtime_for_test(runtime.clone());
        store
            .transaction_create_file_backed_storage_for_test(tmemory_path, tx_log_path, 64)
            .unwrap();
        let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();

        let error = format!(
            "{:#}",
            instance
                .get_typed_func::<(), ()>(&mut store, "write")
                .unwrap()
                .call(&mut store, ())
                .unwrap_err()
        );
        assert!(
            error.contains(&format!("injected MVCC commit fault at {point:?}")),
            "{point:?}: {error}"
        );
        assert!(
            error.contains("transaction committed durably but completion/cleanup failed"),
            "{point:?}: {error}"
        );
        let record = visibility
            .runtime()
            .last_commit_for_test()
            .unwrap()
            .unwrap();
        assert!(
            matches!(record.state(), CommitState::Committed(_)),
            "{point:?}"
        );
        for (granule, mode) in runtime.mvcc_last_certification_for_test().unwrap() {
            if mode != CertificationMode::Exclusive || matches!(granule, GranuleId::Object { .. }) {
                continue;
            }
            let newest = visibility
                .runtime()
                .newest_commit_record_for_granule_for_test(granule)
                .unwrap()
                .unwrap_or_else(|| panic!("{point:?}: no prepared chain for {granule:?}"));
            assert!(
                Arc::ptr_eq(&newest, &record),
                "{point:?}: typed domain did not publish {granule:?}"
            );
        }
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32, i32, i32)>(&mut store, "read_memory")
                .unwrap()
                .call(&mut store, ())
                .unwrap(),
            (41, 43, 2, 47),
            "{point:?}"
        );
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32, i32, i32)>(&mut store, "read_tables")
                .unwrap()
                .call(&mut store, ())
                .unwrap(),
            (0, 2, 0, 0),
            "{point:?}"
        );
        let physical_memory = {
            use crate::AsContextMut;

            let context = store.as_context_mut();
            let instance_ref = context.0.instance_mut(instance.id());
            let instance_ref = instance_ref.as_ref();
            let tmemory = instance_ref
                .get_tmemory(wasmtime_environ::TMemoryIndex::from_u32(0))
                .unwrap();
            (
                tmemory.read_committed(0..4).unwrap(),
                tmemory.read_committed(65536..65540).unwrap(),
            )
        };
        assert_eq!(physical_memory.0, 41_i32.to_le_bytes(), "{point:?}");
        assert_eq!(physical_memory.1, 43_i32.to_le_bytes(), "{point:?}");
        assert!(
            matches!(
                instance
                    .get_transactional_global(&mut store, "g")
                    .unwrap()
                    .get(&mut store),
                crate::Val::I32(47)
            ),
            "{point:?}"
        );
        let fixed = instance
            .get_transactional_table(&mut store, "fixed")
            .unwrap();
        let grow = instance
            .get_transactional_table(&mut store, "grow")
            .unwrap();
        assert!(
            matches!(
                fixed.get(&mut store, 0).unwrap(),
                crate::Val::FuncRef(Some(_))
            ),
            "{point:?}"
        );
        assert_eq!(grow.size(&store), 2, "{point:?}");
        assert!(
            matches!(
                grow.get(&mut store, 1).unwrap(),
                crate::Val::FuncRef(Some(_))
            ),
            "{point:?}"
        );
        assert_eq!(
            visibility.runtime().object_chain_count_for_test().unwrap(),
            if matches!(
                <crate::runtime::transaction::SelectedAddressing as crate::runtime::transaction::Addressing>::KIND,
                crate::runtime::transaction::TransactionAddressingMode::PersistentOffset
            ) { 0 } else { 1 },
            "persistent offset payloads must use only their physical version chain: {point:?}"
        );
        #[cfg(feature = "transaction-address-offset")]
        for object in runtime.persistent_root_ids_for_test().unwrap() {
            assert!(runtime.direct_chain().latest_object_timestamp(object).unwrap().is_some_and(|ts| ts > 0),
                "durably committed physical objects retain their shared outcome: {point:?}");
        }
        assert_eq!(
            runtime.persistent_root_ids_for_test().unwrap().len(),
            1,
            "{point:?}"
        );
        assert!(
            store.transaction_object_table().live_count() >= 1,
            "{point:?}"
        );
        assert!(!store.transaction_state().has_mvcc_terminal_commit());
        assert_eq!(
            runtime.mvcc_certification_counts_for_test().unwrap(),
            (1, 0),
            "{point:?}"
        );
        assert_eq!(
            visibility.snapshot_lifecycle_counts_for_test().unwrap(),
            (0, 3, 3, 0),
            "{point:?}"
        );
        assert_mvcc_selected_policy_released(&runtime, transaction);
        drop(visibility.begin_gc_barrier_for_test().unwrap());
        drop(runtime.begin_persistent_gc_for_test().unwrap());
        clear_current_thread_transaction_for_test();
    }
}
}

#[test]
fn mvcc_commit_prepare_unpromoted_volatile_object_creates_no_sidecar_chain() {
    let mut config = crate::Config::new();
    config.wasm_gc(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (tmemory 1)
              (tfunc (export "create")
                (drop (tstruct.new $s (i32.const 41)))
                (i32.tstore (i32.const 0) (i32.const 7))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime);
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let create = instance
        .get_typed_func::<(), ()>(&mut store, "create")
        .unwrap();

    create.call(&mut store, ()).unwrap();

    assert_eq!(
        visibility.runtime().object_chain_count_for_test().unwrap(),
        0
    );
    assert_eq!(
        visibility
            .runtime()
            .commit_lifecycle_counts_for_test()
            .unwrap(),
        (1, 1, 0)
    );
}

#[test]
fn mvcc_commit_prepare_writer_certifies_union_and_shares_one_record() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (pglobal $g (mut i32) (i32.const 3))
              (ttable $t 1 funcref)
              (tfunc (export "write")
                (drop (i32.tload (i32.const 64)))
                (i32.tstore (i32.const 0) (i32.const 2))
                (tglobal.set $g (i32.const 4))
                (ttable.set $t (i32.const 0) (ref.null func))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();

    write.call(&mut store, ()).unwrap();

    let read_only = GranuleId::TMemory {
        instance: Some(instance.id().as_u32()),
        memory_index: 0,
        granule_index: 1,
    };
    let memory = GranuleId::TMemory {
        instance: Some(instance.id().as_u32()),
        memory_index: 0,
        granule_index: 0,
    };
    let global = GranuleId::TGlobal {
        volatile_owner: None,
        instance: Some(instance.id().as_u32()),
        global_index: 0,
    };
    let memory_size = GranuleId::TMemorySize {
        instance: Some(instance.id().as_u32()),
        memory_index: 0,
    };
    let table = GranuleId::TTable {
        instance: Some(instance.id().as_u32()),
        table_index: 0,
        granule_index: 0,
    };
    let table_size = GranuleId::TTableSize {
        instance: Some(instance.id().as_u32()),
        table_index: 0,
    };
    assert_eq!(
        runtime
            .mvcc_last_certification_for_test()
            .unwrap()
            .as_slice(),
        &[
            (memory, CertificationMode::Exclusive),
            (read_only, CertificationMode::Shared),
            (memory_size, CertificationMode::Shared),
            (global, CertificationMode::Exclusive),
            (table, CertificationMode::Exclusive),
            (table_size, CertificationMode::Shared),
        ]
    );
    let memory_record = visibility
        .runtime()
        .newest_commit_record_for_granule_for_test(memory)
        .unwrap()
        .unwrap();
    let global_record = visibility
        .runtime()
        .newest_commit_record_for_granule_for_test(global)
        .unwrap()
        .unwrap();
    let table_record = visibility
        .runtime()
        .newest_commit_record_for_granule_for_test(table)
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&memory_record, &global_record));
    assert!(Arc::ptr_eq(&memory_record, &table_record));
    assert_eq!(
        visibility
            .runtime()
            .commit_lifecycle_counts_for_test()
            .unwrap(),
        (1, 1, 0)
    );
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (1, 0)
    );
}

#[test]
fn mvcc_commit_prepare_transition_is_atomic_and_keeps_terminal_reservations() {
    use std::time::Duration;

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (pglobal $g (mut i32) (i32.const 3))
              (pglobal $read-only (mut i32) (i32.const 5))
              (func $target)
              (elem declare func $target)
              (ttable $t 1 funcref)
              (tfunc (export "write")
                (drop (tglobal.get $read-only))
                (i32.tstore (i32.const 0) (i32.const 2))
                (tglobal.set $g (i32.const 4))
                (ttable.set $t (i32.const 0) (ref.func $target))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let before = Arc::new(MvccCommitTestHook::new(1));
    let after = Arc::new(MvccCommitTestHook::new(1));
    visibility
        .runtime()
        .set_commit_hooks_for_test(Some(before.clone()), Some(after.clone()), None)
        .unwrap();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let owner = instance.id().as_u32();
    let transaction = TransactionId::from_raw(runtime.next_transaction_id_for_test());
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let writer = std::thread::spawn(move || write.call(&mut store, ()));

    assert!(before.wait_until_reached(Duration::from_secs(120)));
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (1, 1)
    );
    let memory = GranuleId::TMemory {
        instance: Some(owner),
        memory_index: 0,
        granule_index: 0,
    };
    let global = GranuleId::TGlobal {
        volatile_owner: None,
        instance: Some(owner),
        global_index: 0,
    };
    let table = GranuleId::TTable {
        instance: Some(owner),
        table_index: 0,
        granule_index: 0,
    };
    let read_only = GranuleId::TGlobal {
        volatile_owner: None,
        instance: Some(owner),
        global_index: 1,
    };
    let selected_writes = runtime
        .selected_policy_write_granules_for_test(transaction)
        .unwrap();
    assert_eq!(selected_writes.len(), 3);
    for granule in [memory, global, table] {
        assert!(selected_writes.contains(&granule), "missing {granule:?}");
    }
    assert!(!selected_writes.contains(&read_only));
    assert!(
        !runtime
            .selected_policy_read_granules_for_test(transaction)
            .unwrap()
            .contains(&read_only)
    );
    assert_eq!(
        visibility
            .runtime()
            .read_memory(u64::MAX - 1, memory, || panic!("prepared chain must exist"))
            .unwrap()[..4],
        0_i32.to_le_bytes()
    );
    assert_eq!(
        visibility
            .runtime()
            .read_global(u64::MAX - 1, global, || panic!("prepared chain must exist"))
            .unwrap(),
        GlobalSnapshot::I32(3)
    );
    assert_eq!(
        visibility
            .runtime()
            .read_table(u64::MAX - 1, table, || panic!("prepared chain must exist"))
            .unwrap()
            .elements(),
        &[TableElementSnapshot::FuncRef(0)]
    );
    before.release();

    assert!(after.wait_until_reached(Duration::from_secs(120)));
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (1, 1)
    );
    let selected_writes = runtime
        .selected_policy_write_granules_for_test(transaction)
        .unwrap();
    assert_eq!(selected_writes.len(), 3);
    for granule in [memory, global, table] {
        assert!(selected_writes.contains(&granule), "missing {granule:?}");
    }
    assert_eq!(
        visibility
            .runtime()
            .read_memory(u64::MAX - 1, memory, || panic!("prepared chain must exist"))
            .unwrap()[..4],
        2_i32.to_le_bytes()
    );
    assert_eq!(
        visibility
            .runtime()
            .read_global(u64::MAX - 1, global, || panic!("prepared chain must exist"))
            .unwrap(),
        GlobalSnapshot::I32(4)
    );
    assert!(matches!(
        visibility
            .runtime()
            .read_table(u64::MAX - 1, table, || panic!("prepared chain must exist"))
            .unwrap()
            .elements(),
        [TableElementSnapshot::FuncRef(value)] if *value != 0
    ));
    after.release();
    writer.join().unwrap().unwrap();
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (1, 0)
    );
    assert_mvcc_selected_policy_released(&runtime, transaction);
}

#[test]
fn mvcc_commit_prepare_disjoint_installations_overlap() {
    use std::time::Duration;

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory $left 1)
              (tmemory $right 1)
              (tfunc (export "write_left")
                (i32.tstore $left (i32.const 0) (i32.const 1)))
              (tfunc (export "write_right")
                (i32.tstore $right (i32.const 0) (i32.const 2))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let inside_install = Arc::new(MvccCommitTestHook::new(2));
    visibility
        .runtime()
        .set_commit_hooks_for_test(None, None, Some(inside_install.clone()))
        .unwrap();

    let mut left_store = crate::Store::new(&engine, ());
    left_store.set_transaction_region_runtime_for_test(runtime.clone());
    let left_instance = crate::Instance::new(&mut left_store, &module, &[]).unwrap();
    let write_left = left_instance
        .get_typed_func::<(), ()>(&mut left_store, "write_left")
        .unwrap();
    let left = std::thread::spawn(move || write_left.call(&mut left_store, ()));

    let mut right_store = crate::Store::new(&engine, ());
    right_store.set_transaction_region_runtime_for_test(runtime.clone());
    let right_instance = crate::Instance::new(&mut right_store, &module, &[]).unwrap();
    let write_right = right_instance
        .get_typed_func::<(), ()>(&mut right_store, "write_right")
        .unwrap();
    let right = std::thread::spawn(move || write_right.call(&mut right_store, ()));

    assert!(inside_install.wait_until_reached(Duration::from_secs(120)));
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (2, 2)
    );
    inside_install.release();
    left.join().unwrap().unwrap();
    right.join().unwrap().unwrap();
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (2, 0)
    );
}

#[test]
fn mvcc_commit_prepare_collects_physical_predecessors_without_domain_lock() {
    use std::sync::mpsc;
    use std::time::Duration;

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (tmemory 1)
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 1))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let predecessor_collected = Arc::new(MvccCommitTestHook::new(1));
    visibility
        .runtime()
        .set_predecessor_collected_hook_for_test(Some(predecessor_collected.clone()))
        .unwrap();

    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime);
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let memory = GranuleId::TMemory {
        instance: Some(instance.id().as_u32()),
        memory_index: 0,
        granule_index: 0,
    };
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let writer = std::thread::spawn(move || write.call(&mut store, ()));

    assert!(predecessor_collected.wait_until_reached(Duration::from_secs(120)));
    let probe_visibility = visibility.clone();
    let (probe_tx, probe_rx) = mpsc::channel();
    std::thread::spawn(move || {
        probe_tx.send(
            probe_visibility
                .runtime()
                .latest_committed_timestamp(memory),
        )
    });
    let domain_lock_was_free = probe_rx.recv_timeout(MVCC_GATE_TIMEOUT);
    predecessor_collected.release();
    writer.join().unwrap().unwrap();

    assert!(
        matches!(domain_lock_was_free, Ok(Ok(_))),
        "physical predecessor collection completed while the MVCC domain lock was held"
    );
}

#[test]
fn mvcc_certification_assigns_shared_reads_and_exclusive_writes() {
    let policy = ConcurrencyControlState::default();
    let transaction = TransactionId::from_raw(1);
    let read_only = mvcc_certification_granule(0);
    let read_and_write = mvcc_certification_granule(1);
    let blind_write = mvcc_certification_granule(2);
    let reads = BTreeSet::from([read_only, read_and_write]);
    let writes = BTreeSet::from([read_and_write, blind_write]);

    let permit = policy
        .acquire_mvcc_certification(transaction, &reads, &writes)
        .unwrap();

    assert_eq!(
        permit.reservations_for_test(),
        &[
            (read_only, CertificationMode::Shared),
            (read_and_write, CertificationMode::Exclusive),
            (blind_write, CertificationMode::Exclusive),
        ]
    );
}

#[test]
fn mvcc_certification_lifecycle_is_available_for_selected_cc() {
    let authority = Arc::new(MvccCertificationAuthority::default());
    let transaction = TransactionId::from_raw(1);
    let granule = mvcc_certification_granule(3);

    let permit = authority
        .acquire(transaction, &BTreeSet::from([granule]), &BTreeSet::new())
        .unwrap();
    assert_eq!(authority.lifecycle_counts_for_test().unwrap(), (1, 1));

    drop(permit);
    assert_eq!(authority.lifecycle_counts_for_test().unwrap(), (1, 0));
}

#[test]
fn mvcc_certification_shared_and_disjoint_reservations_coexist() {
    let authority = Arc::new(MvccCertificationAuthority::default());
    let shared = mvcc_certification_granule(0);
    let disjoint = mvcc_certification_granule(1);

    let first_shared = authority
        .acquire(
            TransactionId::from_raw(1),
            &BTreeSet::from([shared]),
            &BTreeSet::new(),
        )
        .unwrap();
    let second_shared = authority
        .acquire(
            TransactionId::from_raw(2),
            &BTreeSet::from([shared]),
            &BTreeSet::new(),
        )
        .unwrap();
    let disjoint_writer = authority
        .acquire(
            TransactionId::from_raw(3),
            &BTreeSet::new(),
            &BTreeSet::from([disjoint]),
        )
        .unwrap();

    assert_eq!(
        first_shared.reservations_for_test(),
        &[(shared, CertificationMode::Shared)]
    );
    assert_eq!(
        second_shared.reservations_for_test(),
        &[(shared, CertificationMode::Shared)]
    );
    assert_eq!(
        disjoint_writer.reservations_for_test(),
        &[(disjoint, CertificationMode::Exclusive)]
    );
}

#[test]
fn mvcc_certification_shared_exclusive_waits_until_shared_drops() {
    use std::sync::mpsc;
    use std::time::Duration;

    let authority = Arc::new(MvccCertificationAuthority::default());
    let granule = mvcc_certification_granule(0);
    let shared = authority
        .acquire(
            TransactionId::from_raw(1),
            &BTreeSet::from([granule]),
            &BTreeSet::new(),
        )
        .unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let waiting_authority = authority.clone();
    let waiter = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let permit = waiting_authority.acquire(
            TransactionId::from_raw(2),
            &BTreeSet::new(),
            &BTreeSet::from([granule]),
        );
        finished_tx.send(permit).unwrap();
    });

    started_rx.recv().unwrap();
    assert!(matches!(
        finished_rx.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    drop(shared);

    let permit = finished_rx
        .recv_timeout(MVCC_GATE_TIMEOUT)
        .unwrap()
        .unwrap();
    assert_eq!(
        permit.reservations_for_test(),
        &[(granule, CertificationMode::Exclusive)]
    );
    drop(permit);
    waiter.join().unwrap();
}

#[test]
fn mvcc_certification_exclusive_exclusive_waits_until_permit_drops() {
    use std::sync::mpsc;
    use std::time::Duration;

    let authority = Arc::new(MvccCertificationAuthority::default());
    let granule = mvcc_certification_granule(0);
    let first = authority
        .acquire(
            TransactionId::from_raw(1),
            &BTreeSet::new(),
            &BTreeSet::from([granule]),
        )
        .unwrap();
    let (finished_tx, finished_rx) = mpsc::channel();
    let waiting_authority = authority.clone();
    let waiter = std::thread::spawn(move || {
        let permit = waiting_authority.acquire(
            TransactionId::from_raw(2),
            &BTreeSet::new(),
            &BTreeSet::from([granule]),
        );
        finished_tx.send(permit).unwrap();
    });

    assert!(matches!(
        finished_rx.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    drop(first);

    let second = finished_rx
        .recv_timeout(MVCC_GATE_TIMEOUT)
        .unwrap()
        .unwrap();
    drop(second);
    waiter.join().unwrap();
}

#[test]
fn mvcc_certification_reserves_complete_sorted_set_without_partial_deadlock() {
    use std::sync::mpsc;

    let authority = Arc::new(MvccCertificationAuthority::default());
    let a = mvcc_certification_granule(0);
    let b = mvcc_certification_granule(1);
    assert!(a < b);
    let later = authority
        .acquire(
            TransactionId::from_raw(1),
            &BTreeSet::new(),
            &BTreeSet::from([b]),
        )
        .unwrap();
    let (finished_tx, finished_rx) = mpsc::channel();
    let waiting_authority = authority.clone();
    let waiter = std::thread::spawn(move || {
        let permit = waiting_authority.acquire(
            TransactionId::from_raw(2),
            &BTreeSet::new(),
            &BTreeSet::from([b, a]),
        );
        finished_tx.send(permit).unwrap();
    });

    assert!(
        authority
            .wait_until_blocked_for_test(TransactionId::from_raw(2), MVCC_GATE_TIMEOUT)
            .unwrap(),
        "whole-set waiter did not reach its blocked compatibility check"
    );
    let (probe_tx, probe_rx) = mpsc::channel();
    let probe_authority = authority.clone();
    let probe = std::thread::spawn(move || {
        let permit = probe_authority.acquire(
            TransactionId::from_raw(3),
            &BTreeSet::new(),
            &BTreeSet::from([a]),
        );
        probe_tx.send(permit).unwrap();
    });
    let earlier = probe_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap().unwrap();

    drop(later);
    drop(earlier);
    let complete = finished_rx
        .recv_timeout(MVCC_GATE_TIMEOUT)
        .unwrap()
        .unwrap();
    assert_eq!(
        complete.reservations_for_test(),
        &[
            (a, CertificationMode::Exclusive),
            (b, CertificationMode::Exclusive),
        ]
    );
    drop(complete);
    waiter.join().unwrap();
    probe.join().unwrap();
}

#[test]
fn mvcc_certification_write_skew_access_sets_do_not_overlap() {
    use std::sync::mpsc;
    use std::time::Duration;

    let authority = Arc::new(MvccCertificationAuthority::default());
    let a = mvcc_certification_granule(0);
    let b = mvcc_certification_granule(1);
    let first_reads = BTreeSet::from([a, b]);
    let first_writes = BTreeSet::from([a]);
    let second_reads = BTreeSet::from([a, b]);
    let second_writes = BTreeSet::from([b]);
    let first = authority
        .acquire(TransactionId::from_raw(1), &first_reads, &first_writes)
        .unwrap();
    let (finished_tx, finished_rx) = mpsc::channel();
    let waiting_authority = authority.clone();
    let waiter = std::thread::spawn(move || {
        let permit =
            waiting_authority.acquire(TransactionId::from_raw(2), &second_reads, &second_writes);
        finished_tx.send(permit).unwrap();
    });

    assert!(matches!(
        finished_rx.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    drop(first);

    let second = finished_rx
        .recv_timeout(MVCC_GATE_TIMEOUT)
        .unwrap()
        .unwrap();
    drop(second);
    waiter.join().unwrap();
}

#[test]
fn mvcc_certification_validates_read_and_blind_write_union_after_reservation() {
    use std::sync::mpsc;
    use std::time::Duration;

    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = Arc::new(MvccRuntime::default());
    let read = mvcc_certification_granule(0);
    let blind_write = mvcc_certification_granule(1);
    let blocker = runtime
        .acquire_mvcc_certification(
            TransactionId::from_raw(1),
            &BTreeSet::new(),
            &BTreeSet::from([read]),
            0,
            &visibility,
        )
        .unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let waiting_runtime = runtime.clone();
    let waiting_visibility = visibility.clone();
    let waiter = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let result = waiting_runtime.acquire_mvcc_certification(
            TransactionId::from_raw(2),
            &BTreeSet::from([read]),
            &BTreeSet::new(),
            0,
            &waiting_visibility,
        );
        finished_tx.send(result).unwrap();
    });

    started_rx.recv().unwrap();
    assert!(matches!(
        finished_rx.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    mvcc_certification_install_committed_memory_version(&visibility, read, 1);
    drop(blocker);

    let read_error = finished_rx
        .recv_timeout(MVCC_GATE_TIMEOUT)
        .unwrap()
        .unwrap_err();
    assert!(
        read_error
            .to_string()
            .contains("transaction MVCC certification conflict"),
        "{read_error:?}"
    );
    waiter.join().unwrap();

    mvcc_certification_install_committed_memory_version(&visibility, blind_write, 2);
    let write_error = runtime
        .acquire_mvcc_certification(
            TransactionId::from_raw(3),
            &BTreeSet::new(),
            &BTreeSet::from([blind_write]),
            1,
            &visibility,
        )
        .unwrap_err();
    assert!(
        write_error
            .to_string()
            .contains("transaction MVCC certification conflict"),
        "{write_error:?}"
    );

    let (release_tx, release_rx) = mpsc::channel();
    let release_runtime = runtime.clone();
    let release_visibility = visibility.clone();
    let release = std::thread::spawn(move || {
        let result = release_runtime.acquire_mvcc_certification(
            TransactionId::from_raw(4),
            &BTreeSet::new(),
            &BTreeSet::from([read, blind_write]),
            2,
            &release_visibility,
        );
        release_tx.send(result).unwrap();
    });
    let released = release_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap().unwrap();
    drop(released);
    release.join().unwrap();
}

fn mvcc_physical_table_for_test(
    store: &mut crate::store::StoreOpaque,
    instance: InstanceId,
    table_index: u32,
) -> crate::Table {
    let module = store.instance(instance).env_module();
    let defined = module
        .defined_ttable_index(wasmtime_environ::TTableIndex::from_u32(table_index))
        .unwrap();
    let runtime_index = module.runtime_defined_ttable_index(defined);
    crate::Table::from_raw(
        crate::store::StoreInstanceId::new(store.id(), instance),
        runtime_index,
    )
}

#[cfg(all(unix, has_virtual_memory))]
fn mvcc_serializable_shared_memory_module(engine: &crate::Engine) -> crate::Module {
    transaction_test_module(
        engine,
        r#"
            (module
              (import "host" "sync" (func $sync))
              (tmemory 1)
              (tfunc (export "init") (param i32 i32 i32)
                (i32.tstore (i32.const 0) (local.get 0))
                (i32.tstore (i32.const 64) (local.get 1))
                (i32.tstore (i32.const 128) (local.get 2)))
              (tfunc (export "blind_a") (param i32)
                (i32.tstore (i32.const 0) (local.get 0))
                (call $sync))
              (tfunc (export "increment_a")
                (local $old i32)
                (local.set $old (i32.tload (i32.const 0)))
                (i32.tstore
                  (i32.const 0)
                  (i32.add (local.get $old) (i32.const 1)))
                (call $sync))
              (tfunc (export "read_a_write_b") (param i32)
                (drop (i32.tload (i32.const 0)))
                (i32.tstore (i32.const 64) (local.get 0))
                (call $sync))
              (tfunc (export "write_a") (param i32)
                (call $sync)
                (i32.tstore (i32.const 0) (local.get 0)))
              (tfunc (export "write_b") (param i32)
                (call $sync)
                (i32.tstore (i32.const 64) (local.get 0)))
              (tfunc (export "write_skew_a")
                (local $a i32)
                (local $b i32)
                (local.set $a (i32.tload (i32.const 0)))
                (local.set $b (i32.tload (i32.const 64)))
                (if (i32.and
                      (i32.eq (local.get $a) (i32.const 1))
                      (i32.eq (local.get $b) (i32.const 1)))
                  (then (i32.tstore (i32.const 0) (i32.const 0))))
                (call $sync))
              (tfunc (export "write_skew_b")
                (local $a i32)
                (local $b i32)
                (local.set $a (i32.tload (i32.const 0)))
                (local.set $b (i32.tload (i32.const 64)))
                (if (i32.and
                      (i32.eq (local.get $a) (i32.const 1))
                      (i32.eq (local.get $b) (i32.const 1)))
                  (then (i32.tstore (i32.const 64) (i32.const 0))))
                (call $sync))
              (tfunc (export "read_a_twice") (result i32 i32)
                (local $first i32)
                (local.set $first (i32.tload (i32.const 0)))
                (call $sync)
                (local.get $first)
                (i32.tload (i32.const 0)))
              (tfunc (export "read") (result i32 i32 i32)
                (i32.tload (i32.const 0))
                (i32.tload (i32.const 64))
                (i32.tload (i32.const 128))))
        "#,
    )
}

#[cfg(all(unix, has_virtual_memory))]
fn mvcc_serializable_shared_memory_store(
    engine: &crate::Engine,
    module: &crate::Module,
    runtime: &TransactionRegionRuntime,
    sync: Arc<dyn Fn() -> Result<()> + Send + Sync>,
) -> (crate::Store<()>, crate::Instance) {
    mvcc_serializable_shared_memory_store_after_dummies(engine, module, runtime, sync, 0)
}

#[cfg(all(unix, has_virtual_memory))]
fn mvcc_serializable_shared_memory_store_after_dummies(
    engine: &crate::Engine,
    module: &crate::Module,
    runtime: &TransactionRegionRuntime,
    sync: Arc<dyn Fn() -> Result<()> + Send + Sync>,
    dummy_instances: usize,
) -> (crate::Store<()>, crate::Instance) {
    let mut linker = crate::Linker::new(engine);
    linker.func_wrap("host", "sync", move || sync()).unwrap();
    let mut store = crate::Store::new(engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let dummy = transaction_test_module(engine, "(module)");
    for _ in 0..dummy_instances {
        crate::Instance::new(&mut store, &dummy, &[]).unwrap();
    }
    let instance = linker.instantiate(&mut store, module).unwrap();
    (store, instance)
}

fn mvcc_serializable_assert_one_commit_one_conflict(outcomes: &[std::result::Result<(), String>]) {
    assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
    let conflicts = outcomes
        .iter()
        .filter_map(|outcome| outcome.as_ref().err())
        .collect::<Vec<_>>();
    assert_eq!(conflicts.len(), 1);
    assert!(
        conflicts[0].contains("transaction MVCC certification conflict")
            || conflicts[0].contains("transaction read conflict")
            || conflicts[0].contains("transaction write conflict")
            || conflicts[0].contains("transaction conflict would wait")
            || conflicts[0].contains("transaction was conflict-aborted by another transaction"),
        "unexpected serializable MVCC conflict: {}",
        conflicts[0]
    );
}

fn mvcc_serializable_assert_runtime_quiescent(runtime: &TransactionRegionRuntime) {
    let visibility = runtime.visibility_for_test();
    assert_eq!(runtime.mvcc_certification_counts_for_test().unwrap().1, 0);
    let (active, begun, finished, dropped) =
        visibility.snapshot_lifecycle_counts_for_test().unwrap();
    assert_eq!(active, 0);
    assert_eq!(begun, finished + dropped);
    let (registered, published, aborted) = visibility
        .runtime()
        .commit_lifecycle_counts_for_test()
        .unwrap();
    assert_eq!(registered, published + aborted);
    drop(visibility.begin_gc_barrier_for_test().unwrap());
    drop(runtime.begin_persistent_gc_for_test().unwrap());
}

/// Bound for the serializable tests' cross-thread rendezvous: a writer
/// reaching a commit gate, or reporting its outcome. Like other test gates it
/// only turns a hang into a failure; each writer first runs a file-backed
/// Wasm commit, which under heavy machine load can take seconds.
const MVCC_GATE_TIMEOUT: std::time::Duration = super::super::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT;

fn mvcc_serializable_release_gate_after_reached(
    gate: &MvccCommitTestHook,
    participants: usize,
    description: &str,
) {
    let reached = gate.wait_until_reached(MVCC_GATE_TIMEOUT);
    gate.release();
    assert!(
        reached,
        "{description} did not reach all {participants} participants"
    );
}

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn mvcc_serializable_write_skew_aborts_one_writer() {
    use std::sync::Arc;
    use std::sync::mpsc;

    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let runtime = TransactionRegionRuntime::create_file_backed_for_test(
        &dir.path().join("tmemory.bin"),
        &dir.path().join("tx-log.bin"),
        64,
    )
    .unwrap();
    let engine = crate::Engine::default();
    let module = mvcc_serializable_shared_memory_module(&engine);
    let (mut init_store, init_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    init_instance
        .get_typed_func::<(i32, i32, i32), ()>(&mut init_store, "init")
        .unwrap()
        .call(&mut init_store, (1, 1, 0))
        .unwrap();
    drop(init_store);

    let commit_gate = Arc::new(MvccCommitTestHook::new(2));
    let a_gate = commit_gate.clone();
    let (mut a_store, a_instance) = mvcc_serializable_shared_memory_store(
        &engine,
        &module,
        &runtime,
        Arc::new(move || a_gate.wait()),
    );
    let a_owner = a_instance.id().as_u32();
    let write_a = a_instance
        .get_typed_func::<(), ()>(&mut a_store, "write_skew_a")
        .unwrap();
    let (outcome_tx, outcome_rx) = mpsc::sync_channel(2);
    let a_outcome_tx = outcome_tx.clone();
    let a_writer = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let result = write_a
            .call(&mut a_store, ())
            .map_err(|error| format!("{error:#}"));
        a_outcome_tx.send(result).unwrap();
    });
    let (mut b_store, b_instance) = mvcc_serializable_shared_memory_store_after_dummies(
        &engine,
        &module,
        &runtime,
        Arc::new({
            let commit_gate = commit_gate.clone();
            move || commit_gate.wait()
        }),
        1,
    );
    let b_owner = b_instance.id().as_u32();
    assert_ne!(
        a_owner, b_owner,
        "shared file-backed conflicts must not depend on equal store-local instance ids"
    );
    let write_b = b_instance
        .get_typed_func::<(), ()>(&mut b_store, "write_skew_b")
        .unwrap();
    let b_outcome_tx = outcome_tx;
    let b_writer = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        let result = write_b
            .call(&mut b_store, ())
            .map_err(|error| format!("{error:#}"));
        b_outcome_tx.send(result).unwrap();
    });

    mvcc_serializable_release_gate_after_reached(&commit_gate, 2, "write-skew staging gate");
    let outcomes = [
        outcome_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap(),
        outcome_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap(),
    ];
    a_writer.join().unwrap();
    b_writer.join().unwrap();
    mvcc_serializable_assert_one_commit_one_conflict(&outcomes);

    let (mut read_store, read_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    let (a, b, _) = read_instance
        .get_typed_func::<(), (i32, i32, i32)>(&mut read_store, "read")
        .unwrap()
        .call(&mut read_store, ())
        .unwrap();
    assert!(a + b >= 1, "write skew violated A + B >= 1: A={a}, B={b}");
    mvcc_serializable_assert_runtime_quiescent(&runtime);
    clear_current_thread_transaction_for_test();
}

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn mvcc_serializable_blind_write_write_aborts_one_writer() {
    use std::sync::Arc;
    use std::sync::mpsc;

    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let runtime = TransactionRegionRuntime::create_file_backed_for_test(
        &dir.path().join("tmemory.bin"),
        &dir.path().join("tx-log.bin"),
        64,
    )
    .unwrap();
    let engine = crate::Engine::default();
    let module = mvcc_serializable_shared_memory_module(&engine);
    let (mut init_store, init_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    init_instance
        .get_typed_func::<(i32, i32, i32), ()>(&mut init_store, "init")
        .unwrap()
        .call(&mut init_store, (1, 0, 0))
        .unwrap();
    drop(init_store);

    let ready = Arc::new(MvccCommitTestHook::new(2));
    let (outcome_tx, outcome_rx) = mpsc::sync_channel(2);
    let mut writers = Vec::new();
    let mut owners = Vec::new();
    for (dummy_instances, value) in [2, 3].into_iter().enumerate() {
        let thread_ready = ready.clone();
        let (mut store, instance) = mvcc_serializable_shared_memory_store_after_dummies(
            &engine,
            &module,
            &runtime,
            Arc::new(move || thread_ready.wait()),
            dummy_instances,
        );
        owners.push(instance.id().as_u32());
        let write = instance
            .get_typed_func::<i32, ()>(&mut store, "blind_a")
            .unwrap();
        let outcome_tx = outcome_tx.clone();
        writers.push(std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            outcome_tx
                .send(
                    write
                        .call(&mut store, value)
                        .map_err(|error| format!("{error:#}")),
                )
                .unwrap();
        }));
    }
    assert_ne!(
        owners[0], owners[1],
        "shared file-backed conflicts must not depend on equal store-local instance ids"
    );
    drop(outcome_tx);
    mvcc_serializable_release_gate_after_reached(&ready, 2, "blind-write staging gate");
    let outcomes = [
        outcome_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap(),
        outcome_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap(),
    ];
    for writer in writers {
        writer.join().unwrap();
    }
    mvcc_serializable_assert_one_commit_one_conflict(&outcomes);

    let (mut read_store, read_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    let (a, _, _) = read_instance
        .get_typed_func::<(), (i32, i32, i32)>(&mut read_store, "read")
        .unwrap()
        .call(&mut read_store, ())
        .unwrap();
    assert!(matches!(a, 2 | 3));
    mvcc_serializable_assert_runtime_quiescent(&runtime);
    clear_current_thread_transaction_for_test();
}

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn mvcc_serializable_lost_update_aborts_one_increment() {
    use std::sync::Arc;
    use std::sync::mpsc;

    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let runtime = TransactionRegionRuntime::create_file_backed_for_test(
        &dir.path().join("tmemory.bin"),
        &dir.path().join("tx-log.bin"),
        64,
    )
    .unwrap();
    let engine = crate::Engine::default();
    let module = mvcc_serializable_shared_memory_module(&engine);
    let (mut init_store, init_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    init_instance
        .get_typed_func::<(i32, i32, i32), ()>(&mut init_store, "init")
        .unwrap()
        .call(&mut init_store, (1, 0, 0))
        .unwrap();
    drop(init_store);

    let ready = Arc::new(MvccCommitTestHook::new(2));
    let (outcome_tx, outcome_rx) = mpsc::sync_channel(2);
    let mut writers = Vec::new();
    let mut owners = Vec::new();
    for dummy_instances in 0..2 {
        let thread_ready = ready.clone();
        let (mut store, instance) = mvcc_serializable_shared_memory_store_after_dummies(
            &engine,
            &module,
            &runtime,
            Arc::new(move || thread_ready.wait()),
            dummy_instances,
        );
        owners.push(instance.id().as_u32());
        let increment = instance
            .get_typed_func::<(), ()>(&mut store, "increment_a")
            .unwrap();
        let outcome_tx = outcome_tx.clone();
        writers.push(std::thread::spawn(move || {
            let _cleanup = clear_current_thread_transaction_on_drop_for_test();
            outcome_tx
                .send(
                    increment
                        .call(&mut store, ())
                        .map_err(|error| format!("{error:#}")),
                )
                .unwrap();
        }));
    }
    assert_ne!(
        owners[0], owners[1],
        "shared file-backed conflicts must not depend on equal store-local instance ids"
    );
    drop(outcome_tx);
    mvcc_serializable_release_gate_after_reached(&ready, 2, "lost-update staging gate");
    let outcomes = [
        outcome_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap(),
        outcome_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap(),
    ];
    for writer in writers {
        writer.join().unwrap();
    }
    mvcc_serializable_assert_one_commit_one_conflict(&outcomes);

    let (mut read_store, read_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    let (a, _, _) = read_instance
        .get_typed_func::<(), (i32, i32, i32)>(&mut read_store, "read")
        .unwrap()
        .call(&mut read_store, ())
        .unwrap();
    assert_eq!(a, 2);
    mvcc_serializable_assert_runtime_quiescent(&runtime);
    clear_current_thread_transaction_for_test();
}

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn mvcc_serializable_changed_dependency_aborts_transaction_with_disjoint_write() {
    use std::sync::mpsc;

    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let runtime = TransactionRegionRuntime::create_file_backed_for_test(
        &dir.path().join("tmemory.bin"),
        &dir.path().join("tx-log.bin"),
        64,
    )
    .unwrap();
    let engine = crate::Engine::default();
    let module = mvcc_serializable_shared_memory_module(&engine);
    let (mut init_store, init_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    init_instance
        .get_typed_func::<(i32, i32, i32), ()>(&mut init_store, "init")
        .unwrap()
        .call(&mut init_store, (1, 1, 0))
        .unwrap();
    drop(init_store);

    let dependency_ready = Arc::new(MvccCommitTestHook::new(1));
    let thread_ready = dependency_ready.clone();
    let (mut dependent_store, dependent_instance) = mvcc_serializable_shared_memory_store(
        &engine,
        &module,
        &runtime,
        Arc::new(move || thread_ready.wait()),
    );
    let dependent = dependent_instance
        .get_typed_func::<i32, ()>(&mut dependent_store, "read_a_write_b")
        .unwrap();
    let (outcome_tx, outcome_rx) = mpsc::sync_channel(1);
    let dependent_writer = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        outcome_tx
            .send(
                dependent
                    .call(&mut dependent_store, 9)
                    .map_err(|error| format!("{error:#}")),
            )
            .unwrap();
    });
    if !dependency_ready.wait_until_reached(MVCC_GATE_TIMEOUT) {
        dependency_ready.release();
        panic!("dependent writer did not reach its deterministic commit gate");
    }

    let (mut writer_store, writer_instance) = mvcc_serializable_shared_memory_store_after_dummies(
        &engine,
        &module,
        &runtime,
        Arc::new(|| Ok(())),
        1,
    );
    assert_ne!(
        dependent_instance.id().as_u32(),
        writer_instance.id().as_u32(),
        "shared file-backed conflicts must not depend on equal store-local instance ids"
    );
    writer_instance
        .get_typed_func::<i32, ()>(&mut writer_store, "write_a")
        .unwrap()
        .call(&mut writer_store, 2)
        .unwrap();
    dependency_ready.release();
    let error = outcome_rx
        .recv_timeout(MVCC_GATE_TIMEOUT)
        .unwrap()
        .unwrap_err();
    dependent_writer.join().unwrap();
    assert!(
        error.contains("transaction MVCC certification conflict"),
        "{error}"
    );

    let (mut read_store, read_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    let (a, b, _) = read_instance
        .get_typed_func::<(), (i32, i32, i32)>(&mut read_store, "read")
        .unwrap()
        .call(&mut read_store, ())
        .unwrap();
    assert_eq!((a, b), (2, 1));
    mvcc_serializable_assert_runtime_quiescent(&runtime);
    clear_current_thread_transaction_for_test();
}

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn mvcc_serializable_read_only_snapshot_stays_stable_during_writer() {
    use std::sync::mpsc;

    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let runtime = TransactionRegionRuntime::create_file_backed_for_test(
        &dir.path().join("tmemory.bin"),
        &dir.path().join("tx-log.bin"),
        64,
    )
    .unwrap();
    let engine = crate::Engine::default();
    let module = mvcc_serializable_shared_memory_module(&engine);
    let (mut init_store, init_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    init_instance
        .get_typed_func::<(i32, i32, i32), ()>(&mut init_store, "init")
        .unwrap()
        .call(&mut init_store, (1, 0, 0))
        .unwrap();
    drop(init_store);

    let reader_paused = Arc::new(MvccCommitTestHook::new(1));
    let reader_gate = reader_paused.clone();
    let (mut reader_store, reader_instance) = mvcc_serializable_shared_memory_store(
        &engine,
        &module,
        &runtime,
        Arc::new(move || reader_gate.wait()),
    );
    let read_twice = reader_instance
        .get_typed_func::<(), (i32, i32)>(&mut reader_store, "read_a_twice")
        .unwrap();
    let (outcome_tx, outcome_rx) = mpsc::sync_channel(1);
    let reader = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        outcome_tx
            .send(
                read_twice
                    .call(&mut reader_store, ())
                    .map_err(|error| format!("{error:#}")),
            )
            .unwrap();
    });
    if !reader_paused.wait_until_reached(MVCC_GATE_TIMEOUT) {
        reader_paused.release();
        panic!("read-only transaction did not reach its deterministic read gate");
    }
    let certification_before = runtime.mvcc_certification_counts_for_test().unwrap().0;
    let commits_before = runtime
        .visibility_for_test()
        .runtime()
        .commit_lifecycle_counts_for_test()
        .unwrap()
        .0;

    let (mut writer_store, writer_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    writer_instance
        .get_typed_func::<i32, ()>(&mut writer_store, "write_a")
        .unwrap()
        .call(&mut writer_store, 2)
        .unwrap();
    reader_paused.release();
    let reads = outcome_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap().unwrap();
    reader.join().unwrap();

    assert_eq!(reads, (1, 1));
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap().0,
        certification_before + 1
    );
    assert_eq!(
        runtime
            .visibility_for_test()
            .runtime()
            .commit_lifecycle_counts_for_test()
            .unwrap()
            .0,
        commits_before + 1
    );
    mvcc_serializable_assert_runtime_quiescent(&runtime);
    clear_current_thread_transaction_for_test();
}

#[test]
#[cfg(all(unix, has_virtual_memory))]
fn mvcc_serializable_disjoint_writers_overlap_terminal_publication() {
    use std::sync::mpsc;

    clear_current_thread_transaction_for_test();
    let dir = tempfile::tempdir().unwrap();
    let runtime = TransactionRegionRuntime::create_file_backed_for_test(
        &dir.path().join("tmemory.bin"),
        &dir.path().join("tx-log.bin"),
        64,
    )
    .unwrap();
    let engine = crate::Engine::default();
    let module = mvcc_serializable_shared_memory_module(&engine);
    let visibility = runtime.visibility_for_test();
    let inside_install = Arc::new(MvccCommitTestHook::new(2));
    visibility
        .runtime()
        .set_commit_hooks_for_test(None, None, Some(inside_install.clone()))
        .unwrap();
    let (outcome_tx, outcome_rx) = mpsc::sync_channel(2);

    let (mut left_store, left_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    let left_owner = left_instance.id().as_u32();
    let write_left = left_instance
        .get_typed_func::<i32, ()>(&mut left_store, "write_a")
        .unwrap();

    let (mut right_store, right_instance) = mvcc_serializable_shared_memory_store_after_dummies(
        &engine,
        &module,
        &runtime,
        Arc::new(|| Ok(())),
        1,
    );
    let right_owner = right_instance.id().as_u32();
    assert_ne!(
        left_owner, right_owner,
        "shared file-backed disjointness must not depend on store-local instance ids"
    );
    let write_right = right_instance
        .get_typed_func::<i32, ()>(&mut right_store, "write_b")
        .unwrap();

    // Both fixture Stores restore cold writer state. Complete their setup
    // before either transaction starts; the hook below tests terminal overlap.
    let left_tx = outcome_tx.clone();
    let left = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        left_tx
            .send(
                write_left
                    .call(&mut left_store, 11)
                    .map_err(|error| format!("{error:#}")),
            )
            .unwrap();
    });

    let right = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        outcome_tx
            .send(
                write_right
                    .call(&mut right_store, 22)
                    .map_err(|error| format!("{error:#}")),
            )
            .unwrap();
    });

    if !inside_install.wait_until_reached(MVCC_GATE_TIMEOUT) {
        inside_install.release();
        panic!("disjoint writers did not overlap inside terminal installation");
    }
    assert_eq!(
        runtime.mvcc_certification_counts_for_test().unwrap(),
        (2, 2)
    );
    inside_install.release();
    let outcomes = [
        outcome_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap(),
        outcome_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap(),
    ];
    left.join().unwrap();
    right.join().unwrap();
    assert!(
        outcomes.iter().all(|outcome| outcome.is_ok()),
        "{outcomes:?}"
    );
    visibility
        .runtime()
        .set_commit_hooks_for_test(None, None, None)
        .unwrap();

    let (mut read_store, read_instance) =
        mvcc_serializable_shared_memory_store(&engine, &module, &runtime, Arc::new(|| Ok(())));
    let (a, b, _) = read_instance
        .get_typed_func::<(), (i32, i32, i32)>(&mut read_store, "read")
        .unwrap()
        .call(&mut read_store, ())
        .unwrap();
    assert_eq!((a, b), (11, 22));
    mvcc_serializable_assert_runtime_quiescent(&runtime);
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_serializable_reader_never_mixes_pending_commit_domains() {
    use std::sync::mpsc;

    clear_current_thread_transaction_for_test();
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (func $target)
              (elem declare func $target)
              (tmemory 1)
              (pglobal $g (mut i32) (i32.const 3))
              (ttable $t 1 funcref)
              (tfunc (export "write")
                (i32.tstore (i32.const 0) (i32.const 7))
                (tglobal.set $g (i32.const 9))
                (ttable.set $t (i32.const 0) (ref.func $target))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let before_publish = Arc::new(MvccCommitTestHook::new(1));
    let after_publish = Arc::new(MvccCommitTestHook::new(1));
    visibility
        .runtime()
        .set_commit_hooks_for_test(
            Some(before_publish.clone()),
            Some(after_publish.clone()),
            None,
        )
        .unwrap();

    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let owner = instance.id().as_u32();
    let memory = GranuleId::TMemory {
        instance: Some(owner),
        memory_index: 0,
        granule_index: 0,
    };
    let global = GranuleId::TGlobal {
        volatile_owner: None,
        instance: Some(owner),
        global_index: 0,
    };
    let table = GranuleId::TTable {
        instance: Some(owner),
        table_index: 0,
        granule_index: 0,
    };
    let write = instance
        .get_typed_func::<(), ()>(&mut store, "write")
        .unwrap();
    let (outcome_tx, outcome_rx) = mpsc::sync_channel(1);
    let writer = std::thread::spawn(move || {
        let _cleanup = clear_current_thread_transaction_on_drop_for_test();
        outcome_tx
            .send(
                write
                    .call(&mut store, ())
                    .map_err(|error| format!("{error:#}")),
            )
            .unwrap();
    });

    if !before_publish.wait_until_reached(MVCC_GATE_TIMEOUT) {
        before_publish.release();
        after_publish.release();
        panic!("writer did not reach the pre-publication gate");
    }
    assert!(matches!(
        visibility
            .runtime()
            .last_commit_for_test()
            .unwrap()
            .unwrap()
            .state(),
        CommitState::Pending
    ));
    let mut old_reader = TransactionState::default();
    old_reader.begin_with_region_runtime(&runtime).unwrap();
    let old_context = old_reader.active_visibility_read_context().unwrap();
    let old_memory = old_context
        .read_memory(memory, || panic!("prepared memory chain must exist"))
        .unwrap();
    assert_eq!(old_memory[..4], 0_i32.to_le_bytes());

    before_publish.release();
    if !after_publish.wait_until_reached(MVCC_GATE_TIMEOUT) {
        after_publish.release();
        panic!("writer did not reach the post-publication gate");
    }
    assert!(matches!(
        visibility
            .runtime()
            .last_commit_for_test()
            .unwrap()
            .unwrap()
            .state(),
        CommitState::Committed(_)
    ));
    assert_eq!(
        old_context
            .read_global(global, || panic!("prepared global chain must exist"))
            .unwrap(),
        GlobalSnapshot::I32(3)
    );
    assert_eq!(
        old_context
            .read_memory(memory, || panic!("prepared memory chain must exist"))
            .unwrap()[..4],
        0_i32.to_le_bytes()
    );
    assert_eq!(
        old_context
            .read_table(table, || panic!("prepared table chain must exist"))
            .unwrap()
            .elements(),
        &[TableElementSnapshot::FuncRef(0)]
    );
    old_reader.abort().unwrap();

    after_publish.release();
    outcome_rx.recv_timeout(MVCC_GATE_TIMEOUT).unwrap().unwrap();
    writer.join().unwrap();
    visibility
        .runtime()
        .set_commit_hooks_for_test(None, None, None)
        .unwrap();

    let mut fresh_reader = TransactionState::default();
    fresh_reader.begin_with_region_runtime(&runtime).unwrap();
    let fresh_context = fresh_reader.active_visibility_read_context().unwrap();
    assert_eq!(
        fresh_context
            .read_memory(memory, || panic!("committed memory chain must exist"))
            .unwrap()[..4],
        7_i32.to_le_bytes()
    );
    assert_eq!(
        fresh_context
            .read_global(global, || panic!("committed global chain must exist"))
            .unwrap(),
        GlobalSnapshot::I32(9)
    );
    assert!(matches!(
        fresh_context
            .read_table(table, || panic!("committed table chain must exist"))
            .unwrap()
            .elements(),
        [TableElementSnapshot::FuncRef(value)] if *value != 0
    ));
    fresh_reader.abort().unwrap();
    mvcc_serializable_assert_runtime_quiescent(&runtime);
    clear_current_thread_transaction_for_test();
}

#[derive(Debug)]
struct RealModelTransaction {
    id: TransactionId,
    snapshot: u64,
    begin_order: usize,
    registration: SnapshotRegistration,
    reads: BTreeSet<GranuleId>,
    writes: BTreeMap<GranuleId, i64>,
    operations: Vec<ObservedModelOperation>,
}

#[derive(Clone, Debug)]
enum ObservedModelOperation {
    Read {
        granule: GranuleId,
        value: i64,
        read_your_own_write: bool,
    },
    Write {
        granule: GranuleId,
        value: i64,
    },
}

#[derive(Clone, Debug)]
struct ObservedModelTransaction {
    snapshot: u64,
    begin_order: usize,
    commit_order: usize,
    operations: Vec<ObservedModelOperation>,
    outcome: ModelCommitOutcome,
}

#[derive(Clone, Copy, Debug, Default)]
struct ModelScheduleCoverage {
    conflicts: usize,
    overlapping_disjoint_writers: usize,
    read_only_transactions: usize,
    read_your_own_write_reads: usize,
}

impl ModelScheduleCoverage {
    fn add(&mut self, other: Self) {
        self.conflicts += other.conflicts;
        self.overlapping_disjoint_writers += other.overlapping_disjoint_writers;
        self.read_only_transactions += other.read_only_transactions;
        self.read_your_own_write_reads += other.read_your_own_write_reads;
    }
}

fn mvcc_serializable_model_bytes(value: i64) -> Vec<u8> {
    let mut bytes = vec![0; TMEMORY_GRANULE_SIZE];
    bytes[..8].copy_from_slice(&value.to_le_bytes());
    bytes
}

fn mvcc_serializable_model_value(bytes: &[u8]) -> Result<i64> {
    Ok(i64::from_le_bytes(
        bytes
            .get(..8)
            .context("model memory payload is shorter than i64")?
            .try_into()
            .unwrap(),
    ))
}

fn mvcc_serializable_replay_accepted_transaction(
    model: &mut SerializableMvccModel,
    observed: &ObservedModelTransaction,
) -> Result<()> {
    ensure!(
        matches!(observed.outcome, ModelCommitOutcome::Committed(_)),
        "serial replay received a rejected transaction"
    );
    let mut transaction = model.begin();
    let mut writes = BTreeSet::new();
    for operation in &observed.operations {
        match *operation {
            ObservedModelOperation::Read {
                granule,
                value,
                read_your_own_write,
            } => {
                ensure!(
                    writes.contains(&granule) == read_your_own_write,
                    "recorded RYOW classification changed for {granule:?}"
                );
                let replayed = model.read(&mut transaction, granule);
                ensure!(
                    replayed == value,
                    "serial replay read mismatch for {granule:?}: observed={value}, replayed={replayed}"
                );
            }
            ObservedModelOperation::Write { granule, value } => {
                model.write(&mut transaction, granule, value);
                writes.insert(granule);
            }
        }
    }
    let replayed = model.commit(transaction);
    ensure!(
        replayed == observed.outcome,
        "serial replay outcome mismatch: observed={:?}, replayed={replayed:?}",
        observed.outcome
    );
    Ok(())
}

fn mvcc_serializable_compare_model_schedule(
    operations: &[ModelOperation],
) -> Result<ModelScheduleCoverage> {
    let transaction_count = operations
        .iter()
        .map(|operation| match operation {
            ModelOperation::Begin { transaction }
            | ModelOperation::Read { transaction, .. }
            | ModelOperation::Write { transaction, .. }
            | ModelOperation::Commit { transaction } => *transaction,
        })
        .max()
        .context("generated schedule has no transactions")?
        + 1;
    let granules = operations
        .iter()
        .filter_map(|operation| match operation {
            ModelOperation::Read { granule, .. } | ModelOperation::Write { granule, .. } => {
                Some(*granule)
            }
            ModelOperation::Begin { .. } | ModelOperation::Commit { .. } => None,
        })
        .collect::<BTreeSet<_>>();
    ensure!((2..=4).contains(&transaction_count));
    ensure!((2..=4).contains(&granules.len()));
    let baseline = granules
        .iter()
        .enumerate()
        .map(|(index, granule)| (*granule, i64::try_from(index).unwrap() + 10))
        .collect::<BTreeMap<_, _>>();

    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mvcc = visibility.runtime().clone();
    let mut model = SerializableMvccModel::with_values(
        baseline.iter().map(|(granule, value)| (*granule, *value)),
    );
    let mut model_transactions = (0..transaction_count)
        .map(|_| None)
        .collect::<Vec<Option<ModelTransaction>>>();
    let mut real_transactions = (0..transaction_count)
        .map(|_| None)
        .collect::<Vec<Option<RealModelTransaction>>>();
    let mut observed_transactions = (0..transaction_count)
        .map(|_| None)
        .collect::<Vec<Option<ObservedModelTransaction>>>();

    for (operation_order, operation) in operations.iter().enumerate() {
        match *operation {
            ModelOperation::Begin { transaction } => {
                ensure!(model_transactions[transaction].is_none());
                ensure!(real_transactions[transaction].is_none());
                let model_transaction = model.begin();
                let registration = visibility.begin_snapshot()?;
                let snapshot = SelectedVisibility::snapshot_timestamp(&registration);
                ensure!(model_transaction.snapshot() == snapshot);
                model_transactions[transaction] = Some(model_transaction);
                real_transactions[transaction] = Some(RealModelTransaction {
                    id: runtime.allocate_transaction_id_for_test()?,
                    snapshot,
                    begin_order: operation_order,
                    registration,
                    reads: BTreeSet::new(),
                    writes: BTreeMap::new(),
                    operations: Vec::new(),
                });
            }
            ModelOperation::Read {
                transaction,
                granule,
            } => {
                let model_transaction = model_transactions[transaction]
                    .as_mut()
                    .context("model read transaction is not active")?;
                let model_value = model.read(model_transaction, granule);
                let real_transaction = real_transactions[transaction]
                    .as_mut()
                    .context("real read transaction is not active")?;
                real_transaction.reads.insert(granule);
                let read_your_own_write = real_transaction.writes.contains_key(&granule);
                let real_value = match real_transaction.writes.get(&granule).copied() {
                    Some(value) => value,
                    None => mvcc_serializable_model_value(&mvcc.read_memory(
                        real_transaction.snapshot,
                        granule,
                        || Ok(mvcc_serializable_model_bytes(baseline[&granule])),
                    )?)?,
                };
                ensure!(
                    model_value == real_value,
                    "read mismatch for transaction {transaction} and {granule:?}: model={model_value}, real={real_value}"
                );
                real_transaction
                    .operations
                    .push(ObservedModelOperation::Read {
                        granule,
                        value: real_value,
                        read_your_own_write,
                    });
            }
            ModelOperation::Write {
                transaction,
                granule,
                value,
            } => {
                let model_transaction = model_transactions[transaction]
                    .as_mut()
                    .context("model write transaction is not active")?;
                model.write(model_transaction, granule, value);
                let real_transaction = real_transactions[transaction]
                    .as_mut()
                    .context("real write transaction is not active")?;
                real_transaction.writes.insert(granule, value);
                real_transaction
                    .operations
                    .push(ObservedModelOperation::Write { granule, value });
            }
            ModelOperation::Commit { transaction } => {
                let model_transaction = model_transactions[transaction]
                    .take()
                    .context("model commit transaction is not active")?;
                let expected_reads = model_transaction.reads().clone();
                let expected_writes = model_transaction.writes().clone();
                let model_outcome = model.commit(model_transaction);
                let real_transaction = real_transactions[transaction]
                    .take()
                    .context("real commit transaction is not active")?;
                ensure!(real_transaction.reads == expected_reads);
                ensure!(real_transaction.writes == expected_writes);

                let real_outcome = if real_transaction.writes.is_empty() {
                    real_transaction.registration.finish()?;
                    ModelCommitOutcome::Committed(None)
                } else {
                    let writes = real_transaction
                        .writes
                        .keys()
                        .copied()
                        .collect::<BTreeSet<_>>();
                    match runtime.acquire_mvcc_certification(
                        real_transaction.id,
                        &real_transaction.reads,
                        &writes,
                        real_transaction.snapshot,
                        &mvcc,
                    ) {
                        Ok(permit) => {
                            let (commit, mut pending) = mvcc.begin_pending_commit()?;
                            let mut prepare = mvcc.begin_prepare(commit)?;
                            for (granule, value) in &real_transaction.writes {
                                prepare.prepare_memory(
                                    *granule,
                                    || {
                                        Ok(mvcc_serializable_model_bytes(
                                            baseline.get(granule).copied().unwrap_or_default(),
                                        ))
                                    },
                                    mvcc_serializable_model_bytes(*value),
                                )?;
                            }
                            drop(prepare);
                            let timestamp = pending.publish()?;
                            drop(permit);
                            real_transaction.registration.finish()?;
                            ModelCommitOutcome::Committed(Some(timestamp))
                        }
                        Err(error)
                            if error
                                .to_string()
                                .contains("transaction MVCC certification conflict") =>
                        {
                            real_transaction.registration.finish()?;
                            ModelCommitOutcome::Conflict
                        }
                        Err(error) => return Err(error),
                    }
                };
                ensure!(
                    model_outcome == real_outcome,
                    "commit mismatch for transaction {transaction}: model={model_outcome:?}, real={real_outcome:?}"
                );
                observed_transactions[transaction] = Some(ObservedModelTransaction {
                    snapshot: real_transaction.snapshot,
                    begin_order: real_transaction.begin_order,
                    commit_order: operation_order,
                    operations: real_transaction.operations,
                    outcome: real_outcome,
                });
            }
        }
    }
    ensure!(model_transactions.iter().all(Option::is_none));
    ensure!(real_transactions.iter().all(Option::is_none));
    let observed_transactions = observed_transactions
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .context("generated transaction did not reach commit")?;

    let final_snapshot = visibility.begin_snapshot()?;
    let real_visible = SelectedVisibility::snapshot_timestamp(&final_snapshot);
    ensure!(model.visible_timestamp() == real_visible);
    final_snapshot.finish()?;
    let mut real_final = BTreeMap::new();
    for granule in granules.iter().copied() {
        let value =
            mvcc_serializable_model_value(&mvcc.read_memory(real_visible, granule, || {
                Ok(mvcc_serializable_model_bytes(baseline[&granule]))
            })?)?;
        ensure!(model.visible_value(granule) == value);
        real_final.insert(granule, value);
    }

    let mut coverage = ModelScheduleCoverage::default();
    coverage.conflicts = observed_transactions
        .iter()
        .filter(|transaction| transaction.outcome == ModelCommitOutcome::Conflict)
        .count();
    coverage.read_only_transactions = observed_transactions
        .iter()
        .filter(|transaction| transaction.outcome == ModelCommitOutcome::Committed(None))
        .count();
    coverage.read_your_own_write_reads = observed_transactions
        .iter()
        .flat_map(|transaction| transaction.operations.iter())
        .filter(|operation| {
            matches!(
                operation,
                ObservedModelOperation::Read {
                    read_your_own_write: true,
                    ..
                }
            )
        })
        .count();
    let committed_writers = observed_transactions
        .iter()
        .filter(|transaction| matches!(transaction.outcome, ModelCommitOutcome::Committed(Some(_))))
        .collect::<Vec<_>>();
    for (index, left) in committed_writers.iter().enumerate() {
        let left_writes = left
            .operations
            .iter()
            .filter_map(|operation| match operation {
                ObservedModelOperation::Write { granule, .. } => Some(*granule),
                ObservedModelOperation::Read { .. } => None,
            })
            .collect::<BTreeSet<_>>();
        for right in &committed_writers[index + 1..] {
            let right_writes = right
                .operations
                .iter()
                .filter_map(|operation| match operation {
                    ObservedModelOperation::Write { granule, .. } => Some(*granule),
                    ObservedModelOperation::Read { .. } => None,
                })
                .collect::<BTreeSet<_>>();
            let overlap =
                left.begin_order < right.commit_order && right.begin_order < left.commit_order;
            if overlap && left_writes.is_disjoint(&right_writes) {
                coverage.overlapping_disjoint_writers += 1;
            }
        }
    }

    let mut writers = BTreeMap::new();
    let mut read_only = BTreeMap::<u64, Vec<&ObservedModelTransaction>>::new();
    for transaction in &observed_transactions {
        match transaction.outcome {
            ModelCommitOutcome::Committed(Some(timestamp)) => {
                ensure!(writers.insert(timestamp, transaction).is_none());
            }
            ModelCommitOutcome::Committed(None) => {
                read_only
                    .entry(transaction.snapshot)
                    .or_default()
                    .push(transaction);
            }
            ModelCommitOutcome::Conflict => {}
        }
    }
    let mut serial_model = SerializableMvccModel::with_values(
        baseline.iter().map(|(granule, value)| (*granule, *value)),
    );
    if let Some(transactions) = read_only.remove(&0) {
        for transaction in transactions {
            ensure!(transaction.snapshot == serial_model.visible_timestamp());
            mvcc_serializable_replay_accepted_transaction(&mut serial_model, transaction)?;
        }
    }
    for timestamp in 1..=real_visible {
        let transaction = writers
            .remove(&timestamp)
            .context("serial history is missing an assigned writer timestamp")?;
        ensure!(serial_model.visible_timestamp() + 1 == timestamp);
        mvcc_serializable_replay_accepted_transaction(&mut serial_model, transaction)?;
        if let Some(transactions) = read_only.remove(&timestamp) {
            for transaction in transactions {
                ensure!(transaction.snapshot == serial_model.visible_timestamp());
                mvcc_serializable_replay_accepted_transaction(&mut serial_model, transaction)?;
            }
        }
    }
    ensure!(writers.is_empty());
    ensure!(read_only.is_empty());
    ensure!(serial_model.visible_timestamp() == real_visible);
    for (granule, value) in &real_final {
        ensure!(serial_model.visible_value(*granule) == *value);
    }

    let (active, begun, finished, dropped) = visibility.snapshot_lifecycle_counts_for_test()?;
    ensure!(active == 0);
    ensure!(begun == finished + dropped);
    ensure!(runtime.mvcc_certification_counts_for_test()?.1 == 0);
    let (registered, published, aborted) = mvcc.commit_lifecycle_counts_for_test()?;
    ensure!(registered == published + aborted);
    drop(visibility.begin_gc_barrier_for_test()?);
    drop(runtime.begin_persistent_gc_for_test()?);
    Ok(coverage)
}

#[test]
fn mvcc_serializable_fixed_seed_model_matches_runtime() {
    const CASES_PER_SEED: usize = 24;
    const SEEDS: [u64; 2] = [0x5eed_cafe_d00d_f00d, 0xc001_d00d_1234_5678];

    let mut coverage = ModelScheduleCoverage::default();
    for seed in SEEDS {
        for (case, operations) in generate_model_schedules(seed, CASES_PER_SEED)
            .into_iter()
            .enumerate()
        {
            match mvcc_serializable_compare_model_schedule(&operations) {
                Ok(schedule_coverage) => coverage.add(schedule_coverage),
                Err(error) => {
                    panic!(
                        "serializable MVCC model comparison failed\nseed={seed:#x}\ncase={case}\noperations={operations:#?}\nerror={error:#}"
                    );
                }
            }
        }
    }
    assert!(
        coverage.conflicts > 0
            && coverage.overlapping_disjoint_writers > 0
            && coverage.read_only_transactions > 0
            && coverage.read_your_own_write_reads > 0,
        "fixed schedules missed required coverage: {coverage:?}"
    );
}

fn mvcc_object_install_committed_payload(
    runtime: &MvccRuntime,
    objects: &mut ObjectTable,
    object_id: ObjectId,
    predecessor: Option<ObjectPayload>,
    payload: ObjectPayload,
    timestamp: u64,
) {
    let commit = Arc::new(CommitRecord::pending());
    let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();
    prepare
        .prepare_object(object_id, || Ok(predecessor), payload.clone())
        .unwrap();
    drop(prepare);
    commit.commit(timestamp).unwrap();
    objects
        .install_current_payload_snapshot(object_id, &payload)
        .unwrap();
}

fn mvcc_object_prepare_promoted_payloads(
    runtime: &MvccRuntime,
    commit: Arc<CommitRecord>,
    objects: &[(ObjectId, ObjectPayload)],
) {
    let mut prepare = runtime.begin_prepare(commit.clone()).unwrap();
    for (object_id, payload) in objects {
        prepare
            .prepare_object(*object_id, || Ok(None), payload.clone())
            .unwrap();
    }
    drop(prepare);
}

#[test]
fn mvcc_object_struct_payload_remains_stable_after_newer_commit() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let baseline = ObjectPayload::Struct(vec![ObjectValue::I32(11)]);
    let current = ObjectPayload::Struct(vec![ObjectValue::I32(22)]);
    let object_id = objects
        .allocate_payload_with_persistence(baseline.clone(), true)
        .unwrap();

    state.begin_with_region_runtime(&runtime).unwrap();
    state.acquire_object_write(&mut objects, object_id).unwrap();

    mvcc_object_install_committed_payload(
        visibility.runtime(),
        &mut objects,
        object_id,
        Some(baseline),
        current,
        1,
    );

    assert_eq!(
        state.read_struct_field(&mut objects, object_id, 0).unwrap(),
        ObjectValue::I32(11)
    );
    assert!(
        state
            .active_read_granules()
            .unwrap()
            .contains(&GranuleId::Object { object_id })
    );
    state
        .stage_struct_field(&mut objects, object_id, 0, ObjectValue::I32(99))
        .unwrap();
    assert_eq!(
        state.read_struct_field(&mut objects, object_id, 0).unwrap(),
        ObjectValue::I32(99)
    );
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_object_array_payload_remains_stable_and_staged_element_is_first() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let baseline = ObjectPayload::Array(vec![ObjectValue::I32(11), ObjectValue::I32(12)]);
    let current = ObjectPayload::Array(vec![ObjectValue::I32(21), ObjectValue::I32(22)]);
    let object_id = objects
        .allocate_payload_with_persistence(baseline.clone(), true)
        .unwrap();

    state.begin_with_region_runtime(&runtime).unwrap();
    state.acquire_object_write(&mut objects, object_id).unwrap();
    mvcc_object_install_committed_payload(
        visibility.runtime(),
        &mut objects,
        object_id,
        Some(baseline),
        current,
        1,
    );

    assert_eq!(
        state
            .read_array_element(&mut objects, object_id, 1)
            .unwrap(),
        ObjectValue::I32(12)
    );
    state
        .stage_array_element(&mut objects, object_id, 1, ObjectValue::I32(99))
        .unwrap();
    assert_eq!(
        state
            .read_array_element(&mut objects, object_id, 1)
            .unwrap(),
        ObjectValue::I32(99)
    );
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_object_history_keeps_one_current_slot_and_live_object() {
    let runtime = MvccRuntime::default();
    let mut objects = ObjectTable::default();
    let first = ObjectPayload::Struct(vec![ObjectValue::I32(1)]);
    let second = ObjectPayload::Struct(vec![ObjectValue::I32(2)]);
    let third = ObjectPayload::Struct(vec![ObjectValue::I32(3)]);
    let object_id = objects
        .allocate_payload_with_persistence(first.clone(), true)
        .unwrap();
    let runtime_type_index = wasmtime_environ::VMSharedTypeIndex::new(0x711);
    objects
        .set_runtime_type_index(object_id, runtime_type_index)
        .unwrap();
    let metadata = objects.live_slot(object_id).unwrap().clone();
    let slots = objects.slot_count();
    let live = objects.live_count();

    mvcc_object_install_committed_payload(
        &runtime,
        &mut objects,
        object_id,
        Some(first),
        second.clone(),
        1,
    );
    mvcc_object_install_committed_payload(
        &runtime,
        &mut objects,
        object_id,
        Some(second),
        third.clone(),
        2,
    );

    assert_eq!(runtime.object_chain_count_for_test().unwrap(), 1);
    assert_eq!(runtime.object_version_count_for_test(object_id).unwrap(), 3);
    assert_eq!(objects.slot_count(), slots);
    assert_eq!(objects.live_count(), live);
    assert_eq!(objects.payload(object_id).unwrap(), third);
    let installed = objects.live_slot(object_id).unwrap();
    assert_eq!(installed.kind, metadata.kind);
    assert_eq!(installed.type_layout_id, metadata.type_layout_id);
    assert_eq!(installed.runtime_type_index, Some(runtime_type_index));
    assert_eq!(installed.persistent, metadata.persistent);
}

#[test]
fn mvcc_object_created_after_snapshot_is_missing() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    state.begin_with_region_runtime(&runtime).unwrap();

    let payload = ObjectPayload::Struct(vec![ObjectValue::I32(7)]);
    let object_id = objects
        .allocate_payload_with_persistence(payload.clone(), true)
        .unwrap();
    mvcc_object_install_committed_payload(
        visibility.runtime(),
        &mut objects,
        object_id,
        None,
        payload,
        1,
    );
    state.acquire_object_read(&mut objects, object_id).unwrap();

    let error = state
        .read_object_payload(&mut objects, object_id)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("not visible at transaction snapshot"),
        "{error:?}"
    );
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_object_volatile_id_reuse_bypasses_stale_sidecar_chain() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut objects = ObjectTable::default();
    let historical = ObjectPayload::Struct(vec![ObjectValue::I32(1)]);
    let old_id = objects.allocate_payload(historical.clone()).unwrap();
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    mvcc_object_install_committed_payload(
        visibility.runtime(),
        &mut objects,
        old_id,
        Some(historical),
        ObjectPayload::Struct(vec![ObjectValue::I32(2)]),
        1,
    );
    assert!(objects.free(old_id).unwrap());
    let reused_id = objects.allocate_struct(vec![ObjectValue::I32(77)]).unwrap();
    assert_eq!(reused_id, old_id);
    state.acquire_object_read(&mut objects, reused_id).unwrap();

    assert_eq!(
        state.read_object_payload(&mut objects, reused_id).unwrap(),
        ObjectPayload::Struct(vec![ObjectValue::I32(77)])
    );
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_object_absent_logical_id_reports_snapshot_missing() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let object_id = ObjectId { object_index: 91 };
    state.begin_with_region_runtime(&runtime).unwrap();
    state
        .acquire_granule_read(GranuleId::Object { object_id }, 0)
        .unwrap();

    let error = state
        .read_object_payload(&mut objects, object_id)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("not visible at transaction snapshot"),
        "{error:?}"
    );
    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_commit_prepare_transaction_local_promotion_is_pending_only() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    let local = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(7)], None)
        .unwrap();

    let promoted = state
        .promote_transaction_object_graph_for_test(&mut objects, local)
        .unwrap();
    let payload = state
        .staged_object_payload_for_test(promoted)
        .unwrap()
        .clone();
    let commit = Arc::new(CommitRecord::pending());
    mvcc_object_prepare_promoted_payloads(
        visibility.runtime(),
        commit.clone(),
        &[(promoted, payload)],
    );

    assert_eq!(
        visibility.runtime().object_chain_count_for_test().unwrap(),
        1
    );
    assert_eq!(
        visibility
            .runtime()
            .object_version_count_for_test(promoted)
            .unwrap(),
        1
    );
    assert_eq!(
        visibility
            .runtime()
            .read_object(100, promoted, || panic!("promotion chain must exist"))
            .unwrap(),
        None
    );
    assert_eq!(
        visibility
            .runtime()
            .abort_prepared_object_promotions_for_test(&commit)
            .unwrap(),
        1
    );
    state.abort_allocated_objects(&mut objects).unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_commit_prepare_transaction_local_promotions_share_one_record() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    let local_struct = state
        .allocate_transaction_local_struct(vec![ObjectValue::I32(7)], None)
        .unwrap();
    let local_array = state
        .allocate_transaction_local_array(vec![ObjectValue::I32(8)], None)
        .unwrap();
    let promoted_struct = state
        .promote_transaction_object_graph_for_test(&mut objects, local_struct)
        .unwrap();
    let promoted_array = state
        .promote_transaction_object_graph_for_test(&mut objects, local_array)
        .unwrap();
    let struct_payload = state
        .staged_object_payload_for_test(promoted_struct)
        .unwrap()
        .clone();
    let array_payload = state
        .staged_object_payload_for_test(promoted_array)
        .unwrap()
        .clone();
    let commit = Arc::new(CommitRecord::pending());
    mvcc_object_prepare_promoted_payloads(
        visibility.runtime(),
        commit.clone(),
        &[
            (promoted_struct, struct_payload),
            (promoted_array, array_payload),
        ],
    );

    let struct_record = visibility
        .runtime()
        .object_newest_commit_record_for_test(promoted_struct)
        .unwrap();
    let array_record = visibility
        .runtime()
        .object_newest_commit_record_for_test(promoted_array)
        .unwrap();
    assert!(Arc::ptr_eq(struct_record.as_ref().unwrap(), &commit));
    assert!(Arc::ptr_eq(array_record.as_ref().unwrap(), &commit));
    assert!(Arc::ptr_eq(
        struct_record.as_ref().unwrap(),
        array_record.as_ref().unwrap()
    ));

    assert_eq!(
        visibility
            .runtime()
            .abort_prepared_object_promotions_for_test(&commit)
            .unwrap(),
        2
    );
    state.abort_allocated_objects(&mut objects).unwrap();

    assert_eq!(
        visibility.runtime().object_chain_count_for_test().unwrap(),
        0
    );
    assert_eq!(
        visibility
            .runtime()
            .object_version_count_for_test(promoted_struct)
            .unwrap(),
        0
    );
    assert_eq!(
        visibility
            .runtime()
            .object_version_count_for_test(promoted_array)
            .unwrap(),
        0
    );
    assert!(objects.live_slot(promoted_struct).is_err());
    assert!(objects.live_slot(promoted_array).is_err());
    assert_eq!(objects.live_count(), 0);
    assert_eq!(state.allocated_object_count_for_test(), 0);
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_object_gc_traces_only_current_object_table_payloads() {
    let runtime = MvccRuntime::default();
    let mut objects = ObjectTable::default();
    let historical_child = objects
        .allocate_payload_with_persistence(ObjectPayload::Struct(vec![ObjectValue::I32(1)]), true)
        .unwrap();
    let baseline = ObjectPayload::Struct(vec![ObjectValue::Ref(Some(historical_child))]);
    let current = ObjectPayload::Struct(vec![ObjectValue::Ref(None)]);
    let root = objects
        .allocate_payload_with_persistence(baseline.clone(), true)
        .unwrap();

    mvcc_object_install_committed_payload(&runtime, &mut objects, root, Some(baseline), current, 1);
    let report = objects
        .persistent_mark_sweep_from_roots_uncoordinated_for_test([root])
        .unwrap();

    assert_eq!(runtime.object_chain_count_for_test().unwrap(), 1);
    assert_eq!(runtime.object_version_count_for_test(root).unwrap(), 2);
    assert!(report.mark.reachable.contains(&root));
    assert!(
        report
            .mark
            .unreachable_persistent
            .contains(&historical_child)
    );
    assert!(objects.live_slot(historical_child).is_err());
}

#[test]
fn mvcc_visibility_repeated_tmemory_loads_remain_stable() {
    use crate::AsContextMut;
    use core::sync::atomic::{AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "advance" (func $advance))
              (tmemory $m (export "memory") 1)
              (tfunc (export "read_twice") (result i32 i32)
                (local $first i32)
                (local.set $first (i32.tload $m (i32.const 0)))
                (call $advance)
                (local.get $first)
                (i32.tload $m (i32.const 0))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let host_visibility = visibility.clone();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "advance",
            move |caller: crate::Caller<'_, ()>| -> Result<()> {
                let owner = host_instance_id.load(Ordering::SeqCst);
                let granule = GranuleId::TMemory {
                    instance: Some(owner),
                    memory_index: 0,
                    granule_index: 0,
                };
                let mut baseline = vec![0; TMEMORY_GRANULE_SIZE];
                baseline[..4].copy_from_slice(&11_i32.to_le_bytes());
                let mut current = baseline.clone();
                current[..4].copy_from_slice(&22_i32.to_le_bytes());
                let commit = Arc::new(CommitRecord::pending());
                let mut prepare = host_visibility.runtime().begin_prepare(commit.clone())?;
                prepare.prepare_memory(granule, || Ok(baseline), current.clone())?;
                drop(prepare);
                commit.commit(1)?;

                caller
                    .store
                    .0
                    .instance_mut(InstanceId::from_u32(owner))
                    .get_tmemory_mut(wasmtime_environ::TMemoryIndex::from_u32(0))
                    .context("missing transactional memory sidecar")?
                    .commit_range(0, &current[..4])?;
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    store
        .as_context_mut()
        .0
        .instance_mut(instance.id())
        .get_tmemory_mut(wasmtime_environ::TMemoryIndex::from_u32(0))
        .unwrap()
        .commit_range(0, &11_i32.to_le_bytes())
        .unwrap();
    let read_twice = instance
        .get_typed_func::<(), (i32, i32)>(&mut store, "read_twice")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert_eq!(read_twice.call(&mut store, ()).unwrap(), (11, 11));
    store.transaction_state_mut().abort().unwrap();
}

#[test]
fn mvcc_imported_table_startup_publishes_without_overwriting_older_snapshots() {
    for with_history in [false, true] {
        let engine = crate::Engine::default();
        let exporter = transaction_test_module(
            &engine,
            r#"
            (module
              (ttable $t (export "table") 2 tanyref (tref.ti31 (i32.const 42)))
              (tfunc (export "initialize")
                (ttable.set $t (i32.const 0) (tref.ti31 (i32.const 42)))
                (ttable.set $t (i32.const 1) (tref.ti31 (i32.const 43))))
              (tfunc (export "read") (param i32) (result i32)
                (ti31.get_s (tref.cast (tref ti31) (ttable.get $t (local.get 0))))))
        "#,
        );
        let importer = transaction_test_module(
            &engine,
            r#"
            (module
              (import "exporter" "table" (ttable $t 2 tanyref))
              (telem (ttable $t) (i32.const 0) tanyref (tref.ti31 (i32.const 7))))
        "#,
        );
        let runtime = TransactionRegionRuntime::new_for_test();
        let visibility = runtime.visibility_for_test();
        let mut store = crate::Store::new(&engine, ());
        store.set_transaction_region_runtime_for_test(runtime);
        let instance = crate::Instance::new(&mut store, &exporter, &[]).unwrap();
        if with_history {
            instance
                .get_typed_func::<(), ()>(&mut store, "initialize")
                .unwrap()
                .call(&mut store, ())
                .unwrap();
        }
        let snapshot = visibility.begin_snapshot().unwrap();
        let table = instance.get_export(&mut store, "table").unwrap();
        crate::Instance::new(&mut store, &importer, &[table]).unwrap();
        let read = instance
            .get_typed_func::<i32, i32>(&mut store, "read")
            .unwrap();
        assert_eq!(read.call(&mut store, 0).unwrap(), 7);
        let sibling = if with_history { 43 } else { 42 };
        assert_eq!(read.call(&mut store, 1).unwrap(), sibling);
        let historical = visibility
            .read_table(
                SelectedVisibility::snapshot_timestamp(&snapshot),
                GranuleId::TTable {
                    instance: Some(instance.id().as_u32()),
                    table_index: 0,
                    granule_index: 0,
                },
                || bail!("the historical table version must already exist"),
            )
            .unwrap();
        let immediate = |value| {
            let raw = ObjectTable::encode_raw_i31_ref(value);
            #[cfg(feature = "transaction-address-offset")]
            {
                TableElementSnapshot::TxnRef(raw)
            }
            #[cfg(not(feature = "transaction-address-offset"))]
            {
                TableElementSnapshot::GcRef(u32::try_from(raw).unwrap())
            }
        };
        assert_eq!(
            historical.into_elements(),
            vec![immediate(42), immediate(sibling)]
        );
        visibility.finish_snapshot(snapshot).unwrap();
    }
}

#[test]
fn mvcc_visibility_partial_and_cross_granule_tmemory_stores_use_one_snapshot() {
    use crate::AsContextMut;
    use core::sync::atomic::{AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "advance" (func $advance))
              (tmemory $m 1)
              (tfunc (export "store_and_read") (result i64)
                (call $advance)
                (i32.tstore $m (i32.const 62) (i32.const 0x44332211))
                (i64.tload $m (i32.const 60))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let host_visibility = visibility.clone();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "advance",
            move |caller: crate::Caller<'_, ()>| -> Result<()> {
                let owner = host_instance_id.load(Ordering::SeqCst);
                let mut old0 = vec![0xa0; TMEMORY_GRANULE_SIZE];
                let mut old1 = vec![0xa1; TMEMORY_GRANULE_SIZE];
                old0[60..].copy_from_slice(&[0x10, 0x11, 0x12, 0x13]);
                old1[..4].copy_from_slice(&[0x14, 0x15, 0x16, 0x17]);
                let mut new0 = vec![0xb0; TMEMORY_GRANULE_SIZE];
                let mut new1 = vec![0xb1; TMEMORY_GRANULE_SIZE];
                new0[60..].copy_from_slice(&[0x20, 0x21, 0x22, 0x23]);
                new1[..4].copy_from_slice(&[0x24, 0x25, 0x26, 0x27]);
                let commit = Arc::new(CommitRecord::pending());
                let mut prepare = host_visibility.runtime().begin_prepare(commit.clone())?;
                prepare.prepare_memory(
                    GranuleId::TMemory {
                        instance: Some(owner),
                        memory_index: 0,
                        granule_index: 0,
                    },
                    || Ok(old0),
                    new0.clone(),
                )?;
                prepare.prepare_memory(
                    GranuleId::TMemory {
                        instance: Some(owner),
                        memory_index: 0,
                        granule_index: 1,
                    },
                    || Ok(old1),
                    new1.clone(),
                )?;
                drop(prepare);
                commit.commit(1)?;

                let mut instance = caller.store.0.instance_mut(InstanceId::from_u32(owner));
                let tmemory = instance
                    .as_mut()
                    .get_tmemory_mut(wasmtime_environ::TMemoryIndex::from_u32(0))
                    .context("missing transactional memory sidecar")?;
                tmemory.commit_range(0, &new0)?;
                tmemory.commit_range(TMEMORY_GRANULE_SIZE, &new1)?;
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    {
        let mut instance_ref = store.as_context_mut().0.instance_mut(instance.id());
        let tmemory = instance_ref
            .as_mut()
            .get_tmemory_mut(wasmtime_environ::TMemoryIndex::from_u32(0))
            .unwrap();
        tmemory.commit_range(60, &[0x10, 0x11, 0x12, 0x13]).unwrap();
        tmemory
            .commit_range(TMEMORY_GRANULE_SIZE, &[0x14, 0x15, 0x16, 0x17])
            .unwrap();
    }
    let store_and_read = instance
        .get_typed_func::<(), i64>(&mut store, "store_and_read")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert_eq!(
        store_and_read.call(&mut store, ()).unwrap() as u64,
        u64::from_le_bytes([0x10, 0x11, 0x11, 0x22, 0x33, 0x44, 0x16, 0x17])
    );
    store.transaction_state_mut().abort().unwrap();
}

#[test]
fn mvcc_visibility_tmemory_size_controls_bounds_and_staged_growth() {
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "advance" (func $advance))
              (tmemory $m 1 3)
              (tfunc (export "snapshot_oob") (result i32)
                (call $advance)
                (i32.tload $m (i32.const 65536)))
              (tfunc (export "size_and_grow") (result i32 i32)
                (call $advance)
                (tmemory.size $m)
                (tmemory.grow $m (i32.const 1))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let host_visibility = visibility.clone();
    let advanced = Arc::new(AtomicBool::new(false));
    let host_advanced = Arc::clone(&advanced);
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "advance",
            move |caller: crate::Caller<'_, ()>| -> Result<()> {
                if host_advanced.swap(true, Ordering::SeqCst) {
                    return Ok(());
                }
                let owner = host_instance_id.load(Ordering::SeqCst);
                let commit = Arc::new(CommitRecord::pending());
                let mut prepare = host_visibility.runtime().begin_prepare(commit.clone())?;
                prepare.prepare_memory_size(
                    GranuleId::TMemorySize {
                        instance: Some(owner),
                        memory_index: 0,
                    },
                    || Ok(1),
                    2,
                )?;
                drop(prepare);
                commit.commit(1)?;
                caller
                    .store
                    .0
                    .instance_mut(InstanceId::from_u32(owner))
                    .get_tmemory_mut(wasmtime_environ::TMemoryIndex::from_u32(0))
                    .context("missing transactional memory sidecar")?
                    .grow_to_pages(2)?;
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    let snapshot_oob = instance
        .get_typed_func::<(), i32>(&mut store, "snapshot_oob")
        .unwrap();
    let size_and_grow = instance
        .get_typed_func::<(), (i32, i32)>(&mut store, "size_and_grow")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert!(snapshot_oob.call(&mut store, ()).is_err());
    if store.transaction_state().active_transaction().is_some() {
        store.transaction_state_mut().abort().unwrap();
    }
    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert_eq!(size_and_grow.call(&mut store, ()).unwrap(), (1, 1));
    assert_eq!(
        store
            .transaction_state()
            .staged_memory_size_owned(Some(instance.id()), 0),
        Some(2)
    );
    store.transaction_state_mut().abort().unwrap();
}

#[test]
fn mvcc_visibility_tmemory_staged_growth_reads_zero_then_staged_overlay() {
    use core::sync::atomic::{AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "advance" (func $advance))
              (tmemory $m 1 2)
              (tfunc (export "grow_read_write") (result i32 i32)
                (local $zero i32)
                (call $advance)
                (drop (tmemory.grow $m (i32.const 1)))
                (local.set $zero (i32.tload $m (i32.const 65536)))
                (i32.tstore $m (i32.const 65536) (i32.const 77))
                (local.get $zero)
                (i32.tload $m (i32.const 65536))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let host_visibility = visibility.clone();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "advance",
            move |caller: crate::Caller<'_, ()>| -> Result<()> {
                let owner = host_instance_id.load(Ordering::SeqCst);
                let commit = Arc::new(CommitRecord::pending());
                let mut prepare = host_visibility.runtime().begin_prepare(commit.clone())?;
                prepare.prepare_memory_size(
                    GranuleId::TMemorySize {
                        instance: Some(owner),
                        memory_index: 0,
                    },
                    || Ok(1),
                    2,
                )?;
                drop(prepare);
                commit.commit(1)?;

                let mut instance = caller.store.0.instance_mut(InstanceId::from_u32(owner));
                let tmemory = instance
                    .as_mut()
                    .get_tmemory_mut(wasmtime_environ::TMemoryIndex::from_u32(0))
                    .context("missing transactional memory sidecar")?;
                tmemory.grow_to_pages(2)?;
                tmemory.commit_range(65536, &99_i32.to_le_bytes())?;
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    let grow_read_write = instance
        .get_typed_func::<(), (i32, i32)>(&mut store, "grow_read_write")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert_eq!(grow_read_write.call(&mut store, ()).unwrap(), (0, 77));
    store.transaction_state_mut().abort().unwrap();
}

transaction_global_test! {
fn mvcc_visibility_tglobal_reads_snapshot_and_staged_value_first(transaction_test_module) {
    use core::sync::atomic::{AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "advance" (func $advance))
              (tglobal $g (export "global") (mut i32) (i32.const 11))
              (tfunc (export "read_then_stage") (result i32 i32 i32)
                (local $first i32)
                (local.set $first (tglobal.get $g))
                (call $advance)
                (local.get $first)
                (tglobal.get $g)
                (tglobal.set $g (i32.const 33))
                (tglobal.get $g)))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let host_visibility = visibility.clone();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "advance",
            move |mut caller: crate::Caller<'_, ()>| -> Result<()> {
                let owner = host_instance_id.load(Ordering::SeqCst);
                let commit = Arc::new(CommitRecord::pending());
                let mut prepare = host_visibility.runtime().begin_prepare(commit.clone())?;
                prepare.prepare_global(
                    caller
                        .store
                        .0
                        .transaction_state()
                        .global_granule_id(Some(InstanceId::from_u32(owner)), 0),
                    || Ok(GlobalSnapshot::I32(11)),
                    GlobalSnapshot::I32(22),
                )?;
                drop(prepare);
                commit.commit(1)?;
                caller
                    .get_export("global")
                    .and_then(|export| {
                        export
                            .into_transactional_global()
                            .map(|global| global.physical_global())
                    })
                    .context("missing exported tglobal")?
                    .set(&mut caller, crate::Val::I32(22))?;
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    let read_then_stage = instance
        .get_typed_func::<(), (i32, i32, i32)>(&mut store, "read_then_stage")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert_eq!(read_then_stage.call(&mut store, ()).unwrap(), (11, 11, 33));
    store.transaction_state_mut().abort().unwrap();
}
}

transaction_global_test! {
fn mvcc_visibility_tglobal_reference_snapshot_is_stable(transaction_test_module) {
    use core::sync::atomic::{AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "advance" (func $advance))
              (func $target)
              (export "target" (func $target))
              (tglobal $g (export "global") (mut funcref) (ref.null func))
              (tfunc (export "is_null_after_advance") (result i32)
                (call $advance)
                (ref.is_null (tglobal.get $g))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let host_visibility = visibility.clone();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "advance",
            move |mut caller: crate::Caller<'_, ()>| -> Result<()> {
                let owner = host_instance_id.load(Ordering::SeqCst);
                let commit = Arc::new(CommitRecord::pending());
                let mut prepare = host_visibility.runtime().begin_prepare(commit.clone())?;
                prepare.prepare_global(
                    caller
                        .store
                        .0
                        .transaction_state()
                        .global_granule_id(Some(InstanceId::from_u32(owner)), 0),
                    || Ok(GlobalSnapshot::FuncRef(0)),
                    GlobalSnapshot::FuncRef(1),
                )?;
                drop(prepare);
                commit.commit(1)?;
                let target = caller
                    .get_export("target")
                    .and_then(|export| export.into_func())
                    .context("missing exported function")?;
                caller
                    .get_export("global")
                    .and_then(|export| {
                        export
                            .into_transactional_global()
                            .map(|global| global.physical_global())
                    })
                    .context("missing exported tglobal")?
                    .set(&mut caller, crate::Val::FuncRef(Some(target)))?;
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    let is_null_after_advance = instance
        .get_typed_func::<(), i32>(&mut store, "is_null_after_advance")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert_eq!(is_null_after_advance.call(&mut store, ()).unwrap(), 1);
    store.transaction_state_mut().abort().unwrap();
}
}

#[test]
fn mvcc_visibility_ttable_reads_complete_granule_and_snapshot_size_for_growth() {
    use core::sync::atomic::{AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "advance" (func $advance))
              (func $target)
              (export "target" (func $target))
              (ttable $t (export "table") 17 20 funcref)
              (tfunc (export "read_and_grow") (result i32 i32 i32 i32)
                (call $advance)
                (ttable.size $t)
                (ref.is_null (ttable.get $t (i32.const 16)))
                (ttable.grow $t (ref.null func) (i32.const 1))
                (ref.is_null (ttable.get $t (i32.const 17)))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let host_visibility = visibility.clone();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "advance",
            move |mut caller: crate::Caller<'_, ()>| -> Result<()> {
                let owner = host_instance_id.load(Ordering::SeqCst);
                let commit = Arc::new(CommitRecord::pending());
                let mut prepare = host_visibility.runtime().begin_prepare(commit.clone())?;
                prepare.prepare_table_size(
                    GranuleId::TTableSize {
                        instance: Some(owner),
                        table_index: 0,
                    },
                    || Ok(17),
                    18,
                )?;
                prepare.prepare_table(
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index: 0,
                        granule_index: 1,
                    },
                    || TableGranuleSnapshot::new(vec![TableElementSnapshot::FuncRef(0)]),
                    TableGranuleSnapshot::new(vec![
                        TableElementSnapshot::FuncRef(1),
                        TableElementSnapshot::FuncRef(0),
                    ])?,
                )?;
                drop(prepare);
                commit.commit(1)?;

                let target = caller
                    .get_export("target")
                    .and_then(|export| export.into_func())
                    .context("missing exported function")?;
                let table = caller
                    .get_export("table")
                    .and_then(|export| export.into_transactional_table())
                    .map(|_| {
                        mvcc_physical_table_for_test(
                            caller.store.0.as_store_opaque(),
                            InstanceId::from_u32(owner),
                            0,
                        )
                    })
                    .context("missing exported ttable")?;
                table.grow(&mut caller, 1, crate::Ref::Func(None))?;
                table.set(&mut caller, 16, crate::Ref::Func(Some(target)))?;
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    let read_and_grow = instance
        .get_typed_func::<(), (i32, i32, i32, i32)>(&mut store, "read_and_grow")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert_eq!(read_and_grow.call(&mut store, ()).unwrap(), (17, 1, 17, 1));
    store.transaction_state_mut().abort().unwrap();
}

#[test]
fn mvcc_visibility_ttable_nonzero_granule_offset_selects_requested_element() {
    use core::sync::atomic::{AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "advance" (func $advance))
              (func $target)
              (export "target" (func $target))
              (ttable $t (export "table") 32 funcref)
              (tfunc (export "read_offset_one") (result i32)
                (call $advance)
                (ref.is_null (ttable.get $t (i32.const 17)))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let host_visibility = visibility.clone();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "advance",
            move |mut caller: crate::Caller<'_, ()>| -> Result<()> {
                let owner = host_instance_id.load(Ordering::SeqCst);
                let mut old = vec![TableElementSnapshot::FuncRef(1); 16];
                old[1] = TableElementSnapshot::FuncRef(0);
                let mut current = vec![TableElementSnapshot::FuncRef(0); 16];
                current[1] = TableElementSnapshot::FuncRef(1);
                let commit = Arc::new(CommitRecord::pending());
                let mut prepare = host_visibility.runtime().begin_prepare(commit.clone())?;
                prepare.prepare_table(
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index: 0,
                        granule_index: 1,
                    },
                    || TableGranuleSnapshot::new(old),
                    TableGranuleSnapshot::new(current)?,
                )?;
                drop(prepare);
                commit.commit(1)?;

                let target = caller
                    .get_export("target")
                    .and_then(|export| export.into_func())
                    .context("missing exported function")?;
                caller
                    .get_export("table")
                    .and_then(|export| export.into_transactional_table())
                    .map(|_| {
                        mvcc_physical_table_for_test(
                            caller.store.0.as_store_opaque(),
                            InstanceId::from_u32(owner),
                            0,
                        )
                    })
                    .context("missing exported ttable")?
                    .set(&mut caller, 17, crate::Ref::Func(Some(target)))?;
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    let read_offset_one = instance
        .get_typed_func::<(), i32>(&mut store, "read_offset_one")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert_eq!(read_offset_one.call(&mut store, ()).unwrap(), 1);
    store.transaction_state_mut().abort().unwrap();
}

#[test]
fn mvcc_visibility_ttable_historical_gc_ref_becomes_usable_transaction_handle() {
    use crate::AsContextMut;
    use crate::runtime::vm::VMStore;
    use core::sync::atomic::{AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let historical_read = if matches!(
        <crate::runtime::transaction::SelectedAddressing as crate::runtime::transaction::Addressing>::KIND,
        crate::runtime::transaction::TransactionAddressingMode::PersistentOffset
    ) {
        // Native WasmGC refs remain native in the offset ABI. Read the
        // historical payload instead of merely returning a constant witness.
        r#"(if (i32.eqz
              (ref.eq (ttable.get $t (i32.const 0))
                      (table.get $source (i32.const 0))))
              (then unreachable))
            (struct.get $s 0
              (tref.cast_read
                (ref.as_non_null (ttable.get $t (i32.const 0)))))"#
    } else {
        r#"(drop
              (tref.cast_read
                (ref.as_non_null (ttable.get $t (i32.const 0)))))
            (i32.const 11)"#
    };
    let module = transaction_test_module(
        &engine,
        &format!(
            r#"
            (module
              (type $s (struct (field i32)))
              (import "host" "advance" (func $advance))
              (ttable $t (export "table") 2 (ref null $s))
              (table $source (export "source") 2 (ref null $s))
              (func (export "initialize")
                (table.set $source
                  (i32.const 0)
                  (struct.new $s (i32.const 11)))
                (table.set $source
                  (i32.const 1)
                  (struct.new $s (i32.const 22))))
              (tfunc (export "read_after_advance") (result i32)
                (call $advance)
                {historical_read}))
        "#
        ),
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let host_visibility = visibility.clone();
    let old_reference = Arc::new(std::sync::Mutex::new(
        None::<crate::OwnedRooted<crate::AnyRef>>,
    ));
    let host_old_reference = Arc::clone(&old_reference);
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "advance",
            move |mut caller: crate::Caller<'_, ()>| -> Result<()> {
                let owner = host_instance_id.load(Ordering::SeqCst);
                let table = caller
                    .get_export("table")
                    .and_then(|export| export.into_transactional_table())
                    .map(|_| {
                        mvcc_physical_table_for_test(
                            caller.store.0.as_store_opaque(),
                            InstanceId::from_u32(owner),
                            0,
                        )
                    })
                    .context("missing exported ttable")?;
                let old = table.get(&mut caller, 0).context("missing old element")?;
                let replacement = table
                    .get(&mut caller, 1)
                    .context("missing replacement element")?;
                let old_raw = match &old {
                    crate::Ref::Any(Some(value)) => value.to_raw(&mut caller)?,
                    _ => bail!("old table element is not a non-null GC reference"),
                };
                if let crate::Ref::Any(Some(value)) = &old {
                    *host_old_reference.lock().unwrap() = Some(value.to_owned_rooted(&mut caller)?);
                }
                let replacement_raw = match &replacement {
                    crate::Ref::Any(Some(value)) => value.to_raw(&mut caller)?,
                    _ => bail!("replacement table element is not a non-null GC reference"),
                };
                let table_index = caller
                    .store
                    .0
                    .instance(InstanceId::from_u32(owner))
                    .env_module()
                    .runtime_defined_ttable_index(wasmtime_environ::DefinedTTableIndex::from_u32(0))
                    .as_u32();
                let commit = Arc::new(CommitRecord::pending());
                let mut prepare = host_visibility.runtime().begin_prepare(commit.clone())?;
                prepare.prepare_table(
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index,
                        granule_index: 0,
                    },
                    || {
                        TableGranuleSnapshot::new(vec![
                            TableElementSnapshot::GcRef(old_raw),
                            TableElementSnapshot::GcRef(replacement_raw),
                        ])
                    },
                    TableGranuleSnapshot::new(vec![
                        TableElementSnapshot::GcRef(replacement_raw),
                        TableElementSnapshot::GcRef(replacement_raw),
                    ])?,
                )?;
                drop(prepare);
                commit.commit(1)?;
                table.set(&mut caller, 0, replacement)?;
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    instance
        .get_typed_func::<(), ()>(&mut store, "initialize")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    let source = instance.get_table(&mut store, "source").unwrap();
    let table = mvcc_physical_table_for_test(store.as_store_opaque(), instance.id(), 0);
    for index in 0..2 {
        let value = source.get(&mut store, index).unwrap();
        table.set(&mut store, index, value).unwrap();
    }
    let read_after_advance = instance
        .get_typed_func::<(), i32>(&mut store, "read_after_advance")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert_eq!(read_after_advance.call(&mut store, ()).unwrap(), 11);
    let old = old_reference
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .to_rooted(&mut store);
    let old_raw = old.to_raw(&mut store).unwrap();
    #[cfg(not(feature = "transaction-address-offset"))]
    {
        let promoted = store
            .transaction_state()
            .promoted_gc_ref_for_test(old_raw)
            .unwrap();
        assert_eq!(
            store
                .transaction_state()
                .staged_object_payload_for_test(promoted)
                .unwrap(),
            &ObjectPayload::Struct(vec![ObjectValue::I32(11)])
        );
    }
    #[cfg(feature = "transaction-address-offset")]
    {
        assert_eq!(
            store.transaction_state().promoted_gc_ref_for_test(old_raw),
            None
        );
        let crate::Ref::Any(Some(source_old)) = source.get(&mut store, 0).unwrap() else {
            panic!("old source must remain an ordinary GC object")
        };
        let crate::Ref::Any(Some(replacement)) = source.get(&mut store, 1).unwrap() else {
            panic!("replacement source must remain an ordinary GC object")
        };
        let crate::Ref::Any(Some(current)) = table.get(&mut store, 0).unwrap() else {
            panic!("current physical table element must remain an ordinary GC object")
        };
        assert!(crate::Rooted::ref_eq(&store, &old, &source_old).unwrap());
        assert!(!crate::Rooted::ref_eq(&store, &old, &replacement).unwrap());
        assert!(crate::Rooted::ref_eq(&store, &current, &replacement).unwrap());
        assert!(!crate::Rooted::ref_eq(&store, &current, &old).unwrap());
        assert_eq!(
            old.as_struct(&store)
                .unwrap()
                .unwrap()
                .field(&mut store, 0)
                .unwrap()
                .unwrap_i32(),
            11
        );
        assert_eq!(
            current
                .as_struct(&store)
                .unwrap()
                .unwrap()
                .field(&mut store, 0)
                .unwrap()
                .unwrap_i32(),
            22
        );
    }
    let context = store.as_context_mut();
    let store = context.0.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    state.abort_allocated_objects(object_table).unwrap();
}

#[test]
fn mvcc_visibility_ttable_staged_growth_keeps_snapshot_granule_truncation() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable $t 17 18 funcref)
              (tfunc (export "grow_then_read_old") (result i32)
                (drop (ttable.grow $t (ref.null func) (i32.const 1)))
                (ref.is_null (ttable.get $t (i32.const 16)))))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let grow_then_read_old = instance
        .get_typed_func::<(), i32>(&mut store, "grow_then_read_old")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert_eq!(grow_then_read_old.call(&mut store, ()).unwrap(), 1);
    store.transaction_state_mut().abort().unwrap();
}

fn mvcc_visibility_assert_malformed_table_history_is_rejected(
    table_size: u64,
    index: u64,
    granule_index: u64,
    payload_len: usize,
    expected_len: usize,
) {
    use core::sync::atomic::{AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        &format!(
            r#"
                (module
                  (import "host" "advance" (func $advance))
                  (ttable $t {table_size} funcref)
                  (tfunc (export "read") (result i32)
                    (call $advance)
                    (ref.is_null (ttable.get $t (i32.const {index})))))
            "#
        ),
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let host_visibility = visibility.clone();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "advance",
            move |_caller: crate::Caller<'_, ()>| -> Result<()> {
                let owner = host_instance_id.load(Ordering::SeqCst);
                let malformed = vec![TableElementSnapshot::FuncRef(0); payload_len];
                let commit = Arc::new(CommitRecord::pending());
                let mut prepare = host_visibility.runtime().begin_prepare(commit.clone())?;
                prepare.prepare_table(
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index: 0,
                        granule_index,
                    },
                    || TableGranuleSnapshot::new(malformed.clone()),
                    TableGranuleSnapshot::new(malformed.clone())?,
                )?;
                drop(prepare);
                commit.commit(1)?;
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    let read = instance
        .get_typed_func::<(), i32>(&mut store, "read")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    let error = read.call(&mut store, ()).unwrap_err();
    let error = format!("{error:?}");
    assert!(
        error.contains(&format!(
            "snapshot-visible table granule length mismatch: expected {expected_len} elements, got {payload_len}"
        )),
        "{error}"
    );
}

#[test]
fn mvcc_visibility_ttable_rejects_hole_in_full_granule_payload() {
    mvcc_visibility_assert_malformed_table_history_is_rejected(17, 0, 0, 15, 16);
}

#[test]
fn mvcc_visibility_ttable_rejects_oversized_edge_granule_payload() {
    mvcc_visibility_assert_malformed_table_history_is_rejected(17, 16, 1, 2, 1);
}

#[test]
fn mvcc_visibility_ttable_fill_copy_and_ranges_record_data_and_size_granules() {
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (import "host" "check" (func $check))
              (ttable $t 96 funcref)
              (tfunc (export "operate")
                (i32.const 64)
                (ref.null func)
                (i32.const 17)
                (ttable.fill $t)
                (i32.const 32)
                (i32.const 0)
                (i32.const 16)
                (ttable.copy $t $t)
                (i32.const 96)
                (ref.null func)
                (i32.const 0)
                (ttable.fill $t)
                (i32.const 96)
                (i32.const 96)
                (i32.const 0)
                (ttable.copy $t $t)
                (call $check)))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let instance_id = Arc::new(AtomicU32::new(u32::MAX));
    let host_instance_id = Arc::clone(&instance_id);
    let recorded = Arc::new(AtomicBool::new(false));
    let host_recorded = Arc::clone(&recorded);
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime);
    let mut linker = crate::Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "check",
            move |caller: crate::Caller<'_, ()>| -> Result<()> {
                let owner = host_instance_id.load(Ordering::SeqCst);
                let actual_reads = caller
                    .store
                    .0
                    .transaction_state()
                    .active_read_granules()?
                    .into_iter()
                    .collect::<BTreeSet<_>>();
                let actual_writes = caller
                    .store
                    .0
                    .transaction_state()
                    .active_write_granules()?
                    .into_iter()
                    .collect::<BTreeSet<_>>();
                let expected_reads = BTreeSet::from([
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index: 0,
                        granule_index: 0,
                    },
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index: 0,
                        granule_index: 2,
                    },
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index: 0,
                        granule_index: 4,
                    },
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index: 0,
                        granule_index: 5,
                    },
                    GranuleId::TTableSize {
                        instance: Some(owner),
                        table_index: 0,
                    },
                ]);
                let expected_writes = BTreeSet::from([
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index: 0,
                        granule_index: 2,
                    },
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index: 0,
                        granule_index: 4,
                    },
                    GranuleId::TTable {
                        instance: Some(owner),
                        table_index: 0,
                        granule_index: 5,
                    },
                ]);
                host_recorded.store(
                    actual_reads == expected_reads && actual_writes == expected_writes,
                    Ordering::SeqCst,
                );
                Ok(())
            },
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance_id.store(instance.id().as_u32(), Ordering::SeqCst);
    let operate = instance
        .get_typed_func::<(), ()>(&mut store, "operate")
        .unwrap();

    store.transaction_state_mut().begin().unwrap();
    operate.call(&mut store, ()).unwrap();
    assert!(recorded.load(Ordering::SeqCst));
    store.transaction_state_mut().abort().unwrap();
}

#[test]
fn mvcc_visibility_ttable_ranges_handle_zero_exact_boundary_and_overflow() {
    let mut state = TransactionState::new_for_test(TransactionId::from_raw(9001));
    state.acquire_table_size_read_owned(None, 7, 0).unwrap();
    assert!(
        !state
            .acquire_table_granule_read_range_owned(None, 7, 16, 0, 0)
            .unwrap()
    );
    assert!(
        !state
            .acquire_table_granule_write_range_owned(None, 7, 48, 0, 0)
            .unwrap()
    );
    state
        .acquire_table_granule_read_range_owned(None, 7, 16, 16, 0)
        .unwrap();
    state
        .acquire_table_granule_write_range_owned(None, 7, 48, 16, 0)
        .unwrap();

    let read_error = state
        .acquire_table_granule_read_range_owned(None, 7, u64::MAX, 2, 0)
        .unwrap_err();
    assert!(
        read_error
            .to_string()
            .contains("ttable read range overflow")
    );
    let write_error = state
        .acquire_table_granule_write_range_owned(None, 7, u64::MAX, 2, 0)
        .unwrap_err();
    assert!(
        write_error
            .to_string()
            .contains("ttable write range overflow")
    );
    assert_eq!(
        state.active_read_granules().unwrap(),
        vec![
            GranuleId::TTable {
                instance: None,
                table_index: 7,
                granule_index: 1,
            },
            GranuleId::TTable {
                instance: None,
                table_index: 7,
                granule_index: 3,
            },
            GranuleId::TTableSize {
                instance: None,
                table_index: 7,
            },
        ]
    );
    assert_eq!(
        state.active_write_granules().unwrap(),
        vec![GranuleId::TTable {
            instance: None,
            table_index: 7,
            granule_index: 3,
        }]
    );
    state.abort().unwrap();
}

#[test]
fn mvcc_visibility_ttable_oob_range_traps_before_data_granules() {
    let engine = crate::Engine::default();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (ttable $t 16 funcref)
              (tfunc (export "fill_oob")
                (i32.const 15)
                (ref.null func)
                (i32.const 2)
                (ttable.fill $t)))
        "#,
    );
    let runtime = TransactionRegionRuntime::new_for_test();
    let mut store = crate::Store::new(&engine, ());
    store.set_transaction_region_runtime_for_test(runtime.clone());
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let fill_oob = instance
        .get_typed_func::<(), ()>(&mut store, "fill_oob")
        .unwrap();

    store
        .transaction_state_mut()
        .begin_with_region_runtime(&runtime)
        .unwrap();
    assert!(fill_oob.call(&mut store, ()).is_err());
    assert!(store.transaction_state().read_granules.is_empty());
    assert!(store.transaction_state().write_granules.is_empty());
}

#[test]
fn mvcc_snapshot_workspace_begin_paths_register_one_snapshot() {
    clear_current_thread_transaction_for_test();

    let mut local = TransactionState::default();
    let local_visibility = local.visibility.clone();
    local.begin().unwrap();
    assert_eq!(
        local_visibility
            .snapshot_lifecycle_counts_for_test()
            .unwrap(),
        (1, 1, 0, 0)
    );
    assert!(local.visibility_snapshot.is_some());
    let local_context = local.active_visibility_read_context().unwrap();
    assert_eq!(local_context.snapshot, 0);
    assert!(local.begin_visibility_gc_barrier_for_test().is_err());
    local.abort().unwrap();
    assert_eq!(
        local_visibility
            .snapshot_lifecycle_counts_for_test()
            .unwrap(),
        (0, 1, 1, 0)
    );
    assert!(local.visibility_snapshot.is_none());
    drop(local.begin_visibility_gc_barrier_for_test().unwrap());

    let runtime = TransactionRegionRuntime::new_for_test();
    let shared_visibility = runtime.visibility_for_test();
    let mut shared = TransactionState::default();
    shared.begin_with_region_runtime(&runtime).unwrap();
    assert_eq!(
        shared_visibility
            .snapshot_lifecycle_counts_for_test()
            .unwrap(),
        (1, 1, 0, 0)
    );
    assert!(shared.visibility_snapshot.is_some());
    let shared_context = shared.active_visibility_read_context().unwrap();
    assert!(Arc::ptr_eq(
        shared_context.visibility.runtime(),
        runtime.visibility_for_test().runtime()
    ));
    shared.abort().unwrap();
    assert_eq!(
        shared_visibility
            .snapshot_lifecycle_counts_for_test()
            .unwrap(),
        (0, 1, 1, 0)
    );
    assert!(shared.visibility_snapshot.is_none());

    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_unknown_enter_and_restore_preserve_registration() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime));

    let first = TransactionId::from_raw(71);
    assert_eq!(state.enter_transaction(first).unwrap(), None);
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (1, 1, 0, 0)
    );
    let first_timestamp = state.active_visibility_read_context().unwrap().snapshot;
    assert!(state.visibility_snapshot.is_some());

    let second = TransactionId::from_raw(72);
    assert_eq!(state.enter_transaction(second).unwrap(), Some(first));
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (2, 2, 0, 0)
    );
    let second_timestamp = state.active_visibility_read_context().unwrap().snapshot;
    assert!(state.visibility_snapshot.is_some());

    state.restore_transaction(Some(first)).unwrap();
    assert_eq!(
        state.active_visibility_read_context().unwrap().snapshot,
        first_timestamp
    );
    state.restore_transaction(Some(second)).unwrap();
    assert_eq!(
        state.active_visibility_read_context().unwrap().snapshot,
        second_timestamp
    );

    state.abort().unwrap();
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (1, 2, 1, 0)
    );
    assert!(visibility.begin_gc_barrier_for_test().is_err());
    assert!(state.abort_transaction(first).unwrap());
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 2, 2, 0)
    );
    drop(visibility.begin_gc_barrier_for_test().unwrap());
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_restore_uses_original_visibility() {
    clear_current_thread_transaction_for_test();
    let first_runtime = TransactionRegionRuntime::new_for_test();
    let second_runtime = TransactionRegionRuntime::new_for_test();
    let mut state = TransactionState::default();

    let first = state.begin_with_region_runtime(&first_runtime).unwrap();
    state.restore_transaction(None).unwrap();
    state.begin_with_region_runtime(&second_runtime).unwrap();
    state.abort().unwrap();
    state.restore_transaction(Some(first)).unwrap();

    let context = state.active_visibility_read_context().unwrap();
    assert!(Arc::ptr_eq(
        context.visibility.runtime(),
        first_runtime.visibility_for_test().runtime()
    ));
    assert!(!Arc::ptr_eq(
        context.visibility.runtime(),
        second_runtime.visibility_for_test().runtime()
    ));

    state.abort().unwrap();
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_overlapping_local_workspaces_share_stable_visibility() {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState::default();
    let local_visibility = state.visibility.clone();
    assert!(state.selected_visibility.is_none());

    let first = state.begin().unwrap();
    assert!(Arc::ptr_eq(
        state
            .active_visibility_read_context()
            .unwrap()
            .visibility
            .runtime(),
        local_visibility.runtime()
    ));

    let second = TransactionId::from_raw(first.as_raw() + 100);
    assert_eq!(state.enter_transaction(second).unwrap(), Some(first));
    assert!(Arc::ptr_eq(
        state
            .active_visibility_read_context()
            .unwrap()
            .visibility
            .runtime(),
        local_visibility.runtime()
    ));
    assert_eq!(
        local_visibility
            .snapshot_lifecycle_counts_for_test()
            .unwrap(),
        (2, 2, 0, 0)
    );

    state.restore_transaction(Some(first)).unwrap();
    assert!(Arc::ptr_eq(
        state
            .active_visibility_read_context()
            .unwrap()
            .visibility
            .runtime(),
        local_visibility.runtime()
    ));
    state.restore_transaction(Some(second)).unwrap();
    assert!(Arc::ptr_eq(
        state
            .active_visibility_read_context()
            .unwrap()
            .visibility
            .runtime(),
        local_visibility.runtime()
    ));

    state.abort().unwrap();
    assert!(state.selected_visibility.is_none());
    assert_eq!(
        local_visibility
            .snapshot_lifecycle_counts_for_test()
            .unwrap(),
        (1, 2, 1, 0)
    );
    state.restore_transaction(Some(first)).unwrap();
    state.abort().unwrap();
    assert!(state.selected_visibility.is_none());
    assert_eq!(
        local_visibility
            .snapshot_lifecycle_counts_for_test()
            .unwrap(),
        (0, 2, 2, 0)
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_terminal_paths_unregister_snapshots() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();

    state.begin_with_region_runtime(&runtime).unwrap();
    assert!(visibility.begin_gc_barrier_for_test().is_err());
    state.complete_commit().unwrap();
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    drop(visibility.begin_gc_barrier_for_test().unwrap());

    let active = state.begin_with_region_runtime(&runtime).unwrap();
    state.abort_transaction(active).unwrap();
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 2, 2, 0)
    );
    drop(visibility.begin_gc_barrier_for_test().unwrap());

    let suspended = state.begin_with_region_runtime(&runtime).unwrap();
    state.restore_transaction(None).unwrap();
    assert!(visibility.begin_gc_barrier_for_test().is_err());
    state.abort_transaction(suspended).unwrap();
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 3, 3, 0)
    );
    drop(visibility.begin_gc_barrier_for_test().unwrap());

    let mut objects = ObjectTable::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    state.abort_allocated_objects(&mut objects).unwrap();
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 4, 4, 0)
    );
    drop(visibility.begin_gc_barrier_for_test().unwrap());

    let suspended_object_abort = state.begin_with_region_runtime(&runtime).unwrap();
    let allocated = objects.allocate_struct(vec![ObjectValue::I32(7)]).unwrap();
    state.record_allocated_object(allocated).unwrap();
    state.restore_transaction(None).unwrap();
    state
        .abort_transaction_allocated_objects(&mut objects, suspended_object_abort)
        .unwrap();
    assert!(objects.kind(allocated).is_err());
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 5, 5, 0)
    );
    drop(visibility.begin_gc_barrier_for_test().unwrap());

    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_suspended_object_abort_finishes_after_initial_drain_failure() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    let mut objects = ObjectTable::default();
    let pending = objects.allocate_struct(vec![ObjectValue::I32(1)]).unwrap();
    let target = objects.allocate_struct(vec![ObjectValue::I32(2)]).unwrap();
    state
        .pending_conflict_aborted_allocated_objects
        .push(pending);

    let transaction = state.begin_with_region_runtime(&runtime).unwrap();
    state.record_allocated_object(target).unwrap();
    state.restore_transaction(None).unwrap();
    assert!(state.selected_visibility.is_none());
    objects.next_version = u64::MAX;

    let error = state
        .abort_transaction_allocated_objects(&mut objects, transaction)
        .unwrap_err();
    assert!(
        error.to_string().contains("object table version overflow"),
        "{error:?}"
    );
    assert!(!state.transaction_is_open(transaction));
    assert_eq!(
        state.pending_conflict_aborted_allocated_objects,
        vec![pending, target]
    );
    assert!(objects.kind(pending).is_err());
    assert!(objects.kind(target).is_err());
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_conflict_discard_unregisters_snapshot() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    state.set_shared_region_runtime(Some(runtime));

    let discarded = TransactionId::from_raw(81);
    state.enter_transaction(discarded).unwrap();
    state.restore_transaction(None).unwrap();
    assert!(visibility.begin_gc_barrier_for_test().is_err());

    state
        .discard_conflict_aborted_transaction(Some(discarded))
        .unwrap();
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    drop(visibility.begin_gc_barrier_for_test().unwrap());

    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_gc_barrier_prevents_begin() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let barrier = runtime
        .visibility_for_test()
        .begin_gc_barrier_for_test()
        .unwrap();
    let mut state = TransactionState::default();
    let next_id = runtime.next_transaction_id_for_test();

    let error = state.begin_with_region_runtime(&runtime).unwrap_err();
    assert!(
        error.to_string().contains("persistent GC is active"),
        "{error:?}"
    );
    assert_eq!(state.active_transaction(), None);
    assert!(state.visibility_snapshot.is_none());
    assert_eq!(runtime.next_transaction_id_for_test(), next_id);
    assert_eq!(
        runtime
            .visibility_for_test()
            .snapshot_lifecycle_counts_for_test()
            .unwrap(),
        (0, 0, 0, 0)
    );

    drop(barrier);
    assert_eq!(
        state.begin_with_region_runtime(&runtime).unwrap().as_raw(),
        next_id
    );
    state.abort().unwrap();
    assert_eq!(
        runtime
            .visibility_for_test()
            .snapshot_lifecycle_counts_for_test()
            .unwrap(),
        (0, 1, 1, 0)
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_constructor_failure_unregisters_snapshot() {
    clear_current_thread_transaction_for_test();
    let mut state = TransactionState {
        next_id: u64::MAX,
        ..TransactionState::default()
    };
    let visibility = state.visibility.clone();

    let error = state.begin().unwrap_err();
    assert!(
        error.to_string().contains("transaction id overflow"),
        "{error:?}"
    );
    assert_eq!(state.active_transaction(), None);
    assert!(state.visibility_snapshot.is_none());
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    drop(state.begin_visibility_gc_barrier_for_test().unwrap());

    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_region_constructor_failure_finishes_snapshot() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    runtime.fail_allocate_transaction_id_once_for_test();
    let mut state = TransactionState::default();

    let error = state.begin_with_region_runtime(&runtime).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected transaction id allocation failure"),
        "{error:?}"
    );
    assert_eq!(state.active_transaction(), None);
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_constructor_combines_operation_and_finish_errors() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    runtime.fail_allocate_transaction_id_once_for_test();
    visibility.fail_finish_snapshot_once_for_test().unwrap();
    let mut state = TransactionState::default();

    let error = state.begin_with_region_runtime(&runtime).unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("injected transaction id allocation failure"),
        "{message}"
    );
    assert!(
        message.contains("injected snapshot finish failure"),
        "{message}"
    );
    assert_eq!(state.active_transaction(), None);
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 0, 1)
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_read_acquisition_bypasses_cc_access() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    runtime.poison_lock_authority_for_test();
    let read = global_granule_id(None, 1);

    assert!(state.acquire_granule_read(read, u64::MAX).unwrap());
    assert!(state.owns_granule_read(read));
    state
        .validate_active_reads_with(|_| panic!("MVCC validation called current-version closure"))
        .unwrap();
    state.validate_active_read(read, u64::MAX).unwrap();

    let error = state.clear_active().unwrap_err();
    assert!(error.to_string().contains("lock poisoned"), "{error:?}");
    assert!(state.visibility_snapshot.is_none());
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_active_abort_cleans_up_after_authority_failure() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    runtime.poison_lock_authority_for_test();

    let error = state.abort().unwrap_err();
    assert!(error.to_string().contains("lock poisoned"), "{error:?}");
    assert_eq!(state.active_transaction(), None);
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_active_object_abort_cleans_up_after_authority_failure() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut objects = ObjectTable::default();
    let allocated = objects.allocate_struct(vec![ObjectValue::I32(9)]).unwrap();
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    state.record_allocated_object(allocated).unwrap();
    runtime.poison_lock_authority_for_test();

    let error = state.abort_allocated_objects(&mut objects).unwrap_err();
    assert!(error.to_string().contains("lock poisoned"), "{error:?}");
    assert_eq!(state.active_transaction(), None);
    assert!(objects.kind(allocated).is_err());
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_active_conflict_cleanup_finishes_after_authority_failure() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    state.active_conflict_aborted = true;
    runtime.poison_lock_authority_for_test();

    let error = state.begin_terminal_commit().unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("conflict-aborted"), "{message}");
    assert!(message.contains("lock poisoned"), "{message}");
    assert_eq!(state.active_transaction(), None);
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_commit_combines_policy_and_cleanup_errors() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    runtime.fail_commit_transaction_once_for_test();
    runtime.fail_release_transaction_once_for_test();

    let error = state.complete_commit().unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("injected commit transaction failure"),
        "{message}"
    );
    assert!(
        message.contains("injected release transaction failure"),
        "{message}"
    );
    assert_eq!(state.active_transaction(), None);
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 1, 0)
    );
    clear_current_thread_transaction_for_test();
}

#[test]
fn mvcc_snapshot_workspace_clear_combines_authority_and_snapshot_finish_errors() {
    clear_current_thread_transaction_for_test();
    let runtime = TransactionRegionRuntime::new_for_test();
    let visibility = runtime.visibility_for_test();
    let mut state = TransactionState::default();
    state.begin_with_region_runtime(&runtime).unwrap();
    runtime.fail_release_transaction_once_for_test();
    visibility.fail_finish_snapshot_once_for_test().unwrap();

    let error = state.clear_active().unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("injected release transaction failure"),
        "{message}"
    );
    assert!(
        message.contains("injected snapshot finish failure"),
        "{message}"
    );
    assert_eq!(state.active_transaction(), None);
    assert_eq!(
        visibility.snapshot_lifecycle_counts_for_test().unwrap(),
        (0, 1, 0, 1)
    );
    clear_current_thread_transaction_for_test();
}

#[cfg(any(feature = "transaction-cc-optimistic-validation", feature = "transaction-cc-timestamp-ordering"))]
mod deferred;
#[cfg(any(feature = "transaction-cc-nowait-abort", feature = "transaction-cc-strict-2pl"))]
mod eager_conflict;
#[cfg(feature = "transaction-cc-lockbased")]
mod lock_based;
#[cfg(not(feature = "transaction-address-offset"))]
mod object_table_addressing;
#[cfg(feature = "transaction-address-offset")]
mod offset;
#[cfg(feature = "transaction-cc-optimistic-validation")]
mod optimistic_validation;
#[cfg(any(feature = "transaction-cc-lockbased", feature = "transaction-cc-wound-wait"))]
mod preemptive;
#[cfg(feature = "transaction-cc-wait-die")]
mod wait_die;

/// An `after_commit_lp` failure leaves the commit point acknowledged: the
/// commit is durable. The MVCC driver must not roll it back (the rule of
/// `CommitRollback::finish_on_error`) but quarantine the Store, and
/// recovery then finds the committed value.
#[test]
fn mvcc_failure_after_the_acknowledged_commit_point_keeps_the_durable_commit() {
    clear_current_thread_transaction_for_test();
    let mut config = crate::Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = crate::Engine::new(&config).unwrap();
    let module = transaction_test_module(
        &engine,
        r#"
            (module
              (type $s (tstruct (field (mut i32))))
              (pglobal $root (mut (tref null $s)) (tref.null $s))
              (tfunc (export "set") (param i32)
                (tglobal.set $root (tstruct.new $s (local.get 0))))
              (tfunc (export "value") (result i32)
                (tstruct.get $s 0 (tref.cast_read (tglobal.get $root)))))
        "#,
    );
    let directory = tempfile::tempdir().unwrap();
    let memory = directory.path().join("memory");
    let log = directory.path().join("log");
    let mut store = crate::Store::new(&engine, ());
    store
        .create_transaction_storage(&module, &memory, &log, 64)
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let set = instance
        .get_typed_func::<i32, ()>(&mut store, "set")
        .unwrap();
    set.call(&mut store, 10).unwrap();
    store
        .transaction_state_mut()
        .fail_next_after_commit_lp_for_test();
    let error = format!("{:#}", set.call(&mut store, 777).unwrap_err());
    assert!(
        error.contains("injected failure after the acknowledged commit point"),
        "{error}"
    );
    assert!(error.contains("rollback not attempted"), "{error}");
    assert!(
        store.transaction_state().publication_requires_recovery(),
        "the durable commit was rolled back"
    );
    drop(store);
    clear_current_thread_transaction_for_test();

    let mut store = crate::Store::new(&engine, ());
    store
        .open_transaction_storage(&module, &memory, &log)
        .unwrap();
    let instance = crate::Instance::new(&mut store, &module, &[]).unwrap();
    let value = instance
        .get_typed_func::<(), i32>(&mut store, "value")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    assert_eq!(value, 777);
    clear_current_thread_transaction_for_test();
}
