//! Redo + MVCC (step 6b of `docs/shisoft/2026-11-19-inplace-mvcc-gc-design.md`):
//! one regression test per rule of "Step 6b rules" whose schedule the real
//! commit path can express. Each replays the minimal trace of a case of
//! `tests/transaction_gc_tla/inplace_version_store/InPlaceMvccRedo.tla`
//! (named in the test's comment). The tests shared with Undo + MVCC are in
//! `in_place_mvcc_tests`, which runs under both schemes.

use super::home_versions::BytesRead;
use super::in_place_home_tests::{call, get, module};
use super::in_place_mvcc_tests::{
    LAST_IN_PLACE_FAULT, begin_suspended, call_get, counters, finish, home_pair, oop_module,
    oop_root, read_in, root_id, root_offset, runtime, visible, within,
};
use super::object_heap::decode_record_bytes;
use super::{ObjectPayload, ObjectValue, clear_current_thread_transaction_on_drop_for_test};
use crate::prelude::*;
use crate::{Instance, Store};

fn open(directory: &std::path::Path, create: bool) -> Result<(Store<()>, Instance)> {
    let (engine, module) = module()?;
    super::in_place_home_tests::open(&engine, &module, directory, create)
}

fn first_field(bytes: &[u8]) -> Result<i32> {
    let ObjectPayload::Struct(values) = decode_record_bytes(bytes)? else {
        bail!("a struct");
    };
    match values.first() {
        Some(ObjectValue::I32(v)) => Ok(*v),
        other => bail!("unexpected first field {other:?}"),
    }
}

/// Rules 1 and 5 (`witness_redo_mvcc_uninstalled_read`,
/// `witness_redo_mvcc_partial_install`): a snapshot reads an uninstalled image;
/// an older one reads the installed base (the home, read under the shard
/// lock); a current reader sees the newest image. When the oldest snapshot
/// ends, the install proceeds only up to the next snapshot, leaving the
/// newer image uninstalled; when that one ends, the rest installs.
#[test]
fn snapshots_read_uninstalled_images_and_installs_follow_the_horizon() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 2)?;
    assert_eq!(home_pair(&store)?, (2, 2), "no snapshot: the image installs at once");

    let oldest = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 3)?;
    let middle = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 4)?;
    call(&mut store, &instance, "set", 5)?;
    let newest = begin_suspended(&mut store)?;
    assert_eq!(home_pair(&store)?, (2, 2), "the oldest snapshot pins the base");
    assert_eq!(get(&mut store, &instance)?, (5, 5), "current readers see the newest image");
    assert_eq!(read_in(&mut store, &instance, oldest)?, (2, 2));
    assert_eq!(read_in(&mut store, &instance, middle)?, (3, 3));
    assert_eq!(read_in(&mut store, &instance, newest)?, (5, 5));
    let held = counters(&store);
    assert_eq!(held.preimage_entries, 3, "three uninstalled images: {held:?}");
    assert!(held.installs_deferred_by_snapshot >= 3, "{held:?}");
    assert!(held.snapshot_home_reads >= 1, "{held:?}");
    assert!(held.snapshot_reads_from_store >= 3, "{held:?}");

    // The horizon moves to `middle` (stamp of 3): 3 installs, 4 and 5 wait.
    finish(&mut store, oldest)?;
    assert_eq!(home_pair(&store)?, (3, 3), "install up to the next snapshot only");
    assert_eq!(read_in(&mut store, &instance, middle)?, (3, 3));
    assert_eq!(read_in(&mut store, &instance, newest)?, (5, 5));
    // The horizon moves to `newest` (stamp of 5): 5 installs, 4 is superseded.
    finish(&mut store, middle)?;
    assert_eq!(home_pair(&store)?, (5, 5));
    let installed = counters(&store);
    assert!(installed.installs_superseded >= 1, "{installed:?}");
    assert!(installed.images_superseded_uninstalled >= 1, "{installed:?}");
    assert_eq!(installed.preimage_entries, 0, "{installed:?}");
    assert_eq!(read_in(&mut store, &instance, newest)?, (5, 5));
    finish(&mut store, newest)?;
    let done = counters(&store);
    assert_eq!(done.preimage_bytes_held, 0, "{done:?}");
    // Rule 9 (no unbounded retention): every deferred group retired.
    assert_eq!(done.redo_groups_retained, 0, "{done:?}");
    assert!(done.redo_groups_retained_peak >= 1, "{done:?}");
    Ok(())
}

