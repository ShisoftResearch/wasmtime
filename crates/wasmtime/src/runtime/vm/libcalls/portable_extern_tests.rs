//! Portable ordinary extern identities must not retain another Store's bridge.
use crate::prelude::*;
use crate::runtime::transaction::TransactionRegionRuntime;
use crate::runtime::transaction::direct_address::DirectRef;
use crate::{
    AsContextMut, Config, Engine, ExternRef, Func, Instance, Module, Rooted, Store,
    TransactionExternRef,
};

fn first_wasm_bridge(store: &mut Store<u32>, value: TransactionExternRef) -> Result<u64> {
    // Registration itself must not create the collision. Wasm's Any conversion
    // has already made exactly one bridge; looking it up outside a call scope
    // cannot allocate a missing bridge.
    assert_eq!(store.transaction_extern_root_count_for_test(), 1);
    let raw = store
        .as_context_mut()
        .0
        .transaction_extern_handle(value.get())?;
    assert_eq!(DirectRef::decode(raw)?, DirectRef::Extern(2));
    assert_eq!(store.transaction_extern_root_count_for_test(), 1);
    Ok(raw)
}

fn portable_any_extern_collision(read_export: &str) -> Result<()> {
    let mut config = Config::new();
    config.wasm_gc(true).retain_wasm_bytecode(true);
    #[cfg(feature = "gc-copying")]
    config.collector(crate::Collector::Copying);
    let engine = Engine::new(&config)?;
    let module = Module::new(
        &engine,
        r#"(module
          (tfunc $gc (import "host" "gc"))
          (pglobal $g (mut tanyref) (tref.null tany))
          (ttable $t 1 tanyref)
          (tfunc (export "stash") (param texterntref)
            (tglobal.set $g (tany.convert_textern (local.get 0)))
            (ttable.set $t (i32.const 0) (tany.convert_textern (local.get 0)))
            (tcall $gc) (tcall $gc))
          (tfunc (export "read-global") (result texterntref) (local $v tanyref)
            (local.set $v (tglobal.get $g))
            (tcall $gc) (tcall $gc)
            (textern.convert_tany (local.get $v)))
          (tfunc (export "read-table") (result texterntref) (local $v tanyref)
            (local.set $v (ttable.get $t (i32.const 0)))
            (tcall $gc) (tcall $gc)
            (textern.convert_tany (local.get $v))))"#,
    )?;
    let gc_ty = match module.imports().next().unwrap().ty() {
        crate::ExternType::Func(ty) => ty,
        other => panic!("expected GC function import, found {other:?}"),
    };
    let runtime = TransactionRegionRuntime::default();
    let mut a = Store::new(&engine, 0_u32);
    let mut b = Store::new(&engine, 0_u32);
    a.adopt_shared_runtime_for_test(runtime.clone())?;
    b.adopt_shared_runtime_for_test(runtime)?;
    assert!(a.transaction_region_runtime_is_same_for_test(&b));
    let gc_a = Func::new(&mut a, gc_ty.clone(), |mut caller, _, _| {
        *caller.data_mut() += 1;
        caller.gc(None)
    });
    let gc_b = Func::new(&mut b, gc_ty, |mut caller, _, _| {
        *caller.data_mut() += 1;
        caller.gc(None)
    });
    let instance_a = Instance::new(&mut a, &module, &[gc_a.into()])?;
    let instance_b = Instance::new(&mut b, &module, &[gc_b.into()])?;
    assert_eq!(instance_a.id(), instance_b.id());

    const NAMESPACE: u32 = 0x504f_5254;
    let value_a = ExternRef::new(&mut a, 1_u32)?;
    let value_a = TransactionExternRef::new_durable(&mut a, value_a, NAMESPACE, 1)?;
    let value_b = ExternRef::new(&mut b, 1_u32)?;
    let value_b = TransactionExternRef::new_durable(&mut b, value_b, NAMESPACE, 1)?;
    let decoy_b = ExternRef::new(&mut b, 2_u32)?;
    let decoy_b = TransactionExternRef::new_durable(&mut b, decoy_b, NAMESPACE, 2)?;
    assert!(!Rooted::ref_eq(&b, &value_b.get(), &decoy_b.get())?);
    assert_eq!(a.transaction_extern_root_count_for_test(), 0);
    assert_eq!(b.transaction_extern_root_count_for_test(), 0);

    // B's first selected bridge denotes DECOY. A then publishes VALUE using
    // the same numeric bridge. Both Stores explicitly bind VALUE's identity.
    instance_b
        .get_typed_func::<TransactionExternRef, ()>(&mut b, "stash")?
        .call(&mut b, decoy_b)?;
    let decoy_bridge = first_wasm_bridge(&mut b, decoy_b)?;
    instance_a
        .get_typed_func::<TransactionExternRef, ()>(&mut a, "stash")?
        .call(&mut a, value_a)?;
    let value_bridge = first_wasm_bridge(&mut a, value_a)?;
    assert_eq!(
        value_bridge, decoy_bridge,
        "fixture must collide across Stores"
    );
    assert_eq!((*a.data(), *b.data()), (2, 2));

    let read =
        instance_b.get_typed_func::<(), Option<TransactionExternRef>>(&mut b, read_export)?;
    for _ in 0..2 {
        // The selected Any64 value is live across two native collections in
        // Wasm before textern.convert_tany crosses the exact extern ABI.
        let returned = read
            .call(&mut b, ())?
            .context("stored portable extern must be non-null")?
            .get();
        assert!(
            Rooted::ref_eq(&b, &returned, &value_b.get())?,
            "{read_export} must rebind VALUE in the reading Store"
        );
        assert!(
            !Rooted::ref_eq(&b, &returned, &decoy_b.get())?,
            "{read_export} must not resolve A's raw bridge as B's DECOY"
        );
    }
    assert_eq!(*b.data(), 6);
    Ok(())
}

#[test]
fn mvcc_any_global_extern_rebinds_identity_before_colliding_bridge_lookup() -> Result<()> {
    portable_any_extern_collision("read-global")
}

#[test]
fn mvcc_any_table_extern_rebinds_identity_before_colliding_bridge_lookup() -> Result<()> {
    portable_any_extern_collision("read-table")
}
