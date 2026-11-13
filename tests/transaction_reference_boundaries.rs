#![cfg(all(feature = "transaction", unix))]

#[path = "transaction_test_support/storage_snapshot.rs"]
mod storage_snapshot;
use storage_snapshot::inspect_quiescent_log_snapshot;

use wasmtime::_internal::transaction_persistence::{
    create_checked_module_storage_for_test, module_fingerprint_bytes_for_test,
    open_checked_module_storage_for_test,
};
use wasmtime::{
    ArrayRef, ArrayRefPre, ArrayType, Caller, Collector, Config, Engine, ExternRef, FieldType,
    Func, Instance, Module, Mutability, OwnedRooted, OwnedTransactionAnyRef, StorageType, Store,
    StructRef, StructRefPre, StructType, TransactionAnyRef, TransactionExternRef,
    TransactionModuleNamespace, Val,
};

#[test]
fn ordinary_gc_holder_rejects_untracked_transaction_reference_escape() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config.wasm_gc(true).collector(collector);
        let engine = Engine::new(&config)?;
        let error = Module::new(
            &engine,
            r#"
            (module
              (type $Account (tstruct (field (mut i32))))
              (type $Holder (struct (field (tref null $Account))))
              (tfunc (export "make") (result (ref $Holder))
                (struct.new $Holder (tstruct.new $Account (i32.const 42))))
              (tfunc (export "read") (param (ref $Holder)) (result i32)
                (tstruct.get $Account 0
                  (tref.cast_read (struct.get $Holder 0 (local.get 0))))))
        "#,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("ordinary WasmGC structs and arrays"),
            "{error:#}"
        );
    }
    Ok(())
}

#[test]
fn ordinary_gc_reference_fields_are_rejected_even_without_constructors() -> wasmtime::Result<()> {
    let mut config = Config::new();
    config.wasm_gc(true);
    let engine = Engine::new(&config)?;
    for definition in [
        "(type $Holder (struct (field (tref null $Account))))",
        "(type $Holder (struct (field (mut (tref null $Account)))))",
        "(type $Holder (array (tref null $Account)))",
        "(type $Holder (array (mut (tref null $Account))))",
        "(type $Holder (struct (field tanyref)))",
        "(type $Holder (array texterntref))",
        "(rec (type $Holder (struct (field (tref null $Account)))))",
    ] {
        let source = format!("(module (type $Account (tstruct (field i32))) {definition})");
        let error = Module::new(&engine, source).unwrap_err();
        assert!(
            format!("{error:#}").contains("ordinary WasmGC structs and arrays"),
            "{error:#}"
        );
    }
    Ok(())
}

#[test]
fn host_gc_allocators_reject_transactional_reference_fields() -> wasmtime::Result<()> {
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let mut config = Config::new();
        config.wasm_gc(true).collector(collector);
        let engine = Engine::new(&config)?;
        let mut store = Store::new(&engine, ());
        let signature = Func::wrap(&mut store, |value: Option<TransactionAnyRef>| value);
        let reference_type = signature.ty(&store).param(0).unwrap();
        let null = Val::default_for_ty(&reference_type).unwrap();
        let field = FieldType::new(Mutability::Var, StorageType::ValType(reference_type));
        let struct_type = StructType::new(&engine, [field.clone()])?;
        let allocator = StructRefPre::new(&mut store, struct_type);
        let error = StructRef::new(&mut store, &allocator, &[null]).unwrap_err();
        assert!(format!("{error:#}").contains("ordinary GC"), "{error:#}");
        let array_type = ArrayType::new(&engine, field);
        let allocator = ArrayRefPre::new(&mut store, array_type);
        for len in [0, 1] {
            assert!(ArrayRef::new(&mut store, &allocator, &null, len).is_err());
        }
        assert!(ArrayRef::new_fixed(&mut store, &allocator, &[]).is_err());
        assert!(ArrayRef::new_fixed(&mut store, &allocator, &[null]).is_err());
        store.gc(None)?;
    }
    Ok(())
}

