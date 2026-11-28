//! In-place object homes (Undo/Redo logging) and, for comparison, Zero.
//!
//! Under Undo and Redo a committed persistent object keeps one durable home:
//! later commits overwrite it in place instead of appending a new version.
//! Under Zero every commit appends a new version at a new location.

use crate::prelude::*;
use crate::{Config, Engine, Instance, Module, Store, TransactionLoggingScheme};
use std::path::Path;

pub(super) const PROGRAM: &str = r#"(module
  (type $N (tstruct (field (mut i32)) (field (mut i32))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (param i32)
    (tglobal.set $root (tstruct.new $N (local.get 0) (local.get 0))))
  (tfunc (export "set") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tstruct.set $N 1 (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "get") (result i32 i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root)))
    (tstruct.get $N 1 (tref.cast_read (tglobal.get $root)))))"#;

pub(super) fn module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, PROGRAM)?;
    Ok((engine, module))
}

pub(super) fn open(
    engine: &Engine,
    module: &Module,
    directory: &Path,
    create: bool,
) -> Result<(Store<()>, Instance)> {
    let (memory, log) = (directory.join("memory"), directory.join("log"));
    let mut store = Store::new(engine, ());
    if create {
        store.create_transaction_storage(module, &memory, &log, 256)?;
    } else {
        store.open_transaction_storage(module, &memory, &log)?;
    }
    let instance = Instance::new(&mut store, module, &[])?;
    Ok((store, instance))
}

pub(super) fn call(
    store: &mut Store<()>,
    instance: &Instance,
    name: &str,
    value: i32,
) -> Result<()> {
    instance
        .get_typed_func::<i32, ()>(&mut *store, name)?
        .call(&mut *store, value)
}

pub(super) fn get(store: &mut Store<()>, instance: &Instance) -> Result<(i32, i32)> {
    instance
        .get_typed_func::<(), (i32, i32)>(&mut *store, "get")?
        .call(&mut *store, ())
}

pub(super) fn root_record_offset(store: &Store<()>) -> Result<u64> {
    let roots = store.transaction_state().persistent_root_ids()?;
    let root = *roots.iter().next().context("no persistent root")?;
    store
        .transaction_object_table()
        .mapped_record_offset_for_test(root)?
        .context("the root has no mapped durable record")
}

#[test]
fn committed_objects_update_in_place_or_by_new_version() -> Result<()> {
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    let in_place = TransactionLoggingScheme::compiled().in_place_objects();
    let first_offset;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 41)?;
        first_offset = root_record_offset(&store)?;
        for value in 42..=45 {
            call(&mut store, &instance, "set", value)?;
            assert_eq!(get(&mut store, &instance)?, (value, value));
            let offset = root_record_offset(&store)?;
            if in_place {
                assert_eq!(offset, first_offset, "an in-place update moved the object");
            } else {
                assert_ne!(
                    offset, first_offset,
                    "a Zero update did not append a version"
                );
            }
        }
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (45, 45));
    if in_place {
        assert_eq!(root_record_offset(&store)?, first_offset);
    }
    call(&mut store, &instance, "set", 46)?;
    drop((store, instance));
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (46, 46));
    Ok(())
}

/// Cut every flush and fence of an object update after a restart, with the
/// persistence simulator dropping every unflushed write. Both fields are
/// written by one in-place record write, so a torn home recovers as a mix
/// unless recovery rolls it back (Undo) or replays it (Redo). Zero runs the
/// same oracle on its versioned records.
fn enumerate_object_update_cuts(restart: bool) -> Result<(usize, Vec<String>)> {
    enumerate_object_update_cuts_with(restart, ObjectCutStream::AsBuilt)
}

/// The stream the cut update commits on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ObjectCutStream {
    /// Whatever the build does (a held image stream continues).
    AsBuilt,
    /// Two earlier updates hold their images in the stream, and the cut
    /// update ends it (its block has no room left): the cut commit retires
    /// every image chunk of the stream.
    EndsHeldStream,
}

fn enumerate_object_update_cuts_with(
    restart: bool,
    stream: ObjectCutStream,
) -> Result<(usize, Vec<String>)> {
    use crate::runtime::vm::block_region::persistence_sim::{Controller, Failure};
    let warm = stream == ObjectCutStream::EndsHeldStream;
    let run = |cut: Option<(usize, Failure)>,
               capacity: Option<usize>|
     -> Result<(usize, bool, (i32, i32), Option<u32>)> {
        let _capacity = capacity.map(super::state::image_stream_capacity_for_test);
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let log = directory.path().join("log");
        let (mut first, first_instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut first, &first_instance, "seed", 41)?;
        if warm {
            call(&mut first, &first_instance, "set", 40)?;
            call(&mut first, &first_instance, "set", 41)?;
        }
        let mut held = Some((first, first_instance));
        if restart {
            held = None;
        }
        // SAFETY: this test owns the files and runs every Store on this thread.
        let shadow = unsafe { Controller::attach(&log)? };
        let events;
        let acknowledged;
        let entry;
        {
            let _clear = super::clear_current_thread_transaction_on_drop_for_test();
            let (mut store, instance) = match held.take() {
                Some(held) => held,
                None => open(&engine, &module, directory.path(), false)?,
            };
            match cut {
                Some((event, failure)) => shadow.arm(event, failure),
                None => shadow.arm(usize::MAX, Failure::Before),
            }
            let result = call(&mut store, &instance, "set", 42);
            events = shadow.events();
            acknowledged = result.is_ok();
            entry = super::state::last_commit_point_entry_for_test();
            match cut {
                Some(_) if !acknowledged => {
                    if shadow.pending_words() > 0 {
                        shadow.drain_word(0)?;
                    }
                }
                Some(_) => {}
                None => result?,
            }
        }
        shadow.restore()?;
        drop(shadow);
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        Ok((events, acknowledged, get(&mut store, &instance)?, entry))
    };
    // The capacity under which the cut update, and not the earlier ones,
    // ends the stream: learned from an uncut run's commit point.
    let mut capacity = None;
    if warm {
        let (_, _, _, entry) = run(None, None)?;
        let entry = entry.context("the update published no commit point")? as usize;
        capacity = Some(2 * (entry + 1) - 1);
    }
    let (events, _, value, _) = run(None, capacity)?;
    ensure!(value == (42, 42), "uncut update lost: {value:?}");
    let mut violations = Vec::new();
    for event in 1..=events {
        for failure in [Failure::Before, Failure::After] {
            let (_, acknowledged, value, _) = run(Some((event, failure)), capacity)
                .with_context(|| format!("object update cut {event}/{events} {failure:?}"))?;
            let allowed = if acknowledged {
                value == (42, 42)
            } else {
                value == (41, 41) || value == (42, 42)
            };
            if !allowed {
                violations.push(format!(
                    "{event}/{events} {failure:?} acknowledged={acknowledged} -> {value:?}"
                ));
            }
        }
    }
    Ok((events * 2, violations))
}