/// Scaling fix G4: another Store's drain installs this Store's image and
/// takes the region's one drain request. This Store's next transaction end,
/// with no request pending, still retires the chunks of the commit whose
/// image was installed; before, only a service point polled them, and a
/// transaction end reached one only while a request was pending.
#[test]
fn a_transaction_end_retires_its_stores_commits_installed_elsewhere() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let directory = tempfile::tempdir()?;
    let (engine, module) = module()?;
    let (mut store, instance) =
        super::in_place_home_tests::open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    let mut other = Store::new(&engine, ());
    other.adopt_shared_runtime_for_test(runtime(&store))?;
    other
        .transaction_object_table_mut()
        .install_recovered_type_layouts(store.transaction_object_table().type_layouts())?;
    let _other_instance = Instance::new(&mut other, &module, &[])?;
    let retained = |store: &Store<()>| counters(store).redo_groups_retained;

    // The other Store's snapshot holds the image of 2 back.
    let pin = begin_suspended(&mut other)?;
    call(&mut store, &instance, "set", 2)?;
    assert_eq!(home_pair(&store)?, (1, 1));
    assert_eq!(retained(&store), 1);
    // Its end: its own drain installs 2 and takes the request. The group is
    // complete, but only this Store can retire its chunks.
    finish(&mut other, pin)?;
    assert_eq!(home_pair(&store)?, (2, 2));
    assert_eq!(retained(&store), 1);
    let home = runtime(&store);
    let home = home.home_versions().unwrap();
    assert!(!home.install_service_requested());
    assert_eq!(home.uninstalled_entries(), 0);

    // A transaction of this Store that writes nothing: no request is made
    // (nothing is uninstalled), and its end retires the group.
    let idle = begin_suspended(&mut store)?;
    finish(&mut store, idle)?;
    let done = counters(&store);
    assert_eq!(done.redo_groups_retained, 0, "{done:?}");
    assert_eq!(done.preimage_entries, 0, "{done:?}");
    assert_eq!(get(&mut store, &instance)?, (2, 2));
    Ok(())
}

/// Rule 7 (`witness_redo_mvcc_conflict_uninstalled`): certification sees a
/// committed image that is not installed: the home still holds the version
/// the late transaction read, only the store knows of the newer commit.
#[test]
fn certification_counts_uninstalled_images() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    let late = begin_suspended(&mut store)?;
    assert_eq!(read_in(&mut store, &instance, late)?, (1, 1));
    call(&mut store, &instance, "set", 2)?;
    assert_eq!(home_pair(&store)?, (1, 1), "the late snapshot keeps 2 uninstalled");
    assert_eq!(counters(&store).preimage_entries, 1);
    let result = within(&mut store, late, |store| call(store, &instance, "set", 9))
        .and_then(|()| super::in_place_mvcc_tests::commit(&mut store, &instance, late));
    let error = format!("{:#}", result.unwrap_err());
    assert!(
        super::in_place_mvcc_tests::is_conflict(&error),
        "the uninstalled commit was not certified against: {error}"
    );
    if store.transaction_state().active_transaction().is_some()
        || store.transaction_state().transaction_is_open(late)
    {
        let _ = finish(&mut store, late);
    }
    assert_eq!(get(&mut store, &instance)?, (2, 2), "the lost update committed");
    assert_eq!(home_pair(&store)?, (2, 2));
    Ok(())
}

