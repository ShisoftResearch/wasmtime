//! Prepared host and physical roots for the direct-reference publication boundary.
//!
//! The stack safepoint owns the Store throughout preparation, validation,
//! publication and application. This module never resumes Wasm and exposes no
//! raw slot addresses to the collector's State/ObjectTable callbacks.

use super::{ObjectTable, StoreId, StoreOpaque, TransactionState};
use crate::prelude::*;
use crate::runtime::gc::{PreparedTransactionRootFixups, PreparedTransactionSlotFixups};
use wasmtime_environ::TransactionRefBits;

pub(super) struct PreparedTransactionHostRootFixups {
    owner: StoreId,
    registry: PreparedTransactionRootFixups,
    physical: PreparedTransactionSlotFixups,
}

impl StoreOpaque {
    /// Prepare every registered host cell, dynamic raw call buffer, physical
    /// global, transactional-any table slot and passive element slot.
    ///
    /// # Safety
    /// An exclusive Store safepoint must remain held until this plan is dropped
    /// or applied. Neither the resolver nor publication may reenter Wasm, yield,
    /// move/drop any disclosed buffer or instance, grow a table, or mutate the
    /// root registry. Only State/ObjectTable references reach the resolver.
    pub(super) unsafe fn prepare_transaction_host_root_fixups(
        &mut self,
        relocate: &mut impl FnMut(
            &mut TransactionState,
            &mut ObjectTable,
            TransactionRefBits,
        ) -> Result<TransactionRefBits>,
    ) -> Result<PreparedTransactionHostRootFixups> {
        ensure!(
            !self.gc_roots().transaction_raw_callbacks_are_borrowed(),
            "transaction relocation deferred: unchecked callback borrows its raw buffer"
        );
        let mut slots = Vec::new();
        self.for_each_global(|store, global| {
            // SAFETY: the caller retains the safepoint across the returned plan.
            if let Some(slot) = unsafe { global.transaction_root_slot(store) } {
                slots.push(slot);
            }
        });
        self.for_each_table(|store, table| {
            // SAFETY: the caller forbids growth, teardown and reentry.
            slots.extend(unsafe { table.transaction_root_slots(store) });
        });
        for (_, instance) in &mut self.instances {
            // SAFETY: the caller keeps all instances and segment allocations stable.
            slots.extend(unsafe { instance.handle.get_mut().transaction_element_root_slots() });
        }
        // These fields are disjoint; no temporary empty registry or unchecked
        // Store alias is needed while the collector resolves each replacement.
        let registry = {
            let (roots, state, objects) = self.transaction_root_registry_and_state_mut();
            roots.prepare_transaction_root_fixups(|bits| relocate(state, objects, bits))?
        };
        // SAFETY: all typed slots were disclosed under the same safepoint;
        // the callback cannot access their Store-owned allocations.
        let physical = unsafe {
            PreparedTransactionSlotFixups::prepare(slots, |bits| {
                relocate(
                    &mut self.transaction_state,
                    &mut self.transaction_object_table,
                    bits,
                )
            })?
        };
        Ok(PreparedTransactionHostRootFixups {
            owner: self.id(),
            registry,
            physical,
        })
    }
}

impl PreparedTransactionHostRootFixups {
    /// Run before the publication callback/linearization point.
    pub(super) fn validate(&self, store: &StoreOpaque) -> Result<()> {
        ensure!(
            self.owner == store.id(),
            "host root plan belongs to another Store"
        );
        self.registry.validate(store.gc_roots())?;
        self.physical.validate()
    }

