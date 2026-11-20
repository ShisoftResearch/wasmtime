//! Roll back abortable RAM installs before releasing single-version ownership.
//! Durable object bodies are append-only and are not installed before the LP.
use super::commit_sequence::CommitSequence;
use super::*;
use crate::runtime::transaction::{ObjectId, ObjectPayload};

/// The commit's rollback journal: the RAM state its install overwrites, and
/// the logging scheme's in-place home state (`CommitSequence::HomeCommit`).
pub(super) struct CommitRollback<S: CommitSequence = SelectedLoggingScheme> {
    globals: Vec<(
        InstanceId,
        TGlobalIndex,
        WasmValType,
        GlobalSnapshot,
        Option<SavedGcRoot>,
    )>,
    volatile: Vec<(ObjectId, ObjectPayload)>,
    memories: Vec<(InstanceId, TMemoryIndex, u64, Vec<u8>)>,
    tables: Vec<(
        InstanceId,
        u32,
        u64,
        TableElementSnapshot,
        Option<SavedGcRoot>,
    )>,
    has_growth: bool,
    install_started: bool,
    /// The scheme's in-place home entries of this commit, and whether its
    /// commit point was attempted.
    pub(super) homes: S::HomeCommit,
}

impl<S: CommitSequence> CommitRollback<S> {
    pub(super) fn capture(store: &mut dyn VMStore, instance: InstanceId) -> Result<Self> {
        let records = store
            .store_opaque_mut()
            .transaction_state_mut()
            .staged_records()?;
        let mut globals = Vec::new();
        let mut memories = Vec::new();
        let mut tables = Vec::new();
        let mut has_growth = false;
        for record in records {
            match record {
                StagedRecord::Global {
                    owner_instance,
                    global_index,
                    ..
                } => {
                    let owner = owner_instance.unwrap_or(instance);
                    let index = TGlobalIndex::from_u32(global_index);
                    let (_, _, ty) = transaction_global(store, owner, global_index)?;
                    let value = read_global_snapshot(store, owner, index, ty)?;
                    let managed_raw = match (ty, value) {
                        (_, GlobalSnapshot::ExternalizedRef { wrapper, .. }) => Some(wrapper),
                        (WasmValType::Ref(reference), GlobalSnapshot::GcRef(raw))
                            if !reference.is_transactional_ref()
                                || reference.heap_type.top() == WasmHeapTopType::Extern =>
                        {
                            Some(raw)
                        }
                        _ => None,
                    };
                    let root = managed_raw
                        .map(|raw| SavedGcRoot::capture(store.store_opaque_mut(), raw, false))
                        .transpose()?
                        .flatten();
                    globals.push((owner, index, ty, value, root));
                }
                StagedRecord::MemoryGranule {
                    owner_instance,
                    memory_index,
                    granule_index,
                    bytes,
                } => {
                    let owner = owner_instance.unwrap_or(instance);
                    let index = TMemoryIndex::from_u32(memory_index);
                    let instance_ref = store.instance(owner);
                    let memory = instance_ref
                        .get_tmemory(index)
                        .context("transactional memory missing")?;
                    let start = usize::try_from(granule_index)?
                        .checked_mul(crate::runtime::transaction::TMEMORY_GRANULE_SIZE)
                        .context("tmemory undo offset overflow")?;
                    let end = start
                        .checked_add(bytes.len())
                        .context("tmemory undo end overflow")?
                        .min(memory.byte_len());
                    if start < end {
                        memories.push((
                            owner,
                            index,
                            granule_index,
                            memory.read_committed(start..end)?,
                        ));
                    }
                }
                StagedRecord::TableElement {
                    owner_instance,
                    table_index,
                    element_index,
                    ..
                } => {
                    let owner = owner_instance.unwrap_or(instance);
                    let size = u64::try_from(defined_table_size(store, owner, table_index)?)?;
                    if element_index < size {
                        let snapshot = collect_current_table_granule(
                            store,
                            owner,
                            table_index,
                            element_index / TableGranuleSnapshot::ELEMENT_CAPACITY,
                            size,
                        )?;
                        let old = snapshot.elements()[usize::try_from(
                            element_index % TableGranuleSnapshot::ELEMENT_CAPACITY,
                        )?];
                        let root = match old {
                            TableElementSnapshot::GcRef(raw) => {
                                SavedGcRoot::capture(store.store_opaque_mut(), raw, true)?
                            }
                            TableElementSnapshot::RootedExtern { .. } => None,
                            TableElementSnapshot::TxnRef(_) | TableElementSnapshot::FuncRef(_) => {
                                None
                            }
                        };
                        tables.push((owner, table_index, element_index, old, root));
                    }
                }
                StagedRecord::MemorySize {
                    owner_instance,
                    memory_index,
                    new_pages,
                } => {
                    has_growth |= new_pages
                        > current_tmemory_pages(
                            store,
                            owner_instance.unwrap_or(instance),
                            TMemoryIndex::from_u32(memory_index),
                        )?;
                }
                StagedRecord::TableSize {
                    owner_instance,
                    table_index,
                    new_elements,
                } => {
                    has_growth |= new_elements
                        > u64::try_from(defined_table_size(
                            store,
                            owner_instance.unwrap_or(instance),
                            table_index,
                        )?)?;
                }
            }
        }
        let volatile = {
            let (state, objects) = store
                .store_opaque_mut()
                .transaction_state_and_object_table_mut();
            state.staged_volatile_object_predecessors(objects)?
        };
        Ok(Self {
            globals,
            volatile,
            memories,
            tables,
            has_growth,
            install_started: false,
            homes: Default::default(),
        })
    }