/// Rule 3 (`witness_redo_mvcc_oop_over_uninstalled`, controls
/// `bad_redo_no_freeze`, `bad_redo_abort_flips_head`,
/// `bad_redo_install_after_oop`): an out-of-place publication of an object
/// whose newest committed image is not installed. Aborted first: the frozen
/// entry (below the uninstalled image) flips back and the image still
/// installs. Then committed: snapshots keep reading the frozen base and the
/// dead image, the image is never installed into the new record, and its
/// install group is retired as superseded (rule 9).
#[test]
fn out_of_place_publication_over_an_uninstalled_image_then_abort() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = oop_module()?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) =
        super::in_place_home_tests::open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 2)?;
    let id = oop_root(&store)?;
    let runtime = runtime(&store);
    let home_store = runtime.home_versions().unwrap().clone();
    let base = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 3)?;
    assert_eq!(call_get(&mut store, &instance)?, 3);
    call(&mut store, &instance, "make_volatile", 9)?;
    let record = root_offset(&store, id)?;
    let chain_before = home_store.chain_len(id);

    // Aborted out-of-place publication.
    runtime
        .visibility()
        .runtime()
        .fail_commit_once_for_test(LAST_IN_PLACE_FAULT)?;
    assert!(call(&mut store, &instance, "set_and_promote", 4).is_err());
    assert_eq!(root_offset(&store, id)?, record, "the aborted publication moved the root");
    assert_eq!(home_store.chain_len(id), chain_before, "the abort left an entry");
    assert_eq!(call_get(&mut store, &instance)?, 3, "the uninstalled image is current again");
    assert_eq!(within(&mut store, base, |s| call_get(s, &instance))?, 2);

    // Committed out-of-place publication over the uninstalled image 3.
    //
    // Under D1 (offsets) the promotion commit writes the root in place over
    // image 3 instead: no out-of-place version and no dead image exist, the
    // base still answers the old snapshot and image 5 supersedes image 3.
    // The aborted commit's birth of the volatile object is forgotten (rule
    // B, `offset_repromotion_tests`), so the same object is promoted again.
    let d1 = super::in_place_mvcc_tests::promotion_commits_stay_in_place();
    call(&mut store, &instance, "set_and_promote", 5)?;
    super::in_place_mvcc_tests::assert_promotion_placement(record, root_offset(&store, id)?, "the root");
    assert_eq!(call_get(&mut store, &instance)?, 5);
    assert_eq!(
        within(&mut store, base, |s| call_get(s, &instance))?,
        2,
        "the frozen base answers the old snapshot"
    );
    let published = counters(&store);
    assert_eq!(
        published.images_dead_after_out_of_place,
        u64::from(!d1),
        "image 3 is dead for install and recovery (out of place only): {published:?}"
    );
    finish(&mut store, base)?;
    assert_eq!(call_get(&mut store, &instance)?, 5, "an old image was installed over the new record");
    let done = counters(&store);
    assert_eq!(done.preimage_entries, 0, "{done:?}");
    assert_eq!(done.redo_groups_retained, 0, "{done:?}");
    // A reopen (recovery replays the newest committed image of the current
    // record only) keeps the out-of-place version.
    drop((store, instance, runtime, home_store));
    let (mut store, instance) =
        super::in_place_home_tests::open(&engine, &module, directory.path(), false)?;
    assert_eq!(call_get(&mut store, &instance)?, 5);
    Ok(())
}

/// Rule 8 (`witness_redo_mvcc_marker_uninstalled`, control
/// `bad_redo_marker_reads_home`): an image committed before E but held out
/// of its home by a snapshot is the E version; the marker's E read through
/// the store returns it, although the home holds the older base. A post-E
/// image is invisible at E. Once the snapshot ends the pre-E image installs
/// (E allows it) and the post-E image waits for the pin.
#[test]
fn the_marker_reads_an_uninstalled_pre_e_image() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(directory.path(), true)?;
    call(&mut store, &instance, "seed", 1)?;
    let id = root_id(&store)?;
    let runtime = runtime(&store);
    let home_store = runtime.home_versions().unwrap().clone();
    store.transaction_state().attach_home_store_source();
    let snapshot = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 2)?;
    assert_eq!(home_pair(&store)?, (1, 1));
    let e = visible(&store)?;
    runtime.home_gc_pins().unwrap().pin(11, e);
    let read_e = || -> Result<i32> {
        match home_store.read_bytes(id, e).map_err(|e| format_err!("{e}"))? {
            BytesRead::Overlay(bytes) => first_field(&bytes),
            BytesRead::Home(bytes) => first_field(&bytes),
            other => bail!("unexpected E read {other:?}"),
        }
    };
    assert_eq!(read_e()?, 2, "the marker read the home instead of the pre-E image");
    call(&mut store, &instance, "set", 3)?;
    assert_eq!(read_e()?, 2, "a post-E image is visible at E");

    finish(&mut store, snapshot)?;
    assert_eq!(home_pair(&store)?, (2, 2), "the pre-E image installs under the E pin");
    assert_eq!(read_e()?, 2);
    assert_eq!(get(&mut store, &instance)?, (3, 3));
    let pinned = counters(&store);
    assert_eq!(pinned.preimage_entries, 1, "the E pin holds the post-E image: {pinned:?}");
    assert!(pinned.installs_blocked_by_gc_pin >= 1, "{pinned:?}");

    assert!(runtime.home_gc_pins().unwrap().release(11));
    runtime.request_install_service();
    assert_eq!(get(&mut store, &instance)?, (3, 3));
    assert_eq!(home_pair(&store)?, (3, 3));
    Ok(())
}

