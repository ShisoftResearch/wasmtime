//! Native exception payloads that carry transactional references
//! (`ExternAddressing::EXCEPTION_PAYLOAD_CONVERTS`, M04 4.5).
//!
//! A payload field holds the reference's object-table name. Under offset
//! addressing generated code converts the word at `throw` (marking a
//! transaction-local object as escaping) and at catch (materialising the
//! object's current word). These tests hold an exception across the events
//! that rewrite or retire offset words: commits that promote, publish new
//! versions or relocate frame roots, aborts, and completed persistent GC
//! cycles (which move objects in offset-moving builds).

use super::addressing::{ExternAddressing, GcRecordFormat, SelectedAddressing, SelectedGcFormat};
use super::{
    TransactionComponentConfig, TransactionPersistentCollector, TransactionPersistentGcConfig,
    TransactionStorageConfig, TransactionStorageMode,
};
use crate::{Config, Engine, Instance, Module, Store, ValRaw};
use std::path::Path;

const MODULE: &str = r#"
(module
  (type $s (tstruct (field (mut i32))))
  (tag $error (param (tref null $s)))
  (tag $pair (param (tref null $s) i32 (tref null $s)))
  (pglobal $root (mut (tref null $s)) (tref.null $s))
  (global $held (mut exnref) (ref.null exn))

  (tfunc $root_ref (result (tref null $s)) (tglobal.get $root))
  (tfunc $publish (param $o (tref null $s)) (tglobal.set $root (local.get $o)))
  (tfunc $fresh (param $v i32) (result (tref null $s)) (tstruct.new $s (local.get $v)))
  (tfunc $value_of (param $x (tref null $s)) (result i32)
    (tstruct.get $s 0 (tref.cast_read (local.get $x))))
  (tfunc $root_eq (param $x (tref null $s)) (result i32)
    (tref.eq (local.get $x) (tglobal.get $root)))

  (tfunc (export "init") (param $v i32)
    (tglobal.set $root (tstruct.new $s (local.get $v))))
  (tfunc (export "set_root_value") (param $v i32)
    (tstruct.set $s 0 (tref.cast_write (tglobal.get $root)) (local.get $v)))
  (tfunc (export "read_root") (result i32)
    (tstruct.get $s 0 (tref.cast_read (tglobal.get $root))))

  ;; Throw and catch in one ordinary activation, no transaction involved.
  (func (export "round_trip") (param $null i32) (result i32)
    (local $r (tref null $s))
    (local $caught (tref null $s))
    (local.set $r (tcall $root_ref))
    (local.set $caught
      (block $h (result (tref null $s))
        (try_table (catch $error $h)
          (if (local.get $null) (then (throw $error (tref.null $s))))
          (throw $error (local.get $r)))
        unreachable))
    (if (result i32) (local.get $null)
      (then (tref.is_null (local.get $caught)))
      (else (tcall $root_eq (local.get $caught)))))

  ;; Several fields: two references around a scalar.
  (func (export "pair") (param $v i32) (result i32 i32 i32)
    (local $a (tref null $s))
    (local $b (tref null $s))
    (local $n i32)
    (local.set $a (tcall $root_ref))
    (local.set $b (tcall $fresh (local.get $v)))
    (block $h (result (tref null $s) i32 (tref null $s))
      (try_table (catch $pair $h)
        (throw $pair (local.get $a) (i32.const 7) (local.get $b)))
      unreachable)
    (local.set $b)
    (local.set $n)
    (local.set $a)
    (local.get $n)
    (tcall $root_eq (local.get $a))
    (tcall $value_of (local.get $b)))

  ;; Throw and catch a transaction-local object inside its transaction.
  (tfunc (export "local_round_trip") (param $v i32) (result i32)
    (local $caught (tref null $s))
    (local.set $caught
      (block $h (result (tref null $s))
        (try_table (catch $error $h) (throw $error (tstruct.new $s (local.get $v))))
        unreachable))
    (tstruct.get $s 0 (tref.cast_read (local.get $caught))))

  ;; Hold an exception whose payload is the persistent root.
  (func (export "hold_root")
    (local $r (tref null $s))
    (local.set $r (tcall $root_ref))
    (global.set $held
      (block $h (result exnref)
        (try_table (catch_all_ref $h) (throw $error (local.get $r)))
        unreachable)))

  ;; Throw a transaction-local object inside a transaction and keep the
  ;; exception, but not the object, past the commit.
  (tfunc $throw_fresh_tx (param $v i32) (result exnref)
    (block $h (result exnref)
      (try_table (catch_all_ref $h) (throw $error (tstruct.new $s (local.get $v))))
      unreachable))
  (func (export "hold_fresh") (param $v i32)
    (global.set $held (tcall $throw_fresh_tx (local.get $v))))

  ;; As above, but the object also becomes the persistent root in the same
  ;; transaction, so the commit promotes it to a persistent record.
  (tfunc $throw_rooted_tx (param $v i32) (result exnref)
    (local $o (tref null $s))
    (local.set $o (tstruct.new $s (local.get $v)))
    (tglobal.set $root (local.get $o))
    (block $h (result exnref)
      (try_table (catch_all_ref $h) (throw $error (local.get $o)))
      unreachable))
  (func (export "hold_rooted") (param $v i32)
    (global.set $held (tcall $throw_rooted_tx (local.get $v))))

  ;; The exception is taken inside a transaction that then fails.
  (tfunc $hold_then_fail_tx (param $v i32)
    (global.set $held (tcall $throw_fresh_tx (local.get $v)))
    (tfail (i32.const 9)))
  (func (export "hold_aborted") (param $v i32) (result i32)
    (tblock (result i32)
      ((tcall $hold_then_fail_tx (local.get $v)) (i32.const 0))
      (else)))

  ;; Rethrow the held exception and catch its payload.
  (func $catch_held (result (tref null $s))
    (block $h (result (tref null $s))
      (try_table (catch $error $h) (throw_ref (global.get $held)))
      unreachable))
  (func (export "caught_is_null") (result i32) (tref.is_null (call $catch_held)))
  (func (export "caught_value") (result i32) (tcall $value_of (call $catch_held)))
  (func (export "caught_is_root") (result i32) (tcall $root_eq (call $catch_held)))
  (func (export "caught") (result (tref null $s)) (call $catch_held))

  ;; Kotlin's `finally`: catch_all_ref, a body that commits, then throw_ref.
  ;; The body publishes the payload object, so the commit promotes it and
  ;; rewrites the frame's volatile word; the in-flight payload keeps its name.
  (func (export "finally_commit") (param $v i32) (result i32 i32)
    (local $o (tref null $s))
    (local $e exnref)
    (local $x (tref null $s))
    (local.set $o (tcall $fresh (local.get $v)))
    (local.set $x
      (block $outer (result (tref null $s))
        (try_table (catch $error $outer)
          (local.set $e
            (block $h (result exnref)
              (try_table (catch_all_ref $h) (throw $error (local.get $o)))
              unreachable))
          (tcall $publish (local.get $o))
          (throw_ref (local.get $e)))
        unreachable))
    (tcall $value_of (local.get $x))
    (tcall $root_eq (local.get $x))))