#[test]
fn native_transactional_field_operations_reject_ordinary_gc_object_references()
-> wasmtime::Result<()> {
    let mut config = Config::new();
    config.wasm_gc(true);
    let engine = Engine::new(&config)?;
    for (definition, body) in [
        ("(tstruct (field (mut (ref null $Gc))))",
         "(tfunc (export \"run\") (drop (tstruct.new_default $Container)))"),
        ("(tstruct (field (mut (ref null $Gc))))",
         "(tfunc (export \"run\") (param (tref null $Container)) (result (ref null $Gc))
            (tstruct.get $Container 0 (tref.cast_read (local.get 0))))"),
        ("(tstruct (field (mut (ref null $Gc))))",
         "(tfunc (export \"run\") (param (tref null $Container)) (param (ref null $Gc))
            (tstruct.set $Container 0 (tref.cast_write (local.get 0)) (local.get 1)))"),
        ("(tarray (mut (ref null $Gc)))",
         "(tfunc (export \"run\") (drop (tarray.new_default $Container (i32.const 1))))"),
        ("(tarray (mut (ref null $Gc)))",
         "(tfunc (export \"run\") (param (tref null $Container)) (result (ref null $Gc))
            (tarray.get $Container (tref.cast_read (local.get 0)) (i32.const 0)))"),
        ("(tarray (mut (ref null $Gc)))",
         "(tfunc (export \"run\") (param (tref null $Container)) (param (ref null $Gc))
            (tarray.set $Container (tref.cast_write (local.get 0)) (i32.const 0) (local.get 1)))"),
        ("(tarray (mut anyref))",
         "(tfunc (export \"run\") (param (tref null $Container)) (param anyref)
            (tarray.fill $Container (tref.cast_write (local.get 0)) (i32.const 0) (local.get 1) (i32.const 1)))"),
        ("(tarray (mut (ref null $Gc)))",
         "(tfunc (export \"run\") (param (tref null $Container))
            (tarray.copy $Container $Container (tref.cast_write (local.get 0)) (i32.const 0)
              (tref.cast_read (local.get 0)) (i32.const 0) (i32.const 1)))"),
    ] {
        let source = format!("(module (type $Gc (struct (field i32)))
            (type $Container {definition}) {body})");
        let error = Module::new(&engine, source).unwrap_err();
        assert!(format!("{error:#}").contains("native transactional fields cannot contain ordinary WasmGC"), "{error:#}");
    }
    Module::new(
        &engine,
        "(module (type $Gc (struct (field i32)))
        (type $Container (tstruct (field (ref null $Gc)))))",
    )?;
    let module = Module::new(
        &engine,
        r#"
        (module
          (type $Inline (tstruct (field i31ref)))
          (type $Nulls (tarray (mut nullref)))
          (tfunc (export "inline") (result i32)
            (i31.get_u (tstruct.get $Inline 0
              (tstruct.new $Inline (ref.i31 (i32.const 123))))))
          (tfunc (export "null") (result i32)
            (ref.is_null (tarray.get $Nulls
              (tarray.new_default $Nulls (i32.const 1)) (i32.const 0)))))
        "#,
    )?;
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[])?;
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "inline")?
            .call(&mut store, ())?,
        123
    );
    assert_eq!(
        instance
            .get_typed_func::<(), i32>(&mut store, "null")?
            .call(&mut store, ())?,
        1
    );
    Ok(())
}

#[test]
fn retained_none_references_cannot_bypass_permission_acquisition() -> wasmtime::Result<()> {
    let mut config = Config::new();
    config.wasm_gc(true);
    let engine = Engine::new(&config)?;
    for body in [
        "(tfunc (param (tref $Account)) (drop (tstruct.get $Account 0 (local.get 0))))",
        "(tfunc (param (tref $Account)) (tstruct.set $Account 0 (local.get 0) (i32.const 99)))",
        "(func (param (tref $Account)) (drop (tref.cast_write (local.get 0))))",
        "(tfunc (param (tref read $Account)) (tstruct.set $Account 0 (local.get 0) (i32.const 99)))",
    ] {
        let source = format!("(module (type $Account (tstruct (field (mut i32)))) {body})");
        assert!(Module::new(&engine, source).is_err());
    }
    Ok(())
}

