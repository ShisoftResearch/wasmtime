//! Physical reads and mutable workspace roots for the direct reference ABI.
use super::*;
use crate::runtime::transaction::direct_address::DirectRef;
use crate::runtime::transaction::object_value::{
    OBJECT_VALUE_ABI_LIVE_REF_KIND_I31, OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT,
    OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED, OBJECT_VALUE_ABI_TAG_REF, ObjectValueAbi,
};
use crate::runtime::transaction::persist::direct_address::{
    DirectObjectReadResult, DirectObjectValue, DirectSourceAdmission,
};

/// Immutable classification after promotion/root discovery and before effects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DirectCommitMode {
    Volatile,
    NativeNoMove,
    NativeGraph,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PreparedDirectCommit {
    mode: DirectCommitMode,
    backend: u64,
    transaction: TransactionId,
}

impl PreparedDirectCommit {
    pub(crate) fn publishes_native_graph(&self) -> bool {
        self.mode == DirectCommitMode::NativeGraph
    }

    pub(crate) fn acquire(
        &self,
        state: &TransactionState,
        runtime: &TransactionRegionRuntime,
    ) -> Result<Option<region_runtime::DirectReferenceRelocationGuard>> {
        self.validate_backend(state)?;
        if self.mode == DirectCommitMode::NativeGraph {
            Ok(Some(runtime.begin_direct_reference_relocation()?))
        } else {
            Ok(None)
        }
    }

    fn validate_backend(&self, state: &TransactionState) -> Result<()> {
        ensure!(
            state.active_transaction() == Some(self.transaction),
            "prepared direct commit transaction changed"
        );
        ensure!(
            state.durable_log.publication_plan_identity() == self.backend,
            "prepared direct commit backend changed"
        );
        ensure!(
            state.durable_log.is_volatile() == (self.mode == DirectCommitMode::Volatile),
            "prepared direct commit capability changed"
        );
        Ok(())
    }

    pub(crate) fn validate_pending(
        &self,
        state: &TransactionState,
        objects: &ObjectTable,
    ) -> Result<()> {
        self.validate_backend(state)?;
        if self.mode == DirectCommitMode::NativeNoMove {
            ensure!(
                state.direct_commit_has_no_graph_work(objects)?,
                "no-move commit gained pending graph work"
            );
        }
        Ok(())
    }

    pub(crate) fn validate(
        &self,
        state: &TransactionState,
        publications: &[persist::PendingPublication],
        roots: &PersistentRootDelta,
    ) -> Result<()> {
        self.validate_backend(state)?;
        if self.mode == DirectCommitMode::NativeNoMove {
            ensure!(
                roots.roots.is_empty()
                    && !publications
                        .iter()
                        .any(|publication| persist::direct_graph::is_object(publication)
                            || publication.kind
                                == crate::runtime::vm::PackedGranuleDomain::TGlobal as u16
                            || publication.kind
                                == crate::runtime::vm::PackedGranuleDomain::TTable as u16),
                "no-move commit acquired graph work after preparation"
            );
        }
        if self.mode == DirectCommitMode::NativeGraph {
            state
                .shared_region_runtime
                .as_ref()
                .context("native graph requires shared runtime")?
                .ensure_direct_reference_relocation_admitted()?;
        }
        Ok(())
    }
}

impl TransactionState {
    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn retained_extern_bridges(
        &self,
        owner: crate::store::StoreId,
    ) -> Result<Option<BTreeSet<u32>>> {
        self.visibility_for_new_workspace()
            .runtime()
            .owned_extern_bridges(owner)
    }

    #[cfg(all(test, feature = "transaction-mvcc"))]
    pub(crate) fn retained_terminal_stream_for_test(&self) -> Option<u32> {
        self.mvcc_terminal_commit
            .as_ref()
            .map(|terminal| terminal.stream_id)
    }

