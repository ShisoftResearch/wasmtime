//! The offset moving epoch over in-place homes
//! (`docs/shisoft/2026-11-20-inplace-offset-design.md` §2.8, phase 4), Undo
//! and Redo.
//!
//! A completed cycle of a relocating collector ends with the epoch, which
//! copies every live home to a fresh location and rewrites every word. Over
//! in-place homes it runs only with the home version store drained and every
//! image body of this runtime retired, and is skipped otherwise
//! (`state::DirectMoveDeferral`): a version keyed by an old word, or an image
//! whose payload holds old words, must not outlive the move. The moving seal
//! is a control seal, so recovery under it replays no image logged before
//! its cut. Its carriers certify each copy's frame, not its payload: commits
//! after the move overwrite the copies in place (`GC_CERTIFIES_PAYLOAD`).
//!
//! Model: `tests/transaction_gc_tla/inplace_offset_homes` (`Move*`,
//! `bad_move_*`).

use super::assert_singleton_home;
use crate::prelude::*;
use crate::runtime::transaction::in_place_gc_tests::{open_marking, profile, runtime, stepping};
use crate::runtime::transaction::{ObjectId, TransactionPersistentCollector};
use crate::{
    Config, Engine, Instance, Module, Store, TransactionPersistentGcConfig,
    TransactionPersistentGcReport, TransactionStorageMode,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[cfg(feature = "transaction-mvcc")]
mod mvcc;

/// A root and its child. `back` writes a reference in place (the child names
/// the root again), so the child's image holds the root's word: the image the
/// model's `bad_move_replays_old_image_redo` replays after the move.
const PROGRAM: &str = r#"(module
  (rec (type $N (tstruct (field (mut i32)) (field (mut (tref null $N))))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $list (mut (tref null $N)) (tref.null $N))
  (tfunc (export "grow") (param i32)
    (local $l (tref null $N))
    (local.set $l (tglobal.get $list))
    (block $done
      (loop $next
        (br_if $done (i32.eqz (local.get 0)))
        (local.set $l (tstruct.new $N (local.get 0) (local.get $l)))
        (local.set 0 (i32.sub (local.get 0) (i32.const 1)))
        (br $next)))
    (tglobal.set $list (local.get $l)))
  (tfunc (export "seed") (param i32)
    (tglobal.set $root
      (tstruct.new $N (local.get 0) (tstruct.new $N (local.get 0) (tref.null $N)))))
  (tfunc (export "set_root") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "set_child") (param i32)
    (tstruct.set $N 0
      (tref.cast_write (tstruct.get $N 1 (tref.cast_read (tglobal.get $root))))
      (local.get 0)))
  (tfunc (export "back") (param i32)
    (tstruct.set $N 1
      (tref.cast_write (tstruct.get $N 1 (tref.cast_read (tglobal.get $root))))
      (tglobal.get $root)))
  (tfunc (export "link") (param i32)
    (tstruct.set $N 1 (tref.cast_write (tglobal.get $root))
      (tstruct.new $N (local.get 0) (tref.null $N))))
  (tfunc (export "get") (result i32 i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root)))
    (tstruct.get $N 0
      (tref.cast_read (tstruct.get $N 1 (tref.cast_read (tglobal.get $root))))))
  (tfunc (export "back_value") (result i32)
    (tstruct.get $N 0
      (tref.cast_read
        (tstruct.get $N 1
          (tref.cast_read (tstruct.get $N 1 (tref.cast_read (tglobal.get $root)))))))))"#;

fn module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, PROGRAM)?;
    Ok((engine, module))
}

/// A Store over `directory` with the relocating `RetainedGraph` collector
/// (in-place homes default to the reference collector, which never moves).
fn open(directory: &Path, create: bool) -> Result<(Store<()>, Instance)> {
    let (engine, module) = module()?;
    let mode = if create {
        TransactionStorageMode::Create { log_blocks: 256 }
    } else {
        TransactionStorageMode::Open
    };
    let mut store = Store::new(&engine, ());
    store.configure_transaction_components(
        &module,
        &profile(directory, mode, TransactionPersistentCollector::RetainedGraph),
    )?;
    let instance = Instance::new(&mut store, &module, &[])?;
    Ok((store, instance))
}

fn call(store: &mut Store<()>, instance: &Instance, name: &str, value: i32) -> Result<()> {
    instance
        .get_typed_func::<i32, ()>(&mut *store, name)?
        .call(&mut *store, value)
}