#[test]
fn retaining_a_reference_in_host_gc_does_not_make_a_durable_root() -> wasmtime::Result<()> {
    let bytes = wat::parse_str(
        r#"
        (module
          (type $Account (tstruct (field i32)))
          (tfunc (export "create") (result (tref $Account))
            (tstruct.new $Account (i32.const 42)))
          (tfunc (export "read") (param (tref $Account)) (result i32)
            (tstruct.get $Account 0 (tref.cast_read (local.get 0)))))
    "#,
    )?;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let directory = tempfile::tempdir()?;
        let memory_path = directory.path().join("memory");
        let log_path = directory.path().join("log");
        let mut config = Config::new();
        config
            .wasm_gc(true)
            .retain_wasm_bytecode(true)
            .collector(collector);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, &bytes)?;
        let namespace = TransactionModuleNamespace::new(module_fingerprint_bytes_for_test(&bytes));
        let mut store = Store::new(&engine, ());
        create_checked_module_storage_for_test(
            &mut store,
            &module,
            memory_path.clone(),
            log_path.clone(),
            64,
        )?;
        let instance =
            Instance::new_with_transaction_module_namespace(&mut store, &module, &[], namespace)?;
        let reference = instance
            .get_typed_func::<(), TransactionAnyRef>(&mut store, "create")?
            .call(&mut store, ())?;
        let holder = ExternRef::new(&mut store, reference)?;
        store.gc(None)?;
        let retained = *holder
            .data(&store)?
            .unwrap()
            .downcast_ref::<TransactionAnyRef>()
            .unwrap();
        assert_eq!(
            instance
                .get_typed_func::<TransactionAnyRef, i32>(&mut store, "read")?
                .call(&mut store, retained)?,
            42
        );
        drop(store);
        assert!(
            inspect_quiescent_log_snapshot(&log_path)?
                .root_object_ids
                .is_empty()
        );
        let mut reopened = Store::new(&engine, ());
        open_checked_module_storage_for_test(&mut reopened, &module, memory_path, log_path)?;
        let instance = Instance::new_with_transaction_module_namespace(
            &mut reopened,
            &module,
            &[],
            namespace,
        )?;
        assert!(
            instance
                .get_typed_func::<TransactionAnyRef, i32>(&mut reopened, "read")?
                .call(&mut reopened, retained)
                .is_err()
        );
    }
    Ok(())
}

#[derive(Clone)]
enum CapturedTransactionReference {
    Typed(OwnedTransactionAnyRef),
    Dynamic(OwnedTransactionAnyRef),
}

impl CapturedTransactionReference {
    fn read(&self, store: &mut Store<Option<Self>>, function: Func) -> wasmtime::Result<i32> {
        match self {
            Self::Typed(reference) => {
                let reference = reference.to_rooted(&mut *store)?;
                function
                    .typed::<TransactionAnyRef, i32>(&store)?
                    .call(store, reference)
            }
            Self::Dynamic(reference) => {
                let mut results = [Val::I32(0)];
                let reference = reference.to_val(&mut *store)?;
                function.call(store, &[reference], &mut results)?;
                Ok(results[0].unwrap_i32())
            }
        }
    }

    fn call(&self, store: &mut Store<Option<Self>>, function: Func) -> wasmtime::Result<()> {
        match self {
            Self::Typed(reference) => {
                let reference = reference.to_rooted(&mut *store)?;
                function
                    .typed::<TransactionAnyRef, ()>(&store)?
                    .call(store, reference)
            }
            Self::Dynamic(reference) => {
                let reference = reference.to_val(&mut *store)?;
                function.call(store, &[reference], &mut [])
            }
        }
    }
}

