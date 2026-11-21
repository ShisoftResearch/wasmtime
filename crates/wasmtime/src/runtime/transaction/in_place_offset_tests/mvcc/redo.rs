//! Redo + MVCC over offset homes: the control seal and the installs a
//! snapshot holds back (design 2026-11-20 §2.7, install before the seal).
//!
//! Recovery replays only log entries after the selected control seal's cut
//! (`control_activation`), so every committed image whose entry lies before
//! the cut must be in its home when the seal is written. Under MVCC an open
//! snapshot older than a commit holds that commit's image out of its home;
//! the control slice then reports itself blocked (the GC call returns
//! incomplete) and a later call retries, so the cycle completes once the
//! snapshot ends.

use super::{gc_open, homes, version_at};
use crate::prelude::*;
use crate::runtime::transaction::clear_current_thread_transaction_on_drop_for_test;
use crate::runtime::transaction::in_place_gc_tests::{open_marking, stepping};
use crate::runtime::transaction::in_place_home_tests::{call, get};
use crate::runtime::transaction::in_place_mvcc_tests::runtime;
use crate::runtime::transaction::visibility::{SelectedVisibility, Visibility};

/// A commit during marking under an older snapshot: its image stays out of
/// its home, so the cycle cannot seal while the snapshot is open (every call
/// returns incomplete at the control step, the image stays uninstalled and
/// the store still answers the snapshot with the base; no transaction enters
/// meanwhile). When the snapshot ends the image installs and the same cycle
/// completes; a reopen keeps the committed value, in the same homes unless
/// the cycle ends with the offset moving epoch (`transaction-gc-offset-moving`),
/// which then moves every home.
#[test]
fn a_control_seal_waits_for_the_installs_a_snapshot_holds() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let directory = tempfile::tempdir()?;
    let before;
    {
        let (mut store, instance) = gc_open(directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        let seeded = homes(&store)?;
        // A second child (the first becomes garbage) gives marking more
        // than one slice, so transactions run between its slices.
        call(&mut store, &instance, "link", 2)?;
        before = homes(&store)?;
        let child = *before.keys().find(|id| !seeded.contains_key(id)).context("the child")?;
        open_marking(&mut store)?;
        let visibility = runtime(&store).visibility();
        let snapshot = visibility.begin_snapshot()?;
        let ts = SelectedVisibility::snapshot_timestamp(&snapshot);
        call(&mut store, &instance, "set_child", 7)?;
        let held = runtime(&store).home_store_counters().context("counters")?;
        assert_eq!(held.preimage_entries, 1, "the commit's image waits: {held:?}");
        for _ in 0..2_000 {
            let report = store.transaction_persistent_gc(stepping())?;
            ensure!(!report.complete, "the cycle sealed over an uninstalled image");
        }
        assert_eq!(
            store.transaction_state().gc_postmark_for_test().as_deref(),
            Some("Control"),
            "the cycle waits at its control step"
        );
        let still = runtime(&store).home_store_counters().context("counters")?;
        assert_eq!(still.preimage_entries, 1, "{still:?}");
        assert_eq!(version_at(&store, child, ts)?, 102, "the snapshot's version is the base");
        // Post-mark steps are exclusive (M03 3.9): while the seal waits, no
        // transaction enters, in any Store; the snapshot's holder can still
        // end it.
        let refused = format!("{:#}", get(&mut store, &instance).unwrap_err());
        assert!(refused.contains("durable persistent GC must finish before mutation"), "{refused}");
        visibility.finish_snapshot(snapshot)?;
        let mut completed = false;
        for _ in 0..100_000 {
            if store.transaction_persistent_gc(stepping())?.complete {
                completed = true;
                break;
            }
        }
        ensure!(completed, "the cycle did not complete after the snapshot ended");
        let done = runtime(&store).home_store_counters().context("counters")?;
        assert_eq!(done.preimage_entries, 0, "{done:?}");
        assert_eq!(get(&mut store, &instance)?, (2, 7));
    }
    let (mut store, instance) = gc_open(directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (2, 7));
    let after = homes(&store)?;
    let moved = crate::runtime::transaction::TransactionPersistentCollector::RetainedGraph
        .runs_moving_epoch();
    for (id, home) in &after {
        assert_eq!(before.get(id) == Some(home), !moved, "{id:?}: moved {moved}");
    }
    Ok(())
}
