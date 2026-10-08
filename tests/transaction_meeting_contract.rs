#![cfg(all(feature = "transaction", unix))]

use wasmtime::_internal::transaction_persistence::reopen_and_recover_file_backed_region;
use wasmtime::{
    Caller, Collector, Config, Engine, ExternRef, Func, Instance, Module, RootScope, Store,
};

const MEETING_GRAPH: &str = r#"
(module
  (import "host" "collect" (func $collect))
  (type $Foo (tstruct
    (field $value (mut i32))
    (field $next (mut (tref null $Foo)))
    (field $alias (mut (tref null $Foo)))))
  (pglobal $root (mut (tref null $Foo)) (tref.null $Foo))
  (tfunc $initialize
    (if (tref.is_null (tglobal.get $root))
      (then (tglobal.set $root
        (tstruct.new $Foo (i32.const 10) (tref.null $Foo) (tref.null $Foo))))))
  (func $start (tblock ((tcall $initialize)) (else (drop) unreachable)))
  (start $start)
  (func (export "scenario") (result i32 i32 i32 i32 i32 i32)
    (local $x (tref null $Foo))
    (local $same (tref null $Foo))
    (local $child (tref null $Foo))
    (local $z (tref null $Foo))
    (local $writer (tref null write $Foo))
    (local $reader (tref null read $Foo))
    (local $scalar i32)
    (tblock
      ((local.set $x (local.tee $writer
         (tstruct.new $Foo (i32.const 20) (tref.null $Foo) (tref.null $Foo))))
       (local.set $same (local.get $x))
       (local.set $child
         (tstruct.new $Foo (i32.const 30) (local.get $x) (tref.null $Foo)))
       (tstruct.set $Foo $next (local.get $writer) (local.get $child))
       (tstruct.set $Foo $next (tref.cast_write (tglobal.get $root)) (local.get $x))
       (tstruct.set $Foo $alias (tref.cast_write (tglobal.get $root)) (local.get $x))
       (local.set $reader (tref.cast_read (local.get $x)))
       (drop (tstruct.new $Foo (i32.const 99) (tref.null $Foo) (tref.null $Foo))))
      (else (drop) unreachable))
    (if (i32.eqz (i32.and (tref.is_null (local.get $writer)) (tref.is_null (local.get $reader))))
      (then unreachable))
    (call $collect)
    (tblock
      ((local.set $z (tstruct.get $Foo $next (tref.cast_read (local.get $x))))
       (local.set $reader (tref.cast_read (local.get $z)))
       (local.set $scalar (tstruct.get $Foo $value (local.get $reader)))
       (local.set $writer (tref.cast_write (local.get $x)))
       (tstruct.set $Foo $next (local.get $writer) (tref.null $Foo)))
      (else (drop) unreachable))
    (if (i32.eqz (i32.and (tref.is_null (local.get $writer)) (tref.is_null (local.get $reader))))
      (then unreachable))
    (call $collect)
    (tblock
      ((local.set $writer (tref.cast_write (local.get $z)))
       (tstruct.set $Foo $value (local.get $writer) (i32.const 31))
       (tstruct.set $Foo $alias (tref.cast_write (local.get $x)) (local.get $z)))
      (else (drop) unreachable))
    (call $collect)
    (local.get $scalar)
    (i32.and (tref.is_null (local.get $writer)) (tref.is_null (local.get $reader)))
    (tref.eq (local.get $x) (local.get $same))
    (tblock (result i32 i32 i32)
      ((tstruct.get $Foo $value (tref.cast_read (local.get $z)))
       (tref.is_null (tstruct.get $Foo $next (tref.cast_read (local.get $x))))
       (tref.eq (local.get $x) (tstruct.get $Foo $next (tref.cast_read (local.get $z)))))
      (else (drop) unreachable)))
  (tfunc (export "snapshot") (result i32 i32 i32 i32)
    (local $root (tref null read $Foo))
    (local $x (tref null read $Foo))
    (local $z (tref null read $Foo))
    (local.set $root (tref.cast_read (tglobal.get $root)))
    (local.set $x (tref.cast_read (tstruct.get $Foo $next (local.get $root))))
    (local.set $z (tref.cast_read (tstruct.get $Foo $alias (local.get $x))))
    (tstruct.get $Foo $value (local.get $root))
    (tstruct.get $Foo $value (local.get $x))
    (tstruct.get $Foo $value (local.get $z))
    (i32.and
      (tref.is_null (tstruct.get $Foo $next (local.get $x)))
      (i32.and
        (tref.eq (local.get $x) (tstruct.get $Foo $alias (local.get $root)))
        (tref.eq (local.get $x) (tstruct.get $Foo $next (local.get $z))))))
  (tfunc (export "advance")
    (local $child (tref null write $Foo))
    (local.set $child (tref.cast_write
      (tstruct.get $Foo $alias
        (tref.cast_read (tstruct.get $Foo $next (tref.cast_read (tglobal.get $root)))))))
    (tstruct.set $Foo $value (local.get $child)
      (i32.add (tstruct.get $Foo $value (local.get $child)) (i32.const 1)))))
