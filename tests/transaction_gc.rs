#![cfg(all(feature = "transaction", unix))]

use wasmtime::{
    AsContextMut, Caller, Collector, Config, Engine, Func, Instance, Module,
    OwnedTransactionAnyRef, RootScope, Store, TransactionAnyRef, TransactionExternRef,
};

const GRAPH: &str = r#"
(module
  (rec
    (type $Node (tstruct (field $value (mut i32)) (field $next (mut (tref null $Node)))))
    (type $Array (tarray (mut (tref null $Node)))))
  (global $volatile (mut (tref null $Node)) (tref.null $Node))
  (pglobal $durable (mut (tref null $Node)) (tref.null $Node))
  (tfunc (export "make") (param i32) (result (tref $Node))
    (tstruct.new $Node (local.get 0) (tref.null $Node)))
  (tfunc (export "read") (param (tref $Node)) (result i32)
    (tstruct.get $Node $value (tref.cast_read (local.get 0))))
  (tfunc (export "write") (param (tref $Node) i32)
    (tstruct.set $Node $value (tref.cast_write (local.get 0)) (local.get 1)))
  (tfunc (export "link") (param (tref $Node) (tref null $Node))
    (tstruct.set $Node $next (tref.cast_write (local.get 0)) (local.get 1)))
  (func (export "abort_link") (param (tref $Node)) (result i32)
    (tblock (result i32)
      ((tstruct.set $Node $next (tref.cast_write (local.get 0)) (tref.null $Node))
       (tfail (i32.const 7)))
      (else)))
  (tfunc (export "array") (param (tref $Node)) (result (tref $Array))
    (tarray.new_fixed $Array 2 (local.get 0) (local.get 0)))
  (tfunc (export "array_read") (param (tref $Array)) (result i32 i32)
    (tstruct.get $Node $value
      (tref.cast_read (tarray.get $Array (tref.cast_read (local.get 0)) (i32.const 0))))
    (tref.eq
      (tarray.get $Array (tref.cast_read (local.get 0)) (i32.const 0))
      (tarray.get $Array (tref.cast_read (local.get 0)) (i32.const 1))))
  (func (export "same") (param (tref $Node) (tref $Node)) (result i32)
    (tref.eq (local.get 0) (local.get 1)))
  (func (export "stash") (param (tref null $Node)) (global.set $volatile (local.get 0)))
  (tfunc (export "read_stash") (result i32)
    (tstruct.get $Node $value (tref.cast_read (global.get $volatile))))
  (tfunc (export "publish") (param (tref null $Node)) (tglobal.set $durable (local.get 0)))
  (tfunc (export "read_durable") (result i32)
    (tstruct.get $Node $value (tref.cast_read (tglobal.get $durable))))
  (func (export "churn") (param $count i32)
    (local $index i32) (local $escaped (tref null $Node))
    (loop $again
      (tblock ((local.set $escaped (tstruct.new $Node (local.get $index) (tref.null $Node)))))
      (local.set $index (i32.add (local.get $index) (i32.const 1)))
      (br_if $again (i32.lt_u (local.get $index) (local.get $count))))))
"#;

fn engine(collector: Collector) -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config
        .wasm_gc(true)
        .retain_wasm_bytecode(true)
        .collector(collector);
    Engine::new(&config)
}

#[test]
fn scoped_cycles_arrays_and_aliases_are_retained_then_reclaimed() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let module = Module::new(&engine, GRAPH)?;
        let mut store = Store::new(&engine, ());
        let instance = Instance::new(&mut store, &module, &[])?;
        let make = instance.get_typed_func::<i32, TransactionAnyRef>(&mut store, "make")?;
        let link = instance.get_typed_func::<(TransactionAnyRef, Option<TransactionAnyRef>), ()>(
            &mut store, "link",
        )?;
        let array =
            instance.get_typed_func::<TransactionAnyRef, TransactionAnyRef>(&mut store, "array")?;
        let read_array =
            instance.get_typed_func::<TransactionAnyRef, (i32, i32)>(&mut store, "array_read")?;
        let same = instance
            .get_typed_func::<(TransactionAnyRef, TransactionAnyRef), i32>(&mut store, "same")?;
        {
            let mut scope = RootScope::new(&mut store);
            let first = make.call(&mut scope, 42)?;
            let alias = first;
            let second = make.call(&mut scope, 7)?;
            link.call(&mut scope, (first, Some(second)))?;
            link.call(&mut scope, (second, Some(first)))?;
            let array = array.call(&mut scope, first)?;
            for _round in 0..20 {
                let report = scope.as_context_mut().transaction_gc()?;
                assert!(!report.deferred);
                assert_eq!(report.live_objects, 3);
                assert_eq!(report.retained_records, 3);
                assert_eq!(same.call(&mut scope, (first, alias))?, 1);
                assert_eq!(read_array.call(&mut scope, array)?, (42, 1));
                scope.as_context_mut().gc(None)?;
            }
        }
        let report = store.transaction_gc()?;
        assert_eq!(report.reclaimed_objects, 3);
        assert_eq!(report.retained_records, 0);
        assert_eq!(report.volatile_capacity_bytes, 0);
    }
    Ok(())
}

