//! Roll back abortable RAM installs before releasing single-version ownership.
//! Durable object bodies are append-only and are not installed before the LP.
use super::*;
use crate::runtime::transaction::{ObjectId, ObjectPayload};
#[cfg(any(
    feature = "transaction-logging-undo",
    feature = "transaction-logging-redo"
))]
use alloc::sync::Arc;

pub(super) struct CommitUndo {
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
    /// Undo logging: the in-place home entries of this commit.
    #[cfg(feature = "transaction-logging-undo")]
    homes: Option<HomeCommit>,
    /// Redo logging: the in-place home entries of this commit (pending until
    /// the commit point, installed after it as the pins allow).
    #[cfg(feature = "transaction-logging-redo")]
    redo_homes: Option<RedoHomeCommit>,
    /// The commit point publication was attempted: whether it is durable is
    /// unknown, so recovery (not this process) must decide the homes.
    #[cfg(any(
        feature = "transaction-logging-undo",
        feature = "transaction-logging-redo"
    ))]
    lp_attempted: bool,
}

/// The after-image entries one Redo commit registered in the region's home
/// version store: pending (invisible) until the commit point, then committed
/// and installed into the homes once no pin needs the current versions.
#[cfg(feature = "transaction-logging-redo")]
struct RedoHomeCommit {
    store: Arc<crate::runtime::transaction::HomeVersionStore>,
    commit: Arc<crate::runtime::transaction::commit_record::CommitRecord>,
    /// One group for all the transaction's images: its redo chunks retire
    /// when the last one is installed or superseded.
    group: Arc<crate::runtime::transaction::InstallGroup>,
    entries: Vec<ObjectId>,
}

/// The pre-image entries one Undo commit registered in the region's home
/// version store, resolved exactly once: published after the commit point or
/// aborted (home restored, entry flipped) before it.
#[cfg(feature = "transaction-logging-undo")]
struct HomeCommit {
    store: Arc<crate::runtime::transaction::HomeVersionStore>,
    commit: Arc<crate::runtime::transaction::commit_record::CommitRecord>,
    stream_id: u32,
    txid: u32,
    entries: Vec<HomeEntry>,
}

#[cfg(feature = "transaction-logging-undo")]
struct HomeEntry {
    id: ObjectId,
    home: crate::runtime::transaction::HomeLoc,
    before: Arc<[u8]>,
    /// The home write was started (it may be partial), so an abort must
    /// restore the home before flipping the entry.
    write_started: bool,
}