    /// # Safety
    /// Validation must have succeeded and the same exclusive safepoint must
    /// still be held without intervening Store/root mutation. Application is
    /// infallible and performs no allocation, validation or collector callback.
    pub(super) unsafe fn apply(self, store: &mut StoreOpaque) {
        unsafe {
            self.registry.apply(store.gc_roots_mut());
            self.physical.apply();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AsContextMut, Store};

    #[test]
    #[cfg(all(feature = "cranelift", feature = "wat", feature = "gc-null"))]
    fn transaction_host_plan_rewrites_real_globals_tables_and_passive_segments() -> Result<()> {
        use crate::runtime::transaction::direct_address::DirectRef;
        use crate::{Config, Engine, Instance, Module, Val};
        let mut config = Config::new();
        config.wasm_gc(true).collector(crate::Collector::Null);
        #[cfg(feature = "component-model-async")]
        config.concurrency_support(false);
        let engine = Engine::new(&config)?;
        let mut store = Store::<()>::new(&engine, ());
        let mut references = Vec::new();
        let mut liveness = Vec::new();
        {
            let opaque = store.as_context_mut().0;
            for handle in [0x8000_0100, 0xc000_0100] {
                let (state, objects) = opaque.transaction_state_and_object_table_mut();
                let object = objects.allocate_struct(vec![])?;
                objects.associate_transaction_ref_handle_for_object_id(handle, object)?;
                let raw =
                    state.transaction_ref_handle_for_object_id_avoiding(objects, object, |_| {
                        false
                    })?;
                assert_eq!(raw, DirectRef::Volatile(handle).as_raw()?);
                references.push(raw);
                liveness.push(opaque.gc_roots_mut().push_owned_transaction_root(raw).1);
            }
        }
        let (old, new) = (references[0], references[1]);
        assert_eq!(old as u32, new as u32);
        assert_ne!(old, new);
        let module = Module::new(
            &engine,
            format!(
                r#"(module
            (tglobal (export "root") (mut tanyref) (tref.null tany))
            (ttable (export "roots") 2 tanyref)
            (telem $passive tanyref (tref.null tany))
            (global (export "scalar") i64 (i64.const {scalar})))"#,
                scalar = old as i64,
            ),
        )?;
        let instance = Instance::new(&mut store, &module, &[])?;
        let global = instance
            .get_transactional_global(&mut store, "root")
            .unwrap();
        let table = instance
            .get_transactional_table(&mut store, "roots")
            .unwrap();
        let scalar = instance.get_global(&mut store, "scalar").unwrap();
        {
            let opaque = store.as_context_mut().0;
            // SAFETY: this quiescent Store remains exclusive through application.
            let plan = unsafe {
                opaque.prepare_transaction_host_root_fixups(&mut |_, _, raw| {
                    Ok(if raw == 0 { old } else { raw })
                })
            }?;
            plan.validate(opaque)?;
            unsafe { plan.apply(opaque) };
            assert_eq!(
                global.physical_global().transaction_root_handle(opaque),
                Some(old)
            );
            // SAFETY: same stopped Store; every replacement is prepared before writes.
            let plan = unsafe {
                opaque.prepare_transaction_host_root_fixups(&mut |_, _, raw| {
                    Ok(if raw == old { new } else { raw })
                })
            }?;
            plan.validate(opaque)?;
            unsafe { plan.apply(opaque) };
            let mut passive_roots = Vec::new();
            for (_, instance) in &mut opaque.instances {
                passive_roots.extend(instance.handle.get_mut().transaction_element_root_handles());
            }
            assert!(
                !passive_roots.is_empty(),
                "fixture must retain a passive transaction root"
            );
            assert!(passive_roots.iter().all(|raw| *raw == new));
        }
        let opaque = store.as_context_mut().0;
        assert_eq!(
            global.physical_global().transaction_root_handle(opaque),
            Some(new)
        );
        for index in 0..2 {
            let Some(Val::TransactionRef(reference)) = table.get(&mut store, index) else {
                bail!("transaction table root did not decode through the host facade");
            };
            assert_eq!(reference.object_raw(store.as_context_mut().0), Some(new));
        }
        assert_eq!(scalar.get(&mut store).unwrap_i64() as u64, old);
        drop(liveness);
        Ok(())
    }