#[test]
fn owned_host_roots_and_clones_control_graph_lifetime() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let module = Module::new(&engine, GRAPH)?;
        let mut store = Store::new(&engine, ());
        let instance = Instance::new(&mut store, &module, &[])?;
        let make = instance.get_typed_func::<i32, TransactionAnyRef>(&mut store, "make")?;
        let read = instance.get_typed_func::<TransactionAnyRef, i32>(&mut store, "read")?;
        let owned = {
            let mut scope = RootScope::new(&mut store);
            make.call(&mut scope, 123)?.to_owned_rooted(&mut scope)?
        };
        let clone = owned.clone();
        drop(owned);
        assert_eq!(store.transaction_gc()?.live_objects, 1);
        {
            let mut scope = RootScope::new(&mut store);
            let reference = clone.to_rooted(&mut scope)?;
            assert_eq!(read.call(&mut scope, reference)?, 123);
        }
        drop(clone);
        let report = store.transaction_gc()?;
        assert_eq!(report.reclaimed_objects, 1);
        assert_eq!(report.volatile_capacity_bytes, 0);
    }
    Ok(())
}

#[test]
fn externalized_native_graph_lifetime_follows_its_wasm_gc_wrapper() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let module = Module::new(
            &engine,
            r#"
            (module
              (type $Node (tstruct (field i32)))
              (tfunc (export "make") (result (tref textern))
                (textern.convert_tany (tstruct.new $Node (i32.const 42))))
              (tfunc (export "read") (param (tref textern)) (result i32)
                (tstruct.get $Node 0
                  (tref.cast_read
                    (tref.cast (tref $Node) (tany.convert_textern (local.get 0)))))))
            "#,
        )?;
        let mut store = Store::new(&engine, ());
        let instance = Instance::new(&mut store, &module, &[])?;
        let make = instance.get_typed_func::<(), TransactionExternRef>(&mut store, "make")?;
        let read = instance.get_typed_func::<TransactionExternRef, i32>(&mut store, "read")?;
        let owned = {
            let mut scope = RootScope::new(&mut store);
            make.call(&mut scope, ())?
                .get()
                .to_owned_rooted(&mut scope)?
        };
        for _round in 0..10 {
            store.gc(None)?;
            assert_eq!(store.transaction_gc()?.live_objects, 1);
            let mut scope = RootScope::new(&mut store);
            let reference = TransactionExternRef::new(owned.to_rooted(&mut scope));
            assert_eq!(read.call(&mut scope, reference)?, 42);
        }
        drop(owned);
        for _round in 0..5 {
            store.gc(None)?;
        }
        let report = store.transaction_gc()?;
        assert_eq!(report.live_objects, 0, "collector={collector:?}");
        assert_eq!(report.retained_records, 0);
        assert_eq!(report.volatile_capacity_bytes, 0);
    }
    Ok(())
}

#[test]
fn detached_cycles_are_reclaimed_but_aborted_detach_preserves_children() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let module = Module::new(&engine, GRAPH)?;
        let mut store = Store::new(&engine, ());
        let instance = Instance::new(&mut store, &module, &[])?;
        let make = instance.get_typed_func::<i32, TransactionAnyRef>(&mut store, "make")?;
        let link = instance.get_typed_func::<(TransactionAnyRef, Option<TransactionAnyRef>), ()>(
            &mut store, "link",
        )?;
        let abort_link =
            instance.get_typed_func::<TransactionAnyRef, i32>(&mut store, "abort_link")?;
        let parent = {
            let mut scope = RootScope::new(&mut store);
            let parent = make.call(&mut scope, 1)?;
            let first = make.call(&mut scope, 2)?;
            let second = make.call(&mut scope, 3)?;
            link.call(&mut scope, (parent, Some(first)))?;
            link.call(&mut scope, (first, Some(second)))?;
            link.call(&mut scope, (second, Some(first)))?;
            parent.to_owned_rooted(&mut scope)?
        };
        assert_eq!(store.transaction_gc()?.live_objects, 3);
        {
            let mut scope = RootScope::new(&mut store);
            let reference = parent.to_rooted(&mut scope)?;
            assert_eq!(abort_link.call(&mut scope, reference)?, 7);
        }
        let report = store.transaction_gc()?;
        assert_eq!(report.reclaimed_objects, 0);
        assert_eq!(report.live_objects, 3);
        {
            let mut scope = RootScope::new(&mut store);
            let reference = parent.to_rooted(&mut scope)?;
            link.call(&mut scope, (reference, None))?;
        }
        let report = store.transaction_gc()?;
        assert_eq!(report.reclaimed_objects, 2);
        assert_eq!(report.live_objects, 1);
        assert_eq!(report.retained_records, 1);
        drop(parent);
        assert_eq!(store.transaction_gc()?.reclaimed_objects, 1);
    }
    Ok(())
}