    fn direct_commit_has_no_graph_work(&self, objects: &ObjectTable) -> Result<bool> {
        // Finalization records every retained local in staged_objects, clears
        // local/escaped state, and the draft builders visit staged_objects only.
        // A second finalization is inert when all three are empty.
        Ok(self.staged_objects.is_empty()
            && self.local_object_table.slots.is_empty()
            && self.escaped_objects.is_empty()
            && self.staged_persistent_root_delta(objects)?.roots.is_empty())
    }

    pub(crate) fn retain_quarantined_direct_commit_admission(
        &mut self,
        admission: Option<region_runtime::DirectReferenceRelocationGuard>,
    ) {
        if self.publication_requires_recovery() && admission.is_some() {
            self.direct_commit_quarantine_admission = admission;
        }
    }

    pub(crate) fn prepare_direct_commit(
        &self,
        objects: &ObjectTable,
    ) -> Result<PreparedDirectCommit> {
        let transaction = self.active_transaction_required()?;
        let mode = if self.durable_log.is_volatile() {
            DirectCommitMode::Volatile
        } else if self.direct_commit_has_no_graph_work(objects)? {
            DirectCommitMode::NativeNoMove
        } else {
            DirectCommitMode::NativeGraph
        };
        Ok(PreparedDirectCommit {
            mode,
            backend: self.durable_log.publication_plan_identity(),
            transaction,
        })
    }

    pub(crate) fn close_prepared_direct_commit(
        &mut self,
        plan: &PreparedDirectCommit,
        objects: &mut ObjectTable,
        publications: &mut Vec<persist::PendingPublication>,
        roots: &mut PersistentRootDelta,
    ) -> Result<()> {
        plan.validate(self, publications, roots)?;
        if plan.mode == DirectCommitMode::NativeGraph {
            self.close_direct_publication_graph(objects, publications, roots)?;
        }
        Ok(())
    }
}

impl TransactionState {
    /// A directly addressed current value still passes the selected visibility
    /// policy. Historical MVCC values keep their ordinary semantic value path.
    /// Object-table metadata may certify permissions; it never locates payloads.
    pub(crate) fn read_direct_reference_value(
        &mut self,
        objects: &mut ObjectTable,
        raw: u64,
        request: ObjectRead,
    ) -> Result<Option<(ObjectValue, Option<ObjectValueAbi>)>> {
        let DirectRef::Persistent(reference) = DirectRef::decode(raw)? else {
            return Ok(None);
        };
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct read requires an attached storage runtime")?
            .clone();
        let permit = runtime.begin_user_transaction_region()?;
        let space = self.durable_log.direct_address_space(runtime)?;
        let pinned = space.resolve(reference, DirectSourceAdmission::User(&permit))?;
        let object = pinned.identity();
        if self.staged_objects.contains_key(&object) {
            return Ok(None);
        }
        let granule = GranuleId::Object { object_id: object };
        ensure!(
            self.owns_granule_read(granule),
            "transactional object read permission was not acquired"
        );
        let version = self.current_object_version_for_granule(granule, objects)?;
        self.validate_active_read(granule, version)?;
        let mut current_abi = None;
        let value = self
            .active_visibility_read_context()?
            .read_object_request(object, request, || {
                let (value, abi) = match pinned.read(request)? {
                    DirectObjectReadResult::Value(DirectObjectValue::Reference {
                        reference,
                        identity,
                    }) => {
                        let value = match reference {
                            DirectRef::Persistent(child) => {
                                let identity = identity.context("missing direct child identity")?;
                                space.resolve_with_cached_identity(
                                    child,
                                    identity,
                                    DirectSourceAdmission::User(&permit),
                                )?;
                                ObjectValue::Ref(Some(identity))
                            }
                            DirectRef::Null => ObjectValue::Ref(None),
                            DirectRef::I31(value) => ObjectValue::I31(value),
                            _ => bail!("volatile reference in persistent object"),
                        };
                        let kind = match reference {
                            DirectRef::Persistent(_) => {
                                OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT
                            }
                            DirectRef::I31(_) => OBJECT_VALUE_ABI_LIVE_REF_KIND_I31,
                            DirectRef::Null => OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED,
                            _ => unreachable!(),
                        };
                        let abi = ObjectValueAbi::from_live_parts(
                            OBJECT_VALUE_ABI_TAG_REF,
                            reference.as_raw()?,
                            kind,
                        )?;
                        (value, Some(abi))
                    }
                    DirectObjectReadResult::Value(DirectObjectValue::Value(value)) => (value, None),
                    _ => bail!("direct scalar projection requires a field or array element"),
                };
                current_abi = abi;
                Ok(Some(ObjectReadResult::Value(value)))
            })?
            .context("direct object is not visible at transaction snapshot")?
            .into_value()?;
        Ok(Some((value, current_abi)))
    }
}

