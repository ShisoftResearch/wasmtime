//! Owned, non-authorizing snapshots for one admitted mutator segment.
//!
//! Every attachment borrows the actual guard again. Weak guard identity keeps
//! an expired allocation from being confused with a later guard (physical ABA)
//! without keeping user admission alive. No facts contain a source lease or
//! mapped pointer, and no selected fact can be minted by a caller-supplied key.
use super::*;
use std::sync::Weak;

#[path = "borrowed.rs"]
mod borrowed;
pub(crate) use borrowed::{DirectBorrowedRead, DirectBorrowedView};

#[derive(Debug)]
pub(super) struct CollectiveBinding {
    descriptor: DirectUserAddressSpace,
    guard: Weak<UserTransactionRegionPermit>,
    nonce: u64,
    geometry: Arc<Mutex<Geometry>>,
}

#[derive(Clone, Debug)]
pub(crate) struct DirectCollectiveFacts {
    binding: Arc<CollectiveBinding>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectSelectionKey {
    tx: u64,
    snapshot: u64,
    workspace: u64,
    read_version: u64,
}

impl DirectSelectionKey {
    pub(crate) fn new(tx: u64, snapshot: u64, workspace: u64, read_version: u64) -> Self {
        Self {
            tx,
            snapshot,
            workspace,
            read_version,
        }
    }

    pub(crate) fn snapshot(&self) -> u64 {
        self.snapshot
    }

    pub(crate) fn read_version(&self) -> u64 {
        self.read_version
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DirectFrameFacts {
    binding: Arc<CollectiveBinding>,
    reference: PersistentDirectRef,
    key: SourceKey,
    start: usize,
    end: usize,
    chunk_tail: usize,
    outer: TxDataRecordHeader,
    header: TxObjectHeader,
    array_length: Option<u32>,
    metadata: Option<VersionMetadata>,
    certificate: Option<DirectChainReadCertificate>,
    blocks: [Option<u32>; 4],
    next_block: usize,
}

#[derive(Clone, Debug)]
pub(super) struct SelectionProof {
    anchor: PersistentDirectRef,
    key: DirectSelectionKey,
}

#[derive(Clone, Debug)]
pub(crate) struct DirectSelectedFacts {
    frame: DirectFrameFacts,
    proof: SelectionProof,
}

#[derive(Debug)]
pub(crate) enum DirectSelectionOutcome<'a> {
    Selected(Option<DirectUserRecord<'a>>),
    StrictFallback,
}

impl DirectUserAddressSpace {
    pub(crate) fn begin_collective(
        &self,
        guard: &Arc<UserTransactionRegionPermit>,
        nonce: u64,
    ) -> Result<Option<DirectCollectiveFacts>> {
        crate::runtime::transaction::read_cost_event!(CollectiveBegin);
        if !self.0.runtime.ensure_collective_source_admission(guard)? {
            return Ok(None);
        }
        self.0
            .runtime
            .storage_execution_owner()?
            .validate(&self.0.key)?;
        let geometry = Geometry::read(&self.0)?;
        Ok(Some(DirectCollectiveFacts {
            binding: Arc::new(CollectiveBinding {
                descriptor: self.clone(),
                guard: Arc::downgrade(guard),
                nonce,
                geometry: Arc::new(Mutex::new(geometry)),
            }),
        }))
    }

    /// Stopped-mutator poll boundary for a segment whose actual permit was
    /// never released. This repeats, under the coordination lock, every
    /// admission condition a fresh `begin_collective` would establish: open
    /// unpoisoned user admission, no active GC, no retirement or quarantine
    /// intent, and the unchanged storage execution owner. It authenticates no
    /// frame, selection or payload; those stay bound to this exact guard and
    /// nonce and keep their own per-read checks. `Ok(false)` or an error means
    /// the caller must perform the ordinary release/reacquire handoff.
    pub(crate) fn revalidate_collective(
        &self,
        guard: &Arc<UserTransactionRegionPermit>,
        segment: &DirectCollectiveFacts,
        nonce: u64,
    ) -> Result<bool> {
        let binding = &segment.binding;
        ensure!(
            binding.nonce == nonce
                && Weak::ptr_eq(&binding.guard, &Arc::downgrade(guard))
                && Arc::ptr_eq(&self.0, &binding.descriptor.0),
            "collective direct revalidation has a foreign guard, source or segment"
        );
        if !self.0.runtime.ensure_collective_source_admission(guard)? {
            return Ok(false);
        }
        self.0
            .runtime
            .storage_execution_owner()?
            .validate(&self.0.key)?;
        Ok(true)
    }

    pub(crate) fn collective_scope<'a>(
        &self,
        guard: &'a Arc<UserTransactionRegionPermit>,
        segment: &DirectCollectiveFacts,
        nonce: u64,
    ) -> Result<DirectUserReadScope<'a>> {
        let binding = &segment.binding;
        ensure!(
            binding.nonce == nonce
                && Weak::ptr_eq(&binding.guard, &Arc::downgrade(guard))
                && Arc::ptr_eq(&self.0, &binding.descriptor.0),
            "collective direct scope has a foreign guard, source or segment"
        );
        self.0.runtime.validate_user_admission(guard)?;
        #[cfg(test)]
        mechanisms::session();
        Ok(DirectUserReadScope {
            session: Arc::new(ReadSession {
                descriptor: self.clone(),
                permit: guard,
                geometry: SessionGeometry::Collective(binding.geometry.clone()),
                collective: Some(binding.clone()),
            }),
        })
    }
}

impl DirectFrameFacts {
    /// Cached framing identifies a physical receiver only while its exact
    /// collective guard/source/nonce binding remains admitted. No scope,
    /// certificate clone, metadata callback or mapping pointer is constructed.
    pub(crate) fn checked_identity(
        &self,
        collective: &DirectCollectiveFacts,
        permit: &Arc<UserTransactionRegionPermit>,
        nonce: u64,
        original: PersistentDirectRef,
    ) -> Result<ObjectId> {
        check_borrowed_binding(&self.binding, collective, permit, nonce)?;
        ensure!(
            self.reference == original,
            "direct receiver facts change original reference"
        );
        Ok(self.identity())
    }

