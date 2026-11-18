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

fn root_record_offset(store: &Store<()>) -> Result<u64> {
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
    use crate::runtime::vm::block_region::persistence_sim::{Controller, Failure};
    let run = |cut: Option<(usize, Failure)>| -> Result<(usize, bool, (i32, i32))> {
        let (engine, module) = module()?;
        let directory = tempfile::tempdir()?;
        let log = directory.path().join("log");
        let (mut first, first_instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut first, &first_instance, "seed", 41)?;
        let mut held = Some((first, first_instance));
        if restart {
            held = None;
        }
        // SAFETY: this test owns the files and runs every Store on this thread.
        let shadow = unsafe { Controller::attach(&log)? };
        let events;
        let acknowledged;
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
    ensure!(value == (42, 42), "uncut update lost: {value:?}");
    let mut violations = Vec::new();
    for event in 1..=events {
        for failure in [Failure::Before, Failure::After] {
            let (_, acknowledged, value) = run(Some((event, failure)))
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

const GC_PROGRAM: &str = r#"(module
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
/// Whole dead chunks are retired; under Undo/Redo the mixed chunk is compacted
/// in one quiescent step: the root is copied to a new home, its old chunk
/// retired, and later updates go in place at the new home.
#[test]
fn persistent_gc_compacts_mixed_chunks_with_in_place_homes() -> Result<()> {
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
