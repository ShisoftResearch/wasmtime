//! What a `tglobal.get` of a pglobal object reference returns, in every
//! build (design note 2026-11-23 in
//! `docs/shisoft/2026-11-13-direct-offset-optimization-handoff.md`).
//!
//! An MVCC pglobal version holds the object's identity. The read
//! materialises it into the object's word and, since that word names the
//! object by construction, returns it without resolving it back to an
//! identity (`Visibility::global_version_is_identity`). These tests pin the
//! result that skipped lookup used to check: every read names the snapshot's
//! object, with the snapshot's value, whether the reads are in one segment,
//! on both sides of a host call (a segment boundary), around commits by
//! another Store, or after completed persistent GC cycles (which relocate
//! the graph in offset-moving builds); and every alias of the object
//! compares equal (`tref.eq` compares identities).

use super::addressing::{GcRecordFormat, RefWord, SelectedGcFormat, SelectedRef};
use super::visibility::{SelectedVisibility, Visibility};
use super::{
    TransactionComponentConfig, TransactionPersistentCollector, TransactionPersistentGcConfig,
    TransactionStorageConfig, TransactionStorageMode,
};
use crate::{Config, Engine, Func, Instance, Module, RootScope, Store, TransactionAnyRef, ValRaw};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

const MODULE: &str = r#"
(module
  (tfunc $advance (import "host" "advance"))
  (type $s (tstruct (field (mut i32))))
  (pglobal $root (mut (tref null $s)) (tref.null $s))

  (tfunc $value (param $x (tref null $s)) (result i32)
    (tstruct.get $s 0 (tref.cast_read (local.get $x))))

  (tfunc (export "init") (param $v i32)
    (tglobal.set $root (tstruct.new $s (local.get $v))))
  ;; A new object becomes the root.
  (tfunc (export "replace") (param $v i32)
    (tglobal.set $root (tstruct.new $s (local.get $v))))
  ;; A new version of the root object.
  (tfunc (export "set_value") (param $v i32)
    (tstruct.set $s 0 (tref.cast_write (tglobal.get $root)) (local.get $v)))
  (tfunc (export "read") (result i32) (tcall $value (tglobal.get $root)))
  (tfunc (export "root") (result (tref $s)) (tref.as_non_null (tglobal.get $root)))
  (tfunc (export "is_root") (param $x (tref $s)) (result i32)
    (tref.eq (local.get $x) (tglobal.get $root)))

  ;; $n further reads in one transaction: (all name the first read's object,
  ;; all read its value, that value).
  (tfunc (export "repeat") (param $n i32) (result i32 i32 i32)
    (local $first (tref null $s)) (local $x (tref null $s))
    (local $v i32) (local $eq i32) (local $same i32)
    (local.set $first (tglobal.get $root))
    (local.set $v (tcall $value (local.get $first)))
    (local.set $eq (i32.const 1))
    (local.set $same (i32.const 1))
    (block $done
      (loop $again
        (br_if $done (i32.eqz (local.get $n)))
        (local.set $x (tglobal.get $root))
        (local.set $eq (i32.and (local.get $eq) (tref.eq (local.get $x) (local.get $first))))
        (local.set $same (i32.and (local.get $same)
          (i32.eq (tcall $value (local.get $x)) (local.get $v))))
        (local.set $n (i32.sub (local.get $n) (i32.const 1)))
        (br $again)))
    (local.get $eq) (local.get $same) (local.get $v))

  ;; A read, a host call (another Store may commit), a read:
  ;; (value of the first, value of the second, they compare equal,
  ;;  value of the first word read again).
  (tfunc (export "around_advance") (result i32 i32 i32 i32)
    (local $a (tref null $s)) (local $b (tref null $s)) (local $va i32)
    (local.set $a (tglobal.get $root))
    (local.set $va (tcall $value (local.get $a)))
    (tcall $advance)
    (local.set $b (tglobal.get $root))
    (local.get $va)
    (tcall $value (local.get $b))
    (tref.eq (local.get $a) (local.get $b))
    (tcall $value (local.get $a))))
"#;

fn engine() -> Engine {
    let mut config = Config::new();
    config
        .wasm_gc(true)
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
    let advance = Func::wrap(&mut store, || {});
    let instance = Instance::new(&mut store, &module, &[advance.into()]).unwrap();
    (store, instance)
}

fn call<S: crate::AsContextMut, P: crate::WasmParams, R: crate::WasmResults>(
    mut store: S,
    instance: Instance,
    name: &str,
    params: P,
) -> crate::Result<R> {
    instance
        .get_typed_func::<P, R>(&mut store, name)?
        .call(&mut store, params)
}

/// The raw word `root` returns. Inspected immediately, never fed back.
fn root_raw(store: &mut Store<()>, instance: Instance) -> u64 {
    let function = instance.get_func(&mut *store, "root").unwrap();
    let mut result = [ValRaw::null()];
    // SAFETY: `root` takes no parameters and returns one transactional
    // reference, which fits the single slot.
    unsafe { function.call_unchecked(&mut *store, &mut result).unwrap() };
    u64::from(result[0].get_transactionref())
}