#[test]
fn object_update_is_atomic_under_every_cut_after_restart() -> Result<()> {
    let (cuts, violations) = enumerate_object_update_cuts(true)?;
    eprintln!(
        "object-update-cuts scheme={:?} restart=true: {cuts} cuts, {} violations {violations:?}",
        TransactionLoggingScheme::compiled(),
        violations.len()
    );
    ensure!(
        violations.is_empty(),
        "torn or lost object updates: {violations:?}"
    );
    Ok(())
}

/// An update that ends a held image stream (two earlier updates hold their
/// images in it): cut every flush and fence, including the retirement of
/// the stream's image chunks, which the cut commit runs.
#[test]
fn object_update_is_atomic_under_every_cut_while_ending_a_held_stream() -> Result<()> {
    let (cuts, violations) =
        enumerate_object_update_cuts_with(false, ObjectCutStream::EndsHeldStream)?;
    eprintln!(
        "object-update-cuts scheme={:?} ending a held stream: {cuts} cuts, {} violations \
         {violations:?}",
        TransactionLoggingScheme::compiled(),
        violations.len()
    );
    ensure!(
        violations.is_empty(),
        "torn or lost object updates: {violations:?}"
    );
    Ok(())
}

#[test]
fn object_update_is_atomic_under_every_cut_without_restart() -> Result<()> {
    let (cuts, violations) = enumerate_object_update_cuts(false)?;
    eprintln!(
        "object-update-cuts scheme={:?} restart=false: {cuts} cuts, {} violations {violations:?}",
        TransactionLoggingScheme::compiled(),
        violations.len()
    );
    ensure!(
        violations.is_empty(),
        "torn or lost object updates: {violations:?}"
    );
    Ok(())
}

/// A commit that promotes a new object and links it from an existing home.
pub(super) const LINK_PROGRAM: &str = r#"(module
  (rec (type $N (tstruct (field (mut i32)) (field (mut (tref null $N))))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (tfunc (export "seed") (param i32)
    (tglobal.set $root
      (tstruct.new $N (local.get 0) (tstruct.new $N (local.get 0) (tref.null $N)))))
  (tfunc (export "link") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tstruct.set $N 1 (tref.cast_write (tglobal.get $root))
      (tstruct.new $N (i32.add (local.get 0) (i32.const 100)) (tref.null $N))))
  (tfunc (export "set_child") (param i32)
    (tstruct.set $N 0
      (tref.cast_write (tstruct.get $N 1 (tref.cast_read (tglobal.get $root))))
      (local.get 0)))
  (tfunc (export "get") (result i32 i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root)))
    (tstruct.get $N 0
      (tref.cast_read (tstruct.get $N 1 (tref.cast_read (tglobal.get $root)))))))"#;

pub(super) fn link_module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, LINK_PROGRAM)?;
    Ok((engine, module))
}

/// A commit that both updates a persistent object and promotes the new
/// object it now references; the child is then updated on its own. Values
/// survive reopens in every build (where the parent's record lies is the
/// addressing's business: `in_place_offset_tests` for offsets).
#[test]
fn a_promotion_and_a_home_update_share_one_commit() -> Result<()> {
    let (engine, module) = link_module()?;
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        assert_eq!(get(&mut store, &instance)?, (1, 1));
        call(&mut store, &instance, "link", 2)?;
        assert_eq!(get(&mut store, &instance)?, (2, 102));
        call(&mut store, &instance, "set_child", 7)?;
        assert_eq!(get(&mut store, &instance)?, (2, 7));
        call(&mut store, &instance, "link", 3)?;
        assert_eq!(get(&mut store, &instance)?, (3, 103));
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (3, 103));
    call(&mut store, &instance, "set_child", 9)?;
    drop((store, instance));
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (3, 9));
    Ok(())
}

/// Cut every flush and fence of the promotion + home-update commit, after a
/// restart, with unflushed writes dropped: the parent's home must never name
/// a promoted record that did not become durable, and the commit is atomic.
#[test]
fn a_promotion_and_a_home_update_are_atomic_under_every_cut() -> Result<()> {
    use crate::runtime::vm::block_region::persistence_sim::{Controller, Failure};
    let run = |cut: Option<(usize, Failure)>| -> Result<(usize, bool, (i32, i32))> {
        let (engine, module) = link_module()?;
        let directory = tempfile::tempdir()?;
        let log = directory.path().join("log");
        {
            let (mut first, instance) = open(&engine, &module, directory.path(), true)?;
            call(&mut first, &instance, "seed", 1)?;
        }
        // SAFETY: this test owns the files and runs every Store on this thread.
        let shadow = unsafe { Controller::attach(&log)? };
        let events;
        let acknowledged;
        {
            let _clear = super::clear_current_thread_transaction_on_drop_for_test();
            let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
            match cut {
                Some((event, failure)) => shadow.arm(event, failure),
                None => shadow.arm(usize::MAX, Failure::Before),
            }
            let result = call(&mut store, &instance, "link", 2);
            events = shadow.events();
            acknowledged = result.is_ok();
            match cut {
                Some(_) if !acknowledged => {
                    if shadow.pending_words() > 0 {
                        shadow.drain_word(0)?;
                    }
                }
                Some(_) => {}
                None => result?,
            }
        }
        shadow.restore()?;
        drop(shadow);
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        Ok((events, acknowledged, get(&mut store, &instance)?))
    };
    let (events, _, value) = run(None)?;
    ensure!(value == (2, 102), "uncut promotion commit lost: {value:?}");
    let mut violations = Vec::new();
    for event in 1..=events {
        for failure in [Failure::Before, Failure::After] {
            let (_, acknowledged, value) = run(Some((event, failure)))
                .with_context(|| format!("promotion commit cut {event}/{events} {failure:?}"))?;
            let allowed = if acknowledged {
                value == (2, 102)
            } else {
                value == (1, 1) || value == (2, 102)
            };
            if !allowed {
                violations.push(format!(
                    "{event}/{events} {failure:?} acknowledged={acknowledged} -> {value:?}"
                ));
            }
        }
    }
    eprintln!(
        "promotion-commit-cuts scheme={:?}: {} cuts, {} violations {violations:?}",
        TransactionLoggingScheme::compiled(),
        events * 2,
        violations.len()
    );
    ensure!(violations.is_empty(), "torn or dangling promotion commits: {violations:?}");
    Ok(())
}

pub(super) const GC_PROGRAM: &str = r#"(module
  (type $N (tstruct (field (mut i32)) (field (mut i32))))
  (type $A (tarray (mut (tref null $N))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $garbage (mut (tref null $A)) (tref.null $A))
  (tfunc (export "seed") (param i32)
    (tglobal.set $root (tstruct.new $N (local.get 0) (local.get 0))))
  (tfunc (export "fill") (param i32)
    (local $a (tref null $A)) (local $i i32)
    (local.set $a (tarray.new $A (tref.null $N) (i32.const 8192)))
    (loop $fill
      (tarray.set $A (tref.cast_write (local.get $a)) (local.get $i)
        (tstruct.new $N (local.get $i) (local.get 0)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $fill (i32.lt_u (local.get $i) (i32.const 8192))))
    (tglobal.set $garbage (local.get $a)))
  (tfunc (export "prune") (param i32) (tglobal.set $garbage (tref.null $A)))
  (tfunc (export "set") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tstruct.set $N 1 (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "get") (result i32 i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root)))
    (tstruct.get $N 1 (tref.cast_read (tglobal.get $root)))))"#;