impl TransactionState {
    /// Direct immutable edges require a closed publication graph: an updated
    /// child cannot leave an unchanged parent pointing at its previous record.
    /// This first policy copies the complete persistent graph at commit. The
    /// relocation map lives only for this publication, never for live lookups.
    pub(crate) fn close_direct_publication_graph(
        &mut self,
        objects: &mut ObjectTable,
        publications: &mut Vec<persist::PendingPublication>,
        roots: &mut PersistentRootDelta,
    ) -> Result<()> {
        if publications.is_empty() && roots.roots.is_empty() {
            return Ok(());
        }
        let published = publications
            .iter()
            .filter_map(|p| {
                crate::runtime::vm::unpack_object_granule_id(p.logical_id)
                    .ok()
                    .map(|(_, object_index)| ObjectId { object_index })
            })
            .collect::<BTreeSet<_>>();
        for object in objects.persistent_object_ids()? {
            if published.contains(&object)
                || !matches!(
                    objects.kind(object)?,
                    ObjectKind::Struct | ObjectKind::Array
                )
            {
                continue;
            }
            let payload = objects.payload(object)?;
            let mut copy =
                objects.persistent_object_pending_publication_from_payload(object, &payload)?;
            copy.bumps_object_granule_version = false;
            publications.push(copy);
        }
        // Shared commits install root authority in the runtime, not this
        // State's local fallback map. Close the object/root draft against one
        // coherent committed snapshot, then let staged replacements (including
        // empty tombstones) override it. Never resurrect a stale local alias.
        let mut complete = match &self.shared_region_runtime {
            Some(runtime) => runtime.persistent_root_publication_snapshot()?,
            None => self.persistent_roots.clone(),
        };
        complete.extend(roots.roots.clone());
        roots.roots = complete;
        Ok(())
    }
}

#[must_use]
pub(crate) struct PreparedDirectWorkspaceRoots {
    globals: Vec<(
        Option<TransactionId>,
        GranuleId,
        GlobalSnapshot,
        GlobalSnapshot,
    )>,
    tables: Vec<(
        Option<TransactionId>,
        TableElementKey,
        TableElementSnapshot,
        TableElementSnapshot,
    )>,
}