    pub(crate) fn reference(&self) -> PersistentDirectRef {
        self.reference
    }
    pub(crate) fn identity(&self) -> ObjectId {
        ObjectId {
            object_index: self.header.object_id,
        }
    }
    pub(crate) fn kind(&self) -> ObjectKind {
        if self.array_length.is_some() {
            ObjectKind::Array
        } else {
            ObjectKind::Struct
        }
    }
    pub(crate) fn record_version(&self) -> u32 {
        self.header.version
    }
    pub(crate) fn type_layout_id(&self) -> TypeLayoutId {
        TypeLayoutId::new(self.header.type_layout_id).unwrap()
    }
}

fn check_borrowed_binding(
    binding: &Arc<CollectiveBinding>,
    collective: &DirectCollectiveFacts,
    permit: &Arc<UserTransactionRegionPermit>,
    nonce: u64,
) -> Result<()> {
    ensure!(
        Arc::ptr_eq(binding, &collective.binding)
            && binding.nonce == nonce
            && core::ptr::eq(binding.guard.as_ptr(), Arc::as_ptr(permit)),
        "borrowed direct view has a foreign guard, source or segment"
    );
    binding
        .descriptor
        .0
        .runtime
        .validate_user_admission_fast(permit)?;
    Ok(())
}

impl DirectSelectedFacts {
    pub(crate) fn original_reference(&self) -> PersistentDirectRef {
        self.proof.anchor
    }
    pub(crate) fn reference(&self) -> PersistentDirectRef {
        self.frame.reference
    }
    pub(crate) fn identity(&self) -> ObjectId {
        self.frame.identity()
    }
    pub(crate) fn key(&self) -> DirectSelectionKey {
        self.proof.key
    }
}

impl<'a> DirectUserReadScope<'a> {
    fn check_collective_binding(&self, binding: &Arc<CollectiveBinding>) -> Result<()> {
        let current = self
            .session
            .collective
            .as_ref()
            .context("direct facts require collective source admission")?;
        ensure!(
            Arc::ptr_eq(current, binding)
                && current.nonce == binding.nonce
                && Arc::ptr_eq(&self.session.descriptor.0, &binding.descriptor.0)
                && core::ptr::eq(binding.guard.as_ptr(), self.session.permit),
            "direct facts belong to another collective guard, source or segment"
        );
        Ok(())
    }

