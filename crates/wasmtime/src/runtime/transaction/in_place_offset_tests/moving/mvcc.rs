//! The moving epoch over in-place homes under MVCC: a snapshot never spans a
//! move. While one is open the epoch needs the full barrier it cannot take
//! (`DirectMoveDeferral::Snapshot`), so the cycle completes and skips it;
//! the snapshot keeps reading its versions. Once it ends the next cycle
//! moves, and a snapshot that begins after the move reads its versions
//! through the store keyed by the new words. A GC call admits no transaction
//! of its own Store, so the snapshots are bare registrations on the region's
//! visibility (as in `in_place_offset_tests::mvcc`).

use super::{call, collect_with_move, deferral, get, homes, open};
use crate::prelude::*;
use crate::runtime::transaction::in_place_gc_tests::{open_marking, runtime, stepping};
use crate::runtime::transaction::in_place_mvcc_tests::root_id;
use crate::runtime::transaction::in_place_offset_tests::mvcc::version_at;
use crate::runtime::transaction::visibility::{SelectedVisibility, Visibility};
use crate::runtime::transaction::clear_current_thread_transaction_on_drop_for_test;

#[test]
fn a_snapshot_defers_the_move_and_reads_across_the_later_one() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let directory = tempfile::tempdir()?;
    let path = directory.path();
    {
        let (mut store, instance) = open(path, true)?;
        call(&mut store, &instance, "seed", 1)?;
        call(&mut store, &instance, "set_child", 7)?;
        let root = root_id(&store)?;
        let child = *homes(&store)?
            .keys()
            .find(|id| **id != root)
            .context("the seed has a child")?;
        let before = homes(&store)?;
        open_marking(&mut store)?;
        let visibility = runtime(&store).visibility();
        let snapshot = visibility.begin_snapshot()?;
        let counted = runtime(&store);
        let skipped = || {
            counted
                .home_store_counters()
                .unwrap()
                .moving_epochs_skipped_snapshot
        };
        let skipped_before = skipped();
        let mut completed = None;
        for _ in 0..100_000 {
            let report = store.transaction_persistent_gc(stepping())?;
            if report.complete {
                completed = Some(report);
                break;
            }
        }
        let report = completed.context("the cycle did not complete beside the snapshot")?;
        assert_eq!(report.copied_objects, 0, "the epoch ran beside a snapshot: {report:?}");
        assert_eq!(homes(&store)?, before, "a home moved beside a snapshot");
        assert_eq!(skipped(), skipped_before + 1, "the skip is reported by cause");
        assert_eq!(deferral(&mut store)?.as_deref(), Some("Snapshot"));
        assert_eq!(get(&mut store, &instance)?, (1, 7));
        visibility.finish_snapshot(snapshot)?;
        assert_eq!(deferral(&mut store)?, None);
        collect_with_move(&mut store)?;
        let moved = homes(&store)?;
        // A snapshot after the move: a later commit keeps its version in the
        // store, keyed by the child's new home.
        let later = visibility.begin_snapshot()?;
        let ts = SelectedVisibility::snapshot_timestamp(&later);
        call(&mut store, &instance, "set_child", 9)?;
        assert_eq!(version_at(&store, child, ts)?, 7, "the snapshot's version");
        assert_eq!(get(&mut store, &instance)?, (1, 9));
        assert_eq!(homes(&store)?, moved, "a commit after the move moved a home");
        visibility.finish_snapshot(later)?;
        assert_eq!(get(&mut store, &instance)?, (1, 9));
    }
    for _ in 0..2 {
        let (mut store, instance) = open(path, false)?;
        assert_eq!(get(&mut store, &instance)?, (1, 9));
    }
    Ok(())
}