const CRASH_CHILD: &str =
    "runtime::transaction::in_place_mvcc_redo_tests::crash_with_uninstalled_images_child";
const CRASH_DIRECTORY: &str = "WASMTIME_INPLACE_MVCC_REDO_CRASH_DIRECTORY";
const CRASH_OUT_OF_PLACE: &str = "WASMTIME_INPLACE_MVCC_REDO_CRASH_OUT_OF_PLACE";

/// Runs inside a child process only: open snapshots hold committed images
/// out of their homes, then the process dies without any cleanup. With
/// `CRASH_OUT_OF_PLACE`, the last commit publishes the object out of place
/// over an uninstalled image.
#[test]
#[ignore = "child process for the Redo + MVCC crash tests"]
fn crash_with_uninstalled_images_child() -> Result<()> {
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let directory = std::path::PathBuf::from(std::env::var_os(CRASH_DIRECTORY).context("directory")?);
    let (engine, module) = oop_module()?;
    let (mut store, instance) =
        super::in_place_home_tests::open(&engine, &module, &directory, true)?;
    call(&mut store, &instance, "seed", 1)?;
    call(&mut store, &instance, "set", 2)?;
    let _old = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 3)?;
    let _middle = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 4)?;
    ensure!(
        counters(&store).preimage_entries == 2,
        "the snapshots did not hold the images back"
    );
    if std::env::var_os(CRASH_OUT_OF_PLACE).is_some() {
        call(&mut store, &instance, "make_volatile", 9)?;
        call(&mut store, &instance, "set_and_promote", 5)?;
    }
    std::process::exit(77)
}

fn run_crash_child(directory: &std::path::Path, out_of_place: bool) -> Result<()> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args([
            "--exact",
            CRASH_CHILD,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CRASH_DIRECTORY, directory)
        .env_remove("WASMTIME_TX_CRASH_BEFORE_COMMIT_LP")
        .env_remove("WASMTIME_TX_CRASH_AFTER_COMMIT_LP");
    if out_of_place {
        command.env(CRASH_OUT_OF_PLACE, "1");
    } else {
        command.env_remove(CRASH_OUT_OF_PLACE);
    }
    let output = command.output()?;
    ensure!(
        output.status.code() == Some(77),
        "the child did not stop where it should: {:?}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// Rule 9, recovery (`witness_redo_mvcc_replay`, control
/// `bad_redo_replay_oldest`): after a crash with two committed images held
/// out of their home by snapshots, recovery replays the newest committed
/// image; the RAM store starts empty and serves snapshots again.
#[test]
fn recovery_replays_the_newest_uninstalled_image() -> Result<()> {
    let directory = tempfile::tempdir()?;
    run_crash_child(directory.path(), false)?;
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = oop_module()?;
    let (mut store, instance) =
        super::in_place_home_tests::open(&engine, &module, directory.path(), false)?;
    assert_eq!(call_get(&mut store, &instance)?, 4, "recovery did not replay the newest image");
    let c = counters(&store);
    assert_eq!(
        (c.chains_resident, c.preimage_entries, c.preimage_bytes_held),
        (0, 0, 0),
        "the recovered store must start empty: {c:?}"
    );
    let old = begin_suspended(&mut store)?;
    call(&mut store, &instance, "set", 6)?;
    assert_eq!(within(&mut store, old, |s| call_get(s, &instance))?, 4);
    finish(&mut store, old)?;
    assert_eq!(call_get(&mut store, &instance)?, 6);
    Ok(())
}

/// Rule 9, recovery identity (`witness_redo_mvcc_replay_skipped`, control
/// `bad_redo_replay_ignores_record`): the last commit published the object
/// out of place over uninstalled images. After a crash, recovery must not
/// replay an image of the old record over the new one.
#[test]
fn recovery_skips_images_older_than_an_out_of_place_version() -> Result<()> {
    let directory = tempfile::tempdir()?;
    run_crash_child(directory.path(), true)?;
    let _clear = clear_current_thread_transaction_on_drop_for_test();
    let (engine, module) = oop_module()?;
    let (mut store, instance) =
        super::in_place_home_tests::open(&engine, &module, directory.path(), false)?;
    assert_eq!(
        call_get(&mut store, &instance)?,
        5,
        "recovery replayed an image of the old record over the out-of-place version"
    );
    call(&mut store, &instance, "set", 7)?;
    assert_eq!(call_get(&mut store, &instance)?, 7);
    Ok(())
}