#[test]
fn stale_scopes_and_wrong_stores_cannot_resurrect_reclaimed_objects() -> wasmtime::Result<()> {
    let engine = engine(Collector::Copying)?;
    let module = Module::new(&engine, GRAPH)?;
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[])?;
    let make = instance.get_typed_func::<i32, TransactionAnyRef>(&mut store, "make")?;
    let read = instance.get_typed_func::<TransactionAnyRef, i32>(&mut store, "read")?;
    let stale = {
        let mut scope = RootScope::new(&mut store);
        make.call(&mut scope, 10)?
    };
    assert!(read.call(&mut store, stale).is_err());
    assert_eq!(store.transaction_gc()?.reclaimed_objects, 1);
    let mut wrong_store = Store::new(&engine, ());
    for value in 0..100 {
        let mut scope = RootScope::new(&mut store);
        let fresh = make.call(&mut scope, value)?;
        assert!(stale.to_owned_rooted(&mut scope).is_err());
        assert!(fresh.to_owned_rooted(&mut wrong_store).is_err());
        assert_eq!(read.call(&mut scope, fresh)?, value);
    }
    store.gc(None)?;
    assert_eq!(store.transaction_gc()?.live_objects, 0);
    Ok(())
}

#[test]
fn ordinary_globals_keep_volatile_objects_without_publishing_them() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let module = Module::new(&engine, GRAPH)?;
        let mut store = Store::new(&engine, ());
        let instance = Instance::new(&mut store, &module, &[])?;
        let make = instance.get_typed_func::<i32, TransactionAnyRef>(&mut store, "make")?;
        let stash =
            instance.get_typed_func::<Option<TransactionAnyRef>, ()>(&mut store, "stash")?;
        {
            let mut scope = RootScope::new(&mut store);
            let reference = make.call(&mut scope, 321)?;
            stash.call(&mut scope, Some(reference))?;
        }
        assert_eq!(store.transaction_gc()?.live_objects, 1);
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "read_stash")?
                .call(&mut store, ())?,
            321
        );
        stash.call(&mut store, None)?;
        assert_eq!(store.transaction_gc()?.reclaimed_objects, 1);
    }
    Ok(())
}

#[test]
fn repeated_escape_and_commit_reclaims_real_record_storage() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let module = Module::new(&engine, GRAPH)?;
        let mut store = Store::new(&engine, ());
        let instance = Instance::new(&mut store, &module, &[])?;
        let churn = instance.get_typed_func::<i32, ()>(&mut store, "churn")?;
        for _round in 0..100 {
            churn.call(&mut store, 100)?;
            let report = store.transaction_gc()?;
            assert_eq!(report.reclaimed_objects, 100);
            assert_eq!(report.retained_records, 0);
            assert_eq!(report.volatile_record_bytes, 0);
            assert_eq!(report.volatile_capacity_bytes, 0);
            assert!(report.retired_handle_ranges <= 1);
        }
    }
    Ok(())
}

#[test]
fn obsolete_versions_are_compacted_without_changing_live_identity() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let module = Module::new(&engine, GRAPH)?;
        let mut store = Store::new(&engine, ());
        let instance = Instance::new(&mut store, &module, &[])?;
        let make = instance.get_typed_func::<i32, TransactionAnyRef>(&mut store, "make")?;
        let read = instance.get_typed_func::<TransactionAnyRef, i32>(&mut store, "read")?;
        let write = instance.get_typed_func::<(TransactionAnyRef, i32), ()>(&mut store, "write")?;
        {
            let mut scope = RootScope::new(&mut store);
            let reference = make.call(&mut scope, 0)?;
            for value in 1..=1000 {
                write.call(&mut scope, (reference, value))?;
            }
            let report = scope.as_context_mut().transaction_gc()?;
            assert_eq!(report.retained_records, 1);
            assert!(report.reclaimed_records >= 1000);
            assert_eq!(read.call(&mut scope, reference)?, 1000);
        }
        assert_eq!(store.transaction_gc()?.live_objects, 0);
    }
    Ok(())
}

