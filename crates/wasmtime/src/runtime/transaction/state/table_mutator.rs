//! Bounded borrowed projections for table objects. The cache owns facts only;
//! actual User admission stays live for the entire bounded mutator segment.
use super::*;
use crate::runtime::transaction::addressing::ObjectTableAddressing;
use crate::runtime::transaction::object_heap::TableBorrowedRecord;
#[cfg(feature = "transaction-mvcc")]
use crate::runtime::transaction::object_heap::TableObjectRead;
use crate::runtime::transaction::region_runtime::UserTransactionRegionPermit;

const CAPACITY: usize = 32;

#[derive(Debug)]
enum TableSelection {
    #[cfg(feature = "transaction-mvcc")]
    Historical(Arc<ObjectPayload>),
    Current {
        record: TableBorrowedRecord,
        witness: Option<u64>,
    },
}

#[derive(Debug)]
struct Entry {
    object: ObjectId,
    transaction: TransactionId,
    snapshot: u64,
    workspace_revision: u64,
    selection: TableSelection,
}

#[derive(Debug)]
pub(crate) struct TableMutatorState {
    enabled: bool,
    suppressed: bool,
    /// Set when a read witness fails (`Visibility::READ_WITNESSES`). MVCC
    /// keeps no witnesses and never backs off: `Visibility::ReadBackoff` is
    /// zero-sized there.
    backoff: <SelectedVisibility as Visibility>::ReadBackoff,
    workspace_revision: u64,
    restore_revision: u64,
    segment: Option<UserTransactionRegionPermit>,
    resume_needed: bool,
    entries: Vec<Entry>,
    next: usize,
    #[cfg(test)]
    handoffs: u64,
    #[cfg(test)]
    warm_hits: u64,
}

impl Default for TableMutatorState {
    fn default() -> Self {
        Self {
            enabled: false,
            suppressed: false,
            backoff: Default::default(),
            workspace_revision: 0,
            restore_revision: 1,
            segment: None,
            resume_needed: false,
            entries: Vec::new(),
            next: 0,
            #[cfg(test)]
            handoffs: 0,
            #[cfg(test)]
            warm_hits: 0,
        }
    }
}

impl TableMutatorState {
    fn clear(&mut self) -> bool {
        let had_segment = self.segment.is_some();
        self.entries.clear();
        self.next = 0;
        self.segment = None;
        if self.restore_revision != 0 {
            self.restore_revision = self.restore_revision.checked_add(1).unwrap_or(0);
        }
        had_segment
    }

    /// Eligibility only: rejected results never enter the original reader.
    fn back_off(&mut self) {
        self.clear();
        self.resume_needed = false;
        self.backoff.set();
    }

    fn eligible(&self) -> bool {
        if !self.enabled || self.suppressed || self.restore_revision == 0 {
            return false;
        }
        if self.backoff.is_set() {
            return false;
        }
        true
    }

    fn insert(&mut self, entry: Entry) {
        if self.entries.len() < CAPACITY {
            self.entries.push(entry);
        } else {
            self.entries[self.next] = entry;
            self.next = (self.next + 1) % CAPACITY;
        }
    }
}

/// Project a decoded historical payload. With `numeric_abi`, a plain numeric
/// value is returned in the same ABI the builtin would otherwise build from it
/// (`ObjectValueAbi::from_object_value`); references, i31 and durable
/// identities keep the value form and its live-reference conversion.
#[cfg(feature = "transaction-mvcc")]
fn project_historical(
    request: ObjectRead,
    payload: &ObjectPayload,
    numeric_abi: bool,
) -> Result<TableObjectRead> {
    let result = request.project(payload)?;
    if numeric_abi {
        if let ObjectReadResult::Value(
            value @ (ObjectValue::I32(_)
            | ObjectValue::I64(_)
            | ObjectValue::F32(_)
            | ObjectValue::F64(_)
            | ObjectValue::V128(_)),
        ) = &result
        {
            return Ok(TableObjectRead::ScalarAbi(
                crate::runtime::transaction::object_value::ObjectValueAbi::from_object_value(
                    value,
                )?,
            ));
        }
    }
    Ok(TableObjectRead::Result(result))
}

impl<K: TransactionComponents> TransactionStateG<K> {
    /// Resolve a volatile (table or process-local) handle.
    pub(crate) fn object_id_for_volatile_handle(
        &self,
        object_table: &ObjectTable,
        handle: u32,
    ) -> Result<ObjectId> {
        if let Some(object_id) = self
            .local_object_table
            .known_object_id_for_transaction_ref_handle(handle)
        {
            return Ok(object_id);
        }
        object_table.object_id_for_transaction_ref_handle(handle)
    }
}

