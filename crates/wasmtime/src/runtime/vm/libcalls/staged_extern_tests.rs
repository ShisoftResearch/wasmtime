use super::*;
use crate::{
    AsContextMut, Config, Engine, ExternRef, Func, Instance, Module, Store, TransactionExternRef,
};

fn engine() -> Result<Engine> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    #[cfg(feature = "gc-copying")]
    config.collector(crate::Collector::Copying);
    Engine::new(&config)
}

#[test]
fn staged_exact_extern_globals_and_table_survive_two_native_collections() -> Result<()> {
    let engine = engine()?;
    let module = Module::new(
        &engine,
        r#"(module
      (tfunc $gc (import "host" "gc"))
      (tglobal $g (mut texterntref) (tref.null textern))
      (pglobal $p (mut texterntref) (tref.null textern))
      (ttable $t 1 texterntref)
      (tfunc (export "run") (param texterntref) (result texterntref texterntref texterntref)
        (tglobal.set $g (local.get 0)) (tglobal.set $p (local.get 0))
        (ttable.set $t (i32.const 0) (local.get 0))
        (tcall $gc) (tcall $gc)
        (tglobal.get $g) (tglobal.get $p) (ttable.get $t (i32.const 0))))"#,
    )?;
    let mut store = Store::new(&engine, ());
    let ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        _ => unreachable!(),
    };
    let gc = Func::new(&mut store, ty, |mut caller, _, _| caller.gc(None));
    let instance = Instance::new(&mut store, &module, &[gc.into()])?;
    let reference = ExternRef::new(&mut store, 507_u32)?;
    let reference = TransactionExternRef::new_durable(&mut store, reference, 0x4558, 507)?;
    let (g, p, t) = instance
        .get_typed_func::<TransactionExternRef, (
            Option<TransactionExternRef>,
            Option<TransactionExternRef>,
            Option<TransactionExternRef>,
        )>(&mut store, "run")?
        .call(&mut store, reference)?;
    for value in [g, p, t] {
        let value = value.context("staged non-null extern unexpectedly became null")?;
        assert_eq!(
            *value
                .get()
                .data(&store)?
                .unwrap()
                .downcast_ref::<u32>()
                .unwrap(),
            507
        );
    }
    Ok(())
}

#[test]
fn committed_externalized_wrapper_heads_survive_prune_and_native_gc_then_clear() -> Result<()> {
    let engine = engine()?;
    let module = Module::new(
        &engine,
        r#"(module
      (tfunc $gc (import "host" "gc"))
      (type $N (tstruct (field i32)))
      (pglobal $g (mut texterntref) (tref.null textern))
      (ttable $t 1 texterntref)
      (tfunc (export "seed") (local $w texterntref)
        (local.set $w (textern.convert_tany (tstruct.new $N (i32.const 41))))
        (tglobal.set $g (local.get $w)) (ttable.set $t (i32.const 0) (local.get $w))
        (tcall $gc) (tcall $gc))
      (tfunc (export "read") (result i32 i32)
        (tstruct.get $N 0 (tref.cast_read (tref.cast (tref $N) (tany.convert_textern (tglobal.get $g)))))
        (tstruct.get $N 0 (tref.cast_read (tref.cast (tref $N) (tany.convert_textern (ttable.get $t (i32.const 0)))))))
      (tfunc (export "clear")
        (tglobal.set $g (tref.null textern)) (ttable.set $t (i32.const 0) (tref.null textern))))"#,
    )?;
    let mut store = Store::new(&engine, ());
    let ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        _ => unreachable!(),
    };
    let gc = Func::new(&mut store, ty, |mut caller, _, _| caller.gc(None));
    let instance = Instance::new(&mut store, &module, &[gc.into()])?;
    instance
        .get_typed_func::<(), ()>(&mut store, "seed")?
        .call(&mut store, ())?;
    assert!(store.transaction_extern_root_count_for_test() > 0);
    assert!(!store.transaction_gc()?.deferred);
    store.gc(None)?;
    let values = instance
        .get_typed_func::<(), (i32, i32)>(&mut store, "read")?
        .call(&mut store, ())?;
    assert_eq!(values, (41, 41));
    instance
        .get_typed_func::<(), ()>(&mut store, "clear")?
        .call(&mut store, ())?;
    assert!(!store.transaction_gc()?.deferred);
    store.gc(None)?;
    assert!(!store.transaction_gc()?.deferred);
    assert_eq!(store.transaction_extern_root_count_for_test(), 0);
    Ok(())
}

#[test]
fn qualified_wrapper_refuses_foreign_store_before_colliding_bridge_lookup() -> Result<()> {
    let engine = engine()?;
    let mut a = Store::new(&engine, ());
    let mut b = Store::new(&engine, ());
    let ar = ExternRef::new(&mut a, 51_u32)?;
    let br = ExternRef::new(&mut b, 52_u32)?;
    let _a_scope = a.as_context_mut().0.transaction_enter_extern_scope();
    let _b_scope = b.as_context_mut().0.transaction_enter_extern_scope();
    let raw = ar.to_raw(&mut a)?;
    let root_a = retain_native_extern_root(a.as_context_mut().0, raw)?;
    let raw = br.to_raw(&mut b)?;
    let root_b = retain_native_extern_root(b.as_context_mut().0, raw)?;
    assert_eq!(
        root_a.bridge, root_b.bridge,
        "fixture needs identical local handle numbers"
    );
    assert_ne!(root_a.owner, root_b.owner);
    let count = b.transaction_extern_root_count_for_test();
    let error = materialize_transaction_global_snapshot(
        b.as_context_mut().0,
        GlobalSnapshot::RootedExtern {
            wrapper: root_a,
            inner: None,
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("another Store"));
    let error = materialize_transaction_table_snapshot(
        b.as_context_mut().0,
        TableElementSnapshot::RootedExtern {
            wrapper: root_a,
            inner: None,
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("another Store"));
    assert_eq!(b.transaction_extern_root_count_for_test(), count);
    let local = rooted_extern_word(a.as_context_mut().0, root_a)?;
    assert_eq!(local, ar.to_raw(&mut a)?);
    Ok(())
}
