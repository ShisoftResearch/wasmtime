//! Physical reads and mutable workspace roots for the direct reference ABI.
use super::*;
use crate::runtime::transaction::commit_record::{CommitRecord, CommitState};
use crate::runtime::transaction::direct_address::DirectRef;
use crate::runtime::transaction::direct_chain::{DirectChainAppend, DirectPublicationKey};
use crate::runtime::transaction::persist::direct_address::DirectSourceAdmission;
use crate::runtime::transaction::persist::direct_address::DirectSourcePins;

/// Offset-addressing state that only the direct commit path touches.
#[derive(Debug, Default)]
pub(crate) struct DirectStateExt {
    /// Publication admission kept after an uncertain commit.
    pub(in crate::runtime::transaction) commit_quarantine_admission:
        Option<region_runtime::DirectChainPublicationGuard>,
    pub(in crate::runtime::transaction) chain_publication: Option<DirectChainPublication>,
    pub(in crate::runtime::transaction) chain_bases:
        BTreeMap<ObjectId, super::super::direct_address::PersistentDirectRef>,
    pub(in crate::runtime::transaction) chain_source_pins: DirectSourcePins,
    /// The written objects whose per-object gates this commit takes
    /// (`PreparedDirectCommit::acquire`); `None` when it takes the
    /// region-wide gate exclusively, or no gate. Set by
    /// `prepare_direct_commit`, cleared with the chain bases.
    pub(in crate::runtime::transaction) chain_gate_objects: Option<BTreeSet<ObjectId>>,
    /// Identities of persistent words converted into exception payload names
    /// (bounded). A word `(offset, generation)` names one immutable record
    /// for the life of the image: records are never rewritten in place, and a
    /// reused chunk always takes a new generation. So an identity, once
    /// resolved under source admission, stays the word's identity.
    pub(in crate::runtime::transaction) exception_payload_identities: BTreeMap<u64, ObjectId>,
}

/// Bound of `DirectStateExt::exception_payload_identities`; the memo starts
/// over when full.
const EXCEPTION_PAYLOAD_IDENTITY_MEMO: usize = 1024;

#[derive(Debug)]
pub(in crate::runtime::transaction) struct DirectChainPublication {
    key: DirectPublicationKey,
    timestamp: u64,
    outcome: Arc<CommitRecord>,
    /// False when MVCC owns the shared multi-domain publication decision.
    owns_decision: bool,
    #[cfg(feature = "transaction-mvcc")]
    owned_pending: Option<super::super::mvcc::PendingCommitRegistration>,
    plan: Option<persist::DirectPublicationPlan>,
    sources: DirectSourcePins,
}

impl TransactionState {
    /// The physical reference word of a persistent object, resolved from its
    /// record location; `None` when the object has no persistent record.
    pub(crate) fn direct_persistent_reference_for_object(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
    ) -> Result<Option<TransactionRefBits>> {
        if self.local_object_table.contains(object_id) {
            return Ok(None);
        }
        let Some(source) = object_table.persistent_record_source(object_id)? else {
            return Ok(None);
        };
        if let Some(raw) =
            self.cached_direct_reference_for_record(object_id, source.location.data_record_offset)
        {
            return Ok(Some(raw));
        }
        // A miss inside an admitted segment resolves through the
        // segment's collective scope, exactly as a cold read does, and
        // records the frame so the following identity lookup and read
        // hit it. Outside a segment the leased resolution is unchanged.
        if let Some(grant) = self.direct_mutator_grant()? {
            let (raw, facts) = {
                let scope =
                    grant
                        .space
                        .collective_scope(&grant.guard, &grant.collective, grant.nonce)?;
                let record =
                    scope.reference_at_record_offset(source.location.data_record_offset)?;
                (record.reference().as_raw(), record.frame_facts()?)
            };
            self.cache_frame(raw, facts)?;
            return Ok(Some(raw));
        }
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct persistent reference requires an attached storage runtime")?;
        let permit = runtime.begin_user_transaction_region()?;
        let space = self
            .durable_log
            .direct_user_address_space(runtime.clone())?;
        let scope = space.scope(&permit)?;
        Ok(Some(
            scope
                .reference_at_record_offset(source.location.data_record_offset)?
                .reference()
                .as_raw(),
        ))
    }