fn get(store: &mut Store<()>, instance: &Instance) -> Result<(i32, i32)> {
    instance
        .get_typed_func::<(), (i32, i32)>(&mut *store, "get")?
        .call(&mut *store, ())
}

fn back_value(store: &mut Store<()>, instance: &Instance) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, "back_value")?
        .call(&mut *store, ())
}

/// Every persistent object's home (its one record).
fn homes(store: &Store<()>) -> Result<BTreeMap<ObjectId, u64>> {
    let objects = store.transaction_object_table();
    let mut homes = BTreeMap::new();
    for id in objects.persistent_object_ids()? {
        if let Some(offset) = objects.mapped_record_offset_for_test(id)? {
            homes.insert(id, offset);
        }
    }
    Ok(homes)
}

/// Every home is a singleton chain (no forward cell, no predecessor): the
/// frame check every in-place write makes.
fn assert_singleton_homes(directory: &Path, homes: &BTreeMap<ObjectId, u64>) -> Result<()> {
    for (id, home) in homes {
        assert_singleton_home(&directory.join("log"), *home)
            .with_context(|| format!("{id:?} at {home}"))?;
    }
    Ok(())
}

/// One unbounded GC call.
fn collect(store: &mut Store<()>) -> Result<TransactionPersistentGcReport> {
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    ensure!(report.complete, "an unbounded GC call did not complete");
    Ok(report)
}

/// The cause the moving epoch would wait for now, as its name.
fn deferral(store: &mut Store<()>) -> Result<Option<String>> {
    Ok(store
        .transaction_state_mut()
        .direct_move_deferral()?
        .map(|cause| format!("{cause:?}")))
}

/// An unbounded GC call that skips the epoch: the cycle completes, nothing
/// is copied and no home moves.
fn collect_without_move(store: &mut Store<()>) -> Result<()> {
    let before = homes(store)?;
    let report = collect(store)?;
    assert_eq!(report.copied_objects, 0, "the epoch ran: {report:?}");
    assert_eq!(homes(store)?, before, "a home moved");
    Ok(())
}

/// An unbounded GC call that runs the epoch: every live home moves. (The
/// frames are checked by `assert_singleton_homes` once the Store is gone:
/// the log file belongs to its runtime while it is open.)
fn collect_with_move(store: &mut Store<()>) -> Result<()> {
    let before = homes(store)?;
    let report = collect(store)?;
    assert!(
        report.copied_objects >= 2,
        "the epoch did not copy the live graph: {report:?}"
    );
    let after = homes(store)?;
    assert_eq!(
        after.keys().collect::<Vec<_>>(),
        before.keys().collect::<Vec<_>>(),
        "the move changed the live set"
    );
    for (id, home) in &after {
        assert_ne!(Some(home), before.get(id), "{id:?} kept its home");
    }
    Ok(())
}

/// The epoch copies every home, rewrites every word (the child's back edge
/// included), and later commits overwrite the new homes in place. Two reopens
/// select the new homes, and a second move after more commits does the same.
#[test]
fn a_move_relocates_the_homes_and_later_commits_stay_in_place() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path();
    let moved;
    {
        let (mut store, instance) = open(path, true)?;
        call(&mut store, &instance, "seed", 1)?;
        call(&mut store, &instance, "set_child", 5)?;
        call(&mut store, &instance, "back", 0)?;
        call(&mut store, &instance, "set_root", 2)?;
        assert_eq!(deferral(&mut store)?, None);
        collect_with_move(&mut store)?;
        moved = homes(&store)?;
        assert_eq!(get(&mut store, &instance)?, (2, 5));
        assert_eq!(back_value(&mut store, &instance)?, 2);
        call(&mut store, &instance, "set_root", 3)?;
        call(&mut store, &instance, "set_child", 6)?;
        assert_eq!(homes(&store)?, moved, "a commit after the move moved a home");
        assert_eq!(back_value(&mut store, &instance)?, 3);
    }
    for _ in 0..2 {
        let (mut store, instance) = open(path, false)?;
        assert_eq!(get(&mut store, &instance)?, (3, 6));
        assert_eq!(back_value(&mut store, &instance)?, 3);
        assert_eq!(homes(&store)?, moved, "a reopen selected other homes");
    }
    assert_singleton_homes(path, &moved)?;
    {
        let (mut store, instance) = open(path, false)?;
        call(&mut store, &instance, "set_child", 7)?;
        collect_with_move(&mut store)?;
        call(&mut store, &instance, "set_root", 4)?;
        assert_eq!(get(&mut store, &instance)?, (4, 7));
    }
    let (mut store, instance) = open(path, false)?;
    assert_eq!(get(&mut store, &instance)?, (4, 7));
    assert_eq!(back_value(&mut store, &instance)?, 4);
    Ok(())
}