impl CommitUndo {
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
            #[cfg(feature = "transaction-logging-undo")]
            homes: None,
            #[cfg(feature = "transaction-logging-redo")]
            redo_homes: None,
            #[cfg(any(
                feature = "transaction-logging-undo",
                feature = "transaction-logging-redo"
            ))]
            lp_attempted: false,
        })
    }

    /// Undo, before the first home write: register every pre-image in the
    /// region's version store. All registrations come first, so a refusal (the
    /// held-bytes cap) happens before any home was touched and is a plain
    /// abort: the entries registered so far are removed again.
    #[cfg(feature = "transaction-logging-undo")]
    pub(super) fn register_home_pre_images(
        &mut self,
        store: &mut dyn VMStore,
        stream_id: u32,
        txid: u32,
        updates: &[crate::runtime::transaction::ObjectHomeUpdate],
    ) -> Result<()> {
        use crate::runtime::transaction::{HomeLoc, commit_record::CommitRecord};
        let state = store.store_opaque_mut().transaction_state_mut();
        let Some(home_store) = state
            .shared_region_runtime_for_publication()
            .and_then(|runtime| runtime.home_versions())
            .cloned()
        else {
            return Ok(());
        };
        state.attach_home_store_source();
        let commit = Arc::new(CommitRecord::pending());
        let mut entries: Vec<HomeEntry> = Vec::with_capacity(updates.len());
        for update in updates {
            let home = HomeLoc {
                data_record_offset: update.data_record_offset,
                logical_id: update.logical_id,
                home_version: update.home_version,
                record_len: u32::try_from(update.before.len())?,
            };
            // The one copy: the staged `Vec` stays with the undo image.
            let before: Arc<[u8]> = Arc::from(update.before.as_slice());
            if let Err(error) =
                home_store.register_pre_image(&commit, update.object_id, home, before.clone())
            {
                for entry in entries.drain(..).rev() {
                    let flipped = home_store.abort_pre_image(&commit, entry.id).is_ok();
                    debug_assert!(flipped, "pre-image registered by this commit did not abort");
                    home_store.release_collapsed_object(entry.id);
                }
                let _ = commit.abort();
                return Err(crate::format_err!("in-place home pre-image refused: {error}"));
            }
            entries.push(HomeEntry {
                id: update.object_id,
                home,
                before,
                write_started: false,
            });
        }
        self.homes = Some(HomeCommit {
            store: home_store,
            commit,
            stream_id,
            txid,
            entries,
        });
        Ok(())
    }

    #[cfg(feature = "transaction-logging-undo")]
    pub(super) fn mark_home_write_started(&mut self, index: usize) {
        if let Some(homes) = self.homes.as_mut() {
            homes.entries[index].write_started = true;
        }
    }

    #[cfg(any(
        feature = "transaction-logging-undo",
        feature = "transaction-logging-redo"
    ))]
    pub(super) fn mark_lp_attempted(&mut self) {
        self.lp_attempted = true;
    }

    /// Redo, after every image is durable and before the commit point:
    /// register each object's after-image (pending, invisible) in the region's
    /// version store. A refusal (the held-bytes cap) is a plain abort: nothing
    /// was written to any home, so the entries registered so far just go.
    #[cfg(feature = "transaction-logging-redo")]
    pub(super) fn register_home_after_images(
        &mut self,
        store: &mut dyn VMStore,
        updates: &[crate::runtime::transaction::ObjectHomeUpdate],
    ) -> Result<()> {
        use crate::runtime::transaction::{
            HomeLoc, InstallGroup, commit_record::CommitRecord,
        };
        let state = store.store_opaque_mut().transaction_state_mut();
        let Some(home_store) = state
            .shared_region_runtime_for_publication()
            .and_then(|runtime| runtime.home_versions())
            .cloned()
        else {
            return Ok(());
        };
        state.attach_home_store_source();
        let commit = Arc::new(CommitRecord::pending());
        let group = InstallGroup::new(u32::try_from(updates.len())?);
        let mut entries: Vec<ObjectId> = Vec::with_capacity(updates.len());
        for update in updates {
            let home = HomeLoc {
                data_record_offset: update.data_record_offset,
                logical_id: update.logical_id,
                home_version: update.home_version,
                record_len: u32::try_from(update.after.len())?,
            };
            let after: Arc<[u8]> = Arc::from(update.after.as_slice());
            if let Err(error) = home_store.register_after_image(
                &commit,
                update.object_id,
                home,
                after,
                Some(group.clone()),
            ) {
                for id in entries.drain(..).rev() {
                    let dropped = home_store.abort_after_image(&commit, id).is_ok();
                    debug_assert!(dropped, "after-image registered by this commit did not abort");
                    home_store.release_collapsed_object(id);
                }
                let _ = commit.abort();
                return Err(crate::format_err!("in-place home after-image refused: {error}"));
            }
            entries.push(update.object_id);
        }
        self.redo_homes = Some(RedoHomeCommit {
            store: home_store,
            commit,
            group,
            entries,
        });
        Ok(())
    }

    /// Redo, right after the commit point: stamp the commit, which makes the
    /// registered images visible to the store's readers (current readers see
    /// them through the store whether or not they are installed yet).
    #[cfg(feature = "transaction-logging-redo")]
    pub(super) fn commit_redo_homes(&mut self) -> Result<()> {
        let Some(homes) = self.redo_homes.as_ref() else {
            return Ok(());
        };
        let stamp = homes.store.next_stamp();
        homes.commit.commit(stamp)?;
        Ok(())
    }

    /// Redo, after the commit point: install every image the pins allow, each
    /// as one durable write plus flip under the store's shard lock, through
    /// this Store's own sink. With no pin every image installs right here and
    /// the chains are released; under a pin the images stay in the store,
    /// readers see them there, and a later drain installs them. Returns the
    /// commit's install group, or `None` when no object image was registered.
    #[cfg(feature = "transaction-logging-redo")]
    pub(super) fn install_redo_homes(
        &mut self,
        store: &mut dyn VMStore,
    ) -> Result<Option<Arc<crate::runtime::transaction::InstallGroup>>> {
        let Some(homes) = self.redo_homes.take() else {
            return Ok(None);
        };
        let state = store.store_opaque_mut().transaction_state_mut();
        let mut writer = |home: &crate::runtime::transaction::HomeLoc, record: &[u8]| {
            state.install_home_image(home, record)
        };
        for id in &homes.entries {
            homes
                .store
                .publish_object_with(*id, &mut writer)
                .map_err(|error| crate::format_err!("redo home install failed: {error}"))?;
            homes.store.release_collapsed_object(*id);
        }
        Ok(Some(homes.group))
    }

    /// Error before the commit point was attempted: the commit is certainly
    /// not durable and nothing was written to any home, so dropping the
    /// pending entries is the whole abort.
    #[cfg(feature = "transaction-logging-redo")]
    fn abort_redo_homes(&mut self) {
        if self.lp_attempted {
            return;
        }
        let Some(homes) = self.redo_homes.take() else {
            return;
        };
        let mut unresolved = false;
        for id in homes.entries.iter().rev() {
            if homes.store.abort_after_image(&homes.commit, *id).is_err() {
                unresolved = true;
                continue;
            }
            homes.store.release_collapsed_object(*id);
        }
        if !unresolved {
            let _ = homes.commit.abort();
        }
    }

    /// After the commit point: stamp the commit, then publish and advance the
    /// objects it wrote. With no pin the pre-images are dropped right here and
    /// the chains released, so the store holds nothing.
    #[cfg(feature = "transaction-logging-undo")]
    pub(super) fn publish_homes(&mut self) -> Result<()> {
        let Some(homes) = self.homes.take() else {
            return Ok(());
        };
        let stamp = homes.store.next_stamp();
        homes.commit.commit(stamp)?;
        for entry in &homes.entries {
            let published = homes.store.publish_object(entry.id);
            debug_assert!(published.is_ok(), "Undo publish cannot fail");
            homes.store.release_collapsed_object(entry.id);
        }
        Ok(())
    }

    /// Error before the commit point was attempted: the commit is certainly
    /// not durable, so restore every home that may have been written with the
    /// durable overwrite recovery would use, and only then flip its entry.
    /// A home that cannot be restored keeps its pending entry: the Store is
    /// quarantined next and recovery rolls it back from the undo image.
    #[cfg(feature = "transaction-logging-undo")]
    fn abort_homes(&mut self, store: &mut dyn VMStore) {
        if self.lp_attempted {
            return;
        }
        let Some(homes) = self.homes.take() else {
            return;
        };
        let mut unresolved = false;
        for entry in homes.entries.iter().rev() {
            if entry.write_started {
                let restored = store
                    .store_opaque_mut()
                    .transaction_state_mut()
                    .restore_object_home(homes.stream_id, homes.txid, &entry.home, &entry.before);
                if restored.is_err() {
                    unresolved = true;
                    continue;
                }
            }
            if homes.store.abort_pre_image(&homes.commit, entry.id).is_err() {
                unresolved = true;
                continue;
            }
            homes.store.release_collapsed_object(entry.id);
        }
        if !unresolved {
            let _ = homes.commit.abort();
        }
    }

    pub(super) fn mark_install_started(&mut self) {
        self.install_started = true;
    }

    /// Durable state this journal cannot restore was written before the
    /// commit point (Undo logging's in-place object homes). A failure before
    /// the commit point must then quarantine the Store, so recovery rolls the
    /// homes back from their undo images; it can never be a RAM-only abort.
    pub(super) fn mark_irreversible_install(&mut self) {
        self.install_started = true;
        self.has_growth = true;
    }

    pub(super) fn finish_on_error(
        #[allow(unused_mut)] mut self,
        store: &mut dyn VMStore,
        result: Result<()>,
    ) -> Result<()> {
        let Err(error) = result else {
            return Ok(());
        };
        #[cfg(feature = "transaction-logging-undo")]
        self.abort_homes(store);
        #[cfg(feature = "transaction-logging-redo")]
        self.abort_redo_homes();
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