    /// Resolve a persistent or volatile direct word to its object identity.
    pub(crate) fn direct_object_id_for_ref(
        &self,
        object_table: &ObjectTable,
        handle: TransactionRefBits,
    ) -> Result<ObjectId> {
        match DirectRef::decode(handle)? {
            DirectRef::Volatile(handle) => self.object_id_for_volatile_handle(object_table, handle),
            DirectRef::Persistent(reference) => {
                if let Some(object) = self.cached_direct_identity_shared(handle) {
                    return Ok(object);
                }
                if let Some(grant) = self.direct_mutator_grant()? {
                    let scope =
                        grant
                            .space
                            .collective_scope(&grant.guard, &grant.collective, grant.nonce)?;
                    let record = if let Some(facts) = self.cached_frame(handle) {
                        scope.attach_frame(&facts)?
                    } else {
                        scope.resolve(reference)?
                    };
                    let object = record.identity();
                    self.cache_frame(handle, record.frame_facts()?)?;
                    return Ok(object);
                }
                let runtime = self
                    .shared_region_runtime
                    .as_ref()
                    .context("direct persistent reference requires an attached storage runtime")?;
                let permit = runtime.begin_user_transaction_region()?;
                let space = self
                    .durable_log
                    .direct_user_address_space(runtime.clone())?;
                let scope = space.scope(&permit)?;
                Ok(scope.resolve(reference)?.identity())
            }
            _ => bail!("transaction reference does not name an object"),
        }
    }

    pub(crate) fn has_native_direct_storage(&self) -> bool {
        !self.durable_log.is_volatile()
    }

    pub(crate) fn set_direct_chain_publication(
        &mut self,
        stream: u32,
        transaction: u32,
        timestamp: u64,
        outcome: Arc<CommitRecord>,
    ) -> Result<()> {
        if self.durable_log.is_volatile() {
            return Ok(());
        }
        let key = DirectPublicationKey {
            stream,
            transaction,
        };
        if let Some(current) = &self.ext.chain_publication {
            if current.key == key {
                ensure!(
                    current.timestamp == timestamp && Arc::ptr_eq(&current.outcome, &outcome),
                    "direct publication retry changed its decision"
                );
                return Ok(());
            }
            ensure!(
                !matches!(current.outcome.state(), CommitState::Pending),
                "another direct publication remains pending"
            );
        }
        self.ext.chain_publication = Some(DirectChainPublication {
            key,
            timestamp,
            outcome,
            owns_decision: false,
            #[cfg(feature = "transaction-mvcc")]
            owned_pending: None,
            plan: None,
            sources: DirectSourcePins::default(),
        });
        Ok(())
    }