impl TransactionState {
    pub(crate) fn prepare_direct_workspace_roots(
        &self,
        owner: crate::store::StoreId,
        mut rewrite: impl FnMut(u64) -> Result<u64>,
    ) -> Result<PreparedDirectWorkspaceRoots> {
        fn global(
            value: GlobalSnapshot,
            owner: crate::store::StoreId,
            rewrite: &mut impl FnMut(u64) -> Result<u64>,
        ) -> Result<GlobalSnapshot> {
            Ok(match value {
                GlobalSnapshot::RootedExtern { wrapper, inner } => {
                    ensure!(
                        wrapper.owner == owner,
                        "native extern wrapper belongs to another Store"
                    );
                    ensure!(
                        rewrite(wrapper.bridge)? == wrapper.bridge,
                        "native extern root locator cannot become an object offset"
                    );
                    GlobalSnapshot::RootedExtern {
                        wrapper,
                        inner: inner.map(&mut *rewrite).transpose()?,
                    }
                }
                #[cfg(feature = "transaction-mvcc")]
                GlobalSnapshot::ExternalizedObjectRoot { wrapper, inner } => {
                    ensure!(
                        wrapper.owner == owner,
                        "native extern wrapper belongs to another Store"
                    );
                    ensure!(
                        rewrite(wrapper.bridge)? == wrapper.bridge,
                        "native extern root locator cannot become an object offset"
                    );
                    GlobalSnapshot::ExternalizedObjectRoot { wrapper, inner }
                }
                GlobalSnapshot::TxnRef(raw) => GlobalSnapshot::TxnRef(rewrite(raw)?),
                GlobalSnapshot::ExternalizedRef { wrapper, inner } => {
                    GlobalSnapshot::ExternalizedRef {
                        wrapper,
                        inner: rewrite(inner)?,
                    }
                }
                other => other,
            })
        }
        fn table(
            value: TableElementSnapshot,
            owner: crate::store::StoreId,
            rewrite: &mut impl FnMut(u64) -> Result<u64>,
        ) -> Result<TableElementSnapshot> {
            Ok(match value {
                TableElementSnapshot::RootedExtern { wrapper, inner } => {
                    ensure!(
                        wrapper.owner == owner,
                        "native extern wrapper belongs to another Store"
                    );
                    ensure!(
                        rewrite(wrapper.bridge)? == wrapper.bridge,
                        "native extern root locator cannot become an object offset"
                    );
                    TableElementSnapshot::RootedExtern {
                        wrapper,
                        inner: inner.map(&mut *rewrite).transpose()?,
                    }
                }
                #[cfg(feature = "transaction-mvcc")]
                TableElementSnapshot::ExternalizedObjectRoot { wrapper, inner } => {
                    ensure!(
                        wrapper.owner == owner,
                        "native extern wrapper belongs to another Store"
                    );
                    ensure!(
                        rewrite(wrapper.bridge)? == wrapper.bridge,
                        "native extern root locator cannot become an object offset"
                    );
                    TableElementSnapshot::ExternalizedObjectRoot { wrapper, inner }
                }
                TableElementSnapshot::TxnRef(raw) => TableElementSnapshot::TxnRef(rewrite(raw)?),
                other => other,
            })
        }
        let mut plan = PreparedDirectWorkspaceRoots {
            globals: Vec::new(),
            tables: Vec::new(),
        };
        for (&key, &value) in &self.staged_globals {
            plan.globals
                .push((None, key, value, global(value, owner, &mut rewrite)?));
        }
        for (&key, &value) in &self.staged_table_elements {
            plan.tables
                .push((None, key, value, table(value, owner, &mut rewrite)?));
        }
        for (&id, workspace) in &self.suspended {
            for (&key, &value) in &workspace.staged_globals {
                plan.globals
                    .push((Some(id), key, value, global(value, owner, &mut rewrite)?));
            }
            for (&key, &value) in &workspace.staged_table_elements {
                plan.tables
                    .push((Some(id), key, value, table(value, owner, &mut rewrite)?));
            }
        }
        Ok(plan)
    }

    /// Build the transient fixup map from actual append receipts. No live
    /// lookup uses this map after the stopped publication completes.
    pub(crate) fn direct_publication_targets(
        &self,
        publications: &[persist::PendingPublication],
        markers: &[PendingCommitLogEntry],
    ) -> Result<BTreeMap<ObjectId, u64>> {
        use crate::runtime::transaction::direct_address::PersistentDirectRef;
        ensure!(
            publications.len() == markers.len(),
            "direct publication marker count mismatch"
        );
        // In-memory append receipts are vector indices, never physical words.
        if self.durable_log.is_volatile() {
            return Ok(BTreeMap::new());
        }
        let mut targets = BTreeMap::new();
        for (publication, marker) in publications.iter().zip(markers) {
            if !persist::direct_graph::is_object(publication) {
                continue;
            }
            let (_, object_index) =
                crate::runtime::vm::unpack_object_granule_id(publication.logical_id)?;
            ensure!(
                marker.logical_id == publication.logical_id
                    && marker.version == publication.version
                    && marker.durable_region_index == 0,
                "direct relocation receipt mismatch"
            );
            let offset = u64::from(marker.data_block)
                .checked_mul(crate::runtime::vm::block_region::BLOCK_SIZE as u64)
                .and_then(|n| n.checked_add(u64::from(marker.data_offset)))
                .context("direct relocation offset overflow")?;
            let raw = PersistentDirectRef::new(offset, marker.data_block_generation)?.as_raw();
            ensure!(
                targets.insert(ObjectId { object_index }, raw).is_none(),
                "duplicate direct publication target"
            );
        }
        Ok(targets)
    }