/// A promotion after a move links a record born after the moving seal: the
/// seal's cold validation (every reopen) must not read the copies' payloads,
/// whose edges now name an object outside the moved graph.
#[test]
fn a_promotion_after_a_move_survives_reopens() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path();
    {
        let (mut store, instance) = open(path, true)?;
        call(&mut store, &instance, "seed", 1)?;
        collect_with_move(&mut store)?;
        call(&mut store, &instance, "link", 40)?;
        call(&mut store, &instance, "set_root", 41)?;
        assert_eq!(get(&mut store, &instance)?, (41, 40));
    }
    for _ in 0..2 {
        let (mut store, instance) = open(path, false)?;
        assert_eq!(get(&mut store, &instance)?, (41, 40));
        let selected = homes(&store)?;
        drop((store, instance));
        assert_singleton_homes(path, &selected)?;
    }
    let (mut store, instance) = open(path, false)?;
    collect_with_move(&mut store)?;
    assert_eq!(get(&mut store, &instance)?, (41, 40));
    Ok(())
}

/// Relocating an unfinished exclusive trace (`transaction_persistent_gc_relocate`;
/// no E pin is held, since no commit runs while it is unfinished) copies
/// every home, and the carried trace binding validates frames at reopen. The
/// cycle then completes and its epoch moves the homes again; later commits
/// stay in place and two reopens agree.
#[test]
fn an_unfinished_exclusive_trace_is_relocated_over_in_place_homes() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path();
    // The smallest budgets, and a list of extra nodes, so marking takes
    // many slices (as `transaction_direct_gc::tests::overlap`).
    let bounded = |max_slices| TransactionPersistentGcConfig {
        slice_bytes: 56,
        slice_work: 1,
        slices_per_batch: 1,
        metadata_work: 1,
        max_slices,
        ..Default::default()
    };
    let selected;
    {
        let (mut store, instance) = open(path, true)?;
        call(&mut store, &instance, "seed", 1)?;
        call(&mut store, &instance, "grow", 16)?;
        call(&mut store, &instance, "set_child", 8)?;
        call(&mut store, &instance, "back", 0)?;
        let mut marking = false;
        for _ in 0..20_000 {
            let report = store.transaction_persistent_gc(bounded(Some(1)))?;
            ensure!(!report.complete, "the trace ended before marking was durable");
            if matches!(
                store.transaction_state().committed_gc_progress_for_test(),
                Some((crate::runtime::transaction::durable_gc::GcPhase::Marking, _, _))
            ) {
                marking = true;
                break;
            }
        }
        ensure!(marking, "the trace never reached durable marking");
        assert!(!runtime(&store).home_gc_pin_held(), "an exclusive trace pins no E view");
        let before = homes(&store)?;
        let relocated = store.transaction_persistent_gc_relocate()?;
        assert!(relocated.copied_objects >= 2, "{relocated:?}");
        for (id, home) in &homes(&store)? {
            assert_ne!(Some(home), before.get(id), "{id:?} kept its home");
        }
        let mut done = false;
        for _ in 0..100_000 {
            if store.transaction_persistent_gc(bounded(None))?.complete {
                done = true;
                break;
            }
        }
        ensure!(done, "the cycle never completed");
        assert_eq!(get(&mut store, &instance)?, (1, 8));
        assert_eq!(back_value(&mut store, &instance)?, 1);
        call(&mut store, &instance, "set_child", 9)?;
        selected = homes(&store)?;
    }
    for _ in 0..2 {
        let (mut store, instance) = open(path, false)?;
        assert_eq!(get(&mut store, &instance)?, (1, 9));
        assert_eq!(back_value(&mut store, &instance)?, 1);
        assert_eq!(homes(&store)?, selected);
    }
    assert_singleton_homes(path, &selected)
}