    pub(crate) fn attach_frame(&self, facts: &DirectFrameFacts) -> Result<DirectUserRecord<'a>> {
        self.check_collective_binding(&facts.binding)?;
        #[cfg(test)]
        mechanisms::record();
        let metadata = OnceCell::new();
        if let Some(value) = facts.metadata {
            let _ = metadata.set(value);
        }
        let certificate = OnceCell::new();
        if let Some(value) = &facts.certificate {
            let _ = certificate.set(value.clone());
        }
        Ok(DirectUserRecord {
            session: self.session.clone(),
            reference: facts.reference,
            protection: RecordSourceProtection::Collective(facts.key),
            start: facts.start,
            end: facts.end,
            chunk_tail: facts.chunk_tail,
            outer: facts.outer,
            header: facts.header,
            array_length: facts.array_length,
            metadata,
            certificate,
            blocks: RefCell::new(facts.blocks),
            next_block: Cell::new(facts.next_block),
            selection: None,
        })
    }

    pub(crate) fn select_version_from_keyed(
        &self,
        record: DirectUserRecord<'a>,
        key: &DirectSelectionKey,
    ) -> Result<Option<DirectUserRecord<'a>>> {
        // This is the only factory for new selection proofs. The caller still
        // checks staged writes and read permission/CC before selection or reuse.
        let anchor = record.reference();
        let selected = self.select_version_from(record, key.snapshot)?;
        Ok(selected.map(|mut record| {
            record.selection = Some(SelectionProof { anchor, key: *key });
            record
        }))
    }

    /// At most `max_hops` physical successor/predecessor acquisitions combined.
    /// Exhaustion never mints a selected proof and drops all walking records.
    pub(crate) fn select_version_from_keyed_bounded(
        &self,
        record: DirectUserRecord<'a>,
        key: &DirectSelectionKey,
        max_hops: usize,
    ) -> Result<DirectSelectionOutcome<'a>> {
        let anchor = record.reference();
        let budget = Cell::new(max_hops);
        match self.select_version_with_budget(record, key.snapshot, Some(&budget))? {
            DirectSelectionOutcome::Selected(Some(mut record)) => {
                record.selection = Some(SelectionProof { anchor, key: *key });
                Ok(DirectSelectionOutcome::Selected(Some(record)))
            }
            other => Ok(other),
        }
    }

    pub(crate) fn attach_selected(
        &self,
        facts: &DirectSelectedFacts,
        original: PersistentDirectRef,
        key: &DirectSelectionKey,
    ) -> Result<DirectUserRecord<'a>> {
        ensure!(
            facts.proof.anchor == original && facts.proof.key == *key,
            "direct selection belongs to another original reference or read context"
        );
        let mut record = self.attach_frame(&facts.frame)?;
        record.selection = Some(facts.proof.clone());
        Ok(record)
    }
}

impl DirectUserRecord<'_> {
    pub(crate) fn frame_facts(&self) -> Result<DirectFrameFacts> {
        #[cfg(test)]
        mechanisms::frame_export();
        let binding = self
            .session
            .collective
            .as_ref()
            .context("leased direct records cannot export collective facts")?;
        ensure!(
            core::ptr::eq(binding.guard.as_ptr(), self.session.permit)
                && Arc::ptr_eq(&binding.descriptor.0, &self.session.descriptor.0),
            "direct record has a foreign collective guard or source"
        );
        let key = match &self.protection {
            RecordSourceProtection::Collective(key) => *key,
            RecordSourceProtection::Leased(_) => {
                bail!("leased direct records cannot export collective facts");
            }
        };
        Ok(DirectFrameFacts {
            binding: binding.clone(),
            reference: self.reference,
            key,
            start: self.start,
            end: self.end,
            chunk_tail: self.chunk_tail,
            outer: self.outer,
            header: self.header,
            array_length: self.array_length,
            metadata: self.metadata.get().copied(),
            certificate: self.certificate.get().cloned(),
            blocks: *self.blocks.borrow(),
            next_block: self.next_block.get(),
        })
    }

    pub(crate) fn selected_facts(&self) -> Result<DirectSelectedFacts> {
        let proof = self
            .selection
            .as_ref()
            .context("direct record has not passed keyed version selection")?;
        Ok(DirectSelectedFacts {
            frame: self.frame_facts()?,
            proof: proof.clone(),
        })
    }
}