    pub(crate) fn relocate_direct_reference(
        &self,
        objects: &ObjectTable,
        raw: u64,
        targets: &BTreeMap<ObjectId, u64>,
    ) -> Result<u64> {
        match DirectRef::decode(raw)? {
            DirectRef::Null | DirectRef::I31(_) | DirectRef::Extern(_) => Ok(raw),
            DirectRef::Volatile(_) | DirectRef::Persistent(_) => {
                let object = self.object_id_for_transaction_ref_handle(objects, raw)?;
                Ok(targets.get(&object).copied().unwrap_or(raw))
            }
        }
    }
}

impl PreparedDirectWorkspaceRoots {
    pub(crate) fn validate(&self, state: &TransactionState) -> Result<()> {
        for (id, key, expected, _) in &self.globals {
            let actual = if let Some(id) = id {
                state
                    .suspended
                    .get(id)
                    .and_then(|w| w.staged_globals.get(key))
            } else {
                state.staged_globals.get(key)
            };
            ensure!(
                actual == Some(expected),
                "direct workspace global changed before publication"
            );
        }
        for (id, key, expected, _) in &self.tables {
            let actual = if let Some(id) = id {
                state
                    .suspended
                    .get(id)
                    .and_then(|w| w.staged_table_elements.get(key))
            } else {
                state.staged_table_elements.get(key)
            };
            ensure!(
                actual == Some(expected),
                "direct workspace table changed before publication"
            );
        }
        Ok(())
    }
    /// Only after validate, while the same exclusive safepoint is held and
    /// publication has changed no workspace. All memory was reserved earlier.
    pub(crate) fn apply(self, state: &mut TransactionState) {
        for (id, key, _, replacement) in self.globals {
            let slot = if let Some(id) = id {
                state
                    .suspended
                    .get_mut(&id)
                    .unwrap()
                    .staged_globals
                    .get_mut(&key)
            } else {
                state.staged_globals.get_mut(&key)
            };
            *slot.unwrap() = replacement;
        }
        for (id, key, _, replacement) in self.tables {
            let slot = if let Some(id) = id {
                state
                    .suspended
                    .get_mut(&id)
                    .unwrap()
                    .staged_table_elements
                    .get_mut(&key)
            } else {
                state.staged_table_elements.get_mut(&key)
            };
            *slot.unwrap() = replacement;
        }
    }
}

impl TransactionState {
    /// A mutation copies its source directly from the received physical word.
    /// This transaction-owned payload is a write workspace, not an object
    /// address table. Visibility can select a historical MVCC payload instead.
    pub(crate) fn prepare_direct_write_source(
        &mut self,
        objects: &mut ObjectTable,
        raw: u64,
    ) -> Result<()> {
        let DirectRef::Persistent(_) = DirectRef::decode(raw)? else {
            return Ok(());
        };
        let object = self.object_id_for_transaction_ref_handle(objects, raw)?;
        if self.staged_objects.contains_key(&object) {
            return Ok(());
        }
        let payload = self.read_payload_from_direct_reference(objects, raw)?;
        self.stage_object_payload(objects, object, payload)?;
        Ok(())
    }