"#;

fn engine() -> Engine {
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .wasm_exceptions(true)
        .retain_wasm_bytecode(true)
        .collector(crate::Collector::Copying);
    // Direct reference fixups require compiler safepoints, not debug frames.
    #[cfg(feature = "debug")]
    config.guest_debug(false);
    Engine::new(&config).unwrap()
}

fn collector() -> TransactionPersistentCollector {
    [
        TransactionPersistentCollector::RetainedGraph,
        TransactionPersistentCollector::Reference,
        TransactionPersistentCollector::ParallelSnapshot,
    ]
    .into_iter()
    .find(|collector| collector.is_available())
    .expect("a persistent collector")
}

fn open(engine: &Engine, directory: &Path) -> (Store<()>, Instance) {
    let module = Module::new(engine, MODULE).unwrap();
    let mut store = Store::new(engine, ());
    let mut components = TransactionComponentConfig::new(TransactionStorageConfig::FileBacked {
        memory_path: directory.join("memory"),
        log_path: directory.join("log"),
        mode: TransactionStorageMode::Create { log_blocks: 64 },
    });
    components.persistent_collector = collector();
    store
        .configure_transaction_components(&module, &components)
        .unwrap();
    let instance = Instance::new(&mut store, &module, &[]).unwrap();
    (store, instance)
}

fn call<P: crate::WasmParams, R: crate::WasmResults>(
    store: &mut Store<()>,
    instance: Instance,
    name: &str,
    params: P,
) -> crate::Result<R> {
    instance
        .get_typed_func::<P, R>(&mut *store, name)?
        .call(&mut *store, params)
}

/// The raw word the catch materialised. Inspected immediately and never fed
/// back to Wasm.
fn caught_raw(store: &mut Store<()>, instance: Instance) -> u64 {
    let function = instance.get_func(&mut *store, "caught").unwrap();
    let mut result = [ValRaw::null()];
    // SAFETY: `caught` takes no parameters and returns one transactional
    // reference, which fits the single slot.
    unsafe { function.call_unchecked(&mut *store, &mut result).unwrap() };
    u64::from(result[0].get_transactionref())
}

