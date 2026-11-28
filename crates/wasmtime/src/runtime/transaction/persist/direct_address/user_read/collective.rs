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
    /// Collective generation observed with this segment's admission.
    generation: u64,
}

/// Physical framing of published records, carried from one collective
/// segment of a descriptor to the next segment that observes the SAME
/// collective generation (see
/// `TransactionRegionRuntime::collective_source_admission_generation`).
///
/// Entries are exactly the facts `resolve` derives from immutable bytes and
/// block metadata under collective admission, plus the immutable version
/// metadata and the chain certificate. Neither can change without bumping the
/// generation: retirement, reuse, relocation, recovery install and allocator
/// replacement all do. The certificate's outcome is a live shared record, so
/// a later terminal decision is observed. The forward cell is never cached.
///
/// Entries hold no binding, permit, lease, pin or mapped pointer. Carrying
/// them grants nothing: every attachment still runs inside an admitted
/// segment, and language permission, staging, selection and CC checks are
/// repeated by the caller on every read.
#[derive(Debug, Default)]
pub(super) struct FrameMemo {
    generation: u64,
    geometry: Option<Geometry>,
    entries: Vec<MemoFrame>,
    next: usize,
}

const FRAME_MEMO_CAPACITY: usize = 64;

#[derive(Clone, Debug)]
struct MemoFrame {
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

impl FrameMemo {
    /// `u64::MAX` is the saturated, never-reusable generation.
    fn usable(&mut self, generation: u64) -> bool {
        if generation == u64::MAX || generation < self.generation {
            return false;
        }
        if generation > self.generation {
            crate::runtime::transaction::read_cost_event!(FrameMemoReset);
            self.generation = generation;
            self.geometry = None;
            self.entries.clear();
            self.next = 0;
        }
        true
    }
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
        let Some(generation) = self
            .0
            .runtime
            .collective_source_admission_generation(guard)?
        else {
            return Ok(None);
        };
        if !crate::runtime::transaction::UNCHECKED_DIRECT_ADMISSION {
            self.0
                .runtime
                .storage_execution_owner()?
                .validate(&self.0.key)?;
        }
        // Geometry only grows within a generation and `geometry_for` refreshes
        // on any range beyond it, so an earlier same-generation capture is a
        // valid starting prefix.
        let carried = self.with_frame_memo(generation, |memo| memo.geometry);
        let geometry = match carried {
            Some(geometry) => {
                crate::runtime::transaction::read_cost_event!(FrameMemoGeometry);
                geometry
            }
            None => {
                let geometry = Geometry::read(&self.0)?;
                self.with_frame_memo(generation, |memo| memo.geometry = Some(geometry));
                geometry
            }
        };
        Ok(Some(DirectCollectiveFacts {
            binding: Arc::new(CollectiveBinding {
                descriptor: self.clone(),
                guard: Arc::downgrade(guard),
                nonce,
                geometry: Arc::new(Mutex::new(geometry)),
                generation,
            }),
        }))
    }

    /// Runs `f` on the memo only if `generation` is current (resetting it
    /// when a newer generation is first seen). A poisoned memo is ignored.
    fn with_frame_memo<T: Default>(
        &self,
        generation: u64,
        f: impl FnOnce(&mut FrameMemo) -> T,
    ) -> T {
        let Ok(mut memo) = self.0.frame_memo.lock() else {
            return T::default();
        };
        if !memo.usable(generation) {
            return T::default();
        }
        f(&mut memo)
    }