    pub(crate) fn read_payload_from_direct_reference(
        &mut self,
        objects: &mut ObjectTable,
        raw: u64,
    ) -> Result<ObjectPayload> {
        let DirectRef::Persistent(reference) = DirectRef::decode(raw)? else {
            let object = self.object_id_for_transaction_ref_handle(objects, raw)?;
            return self.read_object_payload(objects, object);
        };
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct read requires attached storage")?
            .clone();
        let permit = runtime.begin_user_transaction_region()?;
        let space = self.durable_log.direct_address_space(runtime)?;
        let record = space.resolve(reference, DirectSourceAdmission::User(&permit))?;
        let object = record.identity();
        if let Some(staged) = self.staged_objects.get(&object) {
            return Ok(staged.payload().clone());
        }
        let granule = GranuleId::Object { object_id: object };
        ensure!(
            self.owns_granule_read(granule),
            "transactional object read permission was not acquired"
        );
        let version = self.current_object_version_for_granule(granule, objects)?;
        self.validate_active_read(granule, version)?;
        let kind = record.kind();
        self.active_visibility_read_context()?
            .read_object_request(object, ObjectRead::Payload, || {
                let DirectObjectReadResult::Payload(values) = record.read(ObjectRead::Payload)?
                else {
                    unreachable!()
                };
                let mut payload = Vec::with_capacity(values.len());
                for value in values {
                    payload.push(match value {
                        DirectObjectValue::Value(value) => value,
                        DirectObjectValue::Reference {
                            reference,
                            identity,
                        } => match reference {
                            DirectRef::Null => ObjectValue::Ref(None),
                            DirectRef::I31(value) => ObjectValue::I31(value),
                            DirectRef::Persistent(reference) => {
                                let identity = identity.context("direct child lacks identity")?;
                                space.resolve_with_cached_identity(
                                    reference,
                                    identity,
                                    DirectSourceAdmission::User(&permit),
                                )?;
                                ObjectValue::Ref(Some(identity))
                            }
                            _ => bail!("volatile reference in persistent graph"),
                        },
                    });
                }
                let payload = match kind {
                    ObjectKind::Struct => ObjectPayload::Struct(payload),
                    ObjectKind::Array => ObjectPayload::Array(payload),
                    _ => bail!("direct payload is not an aggregate"),
                };
                Ok(Some(ObjectReadResult::Payload(payload)))
            })?
            .context("direct object is not visible at transaction snapshot")?
            .into_payload()
    }

    pub(crate) fn read_direct_array_len(
        &mut self,
        objects: &mut ObjectTable,
        raw: u64,
    ) -> Result<Option<usize>> {
        let DirectRef::Persistent(reference) = DirectRef::decode(raw)? else {
            return Ok(None);
        };
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct length requires attached storage")?
            .clone();
        let permit = runtime.begin_user_transaction_region()?;
        let space = self.durable_log.direct_address_space(runtime)?;
        let record = space.resolve(reference, DirectSourceAdmission::User(&permit))?;
        let object = record.identity();
        if self.staged_objects.contains_key(&object) {
            return Ok(Some(self.read_array_len(objects, object)?));
        }
        let granule = GranuleId::Object { object_id: object };
        ensure!(
            self.owns_granule_read(granule),
            "transactional object read permission was not acquired"
        );
        let version = self.current_object_version_for_granule(granule, objects)?;
        self.validate_active_read(granule, version)?;
        let result = self
            .active_visibility_read_context()?
            .read_object_request(object, ObjectRead::ArrayLen, || {
                let DirectObjectReadResult::Len(len) = record.read(ObjectRead::ArrayLen)? else {
                    unreachable!()
                };
                Ok(Some(ObjectReadResult::Len(len)))
            })?
            .context("direct array is not visible at transaction snapshot")?;
        Ok(Some(result.into_len()?))
    }
}

#[cfg(test)]
mod publication_root_tests {
    use super::*;

    fn key(index: u32) -> PersistentRootKey {
        PersistentRootKey::Global {
            instance: None,
            global_index: index,
        }
    }
    fn commit_roots(
        runtime: &TransactionRegionRuntime,
        roots: BTreeMap<PersistentRootKey, BTreeSet<ObjectId>>,
    ) -> Result<()> {
        let versions = runtime.reserve_persistent_root_versions(roots.keys().copied())?;
        runtime.apply_committed_persistent_root_delta(PersistentRootDelta { roots }, versions)
    }
    fn object_draft() -> Result<(ObjectTable, Vec<persist::PendingPublication>, ObjectId)> {
        let mut objects = ObjectTable::default();
        let root =
            objects.allocate_persistent_struct_for_gc_ref(0x710, vec![ObjectValue::I32(69)])?;
        let payload = objects.payload(root)?;
        let publication =
            objects.persistent_object_pending_publication_from_payload(root, &payload)?;
        Ok((objects, vec![publication], root))
    }