fn names_persistent_record(raw: u64) -> bool {
    use super::addressing::{RefWord, ReferenceAddressing, SelectedRef};
    let raw = wasmtime_environ::TransactionRefBits::try_from(raw).unwrap();
    SelectedAddressing::is_persistent_ref(SelectedRef::from_bits(raw))
}

#[test]
fn exception_payload_fact_matches_the_reference_abi() {
    // Generated code converts exactly when the selected mode says so, and the
    // object table's payload word is the reference word itself.
    assert_eq!(
        <SelectedAddressing as ExternAddressing>::EXCEPTION_PAYLOAD_CONVERTS,
        engine()
            .tunables()
            .transaction_addressing
            .exception_payload_converts()
    );
    assert!(
        !<super::addressing::ObjectTableAddressing as ExternAddressing>::EXCEPTION_PAYLOAD_CONVERTS
    );
}

#[test]
fn exception_payloads_round_trip_null_persistent_and_multiple_fields() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    call::<i32, ()>(&mut store, instance, "init", 42).unwrap();
    assert_eq!(
        call::<i32, i32>(&mut store, instance, "round_trip", 0).unwrap(),
        1
    );
    assert_eq!(
        call::<i32, i32>(&mut store, instance, "round_trip", 1).unwrap(),
        1
    );
    assert_eq!(
        call::<i32, (i32, i32, i32)>(&mut store, instance, "pair", 5).unwrap(),
        (7, 1, 5)
    );
    assert_eq!(
        call::<i32, i32>(&mut store, instance, "local_round_trip", 6).unwrap(),
        6
    );
}

#[test]
fn exception_payload_survives_a_new_version_and_names_the_newest_record() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    call::<i32, ()>(&mut store, instance, "init", 10).unwrap();
    call::<(), ()>(&mut store, instance, "hold_root", ()).unwrap();
    // A commit publishes a new version of the root while the exception is held.
    call::<i32, ()>(&mut store, instance, "set_root_value", 11).unwrap();
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_value", ()).unwrap(),
        11
    );
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_is_root", ()).unwrap(),
        1
    );
    if <SelectedAddressing as ExternAddressing>::EXCEPTION_PAYLOAD_CONVERTS {
        assert!(names_persistent_record(caught_raw(&mut store, instance)));
    }
}

#[test]
fn exception_payload_keeps_a_transaction_local_object_past_its_commit() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    call::<i32, ()>(&mut store, instance, "init", 1).unwrap();
    // The object is named only by the held exception's payload when its
    // transaction commits.
    call::<i32, ()>(&mut store, instance, "hold_fresh", 23).unwrap();
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_value", ()).unwrap(),
        23
    );
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_is_root", ()).unwrap(),
        0
    );
    // It stays a volatile object: nothing published it.
    if <SelectedAddressing as ExternAddressing>::EXCEPTION_PAYLOAD_CONVERTS {
        assert!(!names_persistent_record(caught_raw(&mut store, instance)));
    }
}

#[test]
fn exception_payload_object_promoted_by_its_commit_resolves_to_its_record() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    call::<i32, ()>(&mut store, instance, "hold_rooted", 31).unwrap();
    assert_eq!(
        call::<(), i32>(&mut store, instance, "read_root", ()).unwrap(),
        31
    );
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_value", ()).unwrap(),
        31
    );
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_is_root", ()).unwrap(),
        1
    );
    if <SelectedAddressing as ExternAddressing>::EXCEPTION_PAYLOAD_CONVERTS {
        assert!(names_persistent_record(caught_raw(&mut store, instance)));
    }
}

#[test]
fn exception_payload_held_across_a_commit_in_a_finally_body() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    assert_eq!(
        call::<i32, (i32, i32)>(&mut store, instance, "finally_commit", 17).unwrap(),
        (17, 1)
    );
    assert_eq!(
        call::<(), i32>(&mut store, instance, "read_root", ()).unwrap(),
        17
    );
}

#[test]
fn exception_payload_of_an_aborted_transaction_fails_only_on_use() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    call::<i32, ()>(&mut store, instance, "init", 3).unwrap();
    assert_eq!(
        call::<i32, i32>(&mut store, instance, "hold_aborted", 4).unwrap(),
        9
    );
    // Catching the payload of the failed transaction works; the object it
    // names was rolled back with that transaction.
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_is_null", ()).unwrap(),
        0
    );
    let error = call::<(), i32>(&mut store, instance, "caught_value", ()).unwrap_err();
    assert!(
        format!("{error:#}").contains("unknown transaction object ref handle"),
        "{error:#}"
    );
    // The Store stays usable.
    assert_eq!(
        call::<(), i32>(&mut store, instance, "read_root", ()).unwrap(),
        3
    );
}

