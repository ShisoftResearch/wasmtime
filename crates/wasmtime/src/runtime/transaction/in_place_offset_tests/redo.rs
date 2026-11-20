//! Redo over offset homes (`docs/shisoft/2026-11-20-inplace-offset-design.md`,
//! phase 2): a committed after-image waits in the home version store while a
//! pin holds its install back, keyed by the home record.
//!
//! Every offset read (field and length projections, and the payload copy a
//! write stages from) answers from the uninstalled image, which is already in
//! the durable encoding (its references are direct words, a promoted record's
//! included). A control seal becomes the recovery authority, and recovery
//! replays no image logged before its cut, so a cycle installs every image
//! before it seals.

use super::assert_singleton_home;
use crate::prelude::*;
use crate::runtime::transaction::TransactionPersistentCollector;
use crate::runtime::transaction::home_versions::HomeStoreCountersSnapshot;
use crate::runtime::transaction::in_place_home_tests::{
    call, get, link_module, open, root_record_offset,
};
use crate::runtime::transaction::region_runtime::TransactionRegionRuntime;
use crate::{
    Config, Engine, Instance, Module, Store, TransactionComponentConfig,
    TransactionPersistentGcConfig, TransactionStorageConfig, TransactionStorageMode,
};
use std::path::Path;

/// A root with two scalar fields and a reference, and an array; each field
/// is written on its own, so a staged write keeps the other fields.
const PROGRAM: &str = r#"(module
  (rec
    (type $N (tstruct (field (mut i32)) (field (mut i32)) (field (mut (tref null $N)))))
    (type $A (tarray (mut i32))))
  (pglobal $root (mut (tref null $N)) (tref.null $N))
  (pglobal $array (mut (tref null $A)) (tref.null $A))
  (tfunc (export "seed") (param i32)
    (tglobal.set $root (tstruct.new $N (local.get 0) (local.get 0) (tref.null $N)))
    (tglobal.set $array (tarray.new $A (local.get 0) (i32.const 4))))
  (tfunc (export "set_a") (param i32)
    (tstruct.set $N 0 (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "set_b") (param i32)
    (tstruct.set $N 1 (tref.cast_write (tglobal.get $root)) (local.get 0)))
  (tfunc (export "set_elem") (param i32)
    (tarray.set $A (tref.cast_write (tglobal.get $array)) (i32.const 2) (local.get 0)))
  (tfunc (export "a") (result i32)
    (tstruct.get $N 0 (tref.cast_read (tglobal.get $root))))
  (tfunc (export "b") (result i32)
    (tstruct.get $N 1 (tref.cast_read (tglobal.get $root))))
  (tfunc (export "elem") (result i32)
    (tarray.get $A (tref.cast_read (tglobal.get $array)) (i32.const 2)))
  (tfunc (export "len") (result i32)
    (tarray.len (tref.cast_read (tglobal.get $array)))))"#;

fn module() -> Result<(Engine, Module)> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, PROGRAM)?;
    Ok((engine, module))
}

fn value(store: &mut Store<()>, instance: &Instance, name: &str) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, name)?
        .call(&mut *store, ())
}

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

/// A GC pin at the current clock: every later commit's install waits.
fn pin(store: &Store<()>, key: u64) {
    let runtime = runtime(store);
    let e = runtime.home_versions().unwrap().clock_now();
    runtime.home_gc_pins().unwrap().pin(key, e);
}

/// Release the pin and let this Store, which owns a sink, install.
fn release_and_service(store: &mut Store<()>, key: u64) -> Result<()> {
    let runtime = runtime(store);
    assert!(runtime.home_gc_pins().unwrap().release(key));
    runtime.request_install_service();
    store.transaction_state_mut().service_home_installs()
}