    #[test]
    fn direct_publication_closes_shared_roots_after_field_only_cow() -> Result<()> {
        let runtime = TransactionRegionRuntime::new_for_test();
        let (mut objects, mut publications, root) = object_draft()?;
        commit_roots(&runtime, BTreeMap::from([(key(0), BTreeSet::from([root]))]))?;
        let mut state = TransactionState {
            shared_region_runtime: Some(runtime.clone()),
            ..Default::default()
        };
        assert!(state.persistent_roots.is_empty());
        let mut delta = PersistentRootDelta::default();
        state.close_direct_publication_graph(&mut objects, &mut publications, &mut delta)?;
        assert_eq!(
            delta.roots,
            BTreeMap::from([(key(0), BTreeSet::from([root]))])
        );
        // A second physical publication must include the same shared root even
        // though this State never staged a semantic global assignment.
        let mut again = PersistentRootDelta::default();
        state.close_direct_publication_graph(&mut objects, &mut publications, &mut again)?;
        assert_eq!(again, delta);
        Ok(())
    }

    #[test]
    fn direct_publication_shared_authority_preserves_staged_tombstones_and_ignores_local_mirror()
    -> Result<()> {
        let runtime = TransactionRegionRuntime::new_for_test();
        let (mut objects, mut publications, root) = object_draft()?;
        commit_roots(
            &runtime,
            BTreeMap::from([
                (key(0), BTreeSet::from([root])),
                (key(1), BTreeSet::from([root])),
            ]),
        )?;
        // A committed erase removes its GC root. A stale State mirror must not
        // revive it; its prior durable tombstone remains authoritative.
        commit_roots(&runtime, BTreeMap::from([(key(1), BTreeSet::new())]))?;
        let mut state = TransactionState {
            shared_region_runtime: Some(runtime.clone()),
            ..Default::default()
        };
        state
            .persistent_roots
            .insert(key(1), BTreeSet::from([root]));
        state
            .persistent_roots
            .insert(key(9), BTreeSet::from([root]));
        let mut delta = PersistentRootDelta {
            roots: BTreeMap::from([(key(0), BTreeSet::new()), (key(2), BTreeSet::from([root]))]),
        };
        state.close_direct_publication_graph(&mut objects, &mut publications, &mut delta)?;
        assert_eq!(
            delta.roots,
            BTreeMap::from([(key(0), BTreeSet::new()), (key(2), BTreeSet::from([root]))])
        );
        assert_eq!(
            runtime.persistent_root_set(key(0))?,
            Some(BTreeSet::from([root])),
            "draft changed committed root authority"
        );
        assert_eq!(runtime.persistent_root_set(key(1))?, None);
        // A reserved, uncommitted name is not a null root publication.
        runtime.reserve_persistent_root_versions([key(8)])?;
        assert!(
            !runtime
                .persistent_root_publication_snapshot()?
                .contains_key(&key(8))
        );
        Ok(())
    }

    #[test]
    fn direct_publication_local_root_fallback_and_staged_replacement_stay_intact() -> Result<()> {
        let (mut objects, mut publications, root) = object_draft()?;
        let mut state = TransactionState::default();
        state
            .persistent_roots
            .insert(key(0), BTreeSet::from([root]));
        state
            .persistent_roots
            .insert(key(1), BTreeSet::from([root]));
        let mut delta = PersistentRootDelta {
            roots: BTreeMap::from([(key(0), BTreeSet::new())]),
        };
        state.close_direct_publication_graph(&mut objects, &mut publications, &mut delta)?;
        assert_eq!(
            delta.roots,
            BTreeMap::from([(key(0), BTreeSet::new()), (key(1), BTreeSet::from([root]))])
        );
        Ok(())
    }
}

#[cfg(test)]
mod commit_plan_tests;
