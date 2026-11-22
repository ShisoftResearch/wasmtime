use super::type_layout::TypeLayoutId;
use super::{RefWord, ReferenceAddressing, SelectedAddressing, SelectedRef};
use crate::prelude::*;
use alloc::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct DurableFuncIdentity {
    pub(crate) module_fingerprint: u64,
    pub(crate) function_index: u32,
    pub(crate) type_layout_id: TypeLayoutId,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct DurableExternIdentity {
    pub(crate) namespace: u32,
    pub(crate) handle: u64,
    pub(crate) type_layout_id: TypeLayoutId,
}

#[derive(Default)]
pub(crate) struct DurableReferenceRegistry {
    funcs_by_vm_func_ref: BTreeMap<usize, DurableFuncIdentity>,
    vm_func_refs_by_identity: BTreeMap<DurableFuncIdentity, usize>,
    externs_by_raw_gc_ref: BTreeMap<u32, DurableExternIdentity>,
    raw_gc_refs_by_extern_identity: BTreeMap<DurableExternIdentity, u32>,
}

impl DurableReferenceRegistry {
    pub(crate) fn register_func_ref(
        &mut self,
        vm_func_ref_addr: usize,
        identity: DurableFuncIdentity,
    ) -> Result<()> {
        if let Some(existing) = self.funcs_by_vm_func_ref.get(&vm_func_ref_addr) {
            ensure!(
                *existing == identity,
                "durable function reference identity registration conflict"
            );
        }
        if let Some(existing) = self.vm_func_refs_by_identity.get(&identity) {
            ensure!(
                *existing == vm_func_ref_addr,
                "durable function identity resolves to multiple function references"
            );
        }
        if self.funcs_by_vm_func_ref.contains_key(&vm_func_ref_addr)
            && self.vm_func_refs_by_identity.contains_key(&identity)
        {
            return Ok(());
        }
        self.funcs_by_vm_func_ref.insert(vm_func_ref_addr, identity);
        self.vm_func_refs_by_identity
            .insert(identity, vm_func_ref_addr);
        Ok(())
    }

    pub(crate) fn resolve_func_ref(&self, vm_func_ref_addr: usize) -> Option<DurableFuncIdentity> {
        self.funcs_by_vm_func_ref.get(&vm_func_ref_addr).copied()
    }

    pub(crate) fn resolve_func_identity(&self, identity: DurableFuncIdentity) -> Option<usize> {
        self.vm_func_refs_by_identity.get(&identity).copied()
    }

    pub(crate) fn resolve_or_register_live_func_ref(
        &mut self,
        vm_func_ref_addr: usize,
    ) -> Result<DurableFuncIdentity> {
        if let Some(identity) = self.resolve_func_ref(vm_func_ref_addr) {
            return Ok(identity);
        }
        bail!(
            "ordinary GC promotion cannot encode function reference without registered durable function identity"
        )
    }

    pub(crate) fn register_extern_ref(
        &mut self,
        raw_gc_ref: u32,
        identity: DurableExternIdentity,
    ) -> Result<()> {
        ensure!(
            raw_gc_ref != 0,
            "durable external reference cannot register null externref"
        );
        if let Some(existing) = self.externs_by_raw_gc_ref.get(&raw_gc_ref) {
            ensure!(
                *existing == identity,
                "durable external reference identity registration conflict"
            );
        }
        if let Some(existing) = self.raw_gc_refs_by_extern_identity.get(&identity) {
            ensure!(
                *existing == raw_gc_ref,
                "durable external identity resolves to multiple external references"
            );
        }
        if self.externs_by_raw_gc_ref.contains_key(&raw_gc_ref)
            && self.raw_gc_refs_by_extern_identity.contains_key(&identity)
        {
            return Ok(());
        }
        self.externs_by_raw_gc_ref.insert(raw_gc_ref, identity);
        self.raw_gc_refs_by_extern_identity
            .insert(identity, raw_gc_ref);
        Ok(())
    }

    pub(crate) fn resolve_extern_ref(&self, raw_gc_ref: u32) -> Option<DurableExternIdentity> {
        self.externs_by_raw_gc_ref.get(&raw_gc_ref).copied()
    }

    /// The raw word names a registered live extern or function reference, so
    /// a new transaction ref handle must avoid it.
    pub(crate) fn names_registered_live_ref(&self, raw: u32) -> bool {
        self.resolve_extern_ref(raw).is_some() || self.resolve_func_ref(raw as usize).is_some()
    }

    /// Refresh addresses disclosed by the same Store-owned native roots.
    /// This is relocation of existing bindings, never arbitrary rebinding.
    #[cfg(feature = "transaction-address-offset")]
    pub(crate) fn refresh_rooted_extern_refs(
        &mut self,
        bindings: &[(DurableExternIdentity, u32)],
    ) -> Result<()> {
        let mut forward = self.externs_by_raw_gc_ref.clone();
        let mut reverse = self.raw_gc_refs_by_extern_identity.clone();
        for &(identity, _) in bindings {
            let old = reverse
                .get(&identity)
                .context("durable rooted binding is not registered")?;
            ensure!(
                forward.remove(old) == Some(identity),
                "inconsistent durable external binding"
            );
        }
        for &(identity, raw) in bindings {
            ensure!(raw != 0, "durable rooted binding resolved to null");
            ensure!(
                forward
                    .get(&raw)
                    .is_none_or(|existing| *existing == identity),
                "durable external reference identity registration conflict"
            );
            forward.insert(raw, identity);
            reverse.insert(identity, raw);
        }
        self.externs_by_raw_gc_ref = forward;
        self.raw_gc_refs_by_extern_identity = reverse;
        Ok(())
    }

    pub(crate) fn resolve_extern_identity(&self, identity: DurableExternIdentity) -> Option<u32> {
        self.raw_gc_refs_by_extern_identity.get(&identity).copied()
    }

    pub(crate) fn resolve_or_register_live_extern_ref(
        &mut self,
        raw_gc_ref: u32,
    ) -> Result<DurableExternIdentity> {
        if let Some(identity) = self.resolve_extern_ref(raw_gc_ref) {
            return Ok(identity);
        }
        bail!(
            "ordinary GC promotion cannot encode external reference without embedded durable external identity"
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DurableExternRefHostData {
    identity: DurableExternIdentity,
}

/// Host data for the GC-managed wrapper created by `textern.convert_tany`.
///
/// The wrapped word is a native transactional reference identity, not a GC
/// reference. It is only interpreted again by `tany.convert_textern` or by
/// transactional result promotion.
#[cfg(feature = "transaction")]
#[derive(Clone, Debug)]
pub(crate) struct TransactionExternalizedRefHostData {
    reference: ExternalizedTransactionRef,
}

#[cfg(feature = "transaction")]
#[derive(Clone, Debug)]
enum ExternalizedTransactionRef {
    Immediate(wasmtime_environ::TransactionRefBits),
    Rooted {
        index: u32,
        _alive: alloc::sync::Arc<()>,
    },
}

#[cfg(feature = "transaction")]
impl TransactionExternalizedRefHostData {
    pub(crate) fn new(
        raw_ref: wasmtime_environ::TransactionRefBits,
        native_root: Option<(u32, alloc::sync::Arc<()>)>,
    ) -> Self {
        // A word that names an object must be cached through a registered
        // root cell, which relocation rewrites. Only an offset word can be
        // checked here: a `TableRef` cannot tell a Store extern bridge handle
        // from an object handle (`RefWord::TAGS_EXTERN_BRIDGE` false), so
        // `names_no_object` is true for every table word and this assertion
        // checks nothing in table builds. There the guarantee is the
        // caller's (`transaction_textern_convert_tany`, `vm/libcalls.rs`):
        // it roots every word that resolves to a known object, and a table
        // word is an identity name that no relocation rewrites.
        if native_root.is_none() {
            assert!(
                SelectedAddressing::names_no_object(SelectedRef::from_bits(raw_ref)),
                "externalized transaction object requires a registered root cell"
            );
        }
        Self {
            reference: match native_root {
                Some((index, alive)) => ExternalizedTransactionRef::Rooted {
                    index,
                    _alive: alive,
                },
                None => ExternalizedTransactionRef::Immediate(raw_ref),
            },
        }
    }

    /// Read the current offset from the registered cell; never cache a moving
    /// object's raw word in the ordinary GC wrapper's host data.
    pub(crate) fn raw_ref(
        &self,
        store: &crate::store::StoreOpaque,
    ) -> Result<wasmtime_environ::TransactionRefBits> {
        match &self.reference {
            ExternalizedTransactionRef::Immediate(raw) => Ok(*raw),
            ExternalizedTransactionRef::Rooted { index, .. } => store
                .gc_roots()
                .transaction_root_handle(*index)
                .context("externalized transactional reference has been unrooted"),
        }
    }
}

impl DurableExternRefHostData {
    pub(crate) fn new(identity: DurableExternIdentity) -> Self {
        Self { identity }
    }

    pub(crate) fn identity(&self) -> DurableExternIdentity {
        self.identity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "transaction")]
    fn externalized_transaction_ref_reads_rewritten_root_cell() -> Result<()> {
        use crate::AsContextMut;
        let mut store = crate::Store::<()>::default();
        let store = store.as_context_mut().0;
        let root = store.gc_roots_mut().push_owned_transaction_root(18);
        let wrapper = TransactionExternalizedRefHostData::new(18, Some(root));
        let alias = wrapper.clone();
        store
            .gc_roots_mut()
            .rewrite_transaction_roots(|raw| Ok(raw + 4))?;
        assert_eq!(wrapper.raw_ref(store)?, 22);
        assert_eq!(alias.raw_ref(store)?, 22);
        drop(wrapper);
        assert_eq!(store.gc_roots_mut().transaction_root_handles(), vec![22]);
        drop(alias);
        assert!(store.gc_roots_mut().transaction_root_handles().is_empty());
        Ok(())
    }

    #[test]
    #[cfg(feature = "transaction-address-offset")]
    #[should_panic(expected = "requires a registered root cell")]
    fn externalized_offset_cannot_cache_an_unrooted_word() {
        TransactionExternalizedRefHostData::new(2, None);
    }

    #[test]
    fn unregistered_live_references_are_rejected() {
        let mut registry = DurableReferenceRegistry::default();

        assert!(registry.resolve_or_register_live_func_ref(0x1234).is_err());
        assert!(registry.resolve_or_register_live_extern_ref(0x55).is_err());
    }
}