/// Reads see the uninstalled image through every offset read path, and a
/// write stages from it: two single-field commits under one pin keep both
/// fields. The installs and a reopen keep the same values.
#[test]
fn reads_and_staged_writes_see_the_uninstalled_image() -> Result<()> {
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        let home = root_record_offset(&store)?;
        pin(&store, 1);
        let base = counters(&store);
        call(&mut store, &instance, "set_a", 5)?;
        let held = counters(&store);
        assert_eq!(held.installs, base.installs, "the pin holds the install");
        assert_eq!(held.preimage_entries, 1);
        assert_eq!(value(&mut store, &instance, "a")?, 5);
        assert_eq!(value(&mut store, &instance, "b")?, 1);
        // The second commit stages the root from the image: a copy of the
        // stale home would lose `a`.
        call(&mut store, &instance, "set_b", 6)?;
        assert_eq!(value(&mut store, &instance, "a")?, 5);
        assert_eq!(value(&mut store, &instance, "b")?, 6);
        call(&mut store, &instance, "set_elem", 9)?;
        assert_eq!(value(&mut store, &instance, "elem")?, 9);
        assert_eq!(value(&mut store, &instance, "len")?, 4);
        assert_eq!(counters(&store).installs, base.installs);
        assert_eq!(root_record_offset(&store)?, home, "Redo kept the home (D1)");

        release_and_service(&mut store, 1)?;
        let done = counters(&store);
        assert!(done.installs > base.installs);
        assert_eq!(done.preimage_entries, 0);
        assert_eq!(done.chains_resident, 0);
        assert_eq!(value(&mut store, &instance, "a")?, 5);
        assert_eq!(value(&mut store, &instance, "b")?, 6);
        assert_eq!(value(&mut store, &instance, "elem")?, 9);
    }
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(value(&mut store, &instance, "a")?, 5);
    assert_eq!(value(&mut store, &instance, "b")?, 6);
    assert_eq!(value(&mut store, &instance, "elem")?, 9);
    assert_eq!(value(&mut store, &instance, "len")?, 4);
    Ok(())
}

/// A commit that promotes a child and links it from the root: the root's
/// image waits uninstalled and names the promoted record's word. Reads
/// resolve the child through the image; a crash before the install replays
/// the image into the same singleton home.
#[test]
fn an_uninstalled_image_names_the_record_its_commit_promoted() -> Result<()> {
    let (engine, module) = link_module()?;
    let directory = tempfile::tempdir()?;
    let log = directory.path().join("log");
    let home;
    {
        let (mut store, instance) = open(&engine, &module, directory.path(), true)?;
        call(&mut store, &instance, "seed", 1)?;
        home = root_record_offset(&store)?;
        pin(&store, 1);
        call(&mut store, &instance, "link", 2)?;
        assert_eq!(
            counters(&store).preimage_entries,
            1,
            "the root's image waits"
        );
        assert_eq!(get(&mut store, &instance)?, (2, 102));
        // The promoted child is updated in its own home; the root image
        // still names it.
        call(&mut store, &instance, "set_child", 7)?;
        assert_eq!(get(&mut store, &instance)?, (2, 7));
        assert_eq!(root_record_offset(&store)?, home);
        // The Store goes away without installing anything.
    }
    assert_singleton_home(&log, home)?;
    let (mut store, instance) = open(&engine, &module, directory.path(), false)?;
    assert_eq!(get(&mut store, &instance)?, (2, 7));
    assert_eq!(
        root_record_offset(&store)?,
        home,
        "recovery replayed into the home"
    );
    call(&mut store, &instance, "link", 3)?;
    assert_eq!(get(&mut store, &instance)?, (3, 103));
    drop((store, instance));
    assert_singleton_home(&log, home)?;
    Ok(())
}

fn gc_profile(directory: &Path, mode: TransactionStorageMode) -> TransactionComponentConfig {
    let mut profile = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode,
    });
    profile.persistent_collector = TransactionPersistentCollector::RetainedGraph;
    profile
}

fn gc_open(
    engine: &Engine,
    module: &Module,
    directory: &Path,
    mode: TransactionStorageMode,
) -> Result<(Store<()>, Instance)> {
    let mut store = Store::new(engine, ());
    store.configure_transaction_components(module, &gc_profile(directory, mode))?;
    let instance = Instance::new(&mut store, module, &[])?;
    Ok((store, instance))
}