/// Deferral, GC E pin (one this test takes, which the cycle's end does not
/// release; an unfinished cycle's own pin is held only while marking is
/// interleaved, when no relocation is admitted): the cycle completes and
/// skips its epoch; once the pin ends the next cycle moves.
#[test]
fn a_held_gc_pin_defers_the_move() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path();
    let (mut store, instance) = open(path, true)?;
    call(&mut store, &instance, "seed", 1)?;
    // The first call bootstraps the epoch's control, which the pin would
    // defer too (its seal is a recovery cut).
    collect_with_move(&mut store)?;
    let pins = runtime(&store);
    let e = pins.home_versions().context("a home version store")?.clock_now();
    pins.home_gc_pins().context("GC pins")?.pin(u64::MAX, e);
    assert_eq!(deferral(&mut store)?.as_deref(), Some("GcPin"));
    let before = pins.home_store_counters().unwrap();
    collect_without_move(&mut store)?;
    let after = pins.home_store_counters().unwrap();
    assert_eq!(
        after.moving_epochs_skipped_gc_pin,
        before.moving_epochs_skipped_gc_pin + 1,
        "the skip is reported by cause"
    );
    assert!(pins.home_gc_pins().unwrap().release(u64::MAX));
    assert_eq!(deferral(&mut store)?, None);
    collect_with_move(&mut store)?;
    assert_eq!(get(&mut store, &instance)?, (1, 1));
    Ok(())
}

/// Deferral, the causes left after the drain (an uninstalled image, a version
/// the store still holds, an image body not retired), each standing alone:
/// the state is staged in the store's counters, which are what the epoch
/// reads, since no real commit leaves them behind once the drain ran (an
/// install or a retirement that failed would). The epoch is skipped while one
/// holds and runs once none does. (An uninstalled image also keeps a cycle
/// from sealing under Redo, phase 2, so that cause is checked without a
/// cycle.)
#[test]
fn each_drain_cause_defers_the_move() -> Result<()> {
    use core::sync::atomic::{AtomicU64, Ordering};
    let directory = tempfile::tempdir()?;
    let path = directory.path();
    let (mut store, instance) = open(path, true)?;
    call(&mut store, &instance, "seed", 1)?;
    collect_with_move(&mut store)?;
    let homes_store = runtime(&store)
        .home_versions()
        .context("a home version store")?
        .clone();
    let counters = homes_store.counters();
    let causes: [(&str, &AtomicU64); 3] = [
        ("UninstalledImage", &counters.preimage_entries),
        ("StoreVersions", &counters.chains_resident),
        ("ImageBody", &counters.redo_groups_retained),
    ];
    let skipped = |cause: &str| {
        let c = homes_store.snapshot();
        match cause {
            "StoreVersions" => c.moving_epochs_skipped_store_versions,
            "ImageBody" => c.moving_epochs_skipped_image_body,
            _ => c.moving_epochs_skipped_uninstalled_image,
        }
    };
    for (cause, counter) in causes {
        counter.fetch_add(1, Ordering::AcqRel);
        assert_eq!(deferral(&mut store)?.as_deref(), Some(cause));
        if cause != "UninstalledImage" {
            let before = skipped(cause);
            collect_without_move(&mut store)?;
            assert_eq!(skipped(cause), before + 1, "{cause}: the skip is reported");
        }
        counter.fetch_sub(1, Ordering::AcqRel);
        assert_eq!(deferral(&mut store)?, None, "{cause}");
        call(&mut store, &instance, "set_child", 2)?;
        collect_with_move(&mut store)?;
    }
    assert_eq!(get(&mut store, &instance)?, (1, 2));
    drop((store, instance));
    let (mut store, instance) = open(path, false)?;
    assert_eq!(get(&mut store, &instance)?, (1, 2));
    Ok(())
}

// ---- crash matrix (subprocess cuts, `moving_test_crash`)

const CHILD_TEST: &str =
    "runtime::transaction::in_place_offset_tests::moving::in_place_move_crash_child";
const CHILD_DIRECTORY: &str = "WASMTIME_INPLACE_MOVE_TEST_DIRECTORY";
const CRASH_ENV: &str = "WASMTIME_DIRECT_MOVE_CRASH_AT";
/// The epoch's cuts: before its seal, after the seal, after the RAM install,
/// during the retirement of the old homes; `None` lets the move finish.
const CUTS: [Option<&str>; 5] = [
    Some("before-seal"),
    Some("after-seal"),
    Some("after-ram"),
    Some("during-retire"),
    None,
];