#[test]
fn callback_collection_defers_and_owned_capture_survives_commit() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let module = Module::new(
            &engine,
            r#"
          (module
            (type $Node (tstruct (field i32)))
            (func $gc (import "host" "gc"))
            (tfunc $capture (import "host" "capture") (param (tref tany)))
            (func (export "run") (result i32)
              (local $reference (tref null $Node))
              (tblock ((local.set $reference (tstruct.new $Node (i32.const 42)))))
              (call $gc)
              (tblock ((tcall $capture (tref.as_non_null (local.get $reference)))))
              (tcall $read (tref.as_non_null (local.get $reference))))
            (tfunc $read (export "read") (param (tref $Node)) (result i32)
              (tstruct.get $Node 0 (tref.cast_read (local.get 0)))))
        "#,
        )?;
        let mut store = Store::new(&engine, None::<OwnedTransactionAnyRef>);
        let gc = Func::wrap(
            &mut store,
            |mut caller: Caller<'_, Option<OwnedTransactionAnyRef>>| -> wasmtime::Result<()> {
                assert!(caller.as_context_mut().transaction_gc()?.deferred);
                caller.gc(None)
            },
        );
        let capture = Func::wrap(
            &mut store,
            |mut caller: Caller<'_, Option<OwnedTransactionAnyRef>>,
             reference: TransactionAnyRef|
             -> wasmtime::Result<()> {
                let owned = reference.to_owned_rooted(&mut caller)?;
                *caller.data_mut() = Some(owned);
                assert!(caller.as_context_mut().transaction_gc()?.deferred);
                caller.gc(None)
            },
        );
        let instance = Instance::new(&mut store, &module, &[gc.into(), capture.into()])?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut store, "run")?
                .call(&mut store, ())?,
            42
        );
        assert_eq!(store.transaction_gc()?.live_objects, 1);
        {
            let owned = store.data().as_ref().unwrap().clone();
            let mut scope = RootScope::new(&mut store);
            let reference = owned.to_rooted(&mut scope)?;
            assert_eq!(
                instance
                    .get_typed_func::<TransactionAnyRef, i32>(&mut scope, "read")?
                    .call(&mut scope, reference)?,
                42
            );
        }
        *store.data_mut() = None;
        assert_eq!(store.transaction_gc()?.reclaimed_objects, 1);
    }
    Ok(())
}

#[test]
fn volatile_promotion_and_mapped_compaction_preserve_reopen_state() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let engine = engine(collector)?;
        let module = Module::new(&engine, GRAPH)?;
        let directory = tempfile::tempdir()?;
        let memory = directory.path().join("memory");
        let log = directory.path().join("log");
        let mut store = Store::new(&engine, ());
        store.create_transaction_storage(&module, &memory, &log, 64)?;
        let instance = Instance::new(&mut store, &module, &[])?;
        let make = instance.get_typed_func::<i32, TransactionAnyRef>(&mut store, "make")?;
        let publish =
            instance.get_typed_func::<Option<TransactionAnyRef>, ()>(&mut store, "publish")?;
        let link = instance.get_typed_func::<(TransactionAnyRef, Option<TransactionAnyRef>), ()>(
            &mut store, "link",
        )?;
        let write = instance.get_typed_func::<(TransactionAnyRef, i32), ()>(&mut store, "write")?;
        {
            let mut scope = RootScope::new(&mut store);
            let first = make.call(&mut scope, 42)?;
            let second = make.call(&mut scope, 7)?;
            link.call(&mut scope, (first, Some(second)))?;
            link.call(&mut scope, (second, Some(first)))?;
            assert_eq!(scope.as_context_mut().transaction_gc()?.live_objects, 2);
            publish.call(&mut scope, Some(first))?;
            for value in 1..=20 {
                write.call(&mut scope, (first, value))?;
                let report = scope.as_context_mut().transaction_gc()?;
                assert_eq!(report.retained_records, 2);
                assert_eq!(report.volatile_capacity_bytes, 0);
            }
        }
        assert_eq!(store.transaction_gc()?.live_objects, 2);
        drop(store);
        let mut reopened = Store::new(&engine, ());
        reopened.open_transaction_storage(&module, &memory, &log)?;
        let instance = Instance::new(&mut reopened, &module, &[])?;
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut reopened, "read_durable")?
                .call(&mut reopened, ())?,
            20
        );
        assert_eq!(reopened.transaction_gc()?.retained_records, 2);
        assert_eq!(
            instance
                .get_typed_func::<(), i32>(&mut reopened, "read_durable")?
                .call(&mut reopened, ())?,
            20
        );
    }
    Ok(())
}