#[test]
fn host_callback_capture_retains_fresh_graph_without_persisting_it() -> wasmtime::Result<()> {
    let source = r#"
        (module
          (type $Foo (tstruct (field $value (mut i32)) (field $next (tref null $Foo))))
          (tfunc $stash (import "host" "stash") (param i32 (tref null tany) (tref tany)))
          (pglobal $root (mut (tref null $Foo)) (tref.null $Foo))
          (tfunc (export "make")
            (tcall $stash (i32.const 123) (tref.null tany)
              (tstruct.new $Foo (i32.const 42)
                (tstruct.new $Foo (i32.const 7) (tref.null $Foo))))
            (drop (tstruct.new $Foo (i32.const 999) (tref.null $Foo))))
          (tfunc (export "make_abort")
            (tcall $stash (i32.const 123) (tref.null tany)
              (tstruct.new $Foo (i32.const 99) (tref.null $Foo)))
            unreachable)
          (func (export "make_fail")
            (tblock
              ((tcall $stash (i32.const 123) (tref.null tany)
                (tstruct.new $Foo (i32.const 99) (tref.null $Foo)))
               (tfail (i32.const 0)))
              (else (drop))))
          (tfunc (export "read") (param (tref $Foo)) (result i32)
            (tstruct.get $Foo $value (tref.cast_read (local.get 0))))
          (tfunc (export "read_child") (param (tref $Foo)) (result i32)
            (tstruct.get $Foo $value
              (tref.cast_read (tstruct.get $Foo $next (tref.cast_read (local.get 0))))))
          (tfunc (export "mutate_abort") (param (tref $Foo))
            (tstruct.set $Foo $value (tref.cast_write (local.get 0)) (i32.const 100))
            (tcall $stash (i32.const 123) (tref.null tany) (local.get 0))
            unreachable)
          (tfunc (export "publish") (param (tref $Foo))
            (tglobal.set $root (local.get 0)))
          (tfunc (export "snapshot") (result i32)
            (tstruct.get $Foo $value (tref.cast_read (tglobal.get $root)))))
    "#;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for dynamic in [false, true] {
            for reentrant in [false, true] {
                let directory = tempfile::tempdir()?;
                let memory = directory.path().join("memory");
                let log = directory.path().join("log");
                let mut config = Config::new();
                config
                    .wasm_gc(true)
                    .retain_wasm_bytecode(true)
                    .collector(collector);
                let engine = Engine::new(&config)?;
                let module = Module::new(&engine, source)?;
                let mut store = Store::new(&engine, None::<CapturedTransactionReference>);
                store.create_transaction_storage(&module, &memory, &log, 64)?;
                let callback =
                    move |mut caller: Caller<'_, Option<CapturedTransactionReference>>,
                          marker: i32,
                          null: Option<TransactionAnyRef>,
                          reference: TransactionAnyRef|
                          -> wasmtime::Result<()> {
                        assert_eq!(marker, 123);
                        assert!(null.is_none());
                        let owned = reference.to_owned_rooted(&mut caller)?;
                        *caller.data_mut() = Some(CapturedTransactionReference::Typed(owned));
                        if reentrant {
                            let read = caller
                                .get_export("read")
                                .unwrap()
                                .into_func()
                                .unwrap()
                                .typed::<TransactionAnyRef, i32>(&caller)?;
                            assert!(matches!(read.call(&mut caller, reference)?, 42 | 99 | 100));
                        }
                        caller.gc(None)?;
                        Ok(())
                    };
                let typed = Func::wrap(&mut store, callback);
                let stash = if dynamic {
                    let ty = typed.ty(&store);
                    Func::new(&mut store, ty, move |mut caller, params, _results| {
                        assert_eq!(params[0].unwrap_i32(), 123);
                        assert!(matches!(params[1], Val::TransactionRef(_)));
                        assert!(matches!(params[2], Val::TransactionRef(_)));
                        let owned = TransactionAnyRef::from_val(params[2])
                            .unwrap()
                            .to_owned_rooted(&mut caller)?;
                        *caller.data_mut() = Some(CapturedTransactionReference::Dynamic(owned));
                        if reentrant {
                            let read = caller.get_export("read").unwrap().into_func().unwrap();
                            let mut results = [Val::I32(0)];
                            read.call(&mut caller, &[params[2]], &mut results)?;
                            assert!(matches!(results[0].unwrap_i32(), 42 | 99 | 100));
                        }
                        caller.gc(None)?;
                        Ok(())
                    })
                } else {
                    typed
                };
                let instance = Instance::new(&mut store, &module, &[stash.into()])?;
                instance
                    .get_typed_func::<(), ()>(&mut store, "make")?
                    .call(&mut store, ())?;
                let captured = store.data().as_ref().unwrap().clone();
                store.gc(None)?;
                let read = instance.get_func(&mut store, "read").unwrap();
                assert_eq!(captured.read(&mut store, read)?, 42);
                let read_child = instance.get_func(&mut store, "read_child").unwrap();
                assert_eq!(captured.read(&mut store, read_child)?, 7);
                let recovered = inspect_quiescent_log_snapshot(&log)?;
                assert!(recovered.root_object_ids.is_empty());
                assert!(recovered.object_winners.is_empty());
                assert!(
                    instance
                        .get_typed_func::<(), ()>(&mut store, "make_abort")?
                        .call(&mut store, ())
                        .is_err()
                );
                let aborted = store.data().as_ref().unwrap().clone();
                assert!(aborted.read(&mut store, read).is_err());
                assert_eq!(captured.read(&mut store, read)?, 42);
                instance
                    .get_typed_func::<(), ()>(&mut store, "make_fail")?
                    .call(&mut store, ())?;
                let failed = store.data().as_ref().unwrap().clone();
                assert!(failed.read(&mut store, read).is_err());
                assert_eq!(captured.read(&mut store, read)?, 42);
                let mutate_abort = instance.get_func(&mut store, "mutate_abort").unwrap();
                assert!(captured.call(&mut store, mutate_abort).is_err());
                let recaptured = store.data().as_ref().unwrap().clone();
                assert_eq!(recaptured.read(&mut store, read)?, 42);
                assert!(
                    inspect_quiescent_log_snapshot(&log)?
                        .object_winners
                        .is_empty()
                );
                let publish = instance.get_func(&mut store, "publish").unwrap();
                captured.call(&mut store, publish)?;
                store.gc(None)?;
                assert_eq!(captured.read(&mut store, read)?, 42);
                assert_eq!(
                    inspect_quiescent_log_snapshot(&log)?.object_winners.len(),
                    2
                );
                drop(store);
                let engine = Engine::new(&config)?;
                let module = Module::new(&engine, source)?;
                let mut store = Store::new(&engine, None::<TransactionAnyRef>);
                store.open_transaction_storage(&module, &memory, &log)?;
                let stash = Func::wrap(
                    &mut store,
                    |_marker: i32,
                     _null: Option<TransactionAnyRef>,
                     _reference: TransactionAnyRef| {},
                );
                let instance = Instance::new(&mut store, &module, &[stash.into()])?;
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
fn host_callback_capture_retains_externalized_native_identity() -> wasmtime::Result<()> {
    let source = r#"
        (module
          (type $Foo (tstruct (field i32)))
          (tfunc $stash (import "host" "stash") (param (tref null textern)))
          (tfunc (export "make")
            (tcall $stash (tref.null textern))
            (tcall $stash (textern.convert_tany (tstruct.new $Foo (i32.const 42))))
            (tcall $stash (textern.convert_tany (tref.ti31 (i32.const 7)))))
          (tfunc (export "make_abort")
            (tcall $stash (textern.convert_tany (tstruct.new $Foo (i32.const 99))))
            unreachable)
          (tfunc (export "read") (param (tref textern)) (result i32)
            (tstruct.get $Foo 0
              (tref.cast_read (tref.cast (tref $Foo) (tany.convert_textern (local.get 0))))))
          (tfunc (export "read_i31") (param (tref textern)) (result i32)
            (ti31.get_s (tref.cast (tref ti31) (tany.convert_textern (local.get 0)))))
          (tfunc (export "forward") (param (tref textern))
            (tcall $stash (local.get 0))))
    "#;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        for dynamic in [false, true] {
            let directory = tempfile::tempdir()?;
            let memory = directory.path().join("memory");
            let log = directory.path().join("log");
            let mut config = Config::new();
            config
                .wasm_gc(true)
                .retain_wasm_bytecode(true)
                .collector(collector);
            let engine = Engine::new(&config)?;
            let module = Module::new(&engine, source)?;
            let mut store = Store::new(&engine, Vec::<OwnedRooted<ExternRef>>::new());
            store.create_transaction_storage(&module, &memory, &log, 64)?;
            let typed = Func::wrap(
                &mut store,
                |mut caller: Caller<'_, Vec<OwnedRooted<ExternRef>>>,
                 reference: Option<TransactionExternRef>|
                 -> wasmtime::Result<()> {
                    if let Some(reference) = reference {
                        let retained = reference.get().to_owned_rooted(&mut caller)?;
                        caller.data_mut().push(retained);
                    }
                    caller.gc(None)?;
                    Ok(())
                },
            );
            let stash = if dynamic {
                let ty = typed.ty(&store);
                Func::new(&mut store, ty, |mut caller, params, _results| {
                    let Val::TransactionExternRef(reference) = params[0] else {
                        panic!("expected a transactional external reference");
                    };
                    if let Some(reference) = reference {
                        let retained = reference.to_owned_rooted(&mut caller)?;
                        caller.data_mut().push(retained);
                    }
                    caller.gc(None)?;
                    Ok(())
                })
            } else {
                typed
            };
            let instance = Instance::new(&mut store, &module, &[stash.into()])?;
            instance
                .get_typed_func::<(), ()>(&mut store, "make")?
                .call(&mut store, ())?;
            store.gc(None)?;
            assert_eq!(store.data().len(), 2);
            let object = store.data()[0].clone();
            let immediate = store.data()[1].clone();
            let read = instance.get_typed_func::<TransactionExternRef, i32>(&mut store, "read")?;
            let reference = TransactionExternRef::new(object.to_rooted(&mut store));
            assert_eq!(read.call(&mut store, reference)?, 42);
            let reference = TransactionExternRef::new(immediate.to_rooted(&mut store));
            assert_eq!(
                instance
                    .get_typed_func::<TransactionExternRef, i32>(&mut store, "read_i31")?
                    .call(&mut store, reference)?,
                7
            );
            let opaque = ExternRef::new(&mut store, u32::MAX)?;
            instance
                .get_typed_func::<TransactionExternRef, ()>(&mut store, "forward")?
                .call(&mut store, TransactionExternRef::new(opaque))?;
            assert!(
                instance
                    .get_typed_func::<(), ()>(&mut store, "make_abort")?
                    .call(&mut store, ())
                    .is_err()
            );
            store.gc(None)?;
            let aborted = store.data().last().unwrap().clone();
            let reference = TransactionExternRef::new(aborted.to_rooted(&mut store));
            assert!(read.call(&mut store, reference).is_err());
            let reference = TransactionExternRef::new(object.to_rooted(&mut store));
            assert_eq!(read.call(&mut store, reference)?, 42);
            let recovered = inspect_quiescent_log_snapshot(&log)?;
            assert!(recovered.root_object_ids.is_empty());
            assert!(recovered.object_winners.is_empty());
        }
    }
    Ok(())
}

