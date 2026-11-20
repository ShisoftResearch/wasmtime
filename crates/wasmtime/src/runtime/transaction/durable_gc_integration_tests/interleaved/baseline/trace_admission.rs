//! Owned-E polls preserve MVCC history; F must re-enter full admission.
use super::*;
use crate::AsContextMut;
use crate::runtime::transaction::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT;
use crate::runtime::transaction::visibility::TransactionVisibility;

/// Productive one-slice calls these fixtures may take to reach a phase: the
/// bound on progress, which load does not change. Measured alone on Genoa
/// (MVCC build): 160 for the owned-E trace, 146 and 39 for the private F
/// preparation rounds. Time bounds only a stall (see `GcTestPollBudget`).
const TRACE_ADMISSION_PRODUCTIVE_LIMIT: u64 = 2048;

/// MVCC history held outside the domains: under Undo and Redo the versions
/// of objects updated in place live in the region's home version store (its
/// entries and resident chains). Zero for every other scheme (no store is
/// attached to the MVCC runtime).
fn in_place_history(runtime: &crate::runtime::transaction::MvccRuntime) -> u64 {
    runtime.in_place_store().map_or(0, |store| {
        let c = store.snapshot();
        c.preimage_entries + c.chains_resident
    })
}

/// Whether the cycle's E pin still holds in-place versions (Undo, Redo).
fn in_place_pinned(store: &Store<()>) -> bool {
    store
        .transaction_state()
        .shared_region_runtime_for_publication()
        .and_then(|runtime| runtime.gc_e_pin_stamp())
        .is_some()
}

/// Committed object versions retained for MVCC readers. Object-table builds
/// keep them in MVCC payload chains; offset builds keep the physical versions
/// in the direct-chain registry and have no object payload chains.
fn history_for_test<T>(
    store: &mut Store<T>,
    runtime: &crate::runtime::transaction::MvccRuntime,
) -> Result<usize> {
    let history = runtime.total_version_count_for_test()?;
    #[cfg(feature = "transaction-address-offset")]
    let history = history
        + store
            .as_context_mut()
            .0
            .transaction_region_runtime()
            .direct_chain()
            .member_count_for_test()?;
    #[cfg(not(feature = "transaction-address-offset"))]
    let _ = store;
    Ok(history)
}