fn child(directory: &Path, cut: Option<&str>) -> Result<Output> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args([
            "--exact",
            CHILD_TEST,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_DIRECTORY, directory)
        .env_remove(CRASH_ENV);
    if let Some(cut) = cut {
        command.env(CRASH_ENV, cut);
    }
    Ok(command.output()?)
}

/// Subprocess entry: commits whose images are installed and retired before
/// the move (among them the child's back edge, whose image holds the root's
/// pre-move word), then a GC call whose epoch the cut ends. Writes the homes
/// before the move.
#[test]
#[ignore = "subprocess entry of the in-place moving crash matrix"]
fn in_place_move_crash_child() -> Result<()> {
    let directory =
        PathBuf::from(std::env::var_os(CHILD_DIRECTORY).context("missing child directory")?);
    let (mut store, instance) = open(&directory, true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set_child", 5)?;
    call(&mut store, &instance, "back", 0)?;
    call(&mut store, &instance, "set_root", 2)?;
    let before = homes(&store)?
        .into_iter()
        .map(|(id, home)| (id.object_index, home))
        .collect::<BTreeMap<u64, u64>>();
    std::fs::write(directory.join("homes.json"), serde_json::to_vec(&before)?)?;
    assert_eq!(deferral(&mut store)?, None, "the drain left a cause");
    collect(&mut store)?;
    ensure!(
        std::env::var_os(CRASH_ENV).is_none(),
        "the epoch did not reach the requested crash cut"
    );
    Ok(())
}

/// Crash matrix of the epoch over in-place homes (Undo and Redo): a crash
/// before the seal keeps the old homes; a crash after it selects the copies,
/// whose words recovery must not overwrite with a pre-move image (the
/// model's `bad_move_replays_old_image_redo`: the child's back edge). Each
/// case reopens twice with in-place commits between, and a later GC call
/// moves (or finishes the interrupted retirement) and keeps the values.
#[test]
fn in_place_move_crash_matrix_recovers_and_reopens_twice() -> Result<()> {
    for cut in CUTS {
        let directory = tempfile::tempdir()?;
        let path = directory.path();
        let output = child(path, cut)?;
        let out = || {
            format!(
                "{cut:?}:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        };
        match cut {
            Some(_) => assert_eq!(output.status.code(), Some(77), "{}", out()),
            None => assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{}",
                out()
            ),
        }
        let before: BTreeMap<u64, u64> =
            serde_json::from_slice(&std::fs::read(path.join("homes.json"))?)?;
        let selected = {
            let (mut store, instance) = open(path, false)?;
            assert_eq!(get(&mut store, &instance)?, (2, 5), "{cut:?}");
            assert_eq!(back_value(&mut store, &instance)?, 2, "{cut:?}");
            let selected = homes(&store)?;
            let kept = selected
                .iter()
                .filter(|(id, home)| before.get(&id.object_index) == Some(home))
                .count();
            if cut == Some("before-seal") {
                assert_eq!(kept, before.len(), "{cut:?}: the unsealed move was selected");
            } else {
                assert_eq!(kept, 0, "{cut:?}: the sealed move was not selected");
            }
            call(&mut store, &instance, "set_child", 6)?;
            call(&mut store, &instance, "set_root", 3)?;
            assert_eq!(homes(&store)?, selected, "{cut:?}: a commit moved a home");
            selected
        };
        assert_singleton_homes(path, &selected)?;
        {
            let (mut store, instance) = open(path, false)?;
            assert_eq!(get(&mut store, &instance)?, (3, 6), "{cut:?}");
            assert_eq!(back_value(&mut store, &instance)?, 3, "{cut:?}");
            assert_eq!(homes(&store)?, selected, "{cut:?}");
            let report = collect(&mut store)?;
            let _ = report;
            call(&mut store, &instance, "set_child", 7)?;
            assert_eq!(get(&mut store, &instance)?, (3, 7), "{cut:?}");
            assert_eq!(back_value(&mut store, &instance)?, 3, "{cut:?}");
        }
        let (mut store, instance) = open(path, false)?;
        assert_eq!(get(&mut store, &instance)?, (3, 7), "{cut:?}");
        assert_eq!(back_value(&mut store, &instance)?, 3, "{cut:?}");
        let last = homes(&store)?;
        drop((store, instance));
        assert_singleton_homes(path, &last)?;
    }
    Ok(())
}
