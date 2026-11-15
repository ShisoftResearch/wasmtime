//! Two real mapped regions, using the measurement fixture's production scan.
use super::*;
use crate::runtime::transaction::durable_gc_measurement_tests::{multi_store, route};
use alloc::collections::BTreeSet;

// Inspect authenticated resident source coordinates rather than assuming that
// selecting an output region actually placed a committed object there.
fn source_regions(store: &Store<()>) -> Result<BTreeSet<u32>> {
    let state = store.transaction_state();
    let runtime = state
        .shared_region_runtime_for_publication()
        .context("multi-region fixture lacks runtime")?;
    let mut regions = BTreeSet::new();
    let mut after = None;
    while let Some((id, entry)) = runtime.next_persistent_directory_candidate(after)? {
        let entry = entry.context("persistent directory entry disappeared")?;
        regions.insert(
            state
                .durable_log
                .describe_gc_resident_object_extent(&entry)?
                .address()
                .region,
        );
        after = Some(id);
    }
    Ok(regions)
}

#[cfg_attr(
    any(feature = "transaction-logging-undo", feature = "transaction-logging-redo"),
    ignore = "needs GC behaviour in-place (Undo/Redo) logging excludes: retained or interleaved collection, compaction, control capture or versioned objects"
)]
#[test]
fn interleaved_gc_two_regions_from_carried_baseline_reopen_and_reclaim() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let paths = [directory.path().join("zero"), directory.path().join("one")];
    let blocks = 256;
    let (engine, module) = engine()?;
    let mut store = multi_store(&engine, &module, &paths, true, blocks)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "seed")?
        .call(&mut store, 256)?;
    route(&mut store, &paths, blocks, 1)?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "set")?
        .call(&mut store, 15)?;
    assert_eq!(source_regions(&store)?, BTreeSet::from([0, 1]));

    // Establish and reopen a genuine C authority before taking E. This tests
    // reconstruction from carried copies, not just ordinary LP/body history.
    let baseline = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    assert!(baseline.complete);
    drop(store);
    let mut store = multi_store(&engine, &module, &paths, false, blocks)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    let mut observed_c = false;
    store
        .transaction_state()
        .durable_log
        .with_recovered_region_snapshot(&mut |recovered, _| {
            let selected = recovered
                .selected_control()
                .context("baseline GC did not publish C authority")?;
            assert!(selected.copies().next().is_some());
            observed_c = true;
            Ok(())
        })?;
    assert!(observed_c);
    assert_eq!(source_regions(&store)?, BTreeSet::from([0, 1]));
    assert_eq!(result(&mut store, &instance, "value")?, 15);
    assert_eq!(result(&mut store, &instance, "alias")?, 1);

    // Route before capturing E; keep the same backend throughout the cycle.
    // The fixture changes no collector admission or source-retirement guards.
    route(&mut store, &paths, blocks, 1)?;
    let opened = drive_open(&mut store)?;
    assert!(opened.epoch > baseline.epoch);
    instance
        .get_typed_func::<(), ()>(&mut store, "move")?
        .call(&mut store, ())?;
    instance
        .get_typed_func::<i32, ()>(&mut store, "replace_array")?
        .call(&mut store, 64)?;
    let before = all_versions(&store)?;
    instance
        .get_typed_func::<(), ()>(&mut store, "extra")?
        .call(&mut store, ())?;
    let after = all_versions(&store)?;
    let fresh = after
        .keys()
        .filter(|id| !before.contains_key(id))
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(fresh.len(), 1);
    let extra = fresh[0];
    instance
        .get_typed_func::<(), ()>(&mut store, "clear_extra")?
        .call(&mut store, ())?;

    let mut completed = false;
    let mut saw_closing = false;
    let mut writes = 0;
    let mut expected = 15;
    for _ in 0..100_000 {
        let report = store.transaction_persistent_gc(increments())?;
        assert_eq!(report.epoch, opened.epoch);
        if report.complete {
            assert!(report.transactions_allowed);
            completed = true;
            break;
        }
        if report.transactions_allowed {
            expected = 200 + writes;
            instance
                .get_typed_func::<i32, ()>(&mut store, "set")?
                .call(&mut store, expected)?;
            writes += 1;
        } else {
            saw_closing = true;
        }
    }
    assert!(completed && writes > 0 && saw_closing);
    assert_eq!(result(&mut store, &instance, "value")?, expected);
    assert_eq!(result(&mut store, &instance, "moved")?, 7);
    assert_eq!(result(&mut store, &instance, "alias")?, 1);
    assert_eq!(result(&mut store, &instance, "array_other")?, 1);
    assert!(all_versions(&store)?.contains_key(&extra));

    // Reopen before the next cycle: recovery's resident root filter must not
    // hide the floating post-E publication from the complete inventory.
    drop(store);
    let mut store = multi_store(&engine, &module, &paths, false, blocks)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(result(&mut store, &instance, "value")?, expected);
    assert_eq!(result(&mut store, &instance, "moved")?, 7);
    assert_eq!(result(&mut store, &instance, "alias")?, 1);
    assert_eq!(result(&mut store, &instance, "array_other")?, 1);
    assert!(all_versions(&store)?.contains_key(&extra));
    let next = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    assert!(next.complete && next.epoch > opened.epoch);
    assert!(!all_versions(&store)?.contains_key(&extra));

    drop(store);
    let mut store = multi_store(&engine, &module, &paths, false, blocks)?;
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(result(&mut store, &instance, "value")?, expected);
    assert_eq!(result(&mut store, &instance, "moved")?, 7);
    assert_eq!(result(&mut store, &instance, "alias")?, 1);
    assert_eq!(result(&mut store, &instance, "array_other")?, 1);
    assert!(!all_versions(&store)?.contains_key(&extra));
    Ok(())
}