    pub(crate) fn prepare_direct_chain_plan(
        &mut self,
        objects: &ObjectTable,
        stream: u32,
        transaction: u32,
        publications: &[persist::PendingPublication],
    ) -> Result<persist::DirectPublicationPlan> {
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("direct publication requires shared runtime")?
            .clone();
        let key = DirectPublicationKey {
            stream,
            transaction,
        };
        let mut required = persist::direct_graph::referenced_objects(publications)?;
        let mut written = BTreeSet::new();
        for publication in publications
            .iter()
            .filter(|publication| persist::direct_graph::is_object(publication))
        {
            let (_, object_index) =
                crate::runtime::vm::unpack_object_granule_id(publication.logical_id)?;
            let object = ObjectId { object_index };
            required.insert(object);
            written.insert(object);
        }
        // Root-only drafts need physical targets but no object decision or
        // early timestamp reservation. MVCC publishes those at its final gate.
        if !written.is_empty()
            && self
                .ext.chain_publication
                .as_ref()
                .is_none_or(|p| p.key != key)
        {
            #[cfg(feature = "transaction-mvcc")]
            let (outcome, mut pending) = runtime.visibility().runtime().begin_pending_commit()?;
            #[cfg(feature = "transaction-mvcc")]
            let timestamp = pending.reserve_timestamp()?;
            #[cfg(not(feature = "transaction-mvcc"))]
            let (outcome, timestamp) = (
                Arc::new(CommitRecord::pending()),
                runtime.direct_chain().reserve_timestamp()?,
            );
            self.set_direct_chain_publication(stream, transaction, timestamp, outcome)?;
            let current = self.ext.chain_publication.as_mut().unwrap();
            current.owns_decision = true;
            #[cfg(feature = "transaction-mvcc")]
            {
                current.owned_pending = Some(pending);
            }
        }
        if let Some(current) = &self.ext.chain_publication {
            if let Some(plan) = &current.plan {
                return Ok(plan.clone());
            }
        }
        // A per-object commit chooses tails only for objects whose gates it
        // holds (`NoFork`): a written object outside them would fork.
        if let Some(gated) = &self.ext.chain_gate_objects {
            ensure!(
                written.is_subset(gated),
                "direct publication writes an object outside its gates"
            );
        }
        let space = self.durable_log.direct_address_space(runtime.clone())?;
        let permit = runtime.begin_user_transaction_region()?;
        let mut plan = persist::DirectPublicationPlan {
            timestamp: self
                .ext.chain_publication
                .as_ref()
                .map_or(0, |p| p.timestamp),
            ..Default::default()
        };
        let mut sources = DirectSourcePins::default();
        // A written object's tail is its true tail: its gate is held, so no
        // other publication appends to it. An object the batch only
        // references may meanwhile get a pending member from another
        // per-object holder; its reference tail stops before the first
        // pending member, so a committed record names only decided members
        // (`RefDecided`; recovery may abort that member, and GC retention
        // only knows decided ones).
        let tail_of = |reference, object: &ObjectId| {
            if written.contains(object) {
                space.tail(reference, DirectSourceAdmission::User(&permit))
            } else {
                space.tail_before_pending(reference, DirectSourceAdmission::User(&permit))
            }
        };
        for object in required {
            if let Some(&base) = self.ext.chain_bases.get(&object) {
                let tail = tail_of(base, &object)?;
                plan.existing.insert(object, tail.reference());
                if written.contains(&object) {
                    plan.predecessors.insert(object, tail.reference());
                }
                sources.retain(tail)?;
                continue;
            }
            let source = runtime
                .persistent_object_directory_entry(object)?
                .and_then(|entry| entry.record_source);
            let source = match source {
                Some(source) => Some(source),
                None if objects.live_slot(object).is_ok() => {
                    objects.persistent_record_source(object)?
                }
                None => None,
            };
            let Some(source) = source else {
                ensure!(
                    written.contains(&object),
                    "unpublished direct edge target is outside the new object set"
                );
                continue;
            };
            let record = space.reference_at_record_offset(
                source.location.data_record_offset,
                DirectSourceAdmission::User(&permit),
            )?;
            ensure!(
                record.identity() == object,
                "direct publication source identity mismatch"
            );
            let tail = tail_of(record.reference(), &object)?;
            plan.existing.insert(object, tail.reference());
            if written.contains(&object) {
                plan.predecessors.insert(object, tail.reference());
            }
            sources.retain(tail)?;
        }
        if let Some(current) = self.ext.chain_publication.as_mut() {
            current.plan = Some(plan.clone());
            current.sources = sources;
        } else {
            // The owned commit admission prevents physical retirement through
            // the root-only serialization and LP publication.
            self.ext.chain_source_pins.extend(sources)?;
        }
        Ok(plan)
    }

    pub(crate) fn install_direct_chain_members(
        &mut self,
        publications: &[persist::PendingPublication],
        markers: &[persist::PendingCommitLogEntry],
    ) -> Result<()> {
        let Some(publication) = &self.ext.chain_publication else {
            return Ok(());
        };
        let targets = self.direct_publication_targets(publications, markers)?;
        if targets.is_empty() {
            // Root-only and other-domain commits have a shared decision but
            // introduce no physical object member or navigation ordinal.
            return Ok(());
        }
        let runtime = self.shared_region_runtime.as_ref().unwrap().clone();
        let space = self.durable_log.direct_address_space(runtime.clone())?;
        let permit = runtime.begin_user_transaction_region()?;
        let mut members = Vec::with_capacity(targets.len());
        for (&object, &raw) in &targets {
            let DirectRef::Persistent(reference) = DirectRef::decode_durable(raw)? else {
                unreachable!()
            };
            let record = space.resolve_with_cached_identity(
                reference,
                object,
                DirectSourceAdmission::User(&permit),
            )?;
            let metadata = record.version_metadata()?;
            ensure!(
                metadata.publication == publication.key
                    && metadata.timestamp == publication.timestamp,
                "direct member differs from prepared publication"
            );
            if let Some(predecessor) = publication.plan.as_ref().unwrap().predecessors.get(&object)
            {
                ensure!(
                    metadata.predecessor == predecessor.as_raw(),
                    "direct member predecessor mismatch"
                );
                let previous = space.resolve_with_cached_identity(
                    *predecessor,
                    object,
                    DirectSourceAdmission::User(&permit),
                )?;
                ensure!(
                    previous.successor()? == 0,
                    "direct append observed a stale physical tail"
                );
                members.push(DirectChainAppend {
                    object,
                    raw,
                    predecessor: Some((
                        previous.version_metadata()?.publication,
                        predecessor.as_raw(),
                    )),
                });
            } else {
                ensure!(
                    metadata.predecessor == 0,
                    "new direct object has an unexpected predecessor"
                );
                members.push(DirectChainAppend {
                    object,
                    raw,
                    predecessor: None,
                });
            }
        }
        // Under the serialized publication gate, authenticate each observed
        // predecessor against the independent scalar tail before issuing any
        // new ordinal. A later edge-write failure keeps admission quarantined.
        runtime.direct_chain().register_object_members(
            publication.key,
            publication.outcome.clone(),
            members,
        )?;
        for (&object, predecessor) in &publication.plan.as_ref().unwrap().predecessors {
            space
                .resolve_with_cached_identity(
                    *predecessor,
                    object,
                    DirectSourceAdmission::User(&permit),
                )?
                .install_successor(targets[&object])?;
        }
        Ok(())
    }