#[test]
fn stored_global_words_are_not_identities() {
    use super::GlobalSnapshot;
    // A stored word is validated in every build, MVCC included.
    for value in [
        GlobalSnapshot::TxnRef(4),
        GlobalSnapshot::GcRef(4),
        GlobalSnapshot::I32(4),
    ] {
        assert!(!SelectedVisibility::global_version_is_identity(&value));
    }
}

#[test]
fn repeated_pglobal_reads_in_one_transaction_name_one_object_and_value() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    call::<_, i32, ()>(&mut store, instance, "init", 7).unwrap();
    let alias = {
        let mut scope = RootScope::new(&mut store);
        call::<_, (), TransactionAnyRef>(&mut scope, instance, "root", ())
            .unwrap()
            .to_owned_rooted(&mut scope)
            .unwrap()
    };
    assert_eq!(
        call::<_, i32, (i32, i32, i32)>(&mut store, instance, "repeat", 64).unwrap(),
        (1, 1, 7)
    );
    // A new version of the same object: reads name it, with the new value,
    // and a host alias captured before the update compares equal.
    call::<_, i32, ()>(&mut store, instance, "set_value", 8).unwrap();
    assert_eq!(
        call::<_, i32, (i32, i32, i32)>(&mut store, instance, "repeat", 64).unwrap(),
        (1, 1, 8)
    );
    {
        let mut scope = RootScope::new(&mut store);
        let alias = alias.to_rooted(&mut scope).unwrap();
        assert_eq!(
            call::<_, TransactionAnyRef, i32>(&mut scope, instance, "is_root", alias).unwrap(),
            1
        );
    }
    // A new root object: the old alias no longer names the root.
    call::<_, i32, ()>(&mut store, instance, "replace", 9).unwrap();
    assert_eq!(
        call::<_, i32, (i32, i32, i32)>(&mut store, instance, "repeat", 64).unwrap(),
        (1, 1, 9)
    );
    let mut scope = RootScope::new(&mut store);
    let alias = alias.to_rooted(&mut scope).unwrap();
    assert_eq!(
        call::<_, TransactionAnyRef, i32>(&mut scope, instance, "is_root", alias).unwrap(),
        0
    );
}

#[test]
fn pglobal_reads_name_the_same_object_after_completed_gc_cycles() {
    let engine = engine();
    let directory = tempfile::tempdir().unwrap();
    let (mut store, instance) = open(&engine, directory.path());
    call::<_, i32, ()>(&mut store, instance, "init", 50).unwrap();
    for value in 51..55 {
        // Superseded versions give the collector something to reclaim.
        call::<_, i32, ()>(&mut store, instance, "set_value", value).unwrap();
    }
    let alias = {
        let mut scope = RootScope::new(&mut store);
        call::<_, (), TransactionAnyRef>(&mut scope, instance, "root", ())
            .unwrap()
            .to_owned_rooted(&mut scope)
            .unwrap()
    };
    let before = root_raw(&mut store, instance);
    for _ in 0..2 {
        // In offset-moving builds a completed cycle relocates the graph.
        let report = store
            .transaction_persistent_gc(TransactionPersistentGcConfig::default())
            .unwrap();
        assert!(report.complete, "unbounded quiescent cycle must complete");
        assert_eq!(
            call::<_, i32, (i32, i32, i32)>(&mut store, instance, "repeat", 16).unwrap(),
            (1, 1, 54)
        );
        let mut scope = RootScope::new(&mut store);
        let alias = alias.to_rooted(&mut scope).unwrap();
        assert_eq!(
            call::<_, TransactionAnyRef, i32>(&mut scope, instance, "is_root", alias).unwrap(),
            1
        );
    }
    if <SelectedRef as RefWord>::NAMES_PERSISTENT
        && <SelectedGcFormat as GcRecordFormat>::GC_MOVING_EPOCH
    {
        assert_ne!(
            root_raw(&mut store, instance),
            before,
            "the moving epoch kept the old physical word"
        );
    }
}

/// Two Stores on one shared file-backed runtime, the writer driven from its
/// own thread (its own transaction owner).
struct Shared {
    reader: Store<()>,
    reader_instance: Instance,
    writer: Arc<Mutex<(Store<()>, Instance)>>,
}