"#;

fn engine(collector: Collector) -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .wasm_tail_call(true)
        .collector(collector)
        .retain_wasm_bytecode(true);
    Engine::new(&config)
}

fn instantiate(store: &mut Store<()>, module: &Module) -> wasmtime::Result<Instance> {
    let collect = Func::wrap(
        &mut *store,
        |mut caller: Caller<'_, ()>| -> wasmtime::Result<()> {
            {
                let mut scope = RootScope::new(&mut caller);
                for value in 0..32 {
                    let _garbage = ExternRef::new(&mut scope, value)?;
                }
            }
            caller.gc(None)?;
            Ok(())
        },
    );
    Instance::new(store, module, &[collect.into()])
}

#[test]
fn meeting_attach_detach_aliases_and_permissions_survive_live_reopen() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for durable in [false, true] {
            let directory = tempfile::tempdir()?;
            let memory = directory.path().join("memory");
            let log = directory.path().join("log");
            let engine = self::engine(collector)?;
            let module = Module::new(&engine, MEETING_GRAPH)?;
            let mut store = Store::new(&engine, ());
            if durable {
                store.create_transaction_storage(&module, &memory, &log, 64)?;
            }
            let instance = instantiate(&mut store, &module)?;
            assert_eq!(
                instance
                    .get_typed_func::<(), (i32, i32, i32, i32, i32, i32)>(&mut store, "scenario")?
                    .call(&mut store, ())?,
                (30, 1, 1, 31, 1, 1)
            );
            assert_eq!(
                instance
                    .get_typed_func::<(), (i32, i32, i32, i32)>(&mut store, "snapshot")?
                    .call(&mut store, ())?,
                (10, 20, 31, 1)
            );
            drop(store);
            if durable {
                let engine = self::engine(collector)?;
                let _unrelated = Module::new(&engine, "(module (type (struct (field f64))))")?;
                let module = Module::new(&engine, MEETING_GRAPH)?;
                let mut store = Store::new(&engine, ());
                store.open_transaction_storage(&module, &memory, &log)?;
                let instance = instantiate(&mut store, &module)?;
                store.gc(None)?;
                let snapshot =
                    instance.get_typed_func::<(), (i32, i32, i32, i32)>(&mut store, "snapshot")?;
                assert_eq!(snapshot.call(&mut store, ())?, (10, 20, 31, 1));
                instance
                    .get_typed_func::<(), ()>(&mut store, "advance")?
                    .call(&mut store, ())?;
                assert_eq!(snapshot.call(&mut store, ())?, (10, 20, 32, 1));
            }
        }
    }
    Ok(())
}