impl TransactionStateG<BuildComponents<ObjectTableAddressing>> {
    fn table_mutator_lock(&self) -> std::sync::MutexGuard<'_, TableMutatorState> {
        self.mutator
            .lock()
            .expect("table mutator cache poisoned")
    }

    pub(crate) fn table_set_mutator_enabled(&self, enabled: bool) -> bool {
        let mut state = self.table_mutator_lock();
        let had_segment = state.clear();
        state.resume_needed = false;
        state.enabled = enabled;
        had_segment
    }

    pub(crate) fn table_suspend_mutator_segment(&self) -> Result<bool> {
        let mut state = self.table_mutator_lock();
        let had_segment = state.clear();
        state.resume_needed = had_segment;
        #[cfg(test)]
        if had_segment {
            state.handoffs += 1;
        }
        Ok(had_segment)
    }

    pub(crate) fn table_resume_mutator_segment(&self) -> Result<()> {
        let state = self.table_mutator_lock();
        let needed = state.resume_needed
            && state.eligible()
            && self.active.is_some()
            && !self.terminal_commit_active;
        drop(state);
        if needed {
            if let Some(runtime) = &self.shared_region_runtime {
                let permit = runtime.begin_user_transaction_region()?;
                if runtime.ensure_collective_source_admission(&permit)? {
                    let mut state = self.table_mutator_lock();
                    state.segment = Some(permit);
                    state.resume_needed = false;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn table_suppress_mutator(&self) {
        let mut state = self.table_mutator_lock();
        state.clear();
        state.resume_needed = false;
        state.suppressed = true;
    }

    pub(crate) fn table_invalidate_mutator(&self) {
        let mut state = self.table_mutator_lock();
        state.clear();
        state.resume_needed = false;
    }

    pub(crate) fn table_bump_mutator_workspace(&self) {
        let mut state = self.table_mutator_lock();
        state.clear();
        state.resume_needed = false;
        state.workspace_revision = state.workspace_revision.checked_add(1).unwrap_or(0);
    }

    pub(crate) fn table_reset_mutator_workspace(&self) {
        let mut state = self.table_mutator_lock();
        state.clear();
        state.resume_needed = false;
        state.workspace_revision = 0;
        state.suppressed = false;
        state.backoff = Default::default();
    }

    pub(crate) fn table_take_read_backoff(
        &mut self,
    ) -> <SelectedVisibility as Visibility>::ReadBackoff {
        core::mem::take(
            &mut self
                .mutator
                .get_mut()
                .expect("table mutator cache poisoned")
                .backoff,
        )
    }

    pub(crate) fn table_restore_read_backoff(
        &mut self,
        backoff: <SelectedVisibility as Visibility>::ReadBackoff,
    ) {
        self.mutator
            .get_mut()
            .expect("table mutator cache poisoned")
            .backoff = backoff;
    }

    #[cfg(all(test, not(feature = "transaction-mvcc")))]
    pub(crate) fn table_mutator_backed_off_for_test(&self) -> bool {
        self.table_mutator_lock().backoff.is_set()
    }

    #[cfg(test)]
    pub(crate) fn table_mutator_segment_active_for_test(&self) -> bool {
        self.table_mutator_lock().segment.is_some()
    }

    #[cfg(test)]
    pub(crate) fn table_mutator_handoffs_for_test(&self) -> u64 {
        self.table_mutator_lock().handoffs
    }

    #[cfg(test)]
    pub(crate) fn table_mutator_warm_hits_for_test(&self) -> u64 {
        self.table_mutator_lock().warm_hits
    }

}

/// The object table's reads through the bounded record cache of its mutator,
/// and its `ObjectAccessAddressing` hooks. Declared for object-table builds,
/// where `ObjectTableAddressing` is `SelectedAddressing`.
#[cfg(not(feature = "transaction-address-offset"))]
mod object_access {
    use super::*;
    use crate::runtime::transaction::ObjectFieldRead;
    use crate::runtime::transaction::addressing::TableRef;
    use crate::runtime::transaction::object_heap::TableObjectRead;

    impl TransactionState {
        /// Scalar field/element read for the table builtins. Staged and
        /// transaction-local values keep priority; only the bounded table cache's
        /// selected record or historical payload may answer with a validated
        /// numeric ABI, and every other outcome is the ordinary value read.
        pub(crate) fn read_object_scalar_abi_or_value(
            &mut self,
            object_table: &mut ObjectTable,
            object_id: ObjectId,
            request: ObjectRead,
        ) -> Result<TableObjectRead> {
            if let Some(record) = self.staged_objects.get(&object_id) {
                return Ok(TableObjectRead::Result(request.project(record.payload())?));
            }
            if self.local_object_table.contains(object_id) {
                return Ok(TableObjectRead::Result(
                    request.project(
                        &self
                            .local_object_table
                            .slot(object_id)
                            .context("transaction-local object is not live")?
                            .payload,
                    )?,
                ));
            }
            if let Some(value) = self.read_table_object_request(object_table, object_id, request, true)?
            {
                return Ok(value);
            }
            Ok(TableObjectRead::Result(self.read_canonical_object_request(
                object_table,
                object_id,
                request,
            )?))
        }

        /// Called after staged and transaction-local priority. A miss leaves the
        /// original refresh, permission and visibility path as strict fallback.
        pub(crate) fn read_table_object_request(
            &mut self,
            objects: &mut ObjectTable,
            object: ObjectId,
            request: ObjectRead,
            numeric_abi: bool,
        ) -> Result<Option<TableObjectRead>> {
            crate::runtime::transaction::read_cost_event!(TableRequest);
            if matches!(request, ObjectRead::Payload) {
                return Ok(None);
            }
            if !self
                .mutator
                .get_mut()
                .expect("table mutator cache poisoned")
                .eligible()
            {
                return Ok(None);
            }
            if self.terminal_commit_active {
                return Ok(None);
            }
            let Some(transaction) = self.active else {
                return Ok(None);
            };
            let Some(snapshot) = self
                .visibility_snapshot
                .as_ref()
                .map(SelectedVisibility::snapshot_timestamp)
            else {
                return Ok(None);
            };
            let granule = GranuleId::Object { object_id: object };
            if !self.owns_granule_read(granule) {
                return Ok(None);
            }
            if MULTIVERSION {
                self.validate_active_read(granule, 0)?;
            } else {
                self.ensure_active()?;
            }
            let Some(runtime) = self.shared_region_runtime.as_ref() else {
                return Ok(None);
            };
            {
                let state = self
                    .mutator
                    .get_mut()
                    .expect("table mutator cache poisoned");
                if let Some(permit) = state.segment.as_ref() {
                    if let Err(error) = runtime.validate_user_admission_fast(permit) {
                        state.clear();
                        return Err(error);
                    }
                    if let Some(entry) = state.entries.iter().find(|entry| {
                        entry.object == object
                            && entry.transaction == transaction
                            && entry.snapshot == snapshot
                            && entry.workspace_revision == state.workspace_revision
                    }) {
                        let result = match &entry.selection {
                            #[cfg(feature = "transaction-mvcc")]
                            TableSelection::Historical(payload) => {
                                crate::runtime::transaction::read_cost_event!(TableHitHistorical);
                                project_historical(request, payload, numeric_abi)?
                            }
                            TableSelection::Current { record, witness } => {
                                crate::runtime::transaction::read_cost_event!(TableHitCurrent);
                                if READ_WITNESSES
                                    && !witness.is_some_and(|w| runtime.validate_object_read_witness(w))
                                {
                                    state.back_off();
                                    return Ok(None);
                                }
                                // SAFETY: the cold path selected a committed immutable
                                // installed body with authenticated source identity.
                                // This exact User permit is alive and validated above.
                                let result = unsafe { record.read(request, numeric_abi)? };
                                if READ_WITNESSES
                                    && !witness.is_some_and(|w| runtime.validate_object_read_witness(w))
                                {
                                    state.back_off();
                                    return Ok(None);
                                }
                                result
                            }
                        };
                        #[cfg(test)]
                        {
                            state.warm_hits += 1;
                        }
                        return Ok(Some(result));
                    }
                }
            }

            crate::runtime::transaction::read_cost_event!(TableMiss);
            // Cold selection. Start real User admission before inspecting a source;
            // refuse all outstanding retirement/quarantine intents.
            let permit = runtime.begin_user_transaction_region()?;
            if !runtime.ensure_collective_source_admission(&permit)? {
                return Ok(None);
            }
            objects.refresh_persistent_object_from_shared_directory(object)?;
            if objects.live_slot(object).ok().map(|slot| slot.persistent) != Some(true) {
                return Ok(None);
            }
            let version = self.current_object_version_for_granule(granule, objects)?;
            self.validate_active_read(granule, version)?;
            let witness = if READ_WITNESSES {
                runtime.capture_object_read_witness(transaction, granule, version)?
            } else {
                None
            };

            // MVCC reads of in-place homes (R3): a later commit may overwrite the
            // home in place under a cached borrow, and MVCC reads keep no read
            // witness. The version visible at this snapshot never changes, so the
            // selection copies it instead (one decode per object and transaction).
            #[cfg(feature = "transaction-mvcc")]
            let selected = if crate::runtime::transaction::version_store::SNAPSHOT_PINS_VERSION_STORE {
                match self
                    .selected_visibility
                    .as_ref()
                    .context("active visibility missing")?
                    .select_object_for_table(snapshot, object, || {
                        objects.refresh_persistent_object_from_shared_directory(object)?;
                        objects.current_payload_snapshot(object)
                    })? {
                    mvcc::TableObjectSelection::Version(payload) => TableSelection::Historical(payload),
                    mvcc::TableObjectSelection::Missing => {
                        bail!("object is not visible at transaction snapshot: {object:?}")
                    }
                    mvcc::TableObjectSelection::Current(Some(payload)) => {
                        let _ = witness;
                        TableSelection::Historical(Arc::new(payload))
                    }
                    mvcc::TableObjectSelection::Current(None) => return Ok(None),
                }
            } else {
                match self
                    .selected_visibility
                    .as_ref()
                    .context("active visibility missing")?
                    .select_object_for_table(snapshot, object, || {
                        objects.refresh_persistent_object_from_shared_directory(object)?;
                        objects.borrow_current_table_record(object)
                    })? {
                    mvcc::TableObjectSelection::Version(payload) => TableSelection::Historical(payload),
                    mvcc::TableObjectSelection::Missing => {
                        bail!("object is not visible at transaction snapshot: {object:?}")
                    }
                    mvcc::TableObjectSelection::Current(Some(record)) => {
                        TableSelection::Current { record, witness }
                    }
                    mvcc::TableObjectSelection::Current(None) => return Ok(None),
                }
            };
            #[cfg(not(feature = "transaction-mvcc"))]
            let selected = {
                let Some(witness) = witness else {
                    self.mutator
                        .get_mut()
                        .expect("table mutator cache poisoned")
                        .back_off();
                    return Ok(None);
                };
                if !runtime.validate_object_read_witness(witness) {
                    self.mutator
                        .get_mut()
                        .expect("table mutator cache poisoned")
                        .back_off();
                    return Ok(None);
                }
                // The semantic epoch must enclose the refresh that binds this
                // physical record. An earlier refresh may have preceded a commit.
                objects.refresh_persistent_object_from_shared_directory(object)?;
                if !runtime.validate_object_read_witness(witness) {
                    self.mutator
                        .get_mut()
                        .expect("table mutator cache poisoned")
                        .back_off();
                    return Ok(None);
                }
                let Some(record) = objects.borrow_current_table_record(object)? else {
                    return Ok(None);
                };
                if !runtime.validate_object_read_witness(witness) {
                    self.mutator
                        .get_mut()
                        .expect("table mutator cache poisoned")
                        .back_off();
                    return Ok(None);
                }
                TableSelection::Current {
                    record,
                    witness: Some(witness),
                }
            };
            if let TableSelection::Current { record, .. } = &selected {
                runtime
                    .storage_execution_owner()?
                    .validate(record.backing_key())?;
            }
            let result = match &selected {
                #[cfg(feature = "transaction-mvcc")]
                TableSelection::Historical(payload) => {
                    project_historical(request, payload, numeric_abi)?
                }
                TableSelection::Current { record, .. } => {
                    // SAFETY: the concrete source/owner and immutable installed
                    // payload were authenticated above under this live User permit.
                    unsafe { record.read(request, numeric_abi)? }
                }
            };
            if READ_WITNESSES && !witness.is_some_and(|w| runtime.validate_object_read_witness(w)) {
                self.mutator
                    .get_mut()
                    .expect("table mutator cache poisoned")
                    .back_off();
                return Ok(None);
            }
            let state = self
                .mutator
                .get_mut()
                .expect("table mutator cache poisoned");
            state.segment.get_or_insert(permit);
            let workspace_revision = state.workspace_revision;
            state.insert(Entry {
                object,
                transaction,
                snapshot,
                workspace_revision,
                selection: selected,
            });
            Ok(Some(result))
        }
    }

    // The reading hooks are not `#[inline]`: rustc keeps every trait-impl
    // method reachable, so an inlinable body would export the record-cache
    // reads it calls (`read_object_scalar_abi_or_value`,
    // `read_table_object_request`, ...). Exported, they are called through
    // the GOT, lose interprocedural optimisation and reshuffle the release
    // codegen units of the whole transaction runtime. Out of line, they stay
    // internal. Only the empty write hook stays inline.
    impl ObjectAccessAddressing for ObjectTableAddressing {
        /// No-op: writes are staged by identity, so there is no physical
        /// source to copy into the workspace.
        #[inline(always)]
        fn prepare_write_source(
            _state: &mut TransactionStateG<Self::Components>,
            _objects: &mut ObjectTable,
            _raw: TableRef,
        ) -> Result<()> {
            Ok(())
        }
        /// Resolves the handle to its identity, then
        /// `read_object_scalar_abi_or_value`: staged, then transaction-local,
        /// then the record cache (which may answer a numeric slot in the
        /// builtin's ABI), then the canonical read.
        fn read_field(
            state: &mut TransactionStateG<Self::Components>,
            objects: &mut ObjectTable,
            raw: TableRef,
            read: ObjectRead,
        ) -> Result<ObjectFieldRead> {
            let object = state.object_id_for_transaction_ref_handle(objects, raw.bits())?;
            match state.read_object_scalar_abi_or_value(objects, object, read)? {
                TableObjectRead::ScalarAbi(abi) => Ok(ObjectFieldRead::Abi(abi)),
                TableObjectRead::Result(result) => Ok(ObjectFieldRead::Value(result.into_value()?)),
            }
        }
        fn read_array_len(
            state: &mut TransactionStateG<Self::Components>,
            objects: &mut ObjectTable,
            raw: TableRef,
        ) -> Result<usize> {
            let object = state.object_id_for_transaction_ref_handle(objects, raw.bits())?;
            state.read_array_len(objects, object)
        }
        /// Ignores the `dst` word (the builtin already resolved it to
        /// `dst_object`), resolves `src` and copies by identity.
        fn copy_array_range(
            state: &mut TransactionStateG<Self::Components>,
            objects: &mut ObjectTable,
            _dst: TableRef,
            dst_object: ObjectId,
            dst_index: usize,
            src: TableRef,
            src_index: usize,
            len: usize,
        ) -> Result<()> {
            let src_object = state.object_id_for_transaction_ref_handle(objects, src.bits())?;
            state.copy_array_range(objects, dst_object, dst_index, src_object, src_index, len)
        }
        /// The record cache's answer in value form (`numeric_abi` false). A
        /// cache miss selects and borrows the visible record itself and
        /// inserts it (round-robin replacement past 32 entries). `None` for a
        /// payload request, an ineligible mutator, a terminal commit, a
        /// missing read permission or a failed read witness (which also backs
        /// the mutator off).
        fn read_cached_object(
            state: &mut TransactionStateG<Self::Components>,
            objects: &mut ObjectTable,
            object: ObjectId,
            request: ObjectRead,
        ) -> Result<Option<ObjectReadResult>> {
            match state.read_table_object_request(objects, object, request, false)? {
                Some(value) => value.into_result().map(Some),
                None => Ok(None),
            }
        }
        /// Always `None`: the MVCC domains hold the object table's history.
        #[inline(always)]
        fn read_durable_object(
            _state: &mut TransactionStateG<Self::Components>,
            _objects: &mut ObjectTable,
            _object: ObjectId,
            _request: ObjectRead,
        ) -> Result<Option<ObjectReadResult>> {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_restore_revision_remains_disabled() {
        let mut state = TableMutatorState::default();
        state.restore_revision = u64::MAX;
        state.clear();
        assert_eq!(state.restore_revision, 0);
        state.clear();
        assert_eq!(state.restore_revision, 0);
    }

    #[test]
    fn suppression_survives_enable_until_workspace_reset() {
        let state = TransactionStateG::<BuildComponents<ObjectTableAddressing>>::default();
        state.table_suppress_mutator();
        state.table_set_mutator_enabled(true);
        assert!(state.table_mutator_lock().suppressed);
        state.table_reset_mutator_workspace();
        assert!(!state.table_mutator_lock().suppressed);
    }
}