// State stores these values independently of operation-local RefCell records.
const _: fn() = || {
    fn clone_send_sync<T: Clone + Send + Sync + core::fmt::Debug>() {}
    clone_send_sync::<DirectCollectiveFacts>();
    clone_send_sync::<DirectFrameFacts>();
    clone_send_sync::<DirectSelectedFacts>();
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::ObjectPayload;
    use crate::runtime::transaction::commit_record::CommitRecord;
    use crate::runtime::transaction::direct_chain::{DirectChainAppend, DirectPublicationKey};
    use crate::runtime::transaction::object_heap::encode_object_record_for_test;
    use crate::runtime::transaction::persist::{
        DirectPublicationPlan, PendingPublication, StreamPublisher, TxDurableLog,
    };
    use crate::runtime::transaction::region_runtime::RegionStoreAttachment;

    pub(crate) struct Fixture {
        _directory: tempfile::TempDir,
        _attachment: RegionStoreAttachment,
        pub(crate) runtime: TransactionRegionRuntime,
        pub(crate) reader: DirectUserAddressSpace,
        pub(crate) words: Vec<PersistentDirectRef>,
    }

    impl DirectUserAddressSpace {
        // Keep the collective module private; other regression modules can use
        // the inferred fixture type through this test-only constructor.
        pub(crate) fn collective_fixture_for_test(length: u32) -> Result<Fixture> {
            Fixture::new(length)
        }
    }

    impl Fixture {
        pub(super) fn new(length: u32) -> Result<Self> {
            Self::new_shape(length, None)
        }

        pub(super) fn array(elements: usize) -> Result<Self> {
            Self::new_shape(1, Some(elements))
        }

        fn new_shape(length: u32, array_elements: Option<usize>) -> Result<Self> {
            let directory = tempfile::tempdir()?;
            let runtime = TransactionRegionRuntime::default();
            let attachment = runtime.attach_store_for_test();
            let mut log = TxDurableLog::create_file_backed_for_execution(
                &directory.path().join("collective"),
                64,
                None,
                runtime.storage_execution_owner()?,
            )?;
            // Restore allocator authority before the publication guard admits
            // users. Later targets observe the same initialized authority.
            log.bootstrap_publication_allocator(&runtime)?;
            let mut words = Vec::new();
            let mut previous = None;
            let object = ObjectId { object_index: 7 };
            let publication_admission = runtime.begin_direct_chain_publication(false)?;
            for transaction in 1..=length {
                let (domain, payload) = match array_elements {
                    Some(elements) => (
                        PackedGranuleDomain::TArray,
                        ObjectPayload::Array(vec![ObjectValue::I32(transaction as i32); elements]),
                    ),
                    None => (
                        PackedGranuleDomain::TStruct,
                        ObjectPayload::Struct(vec![ObjectValue::I32(transaction as i32)]),
                    ),
                };
                let body = encode_object_record_for_test(7, transaction, 101, &payload)?;
                let publication =
                    PendingPublication::persistent_object(domain, 7, transaction, 101, body)?;
                let target = log.prepare_publication_target(&runtime)?;
                let segment = runtime.acquire_log_segment()?;
                let binding = target.bind(&runtime, segment, transaction)?.1;
                let key = DirectPublicationKey {
                    stream: binding.stream_id(),
                    transaction,
                };
                let mut plan = DirectPublicationPlan {
                    timestamp: u64::from(transaction),
                    ..Default::default()
                };
                if let Some((word, _)) = previous {
                    plan.predecessors.insert(object, word);
                    plan.existing.insert(object, word);
                }
                let marker = {
                    let mut sink = log.bound_stream_sink(&binding)?;
                    let mut publisher =
                        StreamPublisher::new(&mut sink, binding.stream_id(), transaction)
                            .with_direct_chain(plan);
                    let markers = publisher
                        .publish_object_publications_before_commit_with_markers(&[publication])?;
                    let marker = markers[0];
                    publisher.publish_commit_lp(marker)?;
                    marker
                };
                let reference = PersistentDirectRef::new(
                    u64::from(marker.data_block) * BLOCK_SIZE as u64
                        + u64::from(marker.data_offset),
                    marker.data_block_generation,
                )?;
                let outcome = Arc::new(CommitRecord::pending());
                outcome.commit(u64::from(transaction))?;
                runtime.direct_chain().register_object_members(
                    key,
                    outcome,
                    [DirectChainAppend {
                        object,
                        raw: reference.as_raw(),
                        predecessor: previous.map(
                            |(word, key): (PersistentDirectRef, DirectPublicationKey)| {
                                (key, word.as_raw())
                            },
                        ),
                    }],
                )?;
                if let Some((word, _)) = previous {
                    let permit = runtime.begin_user_transaction_region()?;
                    log.direct_address_space(runtime.clone())?
                        .resolve(word, DirectSourceAdmission::User(&permit))?
                        .install_successor(reference.as_raw())?;
                }
                words.push(reference);
                previous = Some((reference, key));
            }
            drop(publication_admission);
            let reader =
                DirectUserAddressSpace::from_strict(log.direct_address_space(runtime.clone())?);
            Ok(Self {
                _directory: directory,
                _attachment: attachment,
                runtime,
                reader,
                words,
            })
        }

        pub(crate) fn native(
            &self,
        ) -> Result<crate::runtime::vm::block_region::FileBackedMemoryBlockRegion> {
            crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_with_execution_owner(
                &self._directory.path().join("collective"),
                Some(self.runtime.storage_execution_owner()?),
            )
        }

        pub(super) fn live_leases(&self) -> Result<usize> {
            Ok(self
                .runtime
                .source_lease_usage()?
                .map_or(0, |usage| usage.live_leases))
        }
    }

    fn scalar(value: i32) -> DirectObjectReadResult {
        DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(value)))
    }

    #[test]
    fn collective_frame_hit_has_no_lease_or_reauthentication_and_does_not_retain_guard()
    -> Result<()> {
        let fixture = Fixture::new(1)?;
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let weak = Arc::downgrade(&guard);
        let segment = fixture.reader.begin_collective(&guard, 11)?.unwrap();
        let facts = {
            let scope = fixture.reader.collective_scope(&guard, &segment, 11)?;
            let record = scope.resolve(fixture.words[0])?;
            assert_eq!(record.read(ObjectRead::StructField(0))?, scalar(1));
            assert_eq!(fixture.live_leases()?, 0);
            record.frame_facts()?
        };
        let before = fixture.reader.counters();
        for _ in 0..64 {
            let scope = fixture.reader.collective_scope(&guard, &segment, 11)?;
            let record = scope.attach_frame(&facts)?;
            assert_eq!(record.read(ObjectRead::StructField(0))?, scalar(1));
            assert_eq!(fixture.live_leases()?, 0);
        }
        let after = fixture.reader.counters();
        assert_eq!(after.resolved, before.resolved);
        assert_eq!(after.record_ranges - before.record_ranges, 64);
        assert_eq!(
            after.record_bytes - before.record_bytes,
            64 * VALUE_BYTES as u64
        );
        assert_eq!(Arc::strong_count(&guard), 1);
        drop(guard);
        assert!(weak.upgrade().is_none());
        // Segment/frame facts remain alive across GC admission and confer no
        // protection until reattached to their exact original live guard.
        let gc = fixture.runtime.begin_persistent_gc()?;
        assert_eq!(fixture.live_leases()?, 0);
        drop(gc);
        let other = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        assert!(
            fixture
                .reader
                .collective_scope(&other, &segment, 11)
                .is_err()
        );
        let replacement = fixture.reader.begin_collective(&other, 11)?.unwrap();
        let scope = fixture.reader.collective_scope(&other, &replacement, 11)?;
        assert!(scope.attach_frame(&facts).is_err());
        Ok(())
    }

    #[test]
    fn collective_facts_reject_nonce_source_and_segment_rebinding() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let other = Fixture::new(1)?;
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let segment = fixture.reader.begin_collective(&guard, 12)?.unwrap();
        let different_guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        assert!(
            fixture
                .reader
                .collective_scope(&different_guard, &segment, 12)
                .is_err()
        );
        // Even an independently created descriptor for the same actual source,
        // incarnation and runtime must not silently reuse this binding.
        let different_descriptor = DirectUserAddressSpace(Arc::new(UserDescriptor {
            source: fixture.reader.0.source.clone(),
            key: fixture.reader.0.key.clone(),
            incarnation: fixture.reader.0.incarnation,
            runtime: fixture.runtime.clone(),
            counters: ReadCounters::default(),
        }));
        assert!(
            different_descriptor
                .collective_scope(&guard, &segment, 12)
                .is_err()
        );
        assert!(
            fixture
                .reader
                .collective_scope(&guard, &segment, 13)
                .is_err()
        );
        assert!(other.reader.collective_scope(&guard, &segment, 12).is_err());
        let scope = fixture.reader.collective_scope(&guard, &segment, 12)?;
        let facts = scope.resolve(fixture.words[0])?.frame_facts()?;
        let next = fixture.reader.begin_collective(&guard, 13)?.unwrap();
        let next_scope = fixture.reader.collective_scope(&guard, &next, 13)?;
        assert!(next_scope.attach_frame(&facts).is_err());
        Ok(())
    }

    #[test]
    fn selected_facts_bind_original_reference_and_every_read_context_field() -> Result<()> {
        let fixture = Fixture::new(2)?;
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let segment = fixture.reader.begin_collective(&guard, 14)?.unwrap();
        let key = DirectSelectionKey::new(1, 2, 3, 4);
        let facts = {
            let scope = fixture.reader.collective_scope(&guard, &segment, 14)?;
            let initial = scope.resolve(fixture.words[0])?;
            assert!(initial.selected_facts().is_err());
            let selected = scope.select_version_from_keyed(initial, &key)?.unwrap();
            assert_eq!(selected.reference(), fixture.words[1]);
            selected.selected_facts()?
        };
        assert_eq!(facts.original_reference(), fixture.words[0]);
        assert_eq!(facts.reference(), fixture.words[1]);
        let scope = fixture.reader.collective_scope(&guard, &segment, 14)?;
        for changed in [
            DirectSelectionKey::new(2, 2, 3, 4),
            DirectSelectionKey::new(1, 3, 3, 4),
            DirectSelectionKey::new(1, 2, 4, 4),
            DirectSelectionKey::new(1, 2, 3, 5),
        ] {
            assert!(
                scope
                    .attach_selected(&facts, fixture.words[0], &changed)
                    .is_err()
            );
        }
        assert!(
            scope
                .attach_selected(&facts, fixture.words[1], &key)
                .is_err()
        );
        let before = fixture.reader.counters();
        for _ in 0..64 {
            let selected = scope.attach_selected(&facts, fixture.words[0], &key)?;
            assert_eq!(selected.read(ObjectRead::StructField(0))?, scalar(2));
            assert_eq!(fixture.live_leases()?, 0);
        }
        assert_eq!(fixture.reader.counters().resolved, before.resolved);
        assert_eq!(fixture.live_leases()?, 0);
        // An unkeyed reselection must not retain or mint this selected proof.
        let selected = scope.attach_selected(&facts, fixture.words[0], &key)?;
        let unkeyed = scope.select_version_from(selected, 1)?.unwrap();
        assert_eq!(unkeyed.reference(), fixture.words[0]);
        assert!(unkeyed.selected_facts().is_err());
        Ok(())
    }

    #[test]
    fn normal_scopes_stay_leased_and_cannot_export_or_attach_collective_facts() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let segment = fixture.reader.begin_collective(&guard, 15)?.unwrap();
        let collective = fixture.reader.collective_scope(&guard, &segment, 15)?;
        let facts = collective.resolve(fixture.words[0])?.frame_facts()?;
        let normal = fixture.reader.scope(&guard)?;
        assert!(normal.attach_frame(&facts).is_err());
        let record = normal.resolve(fixture.words[0])?;
        assert_eq!(fixture.live_leases()?, 1);
        assert!(record.frame_facts().is_err());
        assert!(record.selected_facts().is_err());
        drop(record);
        assert_eq!(fixture.live_leases()?, 0);
        Ok(())
    }

    #[test]
    fn managed_navigation_budget_covers_forward_and_backward_hops_without_minting_on_fallback()
    -> Result<()> {
        let fixture = Fixture::new(3)?;
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        let segment = fixture.reader.begin_collective(&guard, 16)?.unwrap();
        let scope = fixture.reader.collective_scope(&guard, &segment, 16)?;
        let before = fixture.reader.counters().resolved;
        let outcome = scope.select_version_from_keyed_bounded(
            scope.resolve(fixture.words[0])?,
            &DirectSelectionKey::new(1, 3, 0, 0),
            1,
        )?;
        assert!(matches!(outcome, DirectSelectionOutcome::StrictFallback));
        assert_eq!(fixture.reader.counters().resolved - before, 2);
        assert_eq!(fixture.live_leases()?, 0);
        // Starting at the true tail exercises only immutable back-navigation.
        let before = fixture.reader.counters().resolved;
        let key = DirectSelectionKey::new(1, 1, 0, 0);
        let outcome =
            scope.select_version_from_keyed_bounded(scope.resolve(fixture.words[2])?, &key, 1)?;
        assert!(matches!(outcome, DirectSelectionOutcome::StrictFallback));
        assert_eq!(fixture.reader.counters().resolved - before, 2);
        let outcome =
            scope.select_version_from_keyed_bounded(scope.resolve(fixture.words[2])?, &key, 2)?;
        let DirectSelectionOutcome::Selected(Some(selected)) = outcome else {
            panic!("two backward hops must finish");
        };
        assert_eq!(selected.reference(), fixture.words[0]);
        assert_eq!(
            selected.selected_facts()?.original_reference(),
            fixture.words[2]
        );
        assert_eq!(fixture.live_leases()?, 0);
        Ok(())
    }

    #[test]
    fn pending_and_quarantined_retirement_intents_refuse_collective_admission() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let key = {
            let user = fixture.runtime.begin_user_transaction_region()?;
            let scope = fixture.reader.scope(&user)?;
            let record = scope.resolve(fixture.words[0])?;
            let key = record.protection.key();
            drop(record);
            key
        };
        let gc = fixture.runtime.begin_persistent_gc()?;
        fixture.runtime.set_durable_gc_pending(true)?;
        let intent = fixture.runtime.begin_source_retirement(key, &gc)?;
        // Exercise the conservative source-intent gate independently of the
        // outer durable-GC latch. No backend retirement/reuse occurs here.
        fixture.runtime.set_durable_gc_pending(false)?;
        drop(gc);
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        assert!(fixture.reader.begin_collective(&guard, 17)?.is_none());
        drop(guard);
        drop(intent); // An unresolved retirement becomes quarantined.
        let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
        assert!(fixture.reader.begin_collective(&guard, 18)?.is_none());
        assert_eq!(fixture.live_leases()?, 0);
        Ok(())
    }

    #[test]
    fn collective_geometry_refreshes_published_growth_and_checks_new_block_metadata() -> Result<()>
    {
        use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;
        let directory = tempfile::tempdir()?;
        let runtime = TransactionRegionRuntime::default();
        let _attachment = runtime.attach_store_for_test();
        let owner = runtime.storage_execution_owner()?;
        let mut native = FileBackedMemoryBlockRegion::create_for_execution_owner(
            &directory.path().join("collective-growth"),
            64,
            owner.clone(),
        )?;
        let source = native.view().mapped_region_source().unwrap();
        owner.claim(vec![source.backing_lifetime_pin()?])?;
        let strict = DirectAddressSpace::from_mapped_regions(
            vec![MappedGcReadBackend::from_view(&native.view())?],
            native.view().storage_incarnation()?,
            runtime.clone(),
        )?;
        let reader = DirectUserAddressSpace::from_strict(strict);
        let guard = Arc::new(runtime.begin_user_transaction_region()?);
        let segment = reader.begin_collective(&guard, 19)?.unwrap();
        let scope = reader.collective_scope(&guard, &segment, 19)?;
        assert_eq!(scope.session.geometry_for(1)?.header.num_blocks, 64);
        native.grow_to_blocks(96)?;
        let new_block = scope.session.block_meta(64)?;
        assert_eq!(scope.session.geometry_for(1)?.header.num_blocks, 96);
        assert!(!new_block.is_active_or_sealed()?);
        // A mapped/published extension is not itself an object allocation or
        // a generation proof. Newly followed records must check its metadata.
        let reference = PersistentDirectRef::new(64 * BLOCK_SIZE as u64 + 28, 1)?;
        assert!(scope.resolve(reference).is_err());
        assert_eq!(reader.counters().resolved, 0);
        assert_eq!(
            runtime
                .source_lease_usage()?
                .map_or(0, |usage| usage.live_leases),
            0
        );
        // A later helper scope reuses the refreshed segment geometry safely.
        let next = reader.collective_scope(&guard, &segment, 19)?;
        assert_eq!(next.session.geometry_for(1)?.header.num_blocks, 96);
        Ok(())
    }
}