#[test]
fn meeting_native_caller_and_operand_aliases_survive_helper_promotion() -> wasmtime::Result<()> {
    let wasm = r#"
    (module
      (import "host" "collect" (func $collect))
      (type $Foo (tstruct (field $value (mut i32))))
      (global $saved (mut (tref null $Foo)) (tref.null $Foo))
      (pglobal $root (mut (tref null $Foo)) (tref.null $Foo))
      (func $make (result (tref null $Foo))
        (tblock (result (tref null $Foo))
          ((tstruct.new $Foo (i32.const 40)))
          (else (drop) unreachable)))
      (func $publish (param $object (tref null $Foo)) (result (tref null $Foo))
        (local $writer (tref null write $Foo))
        (local $reader (tref null read $Foo))
        (tblock
          ((local.set $writer (tref.cast_write (local.get $object)))
           (tstruct.set $Foo $value (local.get $writer) (i32.const 42))
           (tglobal.set $root (local.get $object))
           (local.set $reader (tref.cast_read (local.get $object))))
          (else (drop) unreachable))
        (if (i32.eqz (i32.and
              (tref.is_null (local.get $writer))
              (tref.is_null (local.get $reader))))
          (then unreachable))
        (call $collect)
        (local.get $object))
      (func $middle (param $object (tref null $Foo)) (result (tref null $Foo))
        (local $result (tref null $Foo))
        (local.set $result (call $publish (local.get $object)))
        (call $collect)
        (if (i32.eqz (tref.eq (local.get $object) (local.get $result)))
          (then unreachable))
        (local.get $result))
      (func $tail (param $object (tref null $Foo)) (result (tref null $Foo))
        (return_call $middle (local.get $object)))
      (func $abort (param $object (tref null $Foo))
        (local $writer (tref null write $Foo))
        (tblock
          ((local.set $writer (tref.cast_write (local.get $object)))
           (tstruct.set $Foo $value (local.get $writer) (i32.const 99))
           (tglobal.set $root (tref.null $Foo))
           (tfail (i32.const 0)))
          (else (drop)))
        (if (i32.eqz (tref.is_null (local.get $writer))) (then unreachable))
        (call $collect))
      (func (export "run") (param $tail i32) (result i32 i32 i32 i32)
        (local $object (tref null $Foo))
        (local $alias (tref null $Foo))
        (local $committed i32)
        (local $aborted i32)
        (local.set $object (call $make))
        (local.set $alias (local.get $object))
        (global.set $saved (local.get $object))
        (local.get $alias)
        (if (result (tref null $Foo)) (local.get $tail)
          (then (call $tail (local.get $object)))
          (else (call $middle (local.get $object))))
        tref.eq
        local.set $committed
        (local.get $alias)
        (call $abort (local.get $object))
        (call $collect)
        (local.get $object)
        tref.eq
        local.set $aborted
        (local.get $committed)
        (local.get $aborted)
        (tblock (result i32 i32)
          ((tstruct.get $Foo $value (tref.cast_read (local.get $alias)))
           (i32.and
             (tref.eq (local.get $object) (tglobal.get $root))
             (tref.eq (local.get $object) (global.get $saved))))
          (else (drop) unreachable)))
      (tfunc (export "snapshot") (result i32)
        (tstruct.get $Foo $value (tref.cast_read (tglobal.get $root)))))
    "#;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for durable in [false, true] {
            let directory = tempfile::tempdir()?;
            let memory = directory.path().join("memory");
            let log = directory.path().join("log");
            let engine = self::engine(collector)?;
            let module = Module::new(&engine, wasm)?;
            let mut store = Store::new(&engine, ());
            if durable {
                store.create_transaction_storage(&module, &memory, &log, 64)?;
            }
            let instance = instantiate(&mut store, &module)?;
            let run = instance.get_typed_func::<i32, (i32, i32, i32, i32)>(&mut store, "run")?;
            for tail in [0, 1, 0, 1] {
                assert_eq!(run.call(&mut store, tail)?, (1, 1, 42, 1));
            }
            drop(store);
            if durable {
                let engine = self::engine(collector)?;
                let module = Module::new(&engine, wasm)?;
                let mut store = Store::new(&engine, ());
                store.open_transaction_storage(&module, &memory, &log)?;
                let instance = instantiate(&mut store, &module)?;
                store.gc(None)?;
                assert_eq!(
                    instance
                        .get_typed_func::<(), i32>(&mut store, "snapshot")?
                        .call(&mut store, ())?,
                    42
                );
            }
        }
    }
    Ok(())
}