/// Persistent GC around in-place updates. Garbage shares chunks with the
/// live root (a Store keeps one stream and data chunk across transactions).
/// A build that runs no control capture (Undo and Redo on the object table)
/// reports its post-mark steps under their own phase: none of their time is a
/// control preparation.
#[test]
fn persistent_gc_report_times_no_control_capture_that_never_runs() -> Result<()> {
    if crate::runtime::transaction::components::derived::CONTROL_CAPTURE_RUNS {
        return Ok(());
    }
    use crate::TransactionPersistentGcConfig;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GC_PROGRAM)?;
    let directory = tempfile::tempdir()?;
    let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
    call(&mut store, &instance, "seed", 41)?;
    for round in 0..3 {
        call(&mut store, &instance, "fill", round)?;
    }
    call(&mut store, &instance, "prune", 0)?;
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    ensure!(report.complete, "collection did not complete");
    ensure!(
        !report.reclaimed_chunks.is_empty(),
        "collection reclaimed nothing"
    );
    assert_eq!(report.control_prepare_calls, 0);
    assert_eq!(report.control_prepare_nanos, 0);
    assert_eq!(report.control_finalize_calls, 0);
    assert!(report.whole_dead_nanos > 0, "{report:?}");
    Ok(())
}

/// Whole dead chunks are retired. Under Undo/Redo the mixed chunk is compacted
/// in one quiescent step: the root object is copied to a new home, and later
/// updates go in place at the new home. The old chunk is not retired: it also
/// holds the committed pglobal root records, which in-place builds cannot
/// relocate (they never start control capture), so retirement skips it.
#[test]
fn persistent_gc_compacts_mixed_chunks_with_in_place_homes() -> Result<()> {
    // In-place compaction moves homes: object table only
    // (`IN_PLACE_COMPACTION`; offsets move homes only in the moving epoch).
    if !crate::runtime::transaction::components::derived::IN_PLACE_COMPACTION {
        return Ok(());
    }
    use crate::TransactionPersistentGcConfig;
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, GC_PROGRAM)?;
    let directory = tempfile::tempdir()?;
    let in_place = TransactionLoggingScheme::compiled().in_place_objects();
    let moved;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 41)?;
        // Three garbage rounds of about 1 MiB each: whole dead chunks, plus
        // the root's chunk, which also holds garbage.
        for round in 0..3 {
            call(&mut store, &instance, "fill", round)?;
        }
        call(&mut store, &instance, "set", 42)?;
        call(&mut store, &instance, "prune", 0)?;
        let before = root_record_offset(&store)?;
        let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
        ensure!(report.complete, "collection did not complete");
        ensure!(
            !report.reclaimed_chunks.is_empty(),
            "collection reclaimed nothing"
        );
        moved = root_record_offset(&store)?;
        if in_place {
            ensure!(
                report.copied_objects > 0 && moved != before,
                "the mixed chunk was not compacted: copied {}, home {before} -> {moved}",
                report.copied_objects
            );
        }
        assert_eq!(get(&mut store, &instance)?, (42, 42));
        call(&mut store, &instance, "set", 43)?;
        assert_eq!(get(&mut store, &instance)?, (43, 43));
        if in_place {
            ensure!(
                root_record_offset(&store)? == moved,
                "an update after compaction left the new home"
            );
        }
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (43, 43));
    if in_place {
        ensure!(
            root_record_offset(&store)? == moved,
            "reopen selected the old home"
        );
    }
    let report = store.transaction_persistent_gc(TransactionPersistentGcConfig::default())?;
    ensure!(report.complete, "second collection did not complete");
    call(&mut store, &instance, "set", 44)?;
    drop((store, instance));
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (44, 44));
    Ok(())
}

const LITTER_PROGRAM: &str = r#"(module
  (type $N (tstruct (field (mut i32)) (field (mut i32))))
  (type $A (tarray (mut (tref null $N))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $garbage (mut (tref null $A)) (tref.null $A))
  (tfunc (export "seed") (param i32)
    (local $a (tref null $A)) (local $i i32)
    (tglobal.set $root (tstruct.new $N (local.get 0) (local.get 0)))
    (local.set $a (tarray.new $A (tref.null $N) (i32.const 64)))
    (loop $fill
      (tarray.set $A (tref.cast_write (local.get $a)) (local.get $i)
        (tstruct.new $N (local.get $i) (local.get 0)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $fill (i32.lt_u (local.get $i) (i32.const 64))))
    (tglobal.set $garbage (local.get $a)))
  (tfunc (export "prune") (param i32) (tglobal.set $garbage (tref.null $A)))
  (tfunc (export "set") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tstruct.set $N 1 (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "get") (result i32 i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root)))
    (tstruct.get $N 1 (tref.cast_read (tglobal.get $root)))))"#;

/// Cut every flush and fence of a collection that compacts a mixed chunk (the
/// live root beside 65 dead objects) and retires it. Whatever the cut — copies
/// without their LP, LP before retirement, partway through retirement — the
/// recovered root keeps its value, a resumed collection completes, and the
/// root then takes an in-place update that survives reopen.
#[test]
fn mixed_chunk_compaction_recovers_under_every_cut() -> Result<()> {
    // In-place compaction moves homes: object table only
    // (`IN_PLACE_COMPACTION`; offsets move homes only in the moving epoch).
    if !crate::runtime::transaction::components::derived::IN_PLACE_COMPACTION {
        return Ok(());
    }
    use crate::TransactionPersistentGcConfig;
    use crate::runtime::vm::block_region::persistence_sim::{Controller, Failure};
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, LITTER_PROGRAM)?;
    let in_place = TransactionLoggingScheme::compiled().in_place_objects();
    if !in_place {
        // Zero compacts through the sliced mixed cleaner, covered elsewhere.
        // (Its collector keeps a mapping alive after a cut collection fails,
        // which this simulator refuses to restore under.)
        return Ok(());
    }
    let run = |cut: Option<(usize, Failure)>| -> Result<(usize, u64)> {
        let directory = tempfile::tempdir()?;
        {
            let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
            call(&mut store, &instance, "seed", 41)?;
            call(&mut store, &instance, "set", 42)?;
            call(&mut store, &instance, "prune", 0)?;
        }
        // SAFETY: this test owns the files and runs every Store on this thread.
        let shadow = unsafe { Controller::attach(&directory.path().join("log"))? };
        let events;
        let mut copied = 0;
        {
            let _clear = super::clear_current_thread_transaction_on_drop_for_test();
            let (mut store, _instance) = open(&engine, &module, directory.path(), false)?;
            match cut {
                Some((event, failure)) => shadow.arm(event, failure),
                None => shadow.arm(usize::MAX, Failure::Before),
            }
            let result = store.transaction_persistent_gc(TransactionPersistentGcConfig::default());
            events = shadow.events();
            match (cut, result) {
                (None, result) => {
                    let report = result?;
                    ensure!(report.complete, "uncut collection did not complete");
                    copied = report.copied_objects;
                }
                (Some(_), Ok(_)) => {}
                (Some(_), Err(_)) => {
                    if shadow.pending_words() > 0 {
                        shadow.drain_word(0)?;
                    }
                }
            }
        }
        shadow.restore()?;
        drop(shadow);
        // A cut after the collection's durable start leaves it pending. As in
        // the CXL failure tests, resume it before instantiating (instantiation
        // mutates); it completes any cut move.
        let (memory, log) = (directory.path().join("memory"), directory.path().join("log"));
        let mut store = Store::new(&engine, ());
        store
            .open_transaction_storage(&module, &memory, &log)
            .context("reopen after cut")?;
        let report = store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())
            .context("collection after cut")?;
        ensure!(report.complete, "collection after recovery did not complete");
        let instance = Instance::new(&mut store, &module, &[]).context("instantiate")?;
        ensure!(
            get(&mut store, &instance).context("read after collection")? == (42, 42),
            "root value lost"
        );
        call(&mut store, &instance, "set", 43).context("update after collection")?;
        drop((store, instance));
        let (mut store, instance) =
            open(&engine, &module, directory.path(), false).context("final reopen")?;
        ensure!(get(&mut store, &instance)? == (43, 43), "update after recovery lost");
        Ok((events, copied))
    };
    let (events, copied) = run(None)?;
    if in_place {
        ensure!(copied > 0, "the uncut collection compacted nothing");
    }
    let mut failures = Vec::new();
    for event in 1..=events {
        for failure in [Failure::Before, Failure::After] {
            if let Err(error) = run(Some((event, failure))) {
                failures.push(format!("{event}/{events} {failure:?}: {error:#}"));
            }
        }
    }
    eprintln!(
        "mixed-compaction-cuts scheme={:?}: {} cuts, {} failures {failures:?}",
        TransactionLoggingScheme::compiled(),
        events * 2,
        failures.len()
    );
    ensure!(failures.is_empty(), "compaction cut failures: {failures:?}");
    Ok(())
}