    #[test]
    #[cfg(all(feature = "cranelift", feature = "wat", feature = "gc-copying"))]
    fn ordinary_transaction_table_full_width_bulk_ops_and_native_gc_exclusion() -> Result<()> {
        use crate::runtime::gc::PreparedTransactionSlotFixups;
        use crate::{Caller, Config, Engine, ExternRef, Func, Instance, Module, ValRaw};
        #[derive(Default)]
        struct Probe {
            native_roots: usize,
            checks: usize,
        }
        fn call(
            store: &mut Store<Probe>,
            instance: &Instance,
            name: &str,
            values: &mut [ValRaw],
        ) -> Result<()> {
            let func = instance.get_func(&mut *store, name).unwrap();
            // SAFETY: each fixture invocation initializes the exact declared
            // parameter types, and all non-null references are rooted objects.
            unsafe { func.call_unchecked(store, values as *mut [ValRaw]) }
        }
        fn get(store: &mut Store<Probe>, instance: &Instance, index: i32) -> Result<u64> {
            let mut values = [ValRaw::i32(index)];
            call(store, instance, "get", &mut values)?;
            Ok(values[0].get_transactionref())
        }
        let mut config = Config::new();
        config.wasm_gc(true).collector(crate::Collector::Copying);
        #[cfg(feature = "component-model-async")]
        config.concurrency_support(false);
        let engine = Engine::new(&config)?;
        let mut store = Store::new(&engine, Probe::default());
        let sentinel = ExternRef::new(&mut store, 17u32)?;
        let mut references = Vec::new();
        let mut liveness = Vec::new();
        {
            let opaque = store.as_context_mut().0;
            for handle in [0x8000_0100, 0xc000_0100] {
                let (state, objects) = opaque.transaction_state_and_object_table_mut();
                let object = objects.allocate_struct(vec![])?;
                objects.associate_transaction_ref_handle_for_object_id(handle, object)?;
                let raw =
                    state.transaction_ref_handle_for_object_id_avoiding(objects, object, |_| {
                        false
                    })?;
                references.push(raw);
                liveness.push(opaque.gc_roots_mut().push_owned_transaction_root(raw).1);
            }
        }
        let (old, new) = (references[0], references[1]);
        assert_eq!(old as u32, new as u32);
        assert_ne!(old, new);
        let gc = Func::wrap(&mut store, |mut caller: Caller<'_, Probe>| -> Result<()> {
            let expected = caller.data().native_roots;
            {
                let mut context = caller.as_context_mut();
                let actual = context.0.transaction_native_gc_root_count_for_test();
                ensure!(
                    actual == expected,
                    "native GC traced transaction words: expected {expected}, found {actual}"
                );
                context.gc(None)?;
            }
            caller.data_mut().checks += 1;
            Ok(())
        });
        let module = Module::new(
            &engine,
            r#"(module
            (import "host" "gc" (func $gc))
            (table $t (export "roots") 2 8 tanyref)
            (table $other 2 8 tanyref)
            (elem $passive tanyref (tref.null tany) (tref.null tany))
            (func (export "get") (param i32) (result tanyref)
                local.get 0 table.get $t)
            (func (export "get_other") (param i32) (result tanyref)
                local.get 0 table.get $other)
            (func (export "set") (param i32 tanyref)
                local.get 0 local.get 1 table.set $t)
            (func (export "grow") (param tanyref i32) (result i32)
                local.get 0 local.get 1 table.grow $t)
            (func (export "fill") (param i32 tanyref i32)
                local.get 0 local.get 1 local.get 2 table.fill $t)
            (func (export "init") (param i32 i32 i32)
                local.get 0 local.get 1 local.get 2 table.init $t $passive)
            (func (export "copy") (param i32 i32 i32)
                local.get 0 local.get 1 local.get 2 table.copy $t $t)
            (func (export "copy_other") (param i32 i32 i32)
                local.get 0 local.get 1 local.get 2 table.copy $other $t)
            (func (export "check_gc") (param tanyref) (result tanyref)
                local.get 0 call $gc)
            (func (export "drop") elem.drop $passive))"#,
        )?;
        let instance = Instance::new(&mut store, &module, &[gc.into()])?;
        {
            let opaque = store.as_context_mut().0;
            let mut slots = Vec::new();
            for (_, instance) in &mut opaque.instances {
                // SAFETY: this quiescent Store retains the passive allocations.
                slots.extend(unsafe { instance.handle.get_mut().transaction_element_root_slots() });
            }
            assert_eq!(slots.len(), 2);
            let mut next = references.iter().copied();
            // SAFETY: allocations remain initialized/stable through apply.
            let plan = unsafe {
                PreparedTransactionSlotFixups::prepare(slots, |_| Ok(next.next().unwrap()))
            }?;
            plan.validate()?;
            unsafe { plan.apply() };
            let native_roots = opaque.transaction_native_gc_root_count_for_test();
            assert!(
                native_roots > 0,
                "the native ExternRef sentinel must be counted"
            );
            store.data_mut().native_roots = native_roots;
        }
        assert_eq!(get(&mut store, &instance, 0)?, 0);
        assert_eq!(get(&mut store, &instance, 1)?, 0);
        call(
            &mut store,
            &instance,
            "init",
            &mut [ValRaw::i32(0), ValRaw::i32(0), ValRaw::i32(2)],
        )?;
        assert_eq!(get(&mut store, &instance, 0)?, old);
        assert_eq!(get(&mut store, &instance, 1)?, new);
        call(
            &mut store,
            &instance,
            "set",
            &mut [ValRaw::i32(1), ValRaw::transactionref(old)],
        )?;
        assert_eq!(get(&mut store, &instance, 0)?, old);
        assert_eq!(get(&mut store, &instance, 1)?, old);
        call(
            &mut store,
            &instance,
            "fill",
            &mut [ValRaw::i32(0), ValRaw::transactionref(new), ValRaw::i32(2)],
        )?;
        assert_eq!(get(&mut store, &instance, 0)?, new);
        assert_eq!(get(&mut store, &instance, 1)?, new);
        let mut grow = [ValRaw::transactionref(old), ValRaw::i32(2)];
        call(&mut store, &instance, "grow", &mut grow)?;
        assert_eq!(grow[0].get_i32(), 2);
        assert_eq!(get(&mut store, &instance, 2)?, old);
        assert_eq!(get(&mut store, &instance, 3)?, old);
        let mut failed_growth = [ValRaw::transactionref(new), ValRaw::i32(9)];
        call(&mut store, &instance, "grow", &mut failed_growth)?;
        assert_eq!(failed_growth[0].get_i32(), -1);
        call(
            &mut store,
            &instance,
            "fill",
            &mut [ValRaw::i32(4), ValRaw::transactionref(new), ValRaw::i32(0)],
        )?;
        assert!(
            call(
                &mut store,
                &instance,
                "fill",
                &mut [ValRaw::i32(3), ValRaw::transactionref(new), ValRaw::i32(2)]
            )
            .is_err()
        );
        assert_eq!(get(&mut store, &instance, 3)?, old);
        call(
            &mut store,
            &instance,
            "copy",
            &mut [ValRaw::i32(1), ValRaw::i32(0), ValRaw::i32(3)],
        )?;
        for (index, expected) in [new, new, new, old].into_iter().enumerate() {
            assert_eq!(get(&mut store, &instance, index as i32)?, expected);
        }
        call(
            &mut store,
            &instance,
            "copy_other",
            &mut [ValRaw::i32(0), ValRaw::i32(2), ValRaw::i32(2)],
        )?;
        let mut other = [ValRaw::i32(0)];
        call(&mut store, &instance, "get_other", &mut other)?;
        assert_eq!(other[0].get_transactionref(), new);
        let mut check = [ValRaw::transactionref(old)];
        call(&mut store, &instance, "check_gc", &mut check)?;
        assert_eq!(check[0].get_transactionref(), old);
        assert_eq!(store.data().checks, 1);
        call(&mut store, &instance, "drop", &mut [])?;
        assert!(
            call(
                &mut store,
                &instance,
                "init",
                &mut [ValRaw::i32(0), ValRaw::i32(0), ValRaw::i32(1)]
            )
            .is_err()
        );
        assert_eq!(
            store
                .as_context_mut()
                .0
                .transaction_native_gc_root_count_for_test(),
            store.data().native_roots
        );
        drop(sentinel);
        drop(liveness);
        Ok(())
    }

    fn rooted_pair<T>(
        store: &mut Store<T>,
    ) -> Result<([TransactionRefBits; 2], Vec<alloc::sync::Arc<()>>)> {
        let mut references = [0; 2];
        let mut alive = Vec::new();
        let opaque = store.as_context_mut().0;
        for (raw, handle) in references.iter_mut().zip([0x8000_0100, 0xc000_0100]) {
            let (state, objects) = opaque.transaction_state_and_object_table_mut();
            let object = objects.allocate_struct(vec![])?;
            objects.associate_transaction_ref_handle_for_object_id(handle, object)?;
            *raw =
                state.transaction_ref_handle_for_object_id_avoiding(objects, object, |_| false)?;
            alive.push(opaque.gc_roots_mut().push_owned_transaction_root(*raw).1);
        }
        Ok((references, alive))
    }

    #[test]
    #[cfg(all(feature = "cranelift", feature = "wat"))]
    fn typed_host_callback_reentry_rewrites_unborrowed_buffers_and_rooted_arguments() -> Result<()>
    {
        use crate::{Caller, Config, Engine, Func, Instance, Module, TransactionAnyRef, ValRaw};
        let mut config = Config::new();
        config.wasm_gc(true);
        let engine = Engine::new(&config)?;
        let mut store = Store::new(&engine, 0usize);
        let ([old, new], _alive) = rooted_pair(&mut store)?;
        let callback = Func::wrap(
            &mut store,
            move |mut caller: Caller<'_, usize>,
                  reference: TransactionAnyRef|
                  -> Result<TransactionAnyRef> {
                let context = caller.as_context_mut();
                ensure!(
                    !context
                        .0
                        .gc_roots()
                        .transaction_raw_callbacks_are_borrowed(),
                    "safe typed callbacks must not retain raw slice borrows"
                );
                let plan = context
                    .0
                    .transaction_stack_roots()?
                    .prepare_fixups(|_, _, raw| Ok(if raw == old { new } else { raw }))?;
                plan.publish_and_apply(|_, _| Ok(()))?;
                *caller.data_mut() += 1;
                Ok(reference)
            },
        );
        let module = Module::new(
            &engine,
            r#"(module
            (import "host" "callback" (func $callback (param (tref tany)) (result (tref tany))))
            (func (export "run") (param (tref tany) (tref tany)) (result (tref tany))
                local.get 0 call $callback drop
                local.get 0))"#,
        )?;
        let instance = Instance::new(&mut store, &module, &[callback.into()])?;
        let run = instance.get_func(&mut store, "run").unwrap();
        let mut values = [ValRaw::transactionref(old), ValRaw::transactionref(new)];
        // SAFETY: both references are real rooted objects of the declared type.
        unsafe { run.call_unchecked(&mut store, &mut values[..] as *mut [ValRaw]) }?;
        assert_eq!(values[0].get_transactionref(), new);
        assert_eq!(*store.data(), 1);
        Ok(())
    }

    #[tokio::test]
    #[cfg(all(feature = "async", feature = "cranelift", feature = "wat"))]
    async fn async_typed_host_callback_reentry_keeps_raw_buffer_unborrowed_across_yield()
    -> Result<()> {
        use crate::{
            Caller, Config, Engine, Func, HeapType, Instance, Module, RefType, TransactionAnyRef,
            Val, ValRaw, ValType,
        };
        let mut config = Config::new();
        config.wasm_gc(true);
        let engine = Engine::new(&config)?;
        let mut store = Store::new(&engine, 0usize);
        let ([old, new], _alive) = rooted_pair(&mut store)?;
        let callback = Func::wrap_async(
            &mut store,
            move |mut caller: Caller<'_, usize>, (reference,): (TransactionAnyRef,)| {
                Box::new(async move {
                    tokio::task::yield_now().await;
                    let context = caller.as_context_mut();
                    ensure!(
                        !context
                            .0
                            .gc_roots()
                            .transaction_raw_callbacks_are_borrowed(),
                        "safe async callback retained a raw slice borrow"
                    );
                    let plan = context
                        .0
                        .transaction_stack_roots()?
                        .prepare_fixups(|_, _, raw| Ok(if raw == old { new } else { raw }))?;
                    plan.publish_and_apply(|_, _| Ok(()))?;
                    *caller.data_mut() += 1;
                    Ok(reference)
                })
            },
        );
        let module = Module::new(
            &engine,
            r#"(module
            (import "host" "callback" (func $callback (param (tref tany)) (result (tref tany))))
            (func (export "run") (param (tref tany) (tref tany)) (result (tref tany))
                local.get 0 call $callback drop
                local.get 0))"#,
        )?;
        let instance = Instance::new_async(&mut store, &module, &[callback.into()]).await?;
        let run = instance
            .get_typed_func::<(TransactionAnyRef, TransactionAnyRef), TransactionAnyRef>(
                &mut store, "run",
            )?;
        let ty = ValType::Ref(RefType::new_transactional(false, HeapType::Any));
        // SAFETY: these Store-owned objects are rooted and match the declared hierarchy.
        let first = TransactionAnyRef::from_val(unsafe {
            Val::from_raw(&mut store, ValRaw::transactionref(old), ty.clone())
        })
        .unwrap();
        let second = TransactionAnyRef::from_val(unsafe {
            Val::from_raw(&mut store, ValRaw::transactionref(new), ty)
        })
        .unwrap();
        let result = run.call_async(&mut store, (first, second)).await?;
        let Val::TransactionRef(reference) = result.into_val() else {
            bail!("expected rooted transaction object");
        };
        assert_eq!(reference.object_raw(store.as_context_mut().0), Some(new));
        assert_eq!(*store.data(), 1);
        Ok(())
    }

    #[test]
    #[cfg(all(feature = "call-hook", feature = "cranelift", feature = "wat"))]
    fn typed_host_callback_return_hook_keeps_result_buffer_registered() -> Result<()> {
        use crate::{
            CallHook, Caller, Config, Engine, Func, Instance, Module, TransactionAnyRef, ValRaw,
        };
        #[derive(Default)]
        struct Probe {
            ready: bool,
            hooks: usize,
        }
        let mut config = Config::new();
        config.wasm_gc(true);
        let engine = Engine::new(&config)?;
        let mut store = Store::new(&engine, Probe::default());
        let ([old, new], _alive) = rooted_pair(&mut store)?;
        let callback = Func::wrap(
            &mut store,
            |mut caller: Caller<'_, Probe>, reference: TransactionAnyRef| {
                caller.data_mut().ready = true;
                reference
            },
        );
        store.call_hook(move |mut context, hook| {
            if matches!(hook, CallHook::ReturningFromHost)
                && context.data().ready
                && context.data().hooks == 0
            {
                let plan = context
                    .0
                    .transaction_stack_roots()?
                    .prepare_fixups(|_, _, raw| Ok(if raw == old { new } else { raw }))?;
                plan.publish_and_apply(|_, _| Ok(()))?;
                context.data_mut().hooks += 1;
            }
            Ok(())
        });
        let module = Module::new(
            &engine,
            r#"(module
            (import "host" "callback" (func $callback (param (tref tany)) (result (tref tany))))
            (func (export "run") (param (tref tany)) (result (tref tany))
                local.get 0 call $callback))"#,
        )?;
        let instance = Instance::new(&mut store, &module, &[callback.into()])?;
        let run = instance.get_func(&mut store, "run").unwrap();
        let mut values = [ValRaw::transactionref(old)];
        // SAFETY: the Store-owned non-null reference matches the fixture's type.
        unsafe { run.call_unchecked(&mut store, &mut values[..] as *mut [ValRaw]) }?;
        assert_eq!(store.data().hooks, 1);
        assert_eq!(values[0].get_transactionref(), new);
        Ok(())
    }

    #[test]
    #[cfg(feature = "cranelift")]
    fn unchecked_host_callback_defers_relocation_after_early_scalar_result_write() -> Result<()> {
        use crate::{Caller, Config, Engine, Func, FuncType, HeapType, RefType, ValRaw, ValType};
        #[derive(Default)]
        struct Probe {
            rejected: usize,
            #[cfg(feature = "call-hook")]
            hooks: usize,
        }
        let mut config = Config::new();
        config.wasm_gc(true);
        let engine = Engine::new(&config)?;
        let mut store = Store::new(&engine, Probe::default());
        let ([old, new], _alive) = rooted_pair(&mut store)?;
        let ty = FuncType::new(
            &engine,
            [ValType::Ref(RefType::new_transactional(
                false,
                HeapType::Any,
            ))],
            [ValType::I64],
        );
        // SAFETY: this callback reads its declared transaction reference input
        // then initializes its declared i64 output before returning success.
        let callback = unsafe {
            Func::new_unchecked(
                &mut store,
                ty,
                move |mut caller: Caller<'_, Probe>, args| {
                    assert_eq!(args[0].assume_init_ref().get_transactionref(), old);
                    args[0].write(ValRaw::u64(old));
                    let mut context = caller.as_context_mut();
                    ensure!(
                        context
                            .0
                            .gc_roots()
                            .transaction_raw_callbacks_are_borrowed(),
                        "unchecked callback must protect its raw slice borrow"
                    );
                    let mut resolved = 0;
                    let result =
                        context
                            .0
                            .prepare_transaction_host_root_fixups(&mut |_, _, raw| {
                                resolved += 1;
                                Ok(if raw == old { new } else { raw })
                            });
                    ensure!(
                        result.is_err(),
                        "publication must defer before accessing unchecked args"
                    );
                    ensure!(
                        resolved == 0,
                        "deferred publication must not read even one raw word"
                    );
                    ensure!(
                        context.transaction_gc()?.deferred,
                        "transaction collection must also defer"
                    );
                    context.gc(None)?; // ordinary native GC is still available
                    context.data_mut().rejected += 1;
                    Ok(())
                },
            )
        };
        #[cfg(feature = "call-hook")]
        store.call_hook(move |mut context, hook| {
            if matches!(hook, crate::CallHook::ReturningFromHost) {
                ensure!(
                    !context
                        .0
                        .gc_roots()
                        .transaction_raw_callbacks_are_borrowed(),
                    "callback borrow must end before the return hook"
                );
                // SAFETY: this stopped Store remains exclusive through apply;
                // result masks must already exclude its scalar output slot.
                let plan = unsafe {
                    context
                        .0
                        .prepare_transaction_host_root_fixups(&mut |_, _, raw| {
                            Ok(if raw == old { new } else { raw })
                        })
                }?;
                plan.validate(context.0)?;
                unsafe { plan.apply(context.0) };
                context.data_mut().hooks += 1;
            }
            Ok(())
        });
        let mut values = [ValRaw::transactionref(old)];
        // SAFETY: initialized exact parameter layout and sufficient result capacity.
        unsafe { callback.call_unchecked(&mut store, &mut values[..] as *mut [ValRaw]) }?;
        assert_eq!(
            values[0].get_u64(),
            old,
            "a pointer-shaped scalar result must never be rewritten"
        );
        assert_eq!(store.data().rejected, 1);
        #[cfg(feature = "call-hook")]
        assert!(store.data().hooks > 0);
        assert!(
            !store
                .as_context_mut()
                .0
                .gc_roots()
                .transaction_raw_callbacks_are_borrowed()
        );
        Ok(())
    }

    #[test]
    fn transaction_host_plan_abandonment_and_application_preserve_root_lifetimes() -> Result<()> {
        let mut store = Store::<()>::default();
        let store = store.as_context_mut().0;
        let (index, alive) = store.gc_roots_mut().push_owned_transaction_root(18);
        // SAFETY: the Store is retained exclusively, with no guest execution,
        // buffer mutation, table growth or instance teardown until plan drop.
        let plan =
            unsafe { store.prepare_transaction_host_root_fixups(&mut |_, _, old| Ok(old + 4)) }?;
        plan.validate(store)?;
        assert_eq!(store.gc_roots().transaction_root_handle(index), Some(18));
        drop(plan);
        assert_eq!(store.gc_roots().transaction_root_handle(index), Some(18));
        // SAFETY: same exclusive quiescent Store as above.
        let plan =
            unsafe { store.prepare_transaction_host_root_fixups(&mut |_, _, old| Ok(old + 4)) }?;
        plan.validate(store)?;
        // SAFETY: publication succeeded without changing any Store-owned root.
        unsafe { plan.apply(store) };
        assert_eq!(store.gc_roots().transaction_root_handle(index), Some(22));
        drop(alive);
        assert!(store.gc_roots_mut().transaction_root_handles().is_empty());
        Ok(())
    }
}