#[test]
fn meeting_local_only_escape_is_volatile_until_root_attachment() -> wasmtime::Result<()> {
    let wasm = r#"
    (module
      (type $Foo (tstruct
        (field $value (mut i32))
        (field $next (mut (tref null $Foo)))
        (field $alias (mut (tref null $Foo)))))
      (global $saved (mut (tref null $Foo)) (tref.null $Foo))
      (pglobal $root (mut (tref null $Foo)) (tref.null $Foo))
      (tfunc $initialize
        (if (tref.is_null (tglobal.get $root))
          (then (tglobal.set $root
            (tstruct.new $Foo (i32.const 1) (tref.null $Foo) (tref.null $Foo))))))
      (func $start (tblock ((tcall $initialize)) (else (drop) unreachable)))
      (start $start)
      (func (export "allocate") (result i32)
        (local $parent (tref null $Foo))
        (local $child (tref null $Foo))
        (local $writer (tref null write $Foo))
        (tblock
          ((local.set $parent (local.tee $writer
            (tstruct.new $Foo (i32.const 10) (tref.null $Foo) (tref.null $Foo))))
           (local.set $child
            (tstruct.new $Foo (i32.const 20) (local.get $parent) (tref.null $Foo)))
           (tstruct.set $Foo $next (local.get $writer) (local.get $child))
           (tstruct.set $Foo $alias (local.get $writer) (local.get $child))
           (drop (tstruct.new $Foo (i32.const 999) (tref.null $Foo) (tref.null $Foo))))
          (else (drop) unreachable))
        (global.set $saved (local.get $parent))
        (tref.is_null (local.get $writer)))
      (func (export "mutate")
        (tblock
          ((tstruct.set $Foo $value (tref.cast_write (global.get $saved)) (i32.const 11)))
          (else (drop) unreachable)))
      (func (export "return_only") (result (tref $Foo))
        (tblock (result (tref $Foo))
          ((tstruct.new $Foo (i32.const 40) (global.get $saved) (tref.null $Foo)))
          (else (drop) unreachable)))
      (tfunc (export "read_result") (param (tref $Foo)) (result i32)
        (tstruct.get $Foo $value (tref.cast_read (local.get 0))))
      (func (export "abort")
        (local $temporary (tref null $Foo))
        (tblock
          ((local.set $temporary
            (tstruct.new $Foo (i32.const 77) (global.get $saved) (tref.null $Foo)))
           (tstruct.set $Foo $value (tref.cast_write (global.get $saved)) (i32.const 99))
           (tfail (i32.const 0)))
          (else (drop)))
        (if (i32.eqz (tref.is_null (local.get $temporary))) (then unreachable)))
      (func (export "grow")
        (tblock
          ((tstruct.set $Foo $next (tref.cast_write (global.get $saved))
             (tstruct.new $Foo (i32.const 30) (global.get $saved) (tref.null $Foo)))
           (tstruct.set $Foo $alias (tref.cast_write (global.get $saved))
             (tstruct.get $Foo $next (tref.cast_read (global.get $saved)))))
          (else (drop) unreachable)))
      (func (export "publish")
        (tblock
          ((tstruct.set $Foo $next (tref.cast_write (tglobal.get $root)) (global.get $saved)))
          (else (drop) unreachable)))
      (func (export "abort_publish")
        (tblock
          ((tstruct.set $Foo $next (tref.cast_write (tglobal.get $root)) (global.get $saved))
           (tfail (i32.const 0)))
          (else (drop))))
      (tfunc (export "volatile_snapshot") (result i32 i32 i32)
        (local $parent (tref null read $Foo))
        (local $child (tref null read $Foo))
        (local.set $parent (tref.cast_read (global.get $saved)))
        (local.set $child (tref.cast_read (tstruct.get $Foo $next (local.get $parent))))
        (tstruct.get $Foo $value (local.get $parent))
        (tstruct.get $Foo $value (local.get $child))
        (i32.and
          (tref.eq (local.get $child) (tstruct.get $Foo $alias (local.get $parent)))
          (tref.eq (global.get $saved) (tstruct.get $Foo $next (local.get $child)))))
      (tfunc (export "persistent_snapshot") (result i32 i32 i32)
        (local $parent (tref null read $Foo))
        (local $child (tref null read $Foo))
        (local.set $parent (tref.cast_read (tstruct.get $Foo $next (tref.cast_read (tglobal.get $root)))))
        (local.set $child (tref.cast_read (tstruct.get $Foo $next (local.get $parent))))
        (tstruct.get $Foo $value (local.get $parent))
        (tstruct.get $Foo $value (local.get $child))
        (i32.and
          (tref.eq (local.get $child) (tstruct.get $Foo $alias (local.get $parent)))
          (tref.eq (local.get $parent) (tstruct.get $Foo $next (local.get $child))))))
    "#;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let directory = tempfile::tempdir()?;
        let memory = directory.path().join("memory");
        let log = directory.path().join("log");
        let engine = self::engine(collector)?;
        let module = Module::new(&engine, wasm)?;
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 64)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        assert_eq!(
            reopen_and_recover_file_backed_region(&log)?
                .object_winners
                .len(),
            1
        );
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "allocate")?
                .call(&mut store, ())?,
            1
        );
        let snapshot =
            instance.get_typed_func::<(), (i32, i32, i32)>(&mut store, "volatile_snapshot")?;
        store.gc(None)?;
        assert_eq!(snapshot.call(&mut store, ())?, (10, 20, 1));
        let returned = instance
            .get_typed_func::<(), wasmtime::TransactionAnyRef>(&mut store, "return_only")?
            .call(&mut store, ())?;
        let read_result = instance
            .get_typed_func::<wasmtime::TransactionAnyRef, i32>(&mut store, "read_result")?;
        store.gc(None)?;
        assert_eq!(read_result.call(&mut store, returned)?, 40);
        assert_eq!(
            reopen_and_recover_file_backed_region(&log)?
                .object_winners
                .len(),
            1,
            "local-only escape must not publish durable object records"
        );
        instance
            .get_typed_func::<(), ()>(&mut store, "mutate")?
            .call(&mut store, ())?;
        instance
            .get_typed_func::<(), ()>(&mut store, "abort")?
            .call(&mut store, ())?;
        store.gc(None)?;
        assert_eq!(snapshot.call(&mut store, ())?, (11, 20, 1));
        assert_eq!(
            reopen_and_recover_file_backed_region(&log)?
                .object_winners
                .len(),
            1
        );
        instance
            .get_typed_func::<(), ()>(&mut store, "grow")?
            .call(&mut store, ())?;
        store.gc(None)?;
        assert_eq!(snapshot.call(&mut store, ())?, (11, 30, 1));
        instance
            .get_typed_func::<(), ()>(&mut store, "abort_publish")?
            .call(&mut store, ())?;
        assert_eq!(
            reopen_and_recover_file_backed_region(&log)?
                .object_winners
                .len(),
            1
        );
        instance
            .get_typed_func::<(), ()>(&mut store, "publish")?
            .call(&mut store, ())?;
        assert_eq!(snapshot.call(&mut store, ())?, (11, 30, 1));
        assert_eq!(
            reopen_and_recover_file_backed_region(&log)?
                .object_winners
                .len(),
            3
        );
        assert_eq!(read_result.call(&mut store, returned)?, 40);
        assert_eq!(
            reopen_and_recover_file_backed_region(&log)?
                .object_winners
                .len(),
            3
        );
        drop(store);
        let engine = self::engine(collector)?;
        let module = Module::new(&engine, wasm)?;
        let mut store = Store::new(&engine, ());
        store.open_transaction_storage(&module, &memory, &log)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        store.gc(None)?;
        assert_eq!(
            instance
                .get_typed_func::<(), (i32, i32, i32)>(&mut store, "persistent_snapshot")?
                .call(&mut store, ())?,
            (11, 30, 1)
        );
    }
    Ok(())
}