    pub(super) fn mark_install_started(&mut self) {
        self.install_started = true;
    }

    /// Durable state this journal cannot restore was written before the
    /// commit point (Undo logging's in-place object homes,
    /// `UndoLogging::install_homes_before_commit`). A failure before
    /// the commit point must then quarantine the Store, so recovery rolls the
    /// homes back from their undo images; it can never be a RAM-only abort.
    pub(super) fn mark_irreversible_install(&mut self) {
        self.install_started = true;
        self.has_growth = true;
    }

    pub(super) fn finish_on_error(
        mut self,
        store: &mut dyn VMStore,
        result: Result<()>,
    ) -> Result<()> {
        let Err(error) = result else {
            return Ok(());
        };
        S::abort_homes(store, &mut self.homes);
        let state = store.store_opaque_mut().transaction_state_mut();
        if state.active_transaction().is_none() {
            return Err(error);
        }
        if state.publication_requires_recovery() {
            let quarantine = state.quarantine_active_publication_for_recovery();
            return combine_operation_and_cleanup_results(
                Err(error
                    .context("single-version publication requires recovery; discard the Store")),
                quarantine,
                "failed to retain single-version quarantine",
            );
        }
        if state.publication_commit_acknowledged() || (self.install_started && self.has_growth) {
            // Growth cannot be undone by this journal. Never label its
            // partially installed failure an abort.
            let quarantine = state.quarantine_active_publication_for_recovery();
            return combine_operation_and_cleanup_results(
                Err(error
                    .context("single-version installation requires recovery; discard the Store")),
                quarantine,
                "failed to quarantine single-version installation",
            );
        }
        if !self.install_started {
            return Err(error);
        }
        let rollback = self.rollback(store);
        if let Err(rollback_error) = rollback {
            let quarantine = store
                .store_opaque_mut()
                .transaction_state_mut()
                .quarantine_active_publication_for_recovery();
            return combine_operation_and_cleanup_results(
                Err(error.context(format!(
                    "single-version RAM rollback failed; recovery required: {rollback_error:#}"
                ))),
                quarantine,
                "failed to quarantine single-version rollback",
            );
        }
        Err(error)
    }