    /// Stopped-mutator poll boundary for a segment whose actual permit was
    /// never released. This repeats, under the coordination lock, every
    /// admission condition a fresh `begin_collective` would establish: open
    /// unpoisoned user admission, no active GC, no retirement or quarantine
    /// intent, and the unchanged storage execution owner. It authenticates no
    /// frame, selection or payload; those stay bound to this exact guard and
    /// nonce and keep their own per-read checks. `Ok(false)` or an error means
    /// the caller must perform the ordinary release/reacquire handoff.
    // Called at every stopped-mutator poll of a read loop: keep it inlinable
    // into the poll path in other codegen units (an unrelated change of
    // module sizes once left it out of line there, +5-9 % on MVCC reads).
    #[inline]
    pub(crate) fn revalidate_collective(
        &self,
        guard: &Arc<UserTransactionRegionPermit>,
        segment: &DirectCollectiveFacts,
        nonce: u64,
    ) -> Result<bool> {
        let binding = &segment.binding;
        if crate::runtime::transaction::UNCHECKED_DIRECT_ADMISSION {
            return Ok(true);
        }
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
        if !crate::runtime::transaction::UNCHECKED_DIRECT_ADMISSION {
            ensure!(
                binding.nonce == nonce
                    && Weak::ptr_eq(&binding.guard, &Arc::downgrade(guard))
                    && Arc::ptr_eq(&self.0, &binding.descriptor.0),
                "collective direct scope has a foreign guard, source or segment"
            );
        }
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
}

fn check_borrowed_binding(
    binding: &Arc<CollectiveBinding>,
    collective: &DirectCollectiveFacts,
    permit: &Arc<UserTransactionRegionPermit>,
    nonce: u64,
) -> Result<()> {
    if crate::runtime::transaction::UNCHECKED_DIRECT_ADMISSION {
        return Ok(());
    }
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
    #[cfg(test)]
    pub(crate) fn original_reference(&self) -> PersistentDirectRef {
        self.proof.anchor
    }
    #[cfg(test)]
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
        if crate::runtime::transaction::UNCHECKED_DIRECT_ADMISSION {
            return Ok(());
        }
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
            memo_fresh: Cell::new(false),
        })
    }

    /// A same-generation memoized frame for `reference`, attached to this
    /// collective scope. Leased scopes never consult the memo.
    pub(super) fn memo_frame(
        &self,
        reference: PersistentDirectRef,
    ) -> Result<Option<DirectUserRecord<'a>>> {
        let Some(binding) = self.session.collective.as_ref() else {
            return Ok(None);
        };
        let Some(frame) = self.session.descriptor.with_frame_memo(binding.generation, |memo| {
            memo.entries
                .iter()
                .find(|entry| entry.reference == reference)
                .cloned()
        }) else {
            crate::runtime::transaction::read_cost_event!(FrameMemoMiss);
            return Ok(None);
        };
        crate::runtime::transaction::read_cost_event!(FrameMemoHit);
        // Defence in depth: the complete allocation lies in this segment's
        // published prefix (refreshing the prefix if it grew).
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            self.session.geometry_for(frame.end)?;
        }
        let complete = frame.metadata.is_some() && frame.certificate.is_some();
        Ok(Some(DirectUserRecord {
            session: self.session.clone(),
            reference: frame.reference,
            protection: RecordSourceProtection::Collective(frame.key),
            start: frame.start,
            end: frame.end,
            chunk_tail: frame.chunk_tail,
            outer: frame.outer,
            header: frame.header,
            array_length: frame.array_length,
            metadata: frame.metadata.map(OnceCell::from).unwrap_or_default(),
            certificate: frame.certificate.map(OnceCell::from).unwrap_or_default(),
            blocks: RefCell::new(frame.blocks),
            next_block: Cell::new(frame.next_block),
            selection: None,
            memo_fresh: Cell::new(complete),
        }))
    }

    #[cfg(test)]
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
        if !self.memo_fresh.get() {
            self.memoize(binding, key);
        }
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

    /// `memoize` for a collectively protected record of this session.
    pub(super) fn memoize_collective(&self) {
        if self.memo_fresh.get() {
            return;
        }
        if let (Some(binding), RecordSourceProtection::Collective(key)) =
            (self.session.collective.as_ref(), &self.protection)
        {
            if core::ptr::eq(binding.guard.as_ptr(), self.session.permit) {
                self.memoize(binding, *key);
            }
        }
    }

    /// Publish (or refresh) this collectively framed record in the
    /// descriptor's same-generation memo. Never fails the caller.
    fn memoize(&self, binding: &CollectiveBinding, key: SourceKey) {
        let frame = MemoFrame {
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
        };
        self.session
            .descriptor
            .with_frame_memo(binding.generation, |memo| {
                if let Some(entry) = memo
                    .entries
                    .iter_mut()
                    .find(|entry| entry.reference == frame.reference)
                {
                    *entry = frame;
                } else if memo.entries.len() < FRAME_MEMO_CAPACITY {
                    memo.entries.push(frame);
                } else {
                    let slot = memo.next;
                    memo.entries[slot] = frame;
                    memo.next = (slot + 1) % FRAME_MEMO_CAPACITY;
                }
            });
        self.memo_fresh.set(true);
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

#[cfg(all(test, feature = "transaction-address-offset"))]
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
        strict: DirectAddressSpace,
        outcomes: Vec<Arc<CommitRecord>>,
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
            Self::new_shape(length, None, false)
        }

        pub(super) fn array(elements: usize) -> Result<Self> {
            Self::new_shape(1, Some(elements), false)
        }

        /// A chain whose last member's publication is still pending, as
        /// another per-object holder's appended member is.
        fn with_pending_tail(length: u32) -> Result<Self> {
            Self::new_shape(length, None, true)
        }

        fn new_shape(length: u32, array_elements: Option<usize>, pending_tail: bool) -> Result<Self> {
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
            let mut outcomes = Vec::new();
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
                if !(pending_tail && transaction == length) {
                    outcome.commit(u64::from(transaction))?;
                }
                outcomes.push(outcome.clone());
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
            let strict = log.direct_address_space(runtime.clone())?;
            let reader = DirectUserAddressSpace::from_strict(strict.clone());
            Ok(Self {
                _directory: directory,
                _attachment: attachment,
                runtime,
                reader,
                words,
                strict,
                outcomes,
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

    /// `RefDecided`: the reference tail of an object another commit is
    /// appending to stops before the pending member, from any start; the
    /// physical tail does not; once the member is decided the walk passes it.
    #[test]
    fn a_reference_tail_stops_before_a_pending_member() -> Result<()> {
        let fixture = Fixture::with_pending_tail(3)?;
        let permit = fixture.runtime.begin_user_transaction_region()?;
        let admission = DirectSourceAdmission::User(&permit);
        let space = &fixture.strict;
        let words = &fixture.words;
        assert_eq!(space.tail_before_pending(words[0], admission)?.reference(), words[1]);
        assert_eq!(space.tail_before_pending(words[1], admission)?.reference(), words[1]);
        // A walk that starts at the pending member cannot stop before it;
        // callers start at a decided base (the directory names only decided
        // members).
        assert_eq!(space.tail_before_pending(words[2], admission)?.reference(), words[2]);
        assert_eq!(space.tail(words[1], admission)?.reference(), words[2]);
        // An aborted member is decided: it routes aliases, the walk passes it.
        fixture.outcomes[2].abort()?;
        assert_eq!(space.tail_before_pending(words[0], admission)?.reference(), words[2]);
        assert_eq!(space.tail_before_pending(words[1], admission)?.reference(), words[2]);
        Ok(())
    }

    /// A committed tail is reached as before.
    #[test]
    fn a_reference_tail_of_a_decided_chain_is_its_tail() -> Result<()> {
        let fixture = Fixture::new(4)?;
        let permit = fixture.runtime.begin_user_transaction_region()?;
        let admission = DirectSourceAdmission::User(&permit);
        for &start in &fixture.words {
            assert_eq!(
                fixture.strict.tail_before_pending(start, admission)?.reference(),
                fixture.words[3]
            );
        }
        Ok(())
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
    fn frame_memo_carries_framing_only_to_same_generation_collective_segments() -> Result<()> {
        let fixture = Fixture::new(2)?;
        let resolve_in_new_segment = |nonce| -> Result<(u64, DirectObjectReadResult)> {
            let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
            let segment = fixture.reader.begin_collective(&guard, nonce)?.unwrap();
            let scope = fixture.reader.collective_scope(&guard, &segment, nonce)?;
            let before = fixture.reader.counters().resolved;
            let record = scope.resolve(fixture.words[0])?;
            let value = record.read(ObjectRead::StructField(0))?;
            // Exporting publishes the frame to the descriptor's memo.
            record.frame_facts()?;
            assert_eq!(fixture.live_leases()?, 0);
            Ok((fixture.reader.counters().resolved - before, value))
        };
        assert_eq!(resolve_in_new_segment(30)?, (1, scalar(1)));
        // No admission closure in between: the next segment reuses framing.
        assert_eq!(resolve_in_new_segment(31)?, (0, scalar(1)));
        assert_eq!(resolve_in_new_segment(32)?, (0, scalar(1)));
        // Any GC admission closes user admission and starts a new generation.
        drop(fixture.runtime.begin_persistent_gc()?);
        assert_eq!(resolve_in_new_segment(33)?, (1, scalar(1)));
        assert_eq!(resolve_in_new_segment(34)?, (0, scalar(1)));
        // So does a durable-GC latch that never made GC active.
        fixture.runtime.set_durable_gc_pending(true)?;
        fixture.runtime.set_durable_gc_pending(false)?;
        assert_eq!(resolve_in_new_segment(35)?, (1, scalar(1)));
        // Leased scopes never consult the memo and keep their own lease.
        let guard = fixture.runtime.begin_user_transaction_region()?;
        let before = fixture.reader.counters().resolved;
        let leased = fixture.reader.scope(&guard)?;
        let record = leased.resolve(fixture.words[0])?;
        assert_eq!(fixture.reader.counters().resolved - before, 1);
        assert_eq!(fixture.live_leases()?, 1);
        drop(record);
        Ok(())
    }

    #[test]
    fn frame_memo_hit_still_navigates_live_forward_cells() -> Result<()> {
        // The memo holds immutable framing and certificates, never successor
        // cells: a memoized anchor still reaches its current tail.
        let fixture = Fixture::new(2)?;
        let key = DirectSelectionKey::new(1, u64::MAX, 0, 0);
        for nonce in [40, 41] {
            let guard = Arc::new(fixture.runtime.begin_user_transaction_region()?);
            let segment = fixture.reader.begin_collective(&guard, nonce)?.unwrap();
            let scope = fixture.reader.collective_scope(&guard, &segment, nonce)?;
            let anchor = scope.resolve(fixture.words[0])?;
            let selected = scope.select_version_from_keyed(anchor, &key)?.unwrap();
            assert_eq!(selected.reference(), fixture.words[1]);
            assert_eq!(selected.read(ObjectRead::StructField(0))?, scalar(2));
            selected.selected_facts()?;
        }
        Ok(())
    }

    #[test]
    fn collective_generation_advances_on_every_admission_closure() -> Result<()> {
        let fixture = Fixture::new(1)?;
        let generation = || -> Result<u64> {
            let guard = fixture.runtime.begin_user_transaction_region()?;
            Ok(fixture
                .runtime
                .collective_source_admission_generation(&guard)?
                .unwrap())
        };
        let mut last = generation()?;
        assert_eq!(generation()?, last, "user segments alone never advance it");
        let mut advanced = |label: &str| -> Result<()> {
            let next = generation()?;
            assert!(next > last, "{label} did not advance the generation");
            last = next;
            Ok(())
        };
        drop(fixture.runtime.begin_persistent_gc()?);
        advanced("persistent GC")?;
        fixture.runtime.set_durable_gc_pending(true)?;
        fixture.runtime.set_durable_gc_pending(false)?;
        advanced("durable GC latch")?;
        drop(fixture.runtime.begin_direct_reference_relocation()?);
        advanced("direct reference relocation")?;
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
            frame_memo: Default::default(),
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
        // The budget counts hops, not resolutions: the predecessor's framing
        // (`words[1]`) is reused from the descriptor memo populated by the
        // first navigation, so only the unseen tail is parsed again.
        let before = fixture.reader.counters().resolved;
        let key = DirectSelectionKey::new(1, 1, 0, 0);
        let outcome =
            scope.select_version_from_keyed_bounded(scope.resolve(fixture.words[2])?, &key, 1)?;
        assert!(matches!(outcome, DirectSelectionOutcome::StrictFallback));
        assert_eq!(fixture.reader.counters().resolved - before, 1);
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