/// One slice per call, transactions admitted between slices.
fn stepping() -> TransactionPersistentGcConfig {
    TransactionPersistentGcConfig {
        interleave_transactions: true,
        slice_bytes: 256,
        slice_work: 1,
        slices_per_batch: 1,
        metadata_work: 64,
        max_slices: Some(1),
        ..Default::default()
    }
}

/// Step the cycle until transactions are admitted between increments.
fn open_marking(store: &mut Store<()>) -> Result<()> {
    for _ in 0..100_000 {
        let report = store.transaction_persistent_gc(stepping())?;
        ensure!(!report.complete, "the cycle ended before an open interval");
        if report.transactions_allowed {
            return Ok(());
        }
    }
    bail!("marking never admitted transactions")
}

/// Step the cycle to its end; the first error ends it too.
fn finish(store: &mut Store<()>) -> Result<()> {
    for _ in 0..100_000 {
        if store.transaction_persistent_gc(stepping())?.complete {
            return Ok(());
        }
    }
    bail!("the cycle never completed")
}

/// A commit during interleaved marking waits for the cycle's E pin. The cycle
/// installs it before its control seal, and a reopen right after the cycle
/// keeps it.
#[test]
fn a_cycle_installs_the_images_it_held_before_its_control_seal() -> Result<()> {
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = gc_open(
            &engine,
            &module,
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 256 },
        )?;
        call(&mut store, &instance, "seed", 1)?;
        open_marking(&mut store)?;
        let base = counters(&store);
        call(&mut store, &instance, "set_a", 42)?;
        assert_eq!(
            counters(&store).installs,
            base.installs,
            "E holds the install"
        );
        assert_eq!(value(&mut store, &instance, "a")?, 42);
        finish(&mut store)?;
        let done = counters(&store);
        assert!(done.installs > base.installs);
        assert_eq!(done.preimage_entries, 0);
        assert_eq!(value(&mut store, &instance, "a")?, 42);
    }
    let (mut store, instance) = gc_open(
        &engine,
        &module,
        directory.path(),
        TransactionStorageMode::Open,
    )?;
    assert_eq!(value(&mut store, &instance, "a")?, 42);
    assert_eq!(value(&mut store, &instance, "b")?, 1);
    Ok(())
}

/// While another pin still holds an image out of its home, the cycle refuses
/// to seal: the seal would make recovery skip the image. Once the pin is
/// released and the image installed, the same cycle resumes and seals, and a
/// reopen keeps the value.
#[test]
fn a_control_seal_is_refused_while_an_image_is_uninstalled() -> Result<()> {
    let (engine, module) = module()?;
    let directory = tempfile::tempdir()?;
    {
        let (mut store, instance) = gc_open(
            &engine,
            &module,
            directory.path(),
            TransactionStorageMode::Create { log_blocks: 256 },
        )?;
        call(&mut store, &instance, "seed", 1)?;
        open_marking(&mut store)?;
        // A pin of its own, which the cycle's end does not release.
        pin(&store, u64::MAX);
        call(&mut store, &instance, "set_a", 43)?;
        let error = finish(&mut store).expect_err("a seal over an uninstalled image");
        assert!(
            format!("{error:#}").contains("every committed in-place image installed"),
            "{error:#}"
        );
        // The cycle stays pending (no transaction is admitted until it
        // ends), and the image stays in the store.
        assert_eq!(counters(&store).preimage_entries, 1);
        release_and_service(&mut store, u64::MAX)?;
        assert_eq!(counters(&store).preimage_entries, 0);
        finish(&mut store)?;
        assert_eq!(value(&mut store, &instance, "a")?, 43);
    }
    let (mut store, instance) = gc_open(
        &engine,
        &module,
        directory.path(),
        TransactionStorageMode::Open,
    )?;
    assert_eq!(value(&mut store, &instance, "a")?, 43);
    Ok(())
}