    /// A quarantined commit owner has no thread transaction; only this bound
    /// publication's explicit recovery phase proves ownership then. A
    /// runtime-wide recovery flag does not.
    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn quarantined_direct_owner(
        &self,
        thread_transaction: Option<TransactionId>,
        stream_id: u32,
        txid: u32,
    ) -> bool {
        thread_transaction.is_none()
            && self.publication_requires_recovery()
            && self.active_publication.as_ref().is_some_and(|publication| {
                publication.phase == PublicationPhase::RecoveryRequired
                    && publication.transaction == self.active
                    && publication.binding.stream_id() == stream_id
                    && publication.binding.txid() == txid
            })
    }

    /// Install chain members after a successful batch, or quarantine the
    /// publication after a failed one.
    pub(crate) fn settle_direct_publication(
        &mut self,
        publications: &[persist::PendingPublication],
        result: &Result<Vec<PendingCommitLogEntry>>,
    ) -> Result<()> {
        if self.durable_log.is_volatile() {
            return Ok(());
        }
        match result {
            Ok(markers) => {
                if let Err(error) = self.install_direct_chain_members(publications, markers) {
                    let quarantine = self.quarantine_active_publication_for_recovery();
                    return Self::combine_results(
                        Err(error),
                        quarantine,
                        "failed to quarantine partial chain installation",
                    );
                }
            }
            // Nothing of the batch reached storage: abort like any commit
            // that failed before its durable step (the chain plan registered
            // nothing; the caller's abort releases the reservation).
            Err(error) if error.is::<persist::DirectBatchNotWritten>() => {}
            Err(_) => {
                self.quarantine_active_publication_for_recovery()?;
            }
        }
        Ok(())
    }

    pub(crate) fn finish_direct_chain_outcome(&mut self) -> Result<()> {
        if let Some(publication) = self.ext.chain_publication.take() {
            let runtime = self.shared_region_runtime.as_ref().unwrap();
            match publication.outcome.state() {
                CommitState::Committed(timestamp) => {
                    ensure!(
                        timestamp == publication.timestamp,
                        "published direct timestamp changed"
                    );
                    runtime.direct_chain().observe_timestamp(timestamp)?;
                }
                CommitState::Aborted => {}
                CommitState::Pending => {
                    self.ext.chain_publication = Some(publication);
                    bail!("direct publication outcome is still pending");
                }
            }
        }
        self.ext.chain_bases.clear();
        self.ext.chain_source_pins.clear();
        self.ext.chain_gate_objects = None;
        Ok(())
    }

    pub(crate) fn commit_owned_direct_chain_after_lp(&mut self) -> Result<()> {
        if self
            .ext.chain_publication
            .as_ref()
            .is_some_and(|p| !p.owns_decision)
        {
            return Ok(());
        }
        if let Some(publication) = &mut self.ext.chain_publication {
            if matches!(publication.outcome.state(), CommitState::Pending) {
                #[cfg(feature = "transaction-mvcc")]
                if let Some(pending) = &mut publication.owned_pending {
                    ensure!(
                        pending.publish()? == publication.timestamp,
                        "owned direct timestamp changed"
                    );
                } else {
                    bail!("owned MVCC direct decision lacks coordinator registration");
                }
                #[cfg(not(feature = "transaction-mvcc"))]
                publication.outcome.commit(publication.timestamp)?;
            }
        }
        self.finish_direct_chain_outcome()
    }