#[test]
fn supported_aliases_survive_host_gc_abort_and_checked_reopen() -> wasmtime::Result<()> {
    let bytes = wat::parse_str(
        r#"
        (module
          (type $Account (tstruct (field (mut i32))))
          (type $Aliases (tarray (mut (tref null $Account))))
          (pglobal $root (mut (tref null $Aliases)) (tref.null $Aliases))
          (tfunc (export "create") (result (tref $Account))
            (local $account (tref $Account))
            (local.set $account (tstruct.new $Account (i32.const 42)))
            (tglobal.set $root (tarray.new_fixed $Aliases 2
              (local.get $account) (local.get $account)))
            (local.get $account))
          (tfunc (export "first") (result (tref null $Account))
            (tarray.get $Aliases (tref.cast_read (tglobal.get $root)) (i32.const 0)))
          (tfunc (export "read") (param (tref null $Account)) (result i32)
            (tstruct.get $Account 0 (tref.cast_read (local.get 0))))
          (tfunc (export "same") (param (tref null $Account)) (result i32)
            (i32.and
              (tref.eq (local.get 0)
                (tarray.get $Aliases (tref.cast_read (tglobal.get $root)) (i32.const 0)))
              (tref.eq (local.get 0)
                (tarray.get $Aliases (tref.cast_read (tglobal.get $root)) (i32.const 1)))))
          (func (export "abort") (param (tref null $Account)) (result i32)
            (tblock (result i32)
              ((tstruct.set $Account 0 (tref.cast_write (local.get 0)) (i32.const 99))
               (tglobal.set $root (tref.null $Aliases))
               (tfail (i32.const 7)))
              (else)))
          (tfunc (export "write") (param (tref null $Account)) (param i32)
            (tstruct.set $Account 0 (tref.cast_write (local.get 0)) (local.get 1))))
    "#,
    )?;
    for collector in [Collector::Copying, Collector::DeferredReferenceCounting] {
        let directory = tempfile::tempdir()?;
        let memory_path = directory.path().join("memory");
        let log_path = directory.path().join("log");
        let mut roots = None;
        for reopened in [false, true] {
            let mut config = Config::new();
            config
                .wasm_gc(true)
                .retain_wasm_bytecode(true)
                .collector(collector);
            let engine = Engine::new(&config)?;
            let module = Module::new(&engine, &bytes)?;
            let mut store = Store::new(&engine, ());
            if reopened {
                open_checked_module_storage_for_test(
                    &mut store,
                    &module,
                    memory_path.clone(),
                    log_path.clone(),
                )?;
            } else {
                create_checked_module_storage_for_test(
                    &mut store,
                    &module,
                    memory_path.clone(),
                    log_path.clone(),
                    64,
                )?;
            }
            let instance = Instance::new_with_transaction_module_namespace(
                &mut store,
                &module,
                &[],
                TransactionModuleNamespace::new(module_fingerprint_bytes_for_test(&bytes)),
            )?;
            let reference = if reopened {
                instance
                    .get_typed_func::<(), Option<TransactionAnyRef>>(&mut store, "first")?
                    .call(&mut store, ())?
                    .unwrap()
            } else {
                instance
                    .get_typed_func::<(), TransactionAnyRef>(&mut store, "create")?
                    .call(&mut store, ())?
            };
            let holder = ExternRef::new(&mut store, reference)?;
            store.gc(None)?;
            let retained = *holder
                .data(&store)?
                .unwrap()
                .downcast_ref::<TransactionAnyRef>()
                .unwrap();
            let read =
                instance.get_typed_func::<Option<TransactionAnyRef>, i32>(&mut store, "read")?;
            let expected = if reopened { 43 } else { 42 };
            assert_eq!(read.call(&mut store, Some(retained))?, expected);
            assert_eq!(
                instance
                    .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut store, "same")?
                    .call(&mut store, Some(retained))?,
                1
            );
            assert_eq!(
                instance
                    .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut store, "abort")?
                    .call(&mut store, Some(retained))?,
                7
            );
            store.gc(None)?;
            assert_eq!(read.call(&mut store, Some(retained))?, expected);
            instance
                .get_typed_func::<(Option<TransactionAnyRef>, i32), ()>(&mut store, "write")?
                .call(&mut store, (Some(retained), 43))?;
            let mut other_store = Store::new(&engine, ());
            let other_instance = Instance::new(&mut other_store, &module, &[])?;
            assert!(
                other_instance
                    .get_typed_func::<Option<TransactionAnyRef>, i32>(&mut other_store, "read")?
                    .call(&mut other_store, Some(retained))
                    .is_err()
            );
            drop(store);
            let recovered = inspect_quiescent_log_snapshot(&log_path)?;
            assert_eq!(recovered.root_object_ids.len(), 1);
            if let Some(expected) = &roots {
                assert_eq!(&recovered.root_object_ids, expected);
            } else {
                roots = Some(recovered.root_object_ids);
            }
        }
    }
    Ok(())
}