    fn rollback(self, store: &mut dyn VMStore) -> Result<()> {
        for (object, payload) in self.volatile.into_iter().rev() {
            store
                .store_opaque_mut()
                .transaction_object_table_mut()
                .install_current_payload_snapshot(object, &payload)?;
        }
        for (owner, index, ty, mut value, root) in self.globals.into_iter().rev() {
            if let Some(root) = &root {
                let raw = root.raw(store.store_opaque_mut())?;
                value = match value {
                    GlobalSnapshot::ExternalizedRef { inner, .. } => {
                        GlobalSnapshot::ExternalizedRef {
                            wrapper: raw,
                            inner,
                        }
                    }
                    GlobalSnapshot::GcRef(_) => GlobalSnapshot::GcRef(raw),
                    _ => unreachable!(),
                };
            }
            let mut global = global_definition_ptr(store, owner, index)?;
            write_transaction_global_snapshot(
                store.store_opaque_mut(),
                unsafe { global.as_mut() },
                ty,
                value,
            )?;
        }
        for (owner, table, index, mut value, root) in self.tables.into_iter().rev() {
            if let Some(root) = &root {
                value = TableElementSnapshot::GcRef(root.raw(store.store_opaque_mut())?);
            }
            write_table_element_snapshot(store, owner, table, index, value)?;
        }
        for (owner, index, granule, bytes) in self.memories.into_iter().rev() {
            let mut instance_ref = store.instance_mut(owner);
            instance_ref
                .as_mut()
                .get_tmemory_mut(index)
                .context("transactional memory missing during rollback")?
                .commit_staged_tmemory_granules_direct(&[(granule, bytes)])?;
        }
        Ok(())
    }
}

/// Real registered roots own managed predecessor references across write
/// barriers and track a moving collector. Native ObjectIds need no WasmGC root.
enum SavedGcRoot {
    #[cfg(feature = "gc")]
    Any(crate::OwnedRooted<crate::AnyRef>),
    #[cfg(feature = "gc")]
    Extern(crate::OwnedRooted<crate::ExternRef>),
    #[cfg(feature = "gc")]
    Exception(crate::OwnedRooted<crate::ExnRef>),
}

impl SavedGcRoot {
    fn capture(store: &mut StoreOpaque, raw: u32, may_be_native: bool) -> Result<Option<Self>> {
        if raw == 0 || ObjectTable::is_raw_i31_ref(u64::from(raw)) {
            return Ok(None);
        }
        #[cfg(not(feature = "transaction-address-offset"))]
        if may_be_native
            && store
                .transaction_state()
                .known_object_id_for_transaction_ref_handle(store.transaction_object_table(), raw)
                .is_some()
        {
            return Ok(None);
        }
        #[cfg(feature = "transaction-address-offset")]
        let _ = may_be_native;
        #[cfg(feature = "gc")]
        {
            let reference = VMGcRef::from_raw_u32(raw).context("managed predecessor is null")?;
            let kind = store.unwrap_gc_store_mut().kind(&reference)?;
            let mut no_gc = AutoAssertNoGc::new(store);
            let cloned = no_gc.clone_gc_ref(&reference);
            let root = if kind.matches(VMGcKind::ExternRef) {
                Self::Extern(crate::OwnedRooted::new(&mut no_gc, cloned)?)
            } else if kind.matches(VMGcKind::ExnRef) {
                Self::Exception(crate::OwnedRooted::new(&mut no_gc, cloned)?)
            } else {
                Self::Any(crate::OwnedRooted::new(&mut no_gc, cloned)?)
            };
            Ok(Some(root))
        }
        #[cfg(not(feature = "gc"))]
        bail!("managed predecessor requires GC support")
    }

    fn raw(&self, store: &mut StoreOpaque) -> Result<u32> {
        #[cfg(feature = "gc")]
        {
            let mut no_gc = AutoAssertNoGc::new(store);
            match self {
                Self::Any(root) => root._to_raw(&mut no_gc),
                Self::Extern(root) => root._to_raw(&mut no_gc),
                Self::Exception(root) => root._to_raw(&mut no_gc),
            }
        }
        #[cfg(not(feature = "gc"))]
        {
            let _ = store;
            match *self {}
        }
    }
}
