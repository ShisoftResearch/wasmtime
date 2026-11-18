//! Owned native extern bridges named by selected transaction reference words.
//!
//! Explicit durable bindings retain their native owned root until Store drop.
//! Bridge pruning does not revoke those bindings; unregister is future work.
use super::*;
use crate::runtime::transaction::direct_address::DirectRef;
use alloc::collections::BTreeSet;

impl StoreOpaque {
    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn direct_extern_durable_identity_for_native(
        &mut self,
        raw: u32,
    ) -> Result<crate::runtime::transaction::DurableExternIdentity> {
        self.refresh_direct_extern_bindings()?;
        let identity = self
            .transaction_durable_refs
            .resolve_or_register_live_extern_ref(raw)?;
        ensure!(
            self.transaction_durable_extern_bindings
                .contains_key(&identity),
            "MVCC native extern snapshot requires an explicit Store-owned durable binding"
        );
        Ok(identity)
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn direct_extern_native_for_durable_identity(
        &mut self,
        identity: crate::runtime::transaction::DurableExternIdentity,
    ) -> Result<u32> {
        self.refresh_direct_extern_bindings()?;
        ensure!(
            self.transaction_durable_extern_bindings
                .contains_key(&identity),
            "MVCC native extern snapshot requires an explicit Store-owned durable binding"
        );
        self.transaction_durable_refs
            .resolve_extern_identity(identity)
            .context("durable external identity is not registered in this Store")
    }

    /// Bind a native extern to an explicit durable identity for the Store's
    /// lifetime; the owned root survives moving native collections.
    pub(crate) fn register_direct_durable_extern_ref(
        &mut self,
        raw_gc_ref: u32,
        identity: crate::runtime::transaction::DurableExternIdentity,
    ) -> Result<()> {
        self.refresh_direct_extern_bindings()?;
        let mut scope = crate::OpaqueRootScope::new(self);
        let reference = {
            let mut no_gc = AutoAssertNoGc::new(&mut *scope);
            ExternRef::_from_raw(&mut no_gc, raw_gc_ref)
                .context("durable external reference cannot register null externref")?
        };
        let owned = reference._to_owned_rooted(&mut scope)?;
        scope
            .transaction_durable_refs
            .register_extern_ref(raw_gc_ref, identity)?;
        scope
            .transaction_durable_extern_bindings
            .entry(identity)
            .or_insert(owned);
        Ok(())
    }

    pub(crate) fn refresh_direct_extern_bindings(&mut self) -> Result<()> {
        let bindings = self
            .transaction_durable_extern_bindings
            .iter()
            .map(|(identity, root)| (*identity, root.clone()))
            .collect::<Vec<_>>();
        let mut scope = crate::OpaqueRootScope::new(self);
        let mut addresses = Vec::with_capacity(bindings.len());
        for (identity, root) in bindings {
            let reference = root._to_rooted(&mut scope);
            let raw = reference._to_raw(&mut AutoAssertNoGc::new(&mut *scope))?;
            addresses.push((identity, raw));
        }
        scope
            .transaction_durable_refs
            .refresh_rooted_extern_refs(&addresses)
    }

    /// A tagged extern names this Store's bridge registry, never a GC address.
    pub(crate) fn direct_extern_native_raw(&mut self, raw: u64) -> Result<u32> {
        self.refresh_direct_extern_bindings()?;
        ensure!(
            matches!(DirectRef::decode(raw)?, DirectRef::Extern(_)),
            "transaction reference is not an extern bridge"
        );
        let mut scope = crate::OpaqueRootScope::new(self);
        let reference = scope
            .transaction_extern_for_handle(raw)
            .context("transaction extern bridge is not registered in this Store")?;
        let mut no_gc = AutoAssertNoGc::new(&mut *scope);
        reference._to_raw(&mut no_gc)
    }

    /// Recreate a live selected bridge from a semantic durable extern leaf.
    pub(crate) fn direct_extern_for_durable_identity(
        &mut self,
        identity: crate::runtime::transaction::DurableExternIdentity,
    ) -> Result<u64> {
        self.refresh_direct_extern_bindings()?;
        let mut scope = crate::OpaqueRootScope::new(self);
        let native = scope
            .transaction_durable_refs
            .resolve_extern_identity(identity)
            .context("durable external identity is not registered in this Store")?;
        let reference = {
            let mut no_gc = AutoAssertNoGc::new(&mut *scope);
            ExternRef::_from_raw(&mut no_gc, native)
                .context("durable external identity resolved to null")?
        };
        let _bridge_scope = scope.transaction_enter_extern_scope();
        scope.transaction_extern_handle(reference)
    }

    /// Prune only after a complete, stopped root inventory has succeeded.
    /// Preparing identity fixups visits registered roots, call buffers, typed
    /// globals/tables/passive segments and frames. The map itself is not a
    /// transaction root; counting it would make every bridge immortal.
    pub(crate) fn prune_direct_extern_roots(&mut self) -> Result<()> {
        ensure!(
            self.transaction_state().can_collect_volatile_objects(),
            "extern bridge collection requires a quiescent transaction boundary"
        );
        let mut live = BTreeSet::new();
        // Quiescence does not mean that current VersionTable heads are empty.
        // Keep this owner's wrappers in every still-retained version too.
        #[cfg(feature = "transaction-mvcc")]
        {
            let Some(history) = self
                .transaction_state()
                .retained_extern_bridges(self.id())?
            else {
                return Ok(());
            };
            live.extend(history);
        }
        let owner = self.id();
        let mut roots = self.transaction_stack_roots()?;
        let mut visit = |raw| {
            if let DirectRef::Extern(handle) = DirectRef::decode(raw)? {
                live.insert(handle);
            }
            Ok(raw)
        };
        let workspace = roots
            .with_gc_state(|state, _| state.prepare_direct_workspace_roots(owner, &mut visit))?;
        let plan = roots.prepare_fixups(|_, _, raw| visit(raw))?;
        // Identity plans disclose live addresses. Release them before dropping
        // owned native roots or mutating the Store's extern bridge registry.
        drop(plan);
        drop(workspace);
        self.transaction_extern_roots_by_handle
            .retain(|handle, _| live.contains(handle));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_extern_gc_keeps_owned_transaction_roots_then_prunes_expired_cells() -> Result<()> {
        let mut store = Store::<()>::default();
        let reference = ExternRef::new(&mut store, 71u32)?;
        let store = store.as_context_mut().0;
        let scope = store.transaction_enter_extern_scope();
        let raw = store.transaction_extern_handle(reference)?;
        let (_, alive) = store.gc_roots_mut().push_owned_transaction_root(raw);
        drop(scope);
        store.prune_direct_extern_roots()?;
        assert_eq!(store.transaction_extern_root_count_for_test(), 1);
        assert!(store.transaction_extern_for_handle(raw).is_some());
        drop(alive);
        store.prune_direct_extern_roots()?;
        assert_eq!(store.transaction_extern_root_count_for_test(), 0);
        assert!(store.transaction_extern_for_handle(raw).is_none());
        Ok(())
    }

    #[cfg(all(
        feature = "cranelift",
        feature = "wat",
        any(feature = "gc-copying", feature = "gc-drc")
    ))]
    #[test]
    fn direct_extern_global_and_table_survive_calls_native_gc_then_prune() -> Result<()> {
        for collector in [
            #[cfg(feature = "gc-copying")]
            crate::Collector::Copying,
            #[cfg(feature = "gc-drc")]
            crate::Collector::DeferredReferenceCounting,
        ] {
            let mut config = crate::Config::new();
            config.wasm_gc(true).collector(collector);
            let engine = crate::Engine::new(&config)?;
            let module = crate::Module::new(
                &engine,
                r#"(module
              (tglobal $any (mut tanyref) (tref.null tany))
              (tglobal $exact (mut texterntref) (tref.null textern))
              (ttable $anys 1 tanyref)
              (ttable $exacts 1 texterntref)
              (tfunc (export "stash") (param texterntref)
                (tglobal.set $any (tany.convert_textern (local.get 0)))
                (ttable.set $anys (i32.const 0) (tany.convert_textern (local.get 0)))
                (tglobal.set $exact (local.get 0))
                (ttable.set $exacts (i32.const 0) (local.get 0)))
              (tfunc (export "any-global") (result texterntref)
                (textern.convert_tany (tglobal.get $any)))
              (tfunc (export "any-table") (result texterntref)
                (textern.convert_tany (ttable.get $anys (i32.const 0))))
              (tfunc (export "exact-global") (result texterntref) (tglobal.get $exact))
              (tfunc (export "exact-table") (result texterntref) (ttable.get $exacts (i32.const 0)))
              (tfunc (export "clear-any-global") (tglobal.set $any (tref.null tany)))
              (tfunc (export "clear-any-table") (ttable.set $anys (i32.const 0) (tref.null tany)))
              (tfunc (export "clear-exact")
                (tglobal.set $exact (tref.null textern))
                (ttable.set $exacts (i32.const 0) (tref.null textern))))"#,
            )?;
            let mut store = Store::new(&engine, ());
            let instance = crate::Instance::new(&mut store, &module, &[])?;
            {
                let mut scope = crate::RootScope::new(&mut store);
                let reference = ExternRef::new(&mut scope, 179u32)?;
                let durable =
                    crate::TransactionExternRef::new_durable(&mut scope, reference, 0x4558, 179)?;
                instance
                    .get_typed_func::<crate::TransactionExternRef, ()>(&mut scope, "stash")?
                    .call(&mut scope, durable)?;
            }
            assert_eq!(
                store
                    .as_context_mut()
                    .0
                    .transaction_extern_root_count_for_test(),
                1
            );
            for _ in 0..3 {
                store.gc(None)?;
                for name in ["any-global", "any-table", "exact-global", "exact-table"] {
                    let mut scope = crate::RootScope::new(&mut store);
                    let reference = instance
                        .get_typed_func::<(), Option<crate::TransactionExternRef>>(
                            &mut scope, name,
                        )?
                        .call(&mut scope, ())?
                        .context("stored external reference is null")?;
                    assert_eq!(
                        reference.get().data(&scope)?.unwrap().downcast_ref::<u32>(),
                        Some(&179)
                    );
                    // Re-registering the same rooted binding after native GC
                    // succeeds; neither identity nor root can be substituted.
                    crate::TransactionExternRef::new_durable(
                        &mut scope,
                        reference.get(),
                        0x4558,
                        179,
                    )
                    .with_context(|| format!("re-registering {name} with {collector:?}"))?;
                    assert!(
                        crate::TransactionExternRef::new_durable(
                            &mut scope,
                            reference.get(),
                            0x4558,
                            180,
                        )
                        .is_err()
                    );
                    let other = ExternRef::new(&mut scope, 180u32)?;
                    assert!(
                        crate::TransactionExternRef::new_durable(&mut scope, other, 0x4558, 179,)
                            .is_err()
                    );
                }
            }
            instance
                .get_typed_func::<(), ()>(&mut store, "clear-any-global")?
                .call(&mut store, ())?;
            store.transaction_gc()?;
            assert_eq!(
                store
                    .as_context_mut()
                    .0
                    .transaction_extern_root_count_for_test(),
                1
            );
            instance
                .get_typed_func::<(), ()>(&mut store, "clear-any-table")?
                .call(&mut store, ())?;
            store.transaction_gc()?;
            assert_eq!(
                store
                    .as_context_mut()
                    .0
                    .transaction_extern_root_count_for_test(),
                0
            );
            // Native exact-extern slots remain independent native GC roots.
            store.gc(None)?;
            for name in ["exact-global", "exact-table"] {
                let mut scope = crate::RootScope::new(&mut store);
                let reference = instance
                    .get_typed_func::<(), Option<crate::TransactionExternRef>>(&mut scope, name)?
                    .call(&mut scope, ())?
                    .context("stored external reference is null")?;
                assert_eq!(
                    reference.get().data(&scope)?.unwrap().downcast_ref::<u32>(),
                    Some(&179)
                );
            }
            instance
                .get_typed_func::<(), ()>(&mut store, "clear-exact")?
                .call(&mut store, ())?;
            store.gc(None)?;
        }
        Ok(())
    }
}