const MIXED_PROGRAM: &str = r#"(module
  (type $N (tstruct (field (mut i32)) (field (mut i32))))
  (tmemory $m 1 1)
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (tfunc $store_both (param $v i32)
    (i32.tstore $m (i32.const 64) (local.get $v))
    (i32.tstore $m (i32.const 128) (local.get $v)))
  (tfunc (export "seed") (param i32)
    (tglobal.set $root (tstruct.new $N (local.get 0) (local.get 0)))
    (tcall $store_both (local.get 0)))
  (tfunc (export "set") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tstruct.set $N 1 (tref.cast_write (tglobal.get $root)) (local.get 0))
    (tcall $store_both (local.get 0)))
  (tfunc (export "get") (result i32 i32 i32 i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root)))
    (tstruct.get $N 1 (tref.cast_read (tglobal.get $root)))
    (i32.tload $m (i32.const 64))
    (i32.tload $m (i32.const 128))))"#;

/// One transaction changes an object and two linear-memory granules. Every
/// flush and fence of both files is cut after a restart; all four values must
/// come from the same transaction. Under Undo and Redo both domains use the
/// scheme's own sequence and share its single commit point.
#[test]
fn object_and_memory_commit_atomically_under_every_cut() -> Result<()> {
    use crate::runtime::vm::block_region::persistence_sim::{Controller, Failure};
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, MIXED_PROGRAM)?;
    let get4 = |store: &mut Store<()>, instance: &Instance| -> Result<(i32, i32, i32, i32)> {
        instance
            .get_typed_func::<(), (i32, i32, i32, i32)>(&mut *store, "get")?
            .call(&mut *store, ())
    };
    // target: false cuts the log, true cuts the memory file.
    let run = |target: bool,
               cut: Option<(usize, Failure)>|
     -> Result<(usize, bool, (i32, i32, i32, i32))> {
        let directory = tempfile::tempdir()?;
        {
            let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
            call(&mut store, &instance, "seed", 41)?;
        }
        // SAFETY: this test owns the files and runs every Store on this thread.
        let log = unsafe { Controller::attach(&directory.path().join("log"))? };
        let memory = unsafe { Controller::attach(&directory.path().join("memory"))? };
        let (shadow, other) = if target {
            (&memory, &log)
        } else {
            (&log, &memory)
        };
        let events;
        let acknowledged;
        {
            let _clear = super::clear_current_thread_transaction_on_drop_for_test();
            let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
            match cut {
                Some((event, failure)) => shadow.arm(event, failure),
                None => shadow.arm(usize::MAX, Failure::Before),
            }
            other.arm(usize::MAX, Failure::Before);
            let result = call(&mut store, &instance, "set", 42);
            events = shadow.events();
            acknowledged = result.is_ok();
            match cut {
                Some(_) if !acknowledged => {
                    for controller in [&log, &memory] {
                        if controller.pending_words() > 0 {
                            controller.drain_word(0)?;
                        }
                    }
                }
                Some(_) => {}
                None => result?,
            }
        }
        memory.restore()?;
        log.restore()?;
        drop((log, memory));
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        Ok((events, acknowledged, get4(&mut store, &instance)?))
    };
    let mut cases = 0;
    let mut violations = Vec::new();
    for target in [false, true] {
        let (events, _, value) = run(target, None)?;
        ensure!(value == (42, 42, 42, 42), "uncut commit lost: {value:?}");
        for event in 1..=events {
            for failure in [Failure::Before, Failure::After] {
                let (_, acknowledged, value) =
                    run(target, Some((event, failure))).with_context(|| {
                        format!("mixed cut memory={target} {event}/{events} {failure:?}")
                    })?;
                cases += 1;
                let allowed = if acknowledged {
                    value == (42, 42, 42, 42)
                } else {
                    value == (41, 41, 41, 41) || value == (42, 42, 42, 42)
                };
                if !allowed {
                    violations.push(format!(
                        "memory={target} {event}/{events} {failure:?} acknowledged={acknowledged} -> {value:?}"
                    ));
                }
            }
        }
    }
    eprintln!(
        "mixed-cuts scheme={:?}: {cases} cuts, {} violations {violations:?}",
        TransactionLoggingScheme::compiled(),
        violations.len()
    );
    ensure!(
        violations.is_empty(),
        "torn mixed transactions: {violations:?}"
    );
    Ok(())
}

/// Undo: the region's home version store holds pre-images only while a pin
/// needs them and is otherwise empty (step 3 of the in-place MVCC/GC design).
#[cfg(feature = "transaction-logging-undo")]
mod undo_home_store {
    use super::*;
    use crate::runtime::transaction::home_versions::{
        BytesRead, HomeIo, HomeLoc, HomeStoreCountersSnapshot,
    };
    use crate::runtime::transaction::object_heap::decode_record_bytes;
    use crate::runtime::transaction::{ObjectId, ObjectPayload, ObjectValue};

    /// Header (32 bytes, padded) plus two 20-byte value slots of the test object.
    const RECORD_LEN: u32 = 32 + 2 * 20;

    fn counters(store: &Store<()>) -> Result<HomeStoreCountersSnapshot> {
        store
            .transaction_state()
            .shared_region_runtime_for_publication()
            .and_then(|runtime| runtime.home_store_counters())
            .context("the Undo build has a home version store")
    }