#[test]
fn interleaved_gc_trace_admission_preserves_history_until_full_f_admission() -> Result<()> {
    let (engine, module) = engine()?;
    let directory = tempfile::tempdir()?;
    let mut profile = file_profile(
        directory.path(),
        TransactionStorageMode::Create { log_blocks: 128 },
    );
    profile.persistent_collector = TransactionPersistentCollector::RetainedGraph;
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(&module, &profile)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 1024)?;
    drive_open(&mut store)?;
    let visibility = store
        .as_context_mut()
        .0
        .transaction_region_runtime()
        .visibility();
    let runtime = visibility.runtime().clone();
    let write = instance.get_typed_func::<i32, ()>(&mut store, "set")?;
    write.call(&mut store, 100)?;
    write.call(&mut store, 101)?;
    assert!(
        instance
            .get_typed_func::<(), ()>(&mut store, "abort")?
            .call(&mut store, ())
            .is_err()
    );
    assert_eq!(result(&mut store, &instance, "value")?, 101);
    assert_eq!(store.transaction_state().durable_gc_phase(), "mark");

    let before = runtime.coordinator_metadata_for_test()?;
    let history = history_for_test(&mut store, &runtime)?;
    let in_place = in_place_history(&runtime);
    assert!(history as u64 + in_place > 0);
    assert!(before.visible_timestamp > before.baseline_timestamp);

    // Step 7: E-only marking admits with a live snapshot and with a pending
    // commit (a trace admission), and like any E-only call it rebases
    // nothing. Finish registrations directly so these checks do not prune
    // any history. (Before step 7 both calls were refused.)
    let snapshot = visibility.begin_snapshot()?;
    let report = store.transaction_persistent_gc(increments())?;
    assert!(!report.complete);
    assert_eq!(history_for_test(&mut store, &runtime)?, history);
    assert_eq!(in_place_history(&runtime), in_place);
    snapshot.finish()?;
    let (_commit, mut pending) = runtime.begin_pending_commit()?;
    let report = store.transaction_persistent_gc(increments())?;
    assert!(!report.complete);
    pending.abort()?;
    assert_eq!(runtime.coordinator_metadata_for_test()?, before);
    let counters = visibility.gc_snapshot_counters()?;
    assert!(counters.trace_admissions >= 2 && counters.trace_admissions_with_snapshots >= 1);
    assert_eq!(history_for_test(&mut store, &runtime)?, history);
    assert_eq!(in_place_history(&runtime), in_place);

    let mut polls = GcTestPollBudget::new(
        "owned-E trace".into(),
        TRACE_ADMISSION_PRODUCTIVE_LIMIT,
        TRANSACTION_TEST_GATE_TIMEOUT,
    );
    let mut preserved_polls = 0;
    loop {
        let report = store.transaction_persistent_gc(increments())?;
        polls.observe(report.clone())?;
        let metadata = runtime.coordinator_metadata_for_test()?;
        assert_eq!(metadata, before);
        assert_eq!(history_for_test(&mut store, &runtime)?, history);
        assert_eq!(in_place_history(&runtime), in_place);
        preserved_polls += 1;
        assert!(!report.complete);
        assert_eq!(report.retained_close_nanos, 0);
        assert_eq!(report.resident_cleanup_nanos, 0);
        assert_eq!(report.whole_dead_nanos, 0);
        assert_eq!(report.mixed_clean_nanos, 0);
        assert_eq!(report.control_prepare_calls, 0);
        if store.transaction_state().durable_gc_phase() == "seal" {
            // E completed, but the trace-only invocation must stop before
            // creating F closing state, publishing its seal, or cleaning up.
            assert_eq!(
                store.transaction_state().retained_gc_closing_for_test(),
                (false, false)
            );
            break;
        }
        assert_eq!(store.transaction_state().durable_gc_phase(), "mark");
        polls.pending().context("owned-E trace stalled")?;
    }
    assert!(
        preserved_polls > 1,
        "fixture must exercise repeated E admission"
    );

    let first_f = store.transaction_persistent_gc(increments())?;
    let rebased = runtime.coordinator_metadata_for_test()?;
    assert_eq!(rebased.visible_timestamp, before.visible_timestamp);
    if in_place_pinned(&store) {
        // In-place homes: no full rebase while the cycle's E pin is held
        // (step 7, `InPlaceMvccGuard.tla`); it runs once the pin ends.
        assert_eq!(rebased.baseline_timestamp, before.baseline_timestamp);
    } else {
        assert_eq!(rebased.baseline_timestamp, before.visible_timestamp);
        // MVCC payload chains are pruned by the rebase. Offset builds keep their
        // physical versions in the direct-chain registry, which the rebase leaves
        // alone (nonmoving GC reclaims the storage, not the registry).
        assert_eq!(runtime.total_version_count_for_test()?, 0);
        assert_eq!(runtime.total_version_chain_count_for_test()?, 0);
        assert_eq!(in_place_history(&runtime), 0);
    }

    // An unbounded full admission still completes the remainder in one call.
    if !first_f.complete {
        let report = store.transaction_persistent_gc(TransactionPersistentGcConfig {
            interleave_transactions: true,
            ..Default::default()
        })?;
        assert!(report.complete);
    }
    let finished = runtime.coordinator_metadata_for_test()?;
    assert_eq!(finished.baseline_timestamp, before.visible_timestamp);
    assert_eq!(runtime.total_version_count_for_test()?, 0);
    assert_eq!(runtime.total_version_chain_count_for_test()?, 0);
    assert_eq!(in_place_history(&runtime), 0);
    assert_eq!(result(&mut store, &instance, "value")?, 101);
    assert_eq!(result(&mut store, &instance, "alias")?, 1);
    drop(store);

    // Reopen with the collector the storage was created for (Undo's default
    // collector is Reference).
    let mut reopened = Store::new(&engine, ());
    profile.storage = file_profile(directory.path(), TransactionStorageMode::Open).storage;
    reopened.configure_transaction_components(&module, &profile)?;
    let instance = Instance::new(&mut reopened, &module, &[])?;
    assert_eq!(result(&mut reopened, &instance, "value")?, 101);
    assert_eq!(result(&mut reopened, &instance, "alias")?, 1);
    Ok(())
}

