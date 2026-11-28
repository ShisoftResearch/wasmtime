//! Commits after a persistent GC cost what they cost before it
//! (`docs/shisoft/2026-11-28-gc-after-commit-slowdown.md`, finding F4 of the
//! comparison-matrix smoke).
//!
//! A GC cycle that runs a control capture installs selected control authority
//! (an append policy) in every region, and it stays installed. The
//! per-transaction publication bootstrap used to treat any installed policy as
//! "not current", so every later commit rescanned the whole region twice
//! (about 3 ms each on Optane, against a 40 µs commit). The check here is
//! structural: it counts bootstraps that a production build runs as a full
//! scan (`publication_binding::bootstrap_counter`), which must not grow with
//! the number of commits after a cycle. Test builds still run the full scan
//! behind every skip and fail if it finds another floor or authority.

use super::in_place_home_tests::{call, get, module, open};
use super::persist::publication_binding::bootstrap_counter;
use crate::TransactionPersistentGcConfig;
use crate::prelude::*;

const COMMITS: i32 = 16;

#[test]
fn commits_after_persistent_gc_do_not_rescan_the_region() -> Result<()> {
    let capture_runs = super::components::derived::CONTROL_CAPTURE_RUNS;
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let mut value = 1;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", value)?;
        value += 1;
        call(&mut store, &instance, "set", value)?;
        let _ = bootstrap_counter::take();
        for _ in 0..COMMITS {
            value += 1;
            call(&mut store, &instance, "set", value)?;
        }
        let (before, skipped) = bootstrap_counter::take();
        ensure!(
            before == 0 && skipped >= COMMITS as u64,
            "steady commits before any GC rescanned: {before} full, {skipped} skipped"
        );
        for cycle in 0..2 {
            let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
            ensure!(report.complete, "cycle {cycle} did not complete");
            // Builds whose cycles run a control capture leave an installed
            // policy behind, the state this test is about.
            ensure!(
                !capture_runs || report.control_prepare_calls > 0,
                "cycle {cycle} ran no control capture: {report:?}"
            );
            let _ = bootstrap_counter::take();
            // The first commit under a newly installed authority may rescan
            // once per bootstrap call (target preparation and the commit's own
            // allocator check).
            value += 1;
            call(&mut store, &instance, "set", value)?;
            let (first, _) = bootstrap_counter::take();
            ensure!(first <= 2, "cycle {cycle}: first commit rescanned {first} times");
            for _ in 0..COMMITS {
                value += 1;
                call(&mut store, &instance, "set", value)?;
            }
            let (after, skipped) = bootstrap_counter::take();
            ensure!(
                after == 0 && skipped >= COMMITS as u64,
                "cycle {cycle}: {COMMITS} commits after GC rescanned {after} times \
                 ({skipped} skipped); before it: {before}"
            );
            ensure!(get(&mut store, &instance)? == (value, value));
        }
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    ensure!(get(&mut store, &instance)? == (value, value));
    Ok(())
}
