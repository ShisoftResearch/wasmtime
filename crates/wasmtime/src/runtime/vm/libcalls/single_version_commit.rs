//! The single-version commit driver (`CommitDriver` for the single-version
//! visibility), and its rollback journal: abortable RAM installs are rolled
//! back before single-version ownership is released. Durable object bodies are
//! append-only and are not installed before the LP.
use super::*;
use crate::runtime::transaction::PendingCommitLogEntry;
use commit_sequence::CommitSequence;

mod commit_sequence;
use crate::runtime::transaction::{ObjectId, ObjectPayload};

/// Measurement-only commit step boundary (logging cost model,
/// `transaction/cost_probe.rs`): compiled into test builds only.
macro_rules! step {
    ($name:literal) => {
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::mark($name);
    };
}

/// The single-version commit driver: `CommitDriver` for
/// `SingleVersionVisibility`, compiled only without `transaction-mvcc` (the
/// default). One call runs the whole commit, so a commit never outlives its
/// call and `terminal_commit_pending` keeps its default `false`; the MVCC
/// driver (`mvcc_commit.rs`) is the other implementation.
impl CommitDriver for SelectedVisibility {
    /// Runs `transaction_commit_single_version_impl`: promote persistent
    /// references, prepare with the addressing's commit admission, take the
    /// region's user-transaction permit (shared region only) and the
    /// certification permit (only when `SINGLE_VERSION_CERTIFICATION`: every
    /// policy but strict 2PL), capture the rollback journal, validate every
    /// read and written granule with the policy, then stage and install in
    /// RAM and reach the commit point through the logging scheme's
    /// `CommitSequence` hooks. An error before the commit point rolls the RAM
    /// installs back and aborts the transaction.
    fn commit(store: &mut dyn VMStore, instance: InstanceId) -> Result<()> {
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::begin();
        let result = transaction_commit_single_version_impl(store, instance);
        #[cfg(test)]
        crate::runtime::transaction::cost_probe::end("sv.epilogue");
        result
    }
}