    fn root_id(store: &Store<()>) -> Result<ObjectId> {
        Ok(*store
            .transaction_state()
            .persistent_root_ids()?
            .iter()
            .next()
            .context("no persistent root")?)
    }

    /// The newest commit stamp: the store's clock, or under MVCC the
    /// coordinator's visible timestamp (MVCC commits are stamped there).
    fn now(store: &Store<()>) -> Result<crate::runtime::transaction::home_versions::Stamp> {
        let runtime = store
            .transaction_state()
            .shared_region_runtime_for_publication()
            .context("shared runtime")?;
        #[cfg(feature = "transaction-mvcc")]
        return runtime.visibility().visible_timestamp();
        #[cfg(not(feature = "transaction-mvcc"))]
        Ok(runtime.home_versions().unwrap().clock_now())
    }

    /// Under MVCC a written object's chain stays resident for certification
    /// (until a rebase); without MVCC it is released at the commit.
    const RESIDENT_AFTER_COMMIT: u64 = if matches!(
        crate::TransactionBuildComponents::compiled().visibility,
        crate::TransactionVisibilityMode::Mvcc
    ) { 1 } else { 0 };

    fn pair(bytes: &[u8]) -> Result<(i32, i32)> {
        let ObjectPayload::Struct(values) = decode_record_bytes(bytes)? else {
            bail!("the test object is a struct");
        };
        match values.as_slice() {
            [ObjectValue::I32(a), ObjectValue::I32(b)] => Ok((*a, *b)),
            other => bail!("unexpected test object fields {other:?}"),
        }
    }

    fn read_home_pair(store: &Store<()>) -> Result<(i32, i32)> {
        let runtime = store
            .transaction_state()
            .shared_region_runtime_for_publication()
            .context("shared runtime")?;
        let io = runtime.home_io().context("home io")?;
        let home = HomeLoc {
            data_record_offset: root_record_offset(store)?,
            record_len: RECORD_LEN,
            ..HomeLoc::default()
        };
        pair(&io.read_home(&home)?)
    }

    #[test]
    fn committed_overwrite_without_pins_leaves_the_store_empty() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        assert_eq!(counters(&store)?, HomeStoreCountersSnapshot::default());
        call(&mut store, &instance, "seed", 1)?;
        for value in 2..=6 {
            call(&mut store, &instance, "set", value)?;
            assert_eq!(get(&mut store, &instance)?, (value, value));
        }
        let c = counters(&store)?;
        assert_eq!(c.preimage_registered, 5);
        assert_eq!(c.preimage_dropped, 5);
        // Under MVCC the writer's own snapshot pins its predecessor through
        // its publish, so the pre-image drops when that snapshot ends.
        let at_publish = if matches!(
            crate::TransactionBuildComponents::compiled().visibility,
            crate::TransactionVisibilityMode::Mvcc
        ) { 0 } else { 5 };
        assert_eq!(c.preimage_dropped_at_publish, at_publish);
        assert_eq!(c.chains_resident, RESIDENT_AFTER_COMMIT);
        assert_eq!(c.preimage_entries, 0);
        assert_eq!(c.preimage_bytes_held, 0);
        assert!(c.preimage_bytes_held_peak > 0);
        Ok(())
    }

    #[test]
    fn aborted_commit_restores_the_home_and_leaves_no_chain_entry() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 10)?;
        call(&mut store, &instance, "set", 11)?;
        let before = counters(&store)?;
        assert_eq!(read_home_pair(&store)?, (11, 11));

        // The failure comes after the home was overwritten and before the
        // commit point: the home must be put back and the entry removed.
        store
            .transaction_state_mut()
            .fail_next_commit_before_lp_for_test();
        let failed = call(&mut store, &instance, "set", 12);
        assert!(failed.is_err(), "the injected commit failure is reported");
        assert_eq!(read_home_pair(&store)?, (11, 11), "the home was not restored");
        let after = counters(&store)?;
        assert_eq!(after.preimage_registered, before.preimage_registered + 1);
        assert_eq!(after.preimage_dropped_at_publish, before.preimage_dropped_at_publish);
        assert_eq!(after.chains_resident, RESIDENT_AFTER_COMMIT);
        assert_eq!(after.preimage_entries, 0);
        assert_eq!(after.preimage_bytes_held, 0);
        let runtime = store
            .transaction_state()
            .shared_region_runtime_for_publication()
            .unwrap();
        assert_eq!(
            runtime.home_versions().unwrap().chain_len(root_id(&store)?) as u64,
            RESIDENT_AFTER_COMMIT
        );
        Ok(())
    }

    /// A failure of the fallible steps between the last commit-sequence
    /// hook and the durable commit operation is certainly not durable: the
    /// home is put back and the entry removed, as for any earlier failure.
    #[test]
    fn commit_failing_on_entering_the_commit_point_restores_the_home() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 10)?;
        call(&mut store, &instance, "set", 11)?;
        let before = counters(&store)?;

        store
            .transaction_state_mut()
            .fail_next_commit_entering_lp_for_test();
        let failed = call(&mut store, &instance, "set", 12);
        assert!(failed.is_err(), "the injected commit failure is reported");
        assert_eq!(
            read_home_pair(&store)?,
            (11, 11),
            "the home was not restored"
        );
        let after = counters(&store)?;
        assert_eq!(after.preimage_registered, before.preimage_registered + 1);
        assert_eq!(
            after.preimage_dropped_at_publish,
            before.preimage_dropped_at_publish
        );
        assert_eq!(after.chains_resident, RESIDENT_AFTER_COMMIT);
        assert_eq!(
            after.preimage_entries, 0,
            "the pre-image entry stayed pending"
        );
        assert_eq!(after.preimage_bytes_held, 0);
        Ok(())
    }

    #[test]
    fn a_gc_pin_retains_the_pre_image_until_it_is_released() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 20)?;
        call(&mut store, &instance, "set", 21)?;
        let runtime = store
            .transaction_state()
            .shared_region_runtime_for_publication()
            .context("shared runtime")?
            .clone();
        let id = root_id(&store)?;
        let home_store = runtime.home_versions().unwrap().clone();

        // E is taken with no commit pending; the pin stays until released.
        let e = now(&store)?;
        runtime.home_gc_pins().unwrap().pin(1, e);
        let counters_before = counters(&store)?;
        call(&mut store, &instance, "set", 22)?;
        assert_eq!(get(&mut store, &instance)?, (22, 22));

        let base = counters_before;
        let held = counters(&store)?;
        assert_eq!(held.chains_resident, 1);
        assert_eq!(held.preimage_entries, 1);
        assert!(held.preimage_bytes_held > 0);
        assert_eq!(held.preimage_dropped, base.preimage_dropped);
        match home_store.read_bytes(id, e).map_err(|e| format_err!("{e}"))? {
            BytesRead::Overlay(bytes) => assert_eq!(pair(&bytes)?, (21, 21)),
            other => bail!("expected the pre-image at E, got {other:?}"),
        }
        // A newer snapshot sees the home.
        match home_store.read_bytes(id, now(&store)?).map_err(|e| format_err!("{e}"))? {
            BytesRead::Home(bytes) => assert_eq!(pair(&bytes)?, (22, 22)),
            other => bail!("expected the home, got {other:?}"),
        }

        assert!(runtime.home_gc_pins().unwrap().release(1));
        home_store.advance_object(id).map_err(|e| format_err!("{e}"))?;
        assert!(home_store.release_collapsed_object(id));
        let released = counters(&store)?;
        assert_eq!(released.chains_resident, 0);
        assert_eq!(released.preimage_entries, 0);
        assert_eq!(released.preimage_bytes_held, 0);
        assert_eq!(released.preimage_dropped, base.preimage_dropped + 1);
        assert!(matches!(home_store.read_bytes(id, e).map_err(|e| format_err!("{e}"))?, BytesRead::NoChain));
        Ok(())
    }

    #[test]
    fn reopen_starts_with_an_empty_store_even_after_a_pinned_run() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        {
            let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
            call(&mut store, &instance, "seed", 30)?;
            let runtime = store
                .transaction_state()
                .shared_region_runtime_for_publication()
                .context("shared runtime")?
                .clone();
            // The pin is never released: the Store goes away holding a chain.
            runtime.home_gc_pins().unwrap().pin(1, now(&store)?);
            call(&mut store, &instance, "set", 31)?;
            assert_eq!(counters(&store)?.chains_resident, 1);
        }
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        // Only the recovery reset itself is counted.
        assert_eq!(
            counters(&store)?,
            HomeStoreCountersSnapshot {
                store_resets: 1,
                ..HomeStoreCountersSnapshot::default()
            }
        );
        assert_eq!(get(&mut store, &instance)?, (31, 31));
        call(&mut store, &instance, "set", 32)?;
        assert_eq!(get(&mut store, &instance)?, (32, 32));
        assert_eq!(counters(&store)?.chains_resident, RESIDENT_AFTER_COMMIT);
        Ok(())
    }
}