fn shared(directory: &Path, advance: impl Fn() + Send + Sync + 'static) -> Shared {
    use crate::_internal::transaction_persistence::{
        SharedTransactionRegionRuntimeForTest, adopt_shared_runtime_for_test,
        bind_shared_transaction_globals_for_test, create_shared_file_backed_runtime_for_test,
        module_fingerprint_bytes_for_test,
        register_module_defined_durable_func_refs_with_fingerprint_for_test,
    };
    fn instantiate(
        store: &mut Store<()>,
        module: &Module,
        runtime: &SharedTransactionRegionRuntimeForTest,
        fingerprint: u64,
        advance: Func,
    ) -> Instance {
        adopt_shared_runtime_for_test(store, runtime).unwrap();
        let instance = Instance::new_with_transaction_module_namespace(
            &mut *store,
            module,
            &[advance.into()],
            crate::TransactionModuleNamespace::new(fingerprint),
        )
        .unwrap();
        register_module_defined_durable_func_refs_with_fingerprint_for_test(
            store,
            &instance,
            fingerprint,
        )
        .unwrap();
        bind_shared_transaction_globals_for_test(store, &instance).unwrap();
        instance
    }
    let runtime = create_shared_file_backed_runtime_for_test(
        directory.join("memory"),
        directory.join("log"),
        64,
    )
    .unwrap();
    let engine = engine();
    let bytes = wat::parse_str(MODULE).unwrap();
    let fingerprint = module_fingerprint_bytes_for_test(&bytes);
    let module = Module::new(&engine, &bytes).unwrap();
    let mut writer = Store::new(&engine, ());
    let noop = Func::wrap(&mut writer, || {});
    let writer_instance = instantiate(&mut writer, &module, &runtime, fingerprint, noop);
    call::<_, i32, ()>(&mut writer, writer_instance, "init", 10).unwrap();
    let mut reader = Store::new(&engine, ());
    let advance = Func::wrap(&mut reader, move || advance());
    let reader_instance = instantiate(&mut reader, &module, &runtime, fingerprint, advance);
    Shared {
        reader,
        reader_instance,
        writer: Arc::new(Mutex::new((writer, writer_instance))),
    }
}

#[test]
fn pglobal_read_keeps_its_snapshot_object_while_another_store_commits() {
    if !<SelectedVisibility as Visibility>::MULTIVERSION {
        // Single-version reads hold read locks the writer would wait on.
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let writer_slot: Arc<Mutex<Option<Arc<Mutex<(Store<()>, Instance)>>>>> = Default::default();
    let for_host = writer_slot.clone();
    let mut shared = shared(directory.path(), move || {
        let writer = for_host.lock().unwrap().clone().expect("writer installed");
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut writer = writer.lock().unwrap();
                    let (store, instance) = &mut *writer;
                    // Two new versions of the root object. (A new root
                    // object would need a promoting commit, whose reference
                    // relocation requires exactly one attached Store.)
                    call::<_, i32, ()>(&mut *store, *instance, "set_value", 30).unwrap();
                    call::<_, i32, ()>(&mut *store, *instance, "set_value", 31).unwrap();
                })
                .join()
                .unwrap()
        });
    });
    *writer_slot.lock().unwrap() = Some(shared.writer.clone());
    // Both reads, on both sides of the host call, see the snapshot's object
    // and value, and compare equal.
    assert_eq!(
        call::<_, (), (i32, i32, i32, i32)>(
            &mut shared.reader,
            shared.reader_instance,
            "around_advance",
            ()
        )
        .unwrap(),
        (10, 10, 1, 10)
    );
    // A later transaction sees the newest version.
    assert_eq!(
        call::<_, i32, (i32, i32, i32)>(&mut shared.reader, shared.reader_instance, "repeat", 8)
            .unwrap(),
        (1, 1, 31)
    );
}

#[test]
fn pglobal_reads_in_one_segment_keep_the_snapshot_while_another_store_commits() {
    if !<SelectedVisibility as Visibility>::MULTIVERSION {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut shared = shared(directory.path(), || {});
    let done = AtomicBool::new(false);
    let commits = AtomicU32::new(0);
    let writer = shared.writer.clone();
    let result = std::thread::scope(|scope| {
        // The writer commits new versions of the root object while the
        // reader's single transaction keeps reading the pglobal.
        scope.spawn(|| {
            let mut writer = writer.lock().unwrap();
            let (store, instance) = &mut *writer;
            let mut value = 100;
            // Bounded: no GC runs while the reader's snapshot is open, so
            // every version stays in the region.
            while !done.load(Ordering::Acquire) && value < 124 {
                call::<_, i32, ()>(&mut *store, *instance, "set_value", value).unwrap();
                commits.fetch_add(1, Ordering::Release);
                value += 1;
            }
        });
        let result = call::<_, i32, (i32, i32, i32)>(
            &mut shared.reader,
            shared.reader_instance,
            "repeat",
            20_000,
        );
        done.store(true, Ordering::Release);
        result
    });
    // Every read names the first read's object with the snapshot's value,
    // which is one committed value (the writer may commit before the
    // reader's snapshot begins).
    let (eq, same, value) = result.unwrap();
    assert_eq!((eq, same), (1, 1));
    assert!(value == 10 || (100..124).contains(&value), "{value}");
    // The last writer commit is visible to the next transaction.
    let commits = commits.load(Ordering::Acquire) as i32;
    let latest =
        call::<_, (), i32>(&mut shared.reader, shared.reader_instance, "read", ()).unwrap();
    assert_eq!(latest, if commits == 0 { 10 } else { 100 + commits - 1 });
}