    pub(crate) fn abort_direct_chain_outcome(&mut self) -> Result<()> {
        ensure!(
            !self.publication_requires_recovery(),
            "uncertain direct publication requires recovery"
        );
        if let Some(publication) = &mut self.ext.chain_publication {
            if matches!(publication.outcome.state(), CommitState::Pending) {
                #[cfg(feature = "transaction-mvcc")]
                if let Some(pending) = &mut publication.owned_pending {
                    pending.abort()?;
                }
                if matches!(publication.outcome.state(), CommitState::Pending) {
                    publication.outcome.abort()?;
                }
            }
            // Rule B: the aborted publication's births leave the registry,
            // so the same objects can be promoted again as new roots. The
            // registry counts them (`DirectChainCounters`).
            if matches!(publication.outcome.state(), CommitState::Aborted) {
                if let Some(runtime) = &self.shared_region_runtime {
                    runtime.direct_chain().forget_aborted_births(publication.key)?;
                }
            }
        }
        self.finish_direct_chain_outcome()
    }
}

/// Immutable classification after promotion/root discovery and before effects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DirectCommitMode {
    Volatile,
    NativeNoMove,
    /// In-place homes only (Undo/Redo, design D1): every written object is a
    /// committed persistent object whose home is overwritten, and the commit
    /// has no new object, promotion or root change. It publishes no chain
    /// record, so it takes no direct-chain publication gate.
    NativeInPlace,
    NativeGraph,
}

#[derive(Clone, Debug)]
pub(crate) struct PreparedDirectCommit {
    mode: DirectCommitMode,
    backend: u64,
    transaction: TransactionId,
    rewrites_local_handles: bool,
    /// A `NativeGraph` commit that only appends versions to existing
    /// objects' chains: the written objects, whose gates it takes under a
    /// shared hold of the region-wide gate. `None`: the exclusive gate.
    gate_objects: Option<Arc<[ObjectId]>>,
}

impl PreparedDirectCommit {
    pub(crate) fn rewrites_local_handles(&self) -> bool {
        self.rewrites_local_handles
    }
    pub(crate) fn publishes_native_graph(&self) -> bool {
        self.mode == DirectCommitMode::NativeGraph
    }