/// Redo: committed images install into their homes only once no pin needs the
/// home's current version (step 5 of the in-place MVCC/GC design). With no
/// pin this is the commit's own install, as before; under a GC pin the image
/// stays in the home version store, every current reader sees it there, and a
/// later drain installs it and retires the commit's redo chunks.
#[cfg(all(
    feature = "transaction-logging-redo",
    not(feature = "transaction-mvcc")
))]
mod redo_home_store {
    use super::*;
    use crate::runtime::transaction::home_versions::{
        BytesRead, HomeIo, HomeLoc, HomeStoreCountersSnapshot, SelectedHomeStore, Stamp,
    };
    use crate::runtime::transaction::object_heap::decode_record_bytes;
    use crate::runtime::transaction::object_value::ObjectRead;
    use crate::runtime::transaction::region_runtime::TransactionRegionRuntime;
    use crate::runtime::transaction::{ObjectId, ObjectPayload, ObjectValue};
    use std::sync::Arc;

    /// Header (32 bytes, padded) plus two 20-byte value slots of the test object.
    const RECORD_LEN: u32 = 32 + 2 * 20;

    fn runtime(store: &Store<()>) -> TransactionRegionRuntime {
        store
            .transaction_state()
            .shared_region_runtime_for_publication()
            .expect("a persistent Store has a shared runtime")
            .clone()
    }

    fn counters(store: &Store<()>) -> HomeStoreCountersSnapshot {
        runtime(store)
            .home_store_counters()
            .expect("the Redo build has a home version store")
    }

    fn root_id(store: &Store<()>) -> Result<ObjectId> {
        Ok(*store
            .transaction_state()
            .persistent_root_ids()?
            .iter()
            .next()
            .context("no persistent root")?)
    }

    fn pair(bytes: &[u8]) -> Result<(i32, i32)> {
        let ObjectPayload::Struct(values) = decode_record_bytes(bytes)? else {
            bail!("the test object is a struct");
        };
        pair_of(&values)
    }

    fn pair_of(values: &[ObjectValue]) -> Result<(i32, i32)> {
        match values {
            [ObjectValue::I32(a), ObjectValue::I32(b)] => Ok((*a, *b)),
            other => bail!("unexpected test object fields {other:?}"),
        }
    }

    /// The durable home, read directly (not through the version store).
    fn read_home_pair(store: &Store<()>) -> Result<(i32, i32)> {
        store.transaction_state().attach_home_store_source();
        let io = runtime(store).home_io().context("home io")?.clone();
        let home = HomeLoc {
            data_record_offset: root_record_offset(store)?,
            record_len: RECORD_LEN,
            ..HomeLoc::default()
        };
        pair(&io.read_home(&home)?)
    }

    /// A GC pin at the current clock, as the cycle's E cut takes it.
    fn pin(store: &Store<()>, epoch: u64) -> (Arc<SelectedHomeStore>, Stamp) {
        let runtime = runtime(store);
        let home_store = runtime.home_versions().unwrap().clone();
        let e = home_store.clock_now();
        runtime.home_gc_pins().unwrap().pin(epoch, e);
        (home_store, e)
    }

    /// What the cycle's end does: release the pin, ask for the installs it
    /// held back, and let a Store call that owns a sink perform them.
    fn release_and_service(store: &mut Store<()>, epoch: u64) -> Result<()> {
        let runtime = runtime(store);
        assert!(runtime.home_gc_pins().unwrap().release(epoch));
        runtime.request_install_service();
        store.transaction_state_mut().service_home_installs()
    }

    fn deferred(store: &Store<()>) -> usize {
        store.transaction_state().deferred_redo_retirements.len()
    }

    /// A store reset (recovery admission) zeroes `redo_groups_retained`. A
    /// retirement counted before the reset and retired after it must not
    /// uncount a group of the new gauge: a plain decrement wrapped it to
    /// `u64::MAX`, and `redo_installs_outstanding` then held image logs for
    /// good. Groups counted after the reset still count and uncount.
    #[test]
    fn a_retirement_counted_before_a_store_reset_does_not_wrap_the_gauge() -> Result<()> {
        use crate::runtime::transaction::home_versions::InstallGroup;
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        let runtime = runtime(&store);
        let home_store = runtime.home_versions().unwrap().clone();
        // Its images are all installed: only the poll is outstanding.
        let stream = 0x7fff_fff0;
        store
            .transaction_state_mut()
            .defer_redo_retirement(stream, InstallGroup::new(0));
        assert_eq!(counters(&store).redo_groups_retained, 1);
        home_store.reset();
        assert_eq!(counters(&store).redo_groups_retained, 0);
        assert_eq!(store.transaction_state_mut().poll_redo_retirements(), 1);
        assert_eq!(
            counters(&store).redo_groups_retained,
            0,
            "the gauge wrapped"
        );
        assert!(!runtime.redo_installs_outstanding());
        // After the reset the gauge counts as before.
        store
            .transaction_state_mut()
            .defer_redo_retirement(stream, InstallGroup::new(0));
        assert_eq!(counters(&store).redo_groups_retained, 1);
        assert!(runtime.redo_installs_outstanding());
        assert_eq!(store.transaction_state_mut().poll_redo_retirements(), 1);
        assert_eq!(counters(&store).redo_groups_retained, 0);
        assert_eq!(deferred(&store), 0);
        Ok(())
    }