#[test]
fn interleaved_gc_private_f_preparation_preserves_history_until_handoff() -> Result<()> {
    for collector in [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::ParallelSnapshot,
    ] {
        if !collector.is_available() {
            continue;
        }
        let (engine, module) = engine()?;
        let directory = tempfile::tempdir()?;
        let mut profile = file_profile(
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 128 },
        );
        profile.persistent_collector = collector;
        let mut store = Store::new(&engine, ());
        store.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        instance
            .get_typed_func::<i32, ()>(&mut store, "seed")?
            .call(&mut store, 64)?;
        let write = instance.get_typed_func::<i32, ()>(&mut store, "set")?;
        let runtime = store
            .as_context_mut()
            .0
            .transaction_region_runtime()
            .visibility()
            .runtime()
            .clone();
        for (round, limit) in [(0, 1), (1, 2)] {
            let mut gc_budget = GcTestPollBudget::new(
                format!("private F preparation round {round}"),
                TRACE_ADMISSION_PRODUCTIVE_LIMIT,
                TRANSACTION_TEST_GATE_TIMEOUT,
            );
            while !store
                .transaction_state()
                .owns_retained_preparation(increments())
            {
                let report = store.transaction_persistent_gc(increments())?;
                gc_budget.observe(report.clone())?;
                assert!(!report.complete);
                gc_budget.pending()?;
            }
            write.call(&mut store, 300 + round * 10)?;
            write.call(&mut store, 301 + round * 10)?;
            let before = runtime.coordinator_metadata_for_test()?;
            let history = history_for_test(&mut store, &runtime)?;
            let in_place = in_place_history(&runtime);
            assert!(history as u64 + in_place > 0);
            assert!(before.visible_timestamp > before.baseline_timestamp);
            let visibility = store
                .as_context_mut()
                .0
                .transaction_region_runtime()
                .visibility();
            // Step 7: a one-slice private preparation call admits with a live
            // snapshot or a pending commit (it was refused before) and keeps
            // the history, as every preparation poll does.
            let mut polls = 0;
            let snapshot = visibility.begin_snapshot()?;
            if store
                .transaction_state()
                .owns_retained_preparation(increments())
            {
                store.transaction_persistent_gc(increments())?;
                polls += 1;
            }
            snapshot.finish()?;
            let (_, mut pending) = runtime.begin_pending_commit()?;
            if store
                .transaction_state()
                .owns_retained_preparation(increments())
            {
                store.transaction_persistent_gc(increments())?;
                polls += 1;
            }
            pending.abort()?;
            assert_eq!(runtime.coordinator_metadata_for_test()?, before);
            assert_eq!(history_for_test(&mut store, &runtime)?, history);
            assert_eq!(in_place_history(&runtime), in_place);

            if limit == 1 {
                while store
                    .transaction_state()
                    .owns_retained_preparation(increments())
                {
                    let report = store.transaction_persistent_gc(increments())?;
                    assert_eq!(runtime.coordinator_metadata_for_test()?, before);
                    assert_eq!(history_for_test(&mut store, &runtime)?, history);
                    assert_eq!(in_place_history(&runtime), in_place);
                    assert_eq!(report.root_inventories, 0);
                    assert_eq!(report.control_prepare_calls, 0);
                    assert!(!report.complete && report.transactions_allowed);
                    polls += 1;
                    gc_budget.observe(report)?;
                    gc_budget.pending()?;
                }
                assert!(polls > 1);
            }
            // Handoff and multi-slice preparation both require fresh roots and
            // full rebase, even though one-slice private preparation did not.
            let report = store.transaction_persistent_gc(TransactionPersistentGcConfig {
                max_slices: Some(limit),
                ..increments()
            })?;
            assert_eq!(report.root_inventories, 1);
            let rebased = runtime.coordinator_metadata_for_test()?;
            if in_place_pinned(&store) {
                // In-place homes: the rebase waits for the E pin to end
                // (step 7, `InPlaceMvccGuard.tla`).
                assert_eq!(rebased.baseline_timestamp, before.baseline_timestamp);
            } else {
                assert_eq!(rebased.baseline_timestamp, before.visible_timestamp);
                // MVCC payload chains are pruned by the rebase. Offset builds keep their
                // physical versions in the direct-chain registry, which the rebase leaves
                // alone (nonmoving GC reclaims the storage, not the registry).
                assert_eq!(runtime.total_version_count_for_test()?, 0);
                assert_eq!(in_place_history(&runtime), 0);
            }
            if !report.complete {
                assert!(
                    store
                        .transaction_persistent_gc(TransactionPersistentGcConfig {
                            interleave_transactions: true,
                            ..Default::default()
                        })?
                        .complete
                );
            }
            let finished = runtime.coordinator_metadata_for_test()?;
            assert_eq!(finished.baseline_timestamp, before.visible_timestamp);
            assert_eq!(runtime.total_version_count_for_test()?, 0);
            assert_eq!(in_place_history(&runtime), 0);
            assert_eq!(result(&mut store, &instance, "value")?, 301 + round * 10);
            assert_eq!(result(&mut store, &instance, "alias")?, 1);
        }
        drop(store);
        profile.storage = file_profile(directory.path(), TransactionStorageMode::Open).storage;
        let mut reopened = Store::new(&engine, ());
        reopened.configure_transaction_components(&module, &profile)?;
        let instance = Instance::new(&mut reopened, &module, &[])?;
        assert_eq!(result(&mut reopened, &instance, "value")?, 311);
        assert_eq!(result(&mut reopened, &instance, "alias")?, 1);
    }
    Ok(())
}