    /// The direct-chain publication gate orders what chain publications
    /// share: physical tail selection and forward-cell installs, registry
    /// births, the chain timestamp and local-handle relocation. Only a
    /// `NativeGraph` commit does any of that; an in-place commit runs like
    /// an object-table commit, under its concurrency policy's write
    /// exclusion alone.
    ///
    /// A `NativeGraph` commit that only appends versions to objects with a
    /// chain base (`gate_objects`) needs the tail and forward cell of those
    /// objects alone: it takes their gates, in ascending order, under a
    /// shared hold of the region-wide gate. Its timestamp is reserved under
    /// them (unique by reservation). Every other `NativeGraph` commit (a
    /// birth, which registers a new chain root other commits could
    /// reference; a relocation of local handles, which freezes Store
    /// attachment; a root or table/global change) holds the region-wide
    /// gate exclusively, as before the per-object gates.
    pub(crate) fn acquire(
        &self,
        state: &TransactionState,
        runtime: &TransactionRegionRuntime,
    ) -> Result<Option<region_runtime::DirectChainPublicationGuard>> {
        self.validate_backend(state)?;
        if self.mode != DirectCommitMode::NativeGraph {
            return Ok(None);
        }
        Ok(Some(match &self.gate_objects {
            Some(objects) => runtime.begin_direct_object_publication(objects)?,
            None => runtime.begin_direct_chain_publication(self.rewrites_local_handles)?,
        }))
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
        if self.mode == DirectCommitMode::NativeInPlace {
            ensure!(
                state.direct_commit_writes_only_homes(objects)?,
                "in-place commit gained graph work after admission was classified"
            );
        }
        ensure!(
            self.mode == DirectCommitMode::Volatile
                || self.rewrites_local_handles
                || !state.direct_commit_rewrites_local_handles(objects)?,
            "direct commit gained promotion after admission was classified"
        );
        if let Some(gated) = &self.gate_objects {
            ensure!(
                state.direct_commit_gate_objects(objects)?.as_deref() == Some(&gated[..]),
                "per-object commit gained work outside its gates after admission was classified"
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
        // Checked before any durable effect: a commit that took no gate
        // publishes no chain record, no root and no table or global word.
        if matches!(
            self.mode,
            DirectCommitMode::NativeNoMove | DirectCommitMode::NativeInPlace
        ) {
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
        if let Some(gated) = &self.gate_objects {
            // Checked before any durable effect: a per-object commit
            // publishes versions of its gated objects only, and no root,
            // table or global word.
            ensure!(roots.roots.is_empty(), "per-object commit acquired a root change");
            for publication in publications {
                ensure!(
                    publication.kind != crate::runtime::vm::PackedGranuleDomain::TGlobal as u16
                        && publication.kind
                            != crate::runtime::vm::PackedGranuleDomain::TTable as u16,
                    "per-object commit acquired a global or table publication"
                );
                if persist::direct_graph::is_object(publication) {
                    let (_, object_index) =
                        crate::runtime::vm::unpack_object_granule_id(publication.logical_id)?;
                    ensure!(
                        gated.binary_search(&ObjectId { object_index }).is_ok(),
                        "per-object commit publishes an object outside its gates"
                    );
                }
            }
        }
        if self.mode == DirectCommitMode::NativeGraph {
            let runtime = state
                .shared_region_runtime
                .as_ref()
                .context("native graph requires shared runtime")?;
            runtime.ensure_direct_chain_publication_admitted()?;
            if self.rewrites_local_handles {
                runtime.ensure_direct_reference_relocation_admitted()?;
            }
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
        self.visibility_state.terminal_commit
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
        admission: Option<region_runtime::DirectChainPublicationGuard>,
    ) {
        if self.publication_requires_recovery() && admission.is_some() {
            self.ext.commit_quarantine_admission = admission;
        }
    }

    pub(crate) fn prepare_direct_commit(
        &mut self,
        objects: &ObjectTable,
    ) -> Result<PreparedDirectCommit> {
        let transaction = self.active_transaction_required()?;
        let mode = if self.durable_log.is_volatile() {
            DirectCommitMode::Volatile
        } else if self.direct_commit_has_no_graph_work(objects)? {
            DirectCommitMode::NativeNoMove
        } else if self.direct_commit_writes_only_homes(objects)? {
            DirectCommitMode::NativeInPlace
        } else {
            DirectCommitMode::NativeGraph
        };
        // In-place commits keep the source lookups and pins of their homes,
        // as graph commits do for their bases.
        if matches!(
            mode,
            DirectCommitMode::NativeGraph | DirectCommitMode::NativeInPlace
        ) {
            let runtime = self
                .shared_region_runtime
                .as_ref()
                .context("direct publication requires shared runtime")?
                .clone();
            #[cfg(test)]
            super::cost_probe::mark("dc.classify");
            let space = self.durable_log.direct_address_space(runtime.clone())?;
            #[cfg(test)]
            super::cost_probe::mark("dc.address_space");
            let permit = runtime.begin_user_transaction_region()?;
            #[cfg(test)]
            super::cost_probe::mark("dc.permit");
            let mut bases = BTreeMap::new();
            let mut pins = DirectSourcePins::default();
            for &object in self.staged_objects.keys() {
                let source = runtime
                    .persistent_object_directory_entry(object)?
                    .and_then(|entry| entry.record_source);
                #[cfg(test)]
                super::cost_probe::mark("dc.directory");
                let source = match source {
                    Some(source) => Some(source),
                    None if objects.live_slot(object).is_ok() => {
                        objects.persistent_record_source(object)?
                    }
                    None => None,
                };
                if let Some(source) = source {
                    let record = space.reference_at_record_offset(
                        source.location.data_record_offset,
                        DirectSourceAdmission::User(&permit),
                    )?;
                    ensure!(record.identity() == object, "direct base identity mismatch");
                    bases.insert(object, record.reference());
                    pins.retain(record)?;
                }
                #[cfg(test)]
                super::cost_probe::mark("dc.resolve_pin");
            }
            self.ext.chain_bases = bases;
            self.ext.chain_source_pins = pins;
        }
        let rewrites_local_handles = mode == DirectCommitMode::NativeGraph
            && self.direct_commit_rewrites_local_handles(objects)?;
        let gate_objects = if mode == DirectCommitMode::NativeGraph && !rewrites_local_handles {
            self.direct_commit_gate_objects(objects)?
        } else {
            None
        };
        self.ext.chain_gate_objects = gate_objects
            .as_ref()
            .map(|objects| objects.iter().copied().collect());
        let prepared = PreparedDirectCommit {
            mode,
            backend: self.durable_log.publication_plan_identity(),
            transaction,
            rewrites_local_handles,
            gate_objects: gate_objects.map(Arc::from),
        };
        #[cfg(test)]
        super::cost_probe::mark("dc.rewrites");
        Ok(prepared)
    }

    /// Whether every staged object is a committed persistent object that the
    /// selected logging scheme overwrites in place (its home) and nothing
    /// else of the commit enters the direct graph: no local or escaped
    /// object, no promotion, no root change. Only in-place schemes on a log
    /// that writes homes (`HOMES_NEED_IN_PLACE_LOG`: such a scheme never
    /// creates a chain successor of an existing object) qualify.
    fn direct_commit_writes_only_homes(&self, objects: &ObjectTable) -> Result<bool> {
        if !crate::runtime::transaction::derived::HOMES_NEED_IN_PLACE_LOG
            || !self.durable_log.supports_in_place_object_homes()
            || self.staged_objects.is_empty()
            || !self.local_object_table.slots.is_empty()
            || !self.escaped_objects.is_empty()
            || !self.pending_in_place_promotions().is_empty()
        {
            return Ok(false);
        }
        for &object in self.staged_objects.keys() {
            // `ObjectTable::object_home_update` finds a home only through the
            // slot's mapped record source; without one the object would be
            // published as a new version.
            if self.allocated_objects.contains(&object)
                || !objects.is_persistent(object)?
                || objects.persistent_record_source(object)?.is_none()
            {
                return Ok(false);
            }
        }
        Ok(self.staged_persistent_root_delta(objects)?.roots.is_empty())
    }

    /// The written objects (ascending) when the commit may take per-object
    /// gates: every staged object has a chain base (a committed persistent
    /// record, so it is an append, never a birth), and the commit has no
    /// transaction-local, escaped or promoted object and changes no root,
    /// global or table element. `None` otherwise (the exclusive gate).
    fn direct_commit_gate_objects(&self, objects: &ObjectTable) -> Result<Option<Vec<ObjectId>>> {
        if self.staged_objects.is_empty()
            || !self.local_object_table.slots.is_empty()
            || !self.escaped_objects.is_empty()
            || !self.staged_globals.is_empty()
            || !self.staged_table_elements.is_empty()
            || !self.pending_in_place_promotions().is_empty()
            || self
                .staged_objects
                .keys()
                .any(|object| !self.ext.chain_bases.contains_key(object))
            || !self.staged_persistent_root_delta(objects)?.roots.is_empty()
        {
            return Ok(None);
        }
        Ok(Some(self.staged_objects.keys().copied().collect()))
    }

    fn direct_commit_rewrites_local_handles(&self, objects: &ObjectTable) -> Result<bool> {
        let promotions = self.pending_in_place_promotions();
        for &object in self.staged_objects.keys() {
            if !self.ext.chain_bases.contains_key(&object)
                && (promotions.contains(&object) || objects.is_persistent(object)?)
            {
                return Ok(true);
            }
        }
        Ok(false)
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

    /// In-place homes (design D1, `HomeAddressing::finalize_home_updates`):
    /// encode each home's staged after-image with durable references, once
    /// the commit's publications are appended. A reference to an object this
    /// commit published (a promotion) takes the word of the appended record;
    /// any other reference takes the word of its target's home, resolved as a
    /// publication resolves an existing edge target.
    pub(crate) fn finalize_direct_home_images(
        &mut self,
        objects: &mut ObjectTable,
        publications: &[persist::PendingPublication],
        markers: &[PendingCommitLogEntry],
        homes: &mut [super::super::object_table::ObjectHomeUpdate],
    ) -> Result<()> {
        if homes.is_empty() {
            return Ok(());
        }
        ensure!(
            !self.durable_log.is_volatile(),
            "in-place object homes need a durable log"
        );
        let targets = self.direct_publication_targets(publications, markers)?;
        for home in homes.iter_mut() {
            let image = persist::direct_graph::durable_home_image(&home.before, &home.after, |object| {
                if let Some(&raw) = targets.get(&object) {
                    return Ok(raw);
                }
                let raw = self
                    .direct_persistent_reference_for_object(objects, object)?
                    .with_context(|| {
                        format!("in-place home references {object:?}, which has no persistent record")
                    })?;
                Ok(raw)
            })?;
            home.after = image;
        }
        Ok(())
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
            DirectRef::Null
            | DirectRef::I31(_)
            | DirectRef::Extern(_)
            | DirectRef::Persistent(_) => Ok(raw),
            DirectRef::Volatile(_) => {
                // A volatile word whose mapping is gone names an object that
                // was aborted or freed (a host root may keep such a handle
                // alive). It cannot be a target of this publication, so keep
                // the word: later use reports the stale handle, as in the
                // object-table build, which has no relocation pass.
                let Some(object) = self.known_object_id_for_transaction_ref_handle(objects, raw)
                else {
                    return Ok(raw);
                };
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

/// Exception payload names (`ExternAddressing::EXCEPTION_PAYLOAD_CONVERTS`).
///
/// A native exception object lives on the ordinary GC heap, where no commit
/// inventory looks. Its transactional payload fields therefore hold the
/// object-table name of each reference, never a physical word:
///
/// | word at `throw` | payload name | word at catch |
/// |---|---|---|
/// | null | 0 | null |
/// | i31 | the same odd immediate | the same i31 |
/// | Store extern bridge handle `h` (even, below `0x8000_0000`) | `h` | the same bridge |
/// | volatile object handle `h` | `h` | the object's current word (persistent once promoted) |
/// | persistent word | the object's transaction ref handle | the object's newest committed record |
///
/// Handles are never reused after retirement, and finalization re-associates
/// an escaping local object's handle with its retained object (the `throw_ref`
/// libcall marks the local objects a payload names, in every mode). So a name
/// survives commits, promotion, forward-chain publication and moving GC; a
/// name whose object is gone resolves to a stale handle that fails on use.
impl TransactionState {
    pub(crate) fn direct_exception_payload_word(
        &mut self,
        object_table: &mut ObjectTable,
        raw: TransactionRefBits,
        is_reserved_live_ref_raw: impl Fn(u32) -> bool,
    ) -> Result<u32> {
        match DirectRef::decode(raw)? {
            DirectRef::Null => Ok(0),
            // An i31 immediate is its own name: it fits 32 bits.
            DirectRef::I31(value) => Ok(u32::try_from(ObjectTable::encode_raw_i31_ref(value))?),
            // Store extern bridge handles lie below the object handle space.
            DirectRef::Extern(handle) => Ok(handle),
            DirectRef::Volatile(handle) => Ok(handle),
            DirectRef::Persistent(_) => {
                let object = match self.ext.exception_payload_identities.get(&raw) {
                    Some(&object) => object,
                    None => {
                        let object = self.direct_object_id_for_ref(object_table, raw)?;
                        let memo = &mut self.ext.exception_payload_identities;
                        if memo.len() >= EXCEPTION_PAYLOAD_IDENTITY_MEMO {
                            memo.clear();
                        }
                        memo.insert(raw, object);
                        object
                    }
                };
                // A live slot is required: the object must still exist.
                object_table
                    .transaction_ref_handle_for_object_id_avoiding(object, is_reserved_live_ref_raw)
            }
        }
    }

    pub(crate) fn direct_exception_payload_ref(
        &mut self,
        object_table: &mut ObjectTable,
        word: u32,
        is_reserved_live_ref_raw: impl Fn(u32) -> bool,
    ) -> Result<TransactionRefBits> {
        if word == 0 {
            return Ok(0);
        }
        if ObjectTable::is_raw_i31_ref(u64::from(word)) {
            return DirectRef::I31(ObjectTable::decode_raw_i31_ref(u64::from(word))?).as_raw();
        }
        // A transaction-local object keeps the handle it was thrown with.
        if self
            .local_object_table
            .known_object_id_for_transaction_ref_handle(word)
            .is_some()
        {
            return DirectRef::Volatile(word).as_raw();
        }
        if let Some(object) = object_table.known_object_id_for_transaction_ref_handle(word) {
            // A volatile object's word is its handle; only a persistent object
            // (promoted since the throw, or thrown as one) needs its record.
            if !object_table.is_persistent(object)? {
                return DirectRef::Volatile(word).as_raw();
            }
            return self.transaction_ref_handle_for_object_id_avoiding(
                object_table,
                object,
                is_reserved_live_ref_raw,
            );
        }
        if word < super::super::object_value::FIRST_TRANSACTION_OBJECT_REF_HANDLE {
            DirectRef::Extern(word).as_raw()
        } else {
            // The object is gone (aborted, or collected while the exception
            // was held across a quiescent boundary). Handles are never
            // reused, so the stale word fails on use and names nothing else.
            DirectRef::Volatile(word).as_raw()
        }
    }
}

#[cfg(test)]
mod commit_plan_tests;