    #[test]
    fn without_pins_the_install_happens_at_the_commit() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        assert_eq!(counters(&store), HomeStoreCountersSnapshot::default());
        call(&mut store, &instance, "seed", 1)?;
        for value in 2..=6 {
            call(&mut store, &instance, "set", value)?;
            assert_eq!(get(&mut store, &instance)?, (value, value));
            // Installed before the commit returned.
            assert_eq!(read_home_pair(&store)?, (value, value));
        }
        let c = counters(&store);
        assert_eq!(c.preimage_registered, 5);
        assert_eq!(c.installs, 5);
        assert_eq!(c.install_flushes, 5);
        assert_eq!(c.installs_superseded, 0);
        assert_eq!(c.installs_blocked_by_gc_pin, 0);
        assert_eq!(c.installs_blocked_by_snapshot, 0);
        assert_eq!(c.chains_resident, 0);
        assert_eq!(c.preimage_entries, 0);
        assert_eq!(c.preimage_bytes_held, 0);
        // Publish-to-install is the write's own latency, not a wait.
        assert_eq!(c.install_delay_samples, 5);
        assert!(
            c.install_delay_ns / c.install_delay_samples < 50_000_000,
            "{c:?}"
        );
        // Every commit retired its chunks at once.
        assert_eq!(deferred(&store), 0);
        assert_eq!(c.redo_groups_retained, 0);
        assert_eq!(c.redo_groups_retained_peak, 0);
        assert_eq!(c.redo_log_blocks_retained_peak, 0);
        Ok(())
    }

    #[test]
    fn aborted_commit_registers_nothing_durable_and_leaves_no_entry() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 10)?;
        call(&mut store, &instance, "set", 11)?;
        let before = counters(&store);
        store
            .transaction_state_mut()
            .fail_next_commit_before_lp_for_test();
        assert!(call(&mut store, &instance, "set", 12).is_err());
        assert_eq!(read_home_pair(&store)?, (11, 11), "nothing reaches the home");
        let after = counters(&store);
        assert_eq!(after.preimage_registered, before.preimage_registered + 1);
        assert_eq!(after.installs, before.installs);
        assert_eq!(after.chains_resident, 0);
        assert_eq!(after.preimage_entries, 0);
        assert_eq!(after.preimage_bytes_held, 0);
        assert_eq!(get(&mut store, &instance)?, (11, 11));
        call(&mut store, &instance, "set", 13)?;
        assert_eq!(get(&mut store, &instance)?, (13, 13));
        assert_eq!(read_home_pair(&store)?, (13, 13));
        Ok(())
    }

    /// A failure of the fallible steps between the last commit-sequence
    /// hook and the durable commit operation is a plain abort: the pending
    /// after-image goes, so a later commit of the object is not refused
    /// ("after-image over a pending head").
    #[test]
    fn commit_failing_on_entering_the_commit_point_leaves_no_pending_entry() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 10)?;
        call(&mut store, &instance, "set", 11)?;
        let before = counters(&store);
        store
            .transaction_state_mut()
            .fail_next_commit_entering_lp_for_test();
        assert!(call(&mut store, &instance, "set", 12).is_err());
        assert_eq!(
            read_home_pair(&store)?,
            (11, 11),
            "nothing reaches the home"
        );
        let after = counters(&store);
        assert_eq!(after.installs, before.installs);
        assert_eq!(after.chains_resident, 0);
        assert_eq!(
            after.preimage_entries, 0,
            "the after-image entry stayed pending"
        );
        assert_eq!(after.preimage_bytes_held, 0);
        assert_eq!(get(&mut store, &instance)?, (11, 11));
        call(&mut store, &instance, "set", 13)?;
        assert_eq!(get(&mut store, &instance)?, (13, 13));
        assert_eq!(read_home_pair(&store)?, (13, 13));
        Ok(())
    }

    /// Under a pin the committed update stays out of the home, and every way of
    /// reading the object sees it anyway; E still reads the old version.
    #[test]
    fn a_committed_update_under_a_gc_pin_is_visible_to_every_current_read() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 20)?;
        call(&mut store, &instance, "set", 21)?;
        let id = root_id(&store)?;
        let (home_store, e) = pin(&store, 1);
        let base = counters(&store);
        call(&mut store, &instance, "set", 22)?;

        let held = counters(&store);
        assert_eq!(held.chains_resident, 1);
        assert_eq!(held.preimage_entries, 1, "the image waits in the store");
        assert_eq!(held.installs, base.installs);
        assert!(held.installs_blocked_by_gc_pin > base.installs_blocked_by_gc_pin);
        assert_eq!(deferred(&store), 1, "the commit's chunks wait for the install");
        assert_eq!(held.redo_groups_retained, 1);
        assert!(held.redo_log_blocks_retained_peak >= 1);
        // The durable home is still the old version.
        assert_eq!(read_home_pair(&store)?, (21, 21));

        // 1. Guest reads, same Store.
        assert_eq!(get(&mut store, &instance)?, (22, 22));
        // 2. Object table: full payload and projections, same Store.
        let table = store.transaction_object_table();
        let ObjectPayload::Struct(fields) = table.payload(id)? else {
            bail!("struct");
        };
        assert_eq!(pair_of(&fields)?, (22, 22));
        assert_eq!(
            table.read(id, ObjectRead::StructField(1))?.into_value()?,
            ObjectValue::I32(22)
        );
        // 3. A borrowed table record would alias the stale home: refused, so
        //    the caller falls back to the owned read above.
        assert!(table.borrow_current_table_record(id)?.is_none());
        // 4. The marker's E version is the home (the update is post-E), and a
        //    newer snapshot sees the committed image.
        match home_store.read_bytes(id, e).map_err(|e| format_err!("{e}"))? {
            BytesRead::Home(bytes) => assert_eq!(pair(&bytes)?, (21, 21)),
            other => bail!("expected the home at E, got {other:?}"),
        }
        match home_store
            .read_bytes(id, home_store.clock_now())
            .map_err(|e| format_err!("{e}"))?
        {
            BytesRead::Overlay(bytes) => assert_eq!(pair(&bytes)?, (22, 22)),
            other => bail!("expected the uninstalled image, got {other:?}"),
        }
        // 5. Another Store attached to the same runtime.
        let mut other = Store::new(&engine, ());
        other.adopt_shared_runtime_for_test(runtime(&store))?;
        other
            .transaction_object_table_mut()
            .install_recovered_type_layouts(store.transaction_object_table().type_layouts())?;
        let ObjectPayload::Struct(fields) =
            other.transaction_object_table_mut().refreshed_payload(id)?
        else {
            bail!("struct");
        };
        assert_eq!(pair_of(&fields)?, (22, 22), "another Store reads the image");

        // Release and drain: the home gets the image, the chunks retire.
        release_and_service(&mut store, 1)?;
        assert_eq!(read_home_pair(&store)?, (22, 22));
        let done = counters(&store);
        assert_eq!(done.installs, base.installs + 1);
        assert_eq!(done.chains_resident, 0);
        assert_eq!(done.preimage_entries, 0);
        assert_eq!(done.preimage_bytes_held, 0);
        assert_eq!(done.redo_groups_retained, 0);
        assert_eq!(deferred(&store), 0);
        assert!(
            done.install_delay_ns >= base.install_delay_ns,
            "the delayed install's wait is counted"
        );
        // Installed: the home may be borrowed again, unless reads are
        // validated (optimistic and timestamp policies never borrow a home).
        assert_eq!(
            store.transaction_object_table().borrow_current_table_record(id)?.is_some(),
            !crate::runtime::transaction::version_store::VALIDATED_HOME_READS
        );
        assert_eq!(get(&mut store, &instance)?, (22, 22));
        Ok(())
    }

    /// Two commits under one pin: one home write for both, and both commits'
    /// chunks retire.
    #[test]
    fn superseded_images_cost_one_home_write_and_both_chunks_retire() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 40)?;
        pin(&store, 1);
        let base = counters(&store);
        call(&mut store, &instance, "set", 41)?;
        call(&mut store, &instance, "set", 42)?;
        let held = counters(&store);
        assert_eq!(held.preimage_entries, 2);
        assert_eq!(deferred(&store), 2);
        assert_eq!(held.redo_groups_retained_peak, 2);
        assert_eq!(get(&mut store, &instance)?, (42, 42));
        assert_eq!(read_home_pair(&store)?, (40, 40));

        release_and_service(&mut store, 1)?;
        let done = counters(&store);
        assert_eq!(done.install_flushes, base.install_flushes + 1, "one write");
        assert_eq!(done.installs, base.installs + 1);
        assert_eq!(done.installs_superseded, base.installs_superseded + 1);
        assert_eq!(read_home_pair(&store)?, (42, 42));
        assert_eq!(deferred(&store), 0, "both chunks retired");
        assert_eq!(done.redo_groups_retained, 0);
        assert_eq!(done.chains_resident, 0);
        Ok(())
    }

    /// The model-correction case: an image committed before E but not yet
    /// installed when E is cut is part of the E version, so the marker reads
    /// it, not the stale home.
    #[test]
    fn an_image_committed_before_e_but_not_installed_is_in_the_e_version() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 50)?;
        let id = root_id(&store)?;
        // An earlier pin (a snapshot standing in for the MVCC pin of step 6)
        // holds the first update out of the home.
        let (home_store, early) = pin(&store, 1);
        call(&mut store, &instance, "set", 51)?;
        assert_eq!(read_home_pair(&store)?, (50, 50));
        // E is cut now: the update committed before it, uninstalled.
        let (_, e) = pin(&store, 2);
        assert!(e > early);
        call(&mut store, &instance, "set", 52)?;
        match home_store.read_bytes(id, e).map_err(|e| format_err!("{e}"))? {
            BytesRead::Overlay(bytes) => assert_eq!(pair(&bytes)?, (51, 51)),
            other => bail!("E must see the pre-E image, got {other:?}"),
        }
        // The stale home would have been wrong.
        assert_eq!(read_home_pair(&store)?, (50, 50));
        // The earlier pin ending installs what stamp <= E allows (the pre-E
        // image), never the post-E one while E is pinned.
        let runtime = runtime(&store);
        assert!(runtime.home_gc_pins().unwrap().release(1));
        runtime.request_install_service();
        store.transaction_state_mut().service_home_installs()?;
        assert_eq!(read_home_pair(&store)?, (51, 51));
        match home_store.read_bytes(id, e).map_err(|e| format_err!("{e}"))? {
            BytesRead::Home(bytes) => assert_eq!(pair(&bytes)?, (51, 51)),
            other => bail!("E reads the installed pre-E image, got {other:?}"),
        }
        assert_eq!(get(&mut store, &instance)?, (52, 52));
        release_and_service(&mut store, 2)?;
        assert_eq!(read_home_pair(&store)?, (52, 52));
        assert_eq!(counters(&store).chains_resident, 0);
        Ok(())
    }

    /// Crash before install (the pin held the image out of the home): recovery
    /// replays the newest committed image from the redo log.
    #[test]
    fn crash_before_install_recovers_the_committed_value() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        {
            let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
            call(&mut store, &instance, "seed", 60)?;
            pin(&store, 1);
            call(&mut store, &instance, "set", 61)?;
            call(&mut store, &instance, "set", 62)?;
            assert_eq!(read_home_pair(&store)?, (60, 60));
            assert_eq!(deferred(&store), 2);
            // The chunks are not retired: nothing installed them.
            assert!(store.transaction_state().durable_log.has_live_image_chunks());
            // The Store goes away without installing anything.
        }
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        assert_eq!(get(&mut store, &instance)?, (62, 62));
        assert_eq!(read_home_pair(&store)?, (62, 62));
        call(&mut store, &instance, "set", 63)?;
        assert_eq!(get(&mut store, &instance)?, (63, 63));
        Ok(())
    }

    /// Crash after install: the home holds the value, replay is idempotent.
    #[test]
    fn crash_after_install_recovers_the_committed_value() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        {
            let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
            call(&mut store, &instance, "seed", 70)?;
            pin(&store, 1);
            call(&mut store, &instance, "set", 71)?;
            release_and_service(&mut store, 1)?;
            assert_eq!(read_home_pair(&store)?, (71, 71));
            call(&mut store, &instance, "set", 72)?;
            assert_eq!(read_home_pair(&store)?, (72, 72));
        }
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        assert_eq!(get(&mut store, &instance)?, (72, 72));
        Ok(())
    }

    /// An install write that fails after the commit point: the outcome is
    /// committed, the entry stays uninstalled (readers still see it), and
    /// recovery replays it.
    #[test]
    fn a_failed_install_keeps_the_entry_and_recovery_replays_it() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        {
            let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
            call(&mut store, &instance, "seed", 80)?;
            pin(&store, 1);
            call(&mut store, &instance, "set", 81)?;
            let id = root_id(&store)?;
            let home_store = runtime(&store).home_versions().unwrap().clone();
            // Drain with a writer that fails: the image stays.
            assert!(runtime(&store).home_gc_pins().unwrap().release(1));
            let failed = home_store.advance_object_with(id, &mut |_, _| bail!("injected write failure"));
            assert!(failed.is_err());
            let c = counters(&store);
            assert_eq!(c.preimage_entries, 1, "the entry stays uninstalled");
            assert_eq!(c.installs, 0);
            assert_eq!(read_home_pair(&store)?, (80, 80));
            assert_eq!(get(&mut store, &instance)?, (81, 81), "readers still see it");
        }
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        assert_eq!(get(&mut store, &instance)?, (81, 81));
        Ok(())
    }

    #[test]
    fn reopen_starts_with_an_empty_store_even_after_a_pinned_run() -> Result<()> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        {
            let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
            call(&mut store, &instance, "seed", 30)?;
            pin(&store, 1);
            call(&mut store, &instance, "set", 31)?;
            assert_eq!(counters(&store).chains_resident, 1);
        }
        let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
        assert_eq!(
            counters(&store),
            HomeStoreCountersSnapshot {
                store_resets: 1,
                ..HomeStoreCountersSnapshot::default()
            }
        );
        assert_eq!(get(&mut store, &instance)?, (31, 31));
        call(&mut store, &instance, "set", 32)?;
        assert_eq!(get(&mut store, &instance)?, (32, 32));
        assert_eq!(counters(&store).chains_resident, 0);
        Ok(())
    }
}