#[test]
fn exception_payload_survives_completed_persistent_gc_cycles() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    call::<i32, ()>(&mut store, instance, "init", 50).unwrap();
    for value in 51..55 {
        // Superseded versions give the collector something to reclaim.
        call::<i32, ()>(&mut store, instance, "set_root_value", value).unwrap();
    }
    call::<(), ()>(&mut store, instance, "hold_root", ()).unwrap();
    let before = caught_raw(&mut store, instance);
    for _ in 0..2 {
        // In offset-moving builds a completed cycle relocates the live graph
        // and rewrites the words its root inventory sees; the held payload is
        // outside that inventory and keeps its name.
        let report = store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())
            .unwrap();
        assert!(report.complete, "unbounded quiescent cycle must complete");
        assert_eq!(
            call::<(), i32>(&mut store, instance, "caught_value", ()).unwrap(),
            54
        );
        assert_eq!(
            call::<(), i32>(&mut store, instance, "caught_is_root", ()).unwrap(),
            1
        );
    }
    if <SelectedAddressing as ExternAddressing>::EXCEPTION_PAYLOAD_CONVERTS
        && <SelectedGcFormat as GcRecordFormat>::GC_MOVING_EPOCH
    {
        assert_ne!(
            caught_raw(&mut store, instance),
            before,
            "the moving epoch kept the old physical word"
        );
    }
}

// Limit (M04 4.9): a payload name is not a root for the collectors that run at
// quiescent boundaries. An object named only by a held exception may be
// collected; its handle is retired, never reused, so a later catch yields a
// stale word that fails on use and names no other object. Same in every mode.

#[test]
fn exception_payload_is_not_a_volatile_gc_root_and_fails_closed() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    call::<i32, ()>(&mut store, instance, "init", 1).unwrap();
    call::<i32, ()>(&mut store, instance, "hold_fresh", 23).unwrap();
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_value", ()).unwrap(),
        23
    );
    let report = store.transaction_gc().unwrap();
    assert!(!report.deferred);
    assert!(report.reclaimed_objects >= 1, "{report:?}");
    let stale = |store: &mut Store<()>| {
        let error = call::<(), i32>(store, instance, "caught_value", ()).unwrap_err();
        assert!(
            format!("{error:#}").contains("unknown transaction object ref handle"),
            "{error:#}"
        );
    };
    stale(&mut store);
    // New objects take fresh handles; the retired one names none of them.
    for value in 0..4 {
        assert_eq!(
            call::<i32, (i32, i32, i32)>(&mut store, instance, "pair", value).unwrap(),
            (7, 1, value)
        );
    }
    stale(&mut store);
    call::<i32, ()>(&mut store, instance, "hold_fresh", 27).unwrap();
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_value", ()).unwrap(),
        27
    );
}

#[test]
fn exception_payload_is_not_a_persistent_gc_root_and_fails_closed() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    call::<i32, ()>(&mut store, instance, "init", 60).unwrap();
    call::<(), ()>(&mut store, instance, "hold_root", ()).unwrap();
    // The held payload now names the only reference to the old root.
    call::<i32, ()>(&mut store, instance, "init", 61).unwrap();
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_value", ()).unwrap(),
        60
    );
    for _ in 0..2 {
        let report = store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())
            .unwrap();
        assert!(report.complete);
    }
    assert_eq!(
        call::<(), i32>(&mut store, instance, "caught_is_null", ()).unwrap(),
        0
    );
    // Object-table `tref.eq` compares words (0 here); offset `tref.eq`
    // resolves identities and so reports the stale handle.
    match call::<(), i32>(&mut store, instance, "caught_is_root", ()) {
        Ok(equal) => assert_eq!(equal, 0),
        Err(error) => assert!(
            format!("{error:#}").contains("unknown transaction object ref handle"),
            "{error:#}"
        ),
    }
    let error = call::<(), i32>(&mut store, instance, "caught_value", ()).unwrap_err();
    assert!(
        format!("{error:#}").contains("unknown transaction object ref handle"),
        "{error:#}"
    );
    assert_eq!(
        call::<(), i32>(&mut store, instance, "read_root", ()).unwrap(),
        61
    );
}