/// The commit's rollback journal: the RAM state its install overwrites, and
/// the logging scheme's in-place home state (`CommitSequence::HomeCommit`).
struct CommitRollback<S: CommitSequence = SelectedLoggingScheme> {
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
        // The scheme's homes are undone here only while the commit is
        // certainly not durable. The publication's phase is the authority:
        // it leaves `Prepared`/`EffectsStarted` only when the durable commit
        // operation is entered, after every fallible step that precedes it.
        let state = store.store_opaque().transaction_state();
        let commit_point_attempted =
            state.publication_requires_recovery() || state.publication_commit_acknowledged();
        if !commit_point_attempted {
            S::abort_homes(store, &mut self.homes);
        }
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

fn transaction_commit_single_version_impl(
    store: &mut dyn VMStore,
    instance: InstanceId,
) -> Result<()> {
    preserve_transaction_commit_references(store)?;
    {
        let store = store.store_opaque_mut();
        let (engine, gc_store, durable_refs, state, object_table) =
            store.transaction_promotion_context_mut();
        let mut adapter =
            StoreBackedOrdinaryGcPromotionAdapter::new(engine, gc_store, durable_refs);
        state
            .promote_persistent_references_before_commit_with_adapter(object_table, &mut adapter)?;
        state.finalize_transaction_local_objects_after_promotion(object_table)?;
    }
    validate_staged_extern_leaves(store, instance)?;
    step!("sv.promote");

    let (prepared_commit, commit_admission) = prepare_commit_with_admission(store)?;
    step!("sv.admission");

    if !store
        .store_opaque()
        .transaction_state()
        .can_commit_without_publication()?
    {
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .ensure_publication_allocator_initialized()?;
    }

    let _user_transaction_region_permit = {
        let state = store.store_opaque_mut().transaction_state_mut();
        if let Some(runtime) = state.shared_region_runtime_for_publication() {
            Some(runtime.begin_user_transaction_region()?)
        } else {
            None
        }
    };

    let _certification = store
        .store_opaque_mut()
        .transaction_state_mut()
        .acquire_single_version_certification()?;

    step!("sv.permits");
    let mut rollback = CommitRollback::capture(store, instance)?;
    step!("sv.rollback_capture");
    let result = transaction_commit_single_version_certified(
        store,
        instance,
        &mut rollback,
        &prepared_commit,
    );
    step!("sv.gc_observe");
    let result = rollback.finish_on_error(store, result);
    let cleanup = abort_active_transaction_on_error(store, &result);
    SelectedCommitStaging::retain_quarantined_admission(
        store.store_opaque_mut().transaction_state_mut(),
        commit_admission,
    );
    combine_operation_and_cleanup_results(
        result,
        cleanup,
        "failed to abort single-version transaction after certified commit failure",
    )
}

fn transaction_commit_single_version_certified(
    store: &mut dyn VMStore,
    instance: InstanceId,
    rollback: &mut CommitRollback,
    prepared_commit: &<SelectedCommitStaging as CommitStaging>::Prepared,
) -> Result<()> {
    {
        let opaque = store.store_opaque_mut();
        let (state, objects) = opaque.transaction_state_and_object_table_mut();
        SelectedCommitStaging::validate_pending_commit(prepared_commit, state, objects)?;
    }
    let (records, read_granules, write_granules) = {
        let state = store.store_opaque_mut().transaction_state_mut();
        (
            state.staged_records()?,
            state.active_read_granules()?,
            state.active_write_granules()?,
        )
    };

    for granule in read_granules {
        let current_version = current_granule_version(store, instance, granule)?;
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .validate_active_read(granule, current_version)?;
    }
    for granule in write_granules {
        let current_version = current_granule_version(store, instance, granule)?;
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .validate_active_write(granule, current_version)?;
    }

    if store
        .store_opaque()
        .transaction_state()
        .can_commit_without_publication()?
    {
        let (state, objects) = store
            .store_opaque_mut()
            .transaction_state_and_object_table_mut();
        state.begin_terminal_commit_with_object_cleanup(objects)?;
        return state.complete_commit();
    }

    step!("sv.validate");
    let (stream_id, txid) = store
        .store_opaque_mut()
        .transaction_state_mut()
        .durable_publication_ids()?;
    step!("sv.publication_ids");

    {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        state.begin_terminal_commit_with_object_cleanup(object_table)?;
    }

    rollback.mark_install_started();
    for record in &records {
        if matches!(record, StagedRecord::MemorySize { .. }) {
            apply_staged_transaction_record(store, instance, record)?;
        }
    }
    step!("sv.begin_terminal");
    let (mut final_marker, redo_installs) =
        commit_staged_tmemory_records(store, instance, &records, stream_id, txid)?;
    step!("sv.tmemory_images_and_homes");

    for record in &records {
        if !matches!(record, StagedRecord::MemorySize { .. }) {
            apply_staged_transaction_record(store, instance, record)?;
        }
    }

    step!("sv.apply_records");
    let mut home_updates = Vec::new();
    let (durable_publications, root_delta, mut persistent_gc_delta) = {
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        let mut object_publications = Vec::new();
        <SelectedLoggingScheme as LoggingScheme>::stage_object_payloads(
            state,
            object_table,
            &mut object_publications,
            &mut home_updates,
        )?;
        let root_delta = state.staged_persistent_root_delta(&*object_table)?;
        SelectedCommitStaging::validate_commit(
            &prepared_commit,
            state,
            &object_publications,
            &root_delta,
        )?;
        let root_publications = state.persistent_root_publications(&root_delta)?;
        let tmemory_size_publications = state.tmemory_size_publications()?;
        let persistent_gc_delta =
            state.persistent_gc_commit_delta(&*object_table, &object_publications)?;
        object_publications.extend(root_publications);
        object_publications.extend(tmemory_size_publications);
        (object_publications, root_delta, persistent_gc_delta)
    };
    // In-place reference changes produce no publication, so they must
    // invalidate the reachability cache explicitly.
    persistent_gc_delta.invalidates_reachable_cache |= !home_updates.is_empty();
    step!("sv.stage_objects");
    let mut durable_publication_markers = Vec::new();
    if !durable_publications.is_empty() {
        durable_publication_markers = {
            let store = store.store_opaque_mut();
            let (state, object_table) = store.transaction_state_and_object_table_mut();
            state.publish_object_publications_before_commit_with_markers(
                stream_id,
                txid,
                &*object_table,
                &durable_publications,
            )?
        };
        final_marker = durable_publication_markers.last().copied().or(final_marker);
    }
    step!("sv.publish_records");
    if !home_updates.is_empty() {
        // The home after-images in the addressing's durable encoding, now that
        // the records this commit publishes (promotions) have their words.
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        <SelectedAddressing as crate::runtime::transaction::addressing::HomeAddressing>::finalize_home_updates(
            state,
            object_table,
            &durable_publications,
            &durable_publication_markers,
            &mut home_updates,
        )?;
    }
    step!("sv.finalize_homes");
    // Undo/Redo logging: committed objects change in place. Their images are
    // logged after the publications of new objects, so the last one carries
    // the commit point. Undo then overwrites the homes before the commit
    // point; Redo overwrites them after it. All images are logged together
    // (one fence for their bodies, one for their entries).
    if !home_updates.is_empty() {
        let markers = store
            .store_opaque_mut()
            .transaction_state_mut()
            .publish_object_images_before_commit(
                stream_id,
                txid,
                &home_updates.iter().collect::<Vec<_>>(),
            )?;
        final_marker = markers.last().copied().or(final_marker);
    }
    step!("sv.object_images");
    <SelectedLoggingScheme as CommitSequence>::install_homes_before_commit(
        store,
        stream_id,
        txid,
        &home_updates,
        rollback,
    )?;
    step!("sv.install_homes_before_lp");
    let mut lp_published = false;
    if let Some(marker) = final_marker {
        #[cfg(test)]
        if let Some(gate) = store
            .store_opaque_mut()
            .transaction_state_mut()
            .take_pause_next_commit_before_lp_for_test()
        {
            gate.wait()?;
        }
        if store
            .store_opaque_mut()
            .transaction_state_mut()
            .take_fail_next_commit_before_lp_for_test()
        {
            bail!("transaction test failure before commit LP");
        }
        crash_before_commit_lp_for_test();
        step!("sv.before_lp");
        publish_transaction_commit_authority(
            store,
            stream_id,
            txid,
            marker,
            &durable_publications,
            &durable_publication_markers,
            &prepared_commit,
        )?;
        step!("sv.commit_point_rest");
        lp_published = true;
        // Stamp the commit in the version store (Undo also drops the
        // pre-images no pin needs; Redo's images become visible).
        <SelectedLoggingScheme as CommitSequence>::at_commit_point(&mut rollback.homes)?;
        crash_after_commit_lp_for_test();
        step!("sv.at_commit_point");
    }

    // Redo linear memory installs only after the commit point. Without a
    // commit point nothing was logged, so there is nothing to install.
    if lp_published {
        if let Err(error) = <SelectedLoggingScheme as CommitSequence>::finish_after_commit(
            store,
            stream_id,
            txid,
            redo_installs,
            &home_updates,
            &mut rollback.homes,
        ) {
            let quarantine = store
                .store_opaque_mut()
                .transaction_state_mut()
                .quarantine_active_publication_for_recovery();
            return combine_operation_and_cleanup_results(
                Err(error.context(
                    "transaction committed durably; redo installation requires recovery",
                )),
                quarantine,
                "failed to quarantine committed redo installation",
            );
        }
    } else {
        ensure!(
            redo_installs.0.is_empty() && home_updates.is_empty(),
            "object or memory images were logged without a commit point"
        );
    }
    step!("sv.finish_after_commit");
    for update in &home_updates {
        store
            .store_opaque_mut()
            .transaction_object_table_mut()
            .note_home_updated(update.object_id)?;
    }
    step!("sv.note_home_updated");

    let object_install_result = (|| -> Result<()> {
        #[cfg(test)]
        if lp_published
            && store
                .store_opaque_mut()
                .transaction_state_mut()
                .take_single_version_post_lp_fault_for_test(false)
        {
            bail!("injected single-version post-LP object installation failure");
        }
        if durable_publication_markers.is_empty() {
            return Ok(());
        }
        let store = store.store_opaque_mut();
        let (state, object_table) = store.transaction_state_and_object_table_mut();
        state
            .install_committed_mapped_object_publications(
                object_table,
                &durable_publications,
                &durable_publication_markers,
            )
            .map(|_| ())
    })();
    if let Err(error) = object_install_result {
        if lp_published {
            let quarantine = store
                .store_opaque_mut()
                .transaction_state_mut()
                .quarantine_active_publication_for_recovery();
            return combine_operation_and_cleanup_results(
                Err(error.context(
                    "transaction committed durably; object installation requires recovery",
                )),
                quarantine,
                "failed to quarantine committed object installation",
            );
        }
        return Err(error);
    }
    step!("sv.object_install");
    store
        .store_opaque_mut()
        .transaction_state_mut()
        .complete_commit_with_persistent_root_delta(root_delta)?;
    step!("sv.complete");

    let store = store.store_opaque_mut();
    let (state, object_table) = store.transaction_state_and_object_table_mut();
    // The transaction is already committed at this point. Persistent GC
    // observation is opportunistic runtime maintenance and must not turn a
    // completed commit into an apparent failure.
    let _ = state.observe_persistent_gc_commit_delta_after_commit_best_effort(
        object_table,
        &persistent_gc_delta,
    );
    Ok(())
}

/// Linear-memory homes a Redo commit installs after its commit point.
#[derive(Default)]
#[must_use = "redo images must be installed after the commit point"]
struct RedoTMemoryInstalls(Vec<(InstanceId, TMemoryIndex, Vec<(u64, Vec<u8>)>)>);

/// Log every staged linear-memory granule before the commit point.
///
/// Undo (also Zero's linear memory): before-images, then the homes are written
/// in place before the commit point. Redo: after-images only; the homes are
/// returned for `CommitSequence::finish_after_commit`. Volatile memories
/// need no log and are written directly in either case.
fn commit_staged_tmemory_records(
    store: &mut dyn VMStore,
    instance: InstanceId,
    records: &[StagedRecord],
    stream_id: u32,
    txid: u32,
) -> Result<(Option<PendingCommitLogEntry>, RedoTMemoryInstalls)> {
    let participants = collect_tmemory_participants(instance, records);
    if participants.is_empty() {
        return Ok((None, RedoTMemoryInstalls::default()));
    }
    let redo = <SelectedLoggingScheme as LoggingScheme>::HOMES_AFTER_COMMIT;

    let mut persistent_images = Vec::new();
    let mut durable = alloc::collections::BTreeSet::new();
    for (participant, staged) in &participants {
        let memory_index = TMemoryIndex::from_u32(participant.memory_index);
        let backend = {
            let instance_ref = store.instance_mut(participant.owner);
            let instance_ref = instance_ref.as_ref();
            let Some(tmemory) = instance_ref.get_tmemory(memory_index) else {
                bail!("transactional memory operation targeted non-transactional memory");
            };
            tmemory.backend()
        };

        if backend == TMemoryBackend::VMemory {
            continue;
        }
        durable.insert(*participant);

        let instance_ref = store.instance_mut(participant.owner);
        let instance_ref = instance_ref.as_ref();
        let Some(tmemory) = instance_ref.get_tmemory(memory_index) else {
            bail!("transactional memory operation targeted non-transactional memory");
        };
        for (granule_index, bytes) in staged {
            let owner = participant.owner_instance_key.map(InstanceId::as_u32);
            persistent_images.push(<SelectedLoggingScheme as LoggingScheme>::prepare_tmemory_image(
                tmemory,
                owner,
                participant.memory_index,
                *granule_index,
                bytes,
            )?);
        }
    }

    // Every image together: one fence for the bodies, one for the entries.
    let final_marker = if persistent_images.is_empty() {
        None
    } else {
        let state = store.store_opaque_mut().transaction_state_mut();
        <SelectedLoggingScheme as LoggingScheme>::publish_tmemory_images(
            state,
            stream_id,
            txid,
            &persistent_images,
        )?
        .last()
        .copied()
    };

    let mut installs = RedoTMemoryInstalls::default();
    for (participant, staged) in &participants {
        let memory_index = TMemoryIndex::from_u32(participant.memory_index);
        if redo && durable.contains(participant) {
            installs
                .0
                .push((participant.owner, memory_index, staged.clone()));
            continue;
        }
        {
            let mut instance_ref = store.instance_mut(participant.owner);
            let Some(tmemory) = instance_ref.as_mut().get_tmemory_mut(memory_index) else {
                bail!("transactional memory operation targeted non-transactional memory");
            };
            tmemory.commit_staged_tmemory_granules_direct(staged)?;
        }
    }

    for participant in participants.keys() {
        store
            .store_opaque_mut()
            .transaction_state_mut()
            .remove_staged_tmemory_granules_owned(
                participant.owner_instance_key,
                participant.memory_index,
            )?;
    }

    Ok((final_marker, installs))
}

fn apply_staged_transaction_record(
    store: &mut dyn VMStore,
    instance: InstanceId,
    record: &StagedRecord,
) -> Result<()> {
    match record {
        StagedRecord::MemoryGranule {
            owner_instance,
            memory_index,
            ..
        } => {
            let owner = owner_instance.unwrap_or(instance);
            let memory_index = TMemoryIndex::from_u32(*memory_index);
            let staged = {
                let state = store.store_opaque_mut().transaction_state_mut();
                state.staged_tmemory_granules_owned(Some(owner), memory_index.as_u32())?
            };
            if staged.is_empty() {
                return Ok(());
            }

            {
                let mut instance_ref = store.instance_mut(owner);
                let Some(tmemory) = instance_ref.as_mut().get_tmemory_mut(memory_index) else {
                    bail!("transactional memory operation targeted non-transactional memory");
                };
                let staged = staged
                    .iter()
                    .map(|(_, granule_index, bytes)| {
                        Ok((
                            u64::try_from(*granule_index)
                                .context("tmemory granule index does not fit durable log")?,
                            bytes.clone(),
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?;
                tmemory.commit_staged_tmemory_granules_direct(&staged)?;
            }

            store
                .store_opaque_mut()
                .transaction_state_mut()
                .remove_staged_tmemory_granules_owned(Some(owner), memory_index.as_u32())?;
        }
        StagedRecord::Global {
            owner_instance,
            global_index,
            value,
        } => {
            let owner = owner_instance.unwrap_or(instance);
            let global_index = TGlobalIndex::from_u32(*global_index);
            let (_, _, wasm_ty) = transaction_global(store, owner, global_index.as_u32())?;
            let mut global = global_definition_ptr(store, owner, global_index)?;
            let global = unsafe { global.as_mut() };
            write_transaction_global_snapshot(store.store_opaque_mut(), global, wasm_ty, *value)?;
        }
        StagedRecord::MemorySize {
            owner_instance,
            memory_index,
            new_pages,
        } => {
            let owner = owner_instance.unwrap_or(instance);
            grow_tmemory_to_pages(store, owner, *memory_index, *new_pages)?;
        }
        StagedRecord::TableSize {
            owner_instance,
            table_index,
            new_elements,
        } => {
            let owner = owner_instance.unwrap_or(instance);
            grow_defined_table_to(store, owner, *table_index, *new_elements)?;
        }
        StagedRecord::TableElement {
            owner_instance,
            table_index,
            element_index,
            value,
        } => {
            let owner = owner_instance.unwrap_or(instance);
            write_table_element_snapshot(store, owner, *table_index, *element_index, *value)?;
        }
    }
    Ok(())
}
