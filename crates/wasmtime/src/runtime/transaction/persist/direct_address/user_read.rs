//! User-admitted immutable facts, bounded post-pin block proofs, fresh cells.
//!
//! No cached mapped pointer or strict backend snapshot is retained. Records
//! retain actual admission and either an independent source lease or a private
//! collective binding. Escaping collective facts never retain admission.
use super::read_bytes::{copy_exact, copy_range};
use super::*;
use crate::runtime::transaction::commit_record::CommitState;
use crate::runtime::transaction::direct_chain::DirectChainReadCertificate;
use crate::runtime::transaction::persist::direct_chain_format::{
    self, AUX_ALLOCATION_BYTES, CHAIN_RECORD_FLAG, VersionMetadata,
};
use crate::runtime::vm::block_region::{
    DIRECT_DATA_CHUNK_MAGIC, DirectBlockMeta, DirectDataChunkHeader, DirectRegionHeader,
};
use core::cell::{Cell, OnceCell, RefCell};
use std::sync::Mutex;

#[cfg(test)]
pub(crate) mod mechanisms {
    use core::cell::Cell;

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub(crate) struct Snapshot {
        pub(crate) sessions: u64,
        pub(crate) records: u64,
        pub(crate) header_checks: u64,
        pub(crate) frame_exports: u64,
        pub(crate) mapped_copies: u64,
    }

    std::thread_local! {
        static COUNTS: Cell<Snapshot> = Cell::new(Snapshot::default());
    }

    fn note(update: impl FnOnce(&mut Snapshot)) {
        COUNTS.with(|counts| {
            let mut value = counts.get();
            update(&mut value);
            counts.set(value);
        });
    }

    pub(crate) fn snapshot() -> Snapshot {
        COUNTS.with(Cell::get)
    }
    pub(super) fn session() {
        note(|s| s.sessions += 1);
    }
    pub(super) fn record() {
        note(|s| s.records += 1);
    }
    pub(super) fn header_check() {
        note(|s| s.header_checks += 1);
    }
    pub(super) fn frame_export() {
        note(|s| s.frame_exports += 1);
    }
    pub(crate) fn mapped_copy() {
        note(|s| s.mapped_copies += 1);
    }
}

mod collective;
use collective::{CollectiveBinding, FrameMemo, SelectionProof};
#[allow(unused_imports)]
pub(crate) use collective::{
    DirectBorrowedRead, DirectBorrowedView, DirectCollectiveFacts, DirectFrameFacts,
    DirectSelectedFacts, DirectSelectionKey, DirectSelectionOutcome,
};

#[derive(Clone, Debug)]
pub(crate) struct DirectUserAddressSpace(Arc<UserDescriptor>);

#[derive(Debug)]
struct UserDescriptor {
    source: Arc<dyn MappedRegionSource>,
    key: StorageCoordinationKey,
    incarnation: StorageIncarnation,
    runtime: TransactionRegionRuntime,
    /// Same-generation physical framing carried across collective segments.
    frame_memo: Mutex<FrameMemo>,
    #[cfg(test)]
    counters: ReadCounters,
}

#[derive(Clone, Copy, Debug)]
struct Geometry {
    header: DirectRegionHeader,
    bytes: usize,
    table: usize,
}

#[derive(Debug)]
struct ReadSession<'a> {
    descriptor: DirectUserAddressSpace,
    permit: &'a UserTransactionRegionPermit,
    geometry: SessionGeometry,
    collective: Option<Arc<CollectiveBinding>>,
}

#[derive(Debug)]
enum SessionGeometry {
    Leased(Mutex<Geometry>),
    Collective(Arc<Mutex<Geometry>>),
}

impl SessionGeometry {
    fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, Geometry>> {
        match self {
            Self::Leased(geometry) => geometry.lock(),
            Self::Collective(geometry) => geometry.lock(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct DirectUserReadScope<'a> {
    session: Arc<ReadSession<'a>>,
}

#[derive(Debug)]
pub(crate) struct DirectUserRecord<'a> {
    session: Arc<ReadSession<'a>>,
    reference: PersistentDirectRef,
    protection: RecordSourceProtection,
    start: usize,
    end: usize,
    chunk_tail: usize,
    outer: TxDataRecordHeader,
    header: TxObjectHeader,
    array_length: Option<u32>,
    metadata: OnceCell<VersionMetadata>,
    certificate: OnceCell<DirectChainReadCertificate>,
    blocks: RefCell<[Option<u32>; 4]>,
    next_block: Cell<usize>,
    selection: Option<SelectionProof>,
    /// The descriptor's frame memo already holds these exact facts
    /// (including filled metadata and certificate); exporting skips the memo.
    memo_fresh: Cell<bool>,
}

#[derive(Debug)]
enum RecordSourceProtection {
    Leased(SourceLease),
    Collective(SourceKey),
}

impl RecordSourceProtection {
    fn key(&self) -> SourceKey {
        match self {
            Self::Leased(lease) => lease.key(),
            Self::Collective(key) => *key,
        }
    }
}

impl DirectUserAddressSpace {
    pub(crate) fn from_strict(strict: DirectAddressSpace) -> Self {
        Self(Arc::new(UserDescriptor {
            source: strict.0.source.clone(),
            key: strict.0.storage_key.clone(),
            incarnation: strict.0.incarnation,
            runtime: strict.0.runtime.clone(),
            frame_memo: Mutex::new(FrameMemo::default()),
            #[cfg(test)]
            counters: ReadCounters::default(),
        }))
    }

    pub(crate) fn matches_runtime(&self, runtime: &TransactionRegionRuntime) -> bool {
        self.0.runtime.same_instance(runtime)
    }

    pub(crate) fn scope<'a>(
        &self,
        permit: &'a UserTransactionRegionPermit,
    ) -> Result<DirectUserReadScope<'a>> {
        self.0.runtime.validate_user_admission(permit)?;
        self.0
            .runtime
            .storage_execution_owner()?
            .validate(&self.0.key)?;
        let geometry = Geometry::read(&self.0)?;
        #[cfg(test)]
        mechanisms::session();
        Ok(DirectUserReadScope {
            session: Arc::new(ReadSession {
                descriptor: self.clone(),
                permit,
                geometry: SessionGeometry::Leased(Mutex::new(geometry)),
                collective: None,
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn counters(&self) -> DirectReadCounters {
        let counters = &self.0.counters;
        DirectReadCounters {
            resolved: counters.resolved.load(Ordering::Relaxed),
            record_ranges: counters.record_ranges.load(Ordering::Relaxed),
            record_bytes: counters.record_bytes.load(Ordering::Relaxed),
            projected_slots: counters.projected_slots.load(Ordering::Relaxed),
        }
    }
}

impl Geometry {
    fn read(descriptor: &UserDescriptor) -> Result<Self> {
        let header =
            DirectRegionHeader::from_bytes(copy_exact::<48>(&*descriptor.source, 0, |_| {})?)?;
        crate::runtime::vm::block_region::validate_direct_region_geometry(header)?;
        ensure!(
            header.storage_incarnation == descriptor.incarnation,
            "direct user region identity changed"
        );
        let bytes = (header.num_blocks as usize)
            .checked_mul(BLOCK_SIZE)
            .context("direct user region capacity overflow")?;
        let table = (header.block_table_start_block as usize)
            .checked_mul(BLOCK_SIZE)
            .context("direct user metadata base overflow")?;
        let table_bytes = (header.block_table_block_count as usize)
            .checked_mul(BLOCK_SIZE)
            .context("direct user metadata capacity overflow")?;
        ensure!(
            table >= BLOCK_SIZE
                && (header.num_blocks as usize)
                    .checked_mul(DirectBlockMeta::BYTE_LEN)
                    .is_some_and(|n| n <= table_bytes)
                && table
                    .checked_add(table_bytes)
                    .is_some_and(|end| end <= bytes),
            "direct user metadata table outside published region"
        );
        ensure!(
            descriptor
                .source
                .storage_coordination_key_for_range(0, bytes)?
                == Some((descriptor.key.clone(), 0)),
            "direct user region backing changed"
        );
        Ok(Self {
            header,
            bytes,
            table,
        })
    }
}

impl ReadSession<'_> {
    fn geometry_for(&self, end: usize) -> Result<Geometry> {
        let old = *self
            .geometry
            .lock()
            .map_err(|_| crate::format_err!("direct user geometry lock poisoned"))?;
        if end <= old.bytes {
            return Ok(old);
        }
        // Refresh outside the geometry mutex and all byte callbacks. Remapping
        // precedes publication; only the header's capacity authorizes a target.
        crate::runtime::transaction::read_cost_event!(GeometryRefresh);
        let fresh = Geometry::read(&self.descriptor.0)?;
        ensure!(
            fresh.header.num_blocks >= old.header.num_blocks
                && fresh.header.block_table_start_block == old.header.block_table_start_block
                && fresh.header.block_table_block_count == old.header.block_table_block_count
                && fresh.header.metadata_descs_start_block == old.header.metadata_descs_start_block
                && fresh.header.metadata_descs_block_count == old.header.metadata_descs_block_count,
            "direct user geometry was rebound"
        );
        ensure!(
            end <= fresh.bytes,
            "direct range exceeds published region capacity"
        );
        let mut geometry = self
            .geometry
            .lock()
            .map_err(|_| crate::format_err!("direct user geometry lock poisoned"))?;
        if fresh.bytes > geometry.bytes {
            *geometry = fresh;
        }
        Ok(*geometry)
    }

    fn block_meta(&self, block: u32) -> Result<DirectBlockMeta> {
        crate::runtime::transaction::read_cost_event!(BlockProof);
        let end = (block as usize)
            .checked_add(1)
            .and_then(|n| n.checked_mul(BLOCK_SIZE))
            .context("direct block extent overflow")?;
        let geometry = self.geometry_for(end)?;
        let at = (block as usize)
            .checked_mul(DirectBlockMeta::BYTE_LEN)
            .and_then(|n| geometry.table.checked_add(n))
            .context("direct block metadata offset overflow")?;
        DirectBlockMeta::from_bytes(copy_exact::<32>(&*self.descriptor.0.source, at, |_| {})?)
    }
}

impl<'a> DirectUserReadScope<'a> {
    pub(crate) fn reference_at_record_offset(&self, offset: u64) -> Result<DirectUserRecord<'a>> {
        let absolute = usize::try_from(offset).context("direct offset exceeds usize")?;
        let block = u32::try_from(absolute / BLOCK_SIZE)?;
        let generation = self.session.block_meta(block)?.generation;
        self.resolve(PersistentDirectRef::new(offset, generation)?)
    }

    pub(crate) fn resolve_with_cached_identity(
        &self,
        reference: PersistentDirectRef,
        identity: ObjectId,
    ) -> Result<DirectUserRecord<'a>> {
        let record = self.resolve(reference)?;
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            ensure!(
                record.identity() == identity,
                "direct reference cached identity does not match child header"
            );
        }
        Ok(record)
    }

    pub(crate) fn resolve(&self, reference: PersistentDirectRef) -> Result<DirectUserRecord<'a>> {
        if let Some(record) = self.memo_frame(reference)? {
            return Ok(record);
        }
        crate::runtime::transaction::read_cost_event!(FrameResolve);
        let start =
            usize::try_from(reference.file_offset()).context("direct offset exceeds usize")?;
        self.session.geometry_for(
            start
                .checked_add(OUTER_BYTES)
                .context("direct prefix overflow")?,
        )?;
        let block = u32::try_from(start / BLOCK_SIZE)?;
        let span = self.session.block_meta(block)?;
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            ensure!(
                span.is_active_or_sealed()?
                    && span.kind()? == GcBlockKind::ObjectData
                    && span.generation == reference.generation(),
                "stale direct block generation or kind"
            );
        }
        let head = self.session.block_meta(span.chunk_start)?;
        let descriptor = &self.session.descriptor.0;
        let key = SourceKey {
            incarnation_high: descriptor.incarnation.high,
            incarnation_low: descriptor.incarnation.low,
            region: 0,
            chunk: span.chunk_start,
            span_blocks: head.chunk_blocks,
            generation: reference.generation(),
        };
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            key.validate()?;
        }
        let protection = if self.session.collective.is_some() {
            RecordSourceProtection::Collective(key)
        } else {
            crate::runtime::transaction::read_cost_event!(SourceLease);
            RecordSourceProtection::Leased(
                descriptor
                    .runtime
                    .acquire_source_lease(key, self.session.permit)?,
            )
        };
        // All provisional allocation facts are checked again AFTER acquiring
        // the lease, or under clean collective admission. Only these protected
        // facts may seed the four-block cache.
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            let pinned_head = self.session.block_meta(key.chunk)?;
            validate_block(pinned_head, key)?;
        }
        let base = (key.chunk as usize)
            .checked_mul(BLOCK_SIZE)
            .context("direct chunk offset overflow")?;
        let capacity = (key.span_blocks as usize)
            .checked_mul(BLOCK_SIZE)
            .context("direct chunk capacity overflow")?;
        let chunk_end = base
            .checked_add(capacity)
            .context("direct chunk extent overflow")?;
        self.session.geometry_for(chunk_end)?;
        ensure!(
            start >= base && start < chunk_end,
            "direct record outside leased chunk"
        );
        // Unchecked diagnostics bound records by chunk capacity, not the
        // durable chunk tail, and skip the chunk header read.
        let chunk_tail = if crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            chunk_end
        } else {
            let chunk = DirectDataChunkHeader::from_bytes(copy_exact::<28>(
                &*descriptor.source,
                base,
                |_| {},
            )?)?;
            let tail = (chunk.tail_block_delta as usize)
                .checked_mul(BLOCK_SIZE)
                .and_then(|n| n.checked_add(chunk.tail_in_block as usize))
                .context("direct tail overflow")?;
            ensure!(
                chunk.magic == DIRECT_DATA_CHUNK_MAGIC
                    && chunk.chunk_blocks == key.span_blocks
                    && (chunk.tail_in_block as usize) < BLOCK_SIZE
                    && tail <= capacity
                    && start.checked_sub(base).is_some_and(|n| n >= 28),
                "direct record outside durable chunk tail"
            );
            base.checked_add(tail)
                .context("direct tail offset overflow")?
        };
        // Private provisional framing: callers never receive a record until
        // its exact complete allocation has replaced this chunk-tail bound.
        #[cfg(test)]
        mechanisms::record();
        let mut record = DirectUserRecord {
            session: self.session.clone(),
            reference,
            protection,
            start,
            end: chunk_tail,
            chunk_tail,
            outer: TxDataRecordHeader {
                logical_id: 0,
                version: 0,
                kind: 0,
                role: 0,
                payload_len: 0,
                type_info: 0,
            },
            header: TxObjectHeader {
                record_len: 0,
                object_id: 0,
                version: 0,
                kind: 0,
                flags: 0,
                type_layout_id: 0,
            },
            array_length: None,
            metadata: OnceCell::new(),
            certificate: OnceCell::new(),
            blocks: RefCell::new([Some(key.chunk), None, None, None]),
            next_block: Cell::new(1),
            selection: None,
            memo_fresh: Cell::new(false),
        };
        let outer = TxDataRecordHeader::from_bytes(&record.read_exact::<24>(start)?)?;
        let (domain, object) = unpack_object_granule_id(outer.logical_id)?;
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            ensure!(
                outer.role()? == GcDataRecordRole::TObjectPub
                    && outer.kind == domain as u16
                    && matches!(
                        domain,
                        PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray
                    ),
                "direct source is not an object publication"
            );
            ensure!(
                outer.payload_len as usize >= size_of::<TxObjectHeader>(),
                "direct object record is shorter than its header"
            );
        }
        let object_end = start
            .checked_add(OUTER_BYTES)
            .and_then(|n| n.checked_add(outer.payload_len as usize))
            .context("direct outer record length overflow")?;
        record.check_extent(start, object_end.checked_sub(start).unwrap())?;
        let inner_at = start
            .checked_add(OUTER_BYTES)
            .context("direct object header offset overflow")?;
        let header = TxObjectHeader::read_from_prefix(&record.read_exact::<32>(inner_at)?)?;
        #[cfg(test)]
        mechanisms::header_check();
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            ensure!(
                header.flags & DIRECT_OBJECT_RECORD_FLAG != 0
                    && header.flags & CHAIN_RECORD_FLAG != 0,
                "persistent object requires the direct-offset chain format"
            );
            ensure!(
                header.object_id == object
                    && header.object_id < (1 << 60)
                    && header.version == outer.version
                    && header.type_layout_id == outer.type_info
                    && header.record_len == u64::from(outer.payload_len),
                "direct object header mismatch"
            );
            ensure!(
                (domain == PackedGranuleDomain::TStruct
                    && header.kind == ObjectKind::Struct as u16)
                    || (domain == PackedGranuleDomain::TArray
                        && header.kind == ObjectKind::Array as u16),
                "direct object kind mismatch"
            );
            TypeLayoutId::new(header.type_layout_id)
                .context("direct object layout cannot be zero")?;
        }
        let end = object_end
            .checked_add(AUX_ALLOCATION_BYTES)
            .context("direct record length overflow")?;
        // A target may start in the captured prefix and END beyond it. Refresh
        // on this complete allocation, never just on its starting address.
        self.session.geometry_for(end)?;
        record.check_extent(start, end.checked_sub(start).unwrap())?;
        record.outer = outer;
        record.header = header;
        record.end = end;
        if domain == PackedGranuleDomain::TArray {
            ensure!(
                header.record_len >= size_of::<TxArrayHeader>() as u64,
                "direct array record is shorter than its header"
            );
            record.array_length = Some(u32::from_le_bytes(
                record.read_range_exact::<4>(size_of::<TxObjectHeader>())?,
            ));
        }
        project_object_record(header, record.array_length, ObjectRead::Payload)?;
        #[cfg(test)]
        descriptor.counters.resolved.fetch_add(1, Ordering::Relaxed);
        Ok(record)
    }

    pub(crate) fn select_version_from(
        &self,
        record: DirectUserRecord<'a>,
        snapshot: u64,
    ) -> Result<Option<DirectUserRecord<'a>>> {
        match self.select_version_with_budget(record, snapshot, None)? {
            DirectSelectionOutcome::Selected(record) => Ok(record),
            DirectSelectionOutcome::StrictFallback => {
                unreachable!("unbounded direct navigation exhausted a budget")
            }
        }
    }

    fn select_version_with_budget(
        &self,
        mut record: DirectUserRecord<'a>,
        snapshot: u64,
        budget: Option<&Cell<usize>>,
    ) -> Result<DirectSelectionOutcome<'a>> {
        ensure!(
            Arc::ptr_eq(&self.session, &record.session),
            "direct record belongs to another read session"
        );
        // A new selection cannot inherit an older context's selected proof.
        record.selection = None;
        let Some(mut record) = self.tail_with_budget(record, budget)? else {
            return Ok(DirectSelectionOutcome::StrictFallback);
        };
        let identity = record.identity();
        loop {
            let metadata = record.version_metadata()?;
            let certificate = record.read_certificate()?;
            if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
                ensure!(
                    certificate.position.ordinal().is_some(),
                    "detached E member cannot navigate a current chain"
                );
            }
            crate::runtime::transaction::read_cost_event!(OutcomeCheck);
            match certificate.outcome.state() {
                CommitState::Committed(timestamp) => {
                    if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
                        ensure!(
                            timestamp == metadata.timestamp,
                            "direct version timestamp differs from shared decision"
                        );
                    }
                    if timestamp <= snapshot {
                        return Ok(DirectSelectionOutcome::Selected(Some(record)));
                    }
                }
                CommitState::Pending | CommitState::Aborted => {}
            }
            let DirectRef::Persistent(previous) = DirectRef::decode_durable(metadata.predecessor)?
            else {
                ensure!(metadata.predecessor == 0, "non-object direct predecessor");
                return Ok(DirectSelectionOutcome::Selected(None));
            };
            if !take_navigation_step(budget) {
                return Ok(DirectSelectionOutcome::StrictFallback);
            }
            crate::runtime::transaction::read_cost_event!(PredecessorHop);
            let predecessor = self.resolve_with_cached_identity(previous, identity)?;
            if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
                ensure!(
                    certificate
                        .position
                        .strictly_after(&predecessor.read_certificate()?.position)?,
                    "direct predecessor does not decrease the authenticated chain"
                );
            }
            record = predecessor;
        }
    }

    pub(crate) fn tail_from(&self, anchor: DirectUserRecord<'a>) -> Result<DirectUserRecord<'a>> {
        self.tail_with_budget(anchor, None)?
            .context("unbounded direct navigation exhausted a budget")
    }

    fn tail_with_budget(
        &self,
        anchor: DirectUserRecord<'a>,
        budget: Option<&Cell<usize>>,
    ) -> Result<Option<DirectUserRecord<'a>>> {
        ensure!(
            Arc::ptr_eq(&self.session, &anchor.session),
            "direct record belongs to another read session"
        );
        let anchor_position = anchor.read_certificate()?.position;
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            ensure!(
                anchor_position.ordinal().is_some(),
                "detached E member cannot navigate a current chain"
            );
        }
        let observed = anchor.successor()?;
        let DirectRef::Persistent(first) = DirectRef::decode_durable(observed)? else {
            ensure!(observed == 0, "non-object direct successor");
            return Ok(Some(anchor));
        };
        if !take_navigation_step(budget) {
            return Ok(None);
        }
        let identity = anchor.identity();
        crate::runtime::transaction::read_cost_event!(ForwardHop);
        let mut record = self.resolve_with_cached_identity(first, identity)?;
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            ensure!(
                record
                    .read_certificate()?
                    .position
                    .strictly_after(&anchor_position)?,
                "direct first successor does not advance the authenticated chain"
            );
        }
        loop {
            let raw = record.successor()?;
            let DirectRef::Persistent(next) = DirectRef::decode_durable(raw)? else {
                ensure!(raw == 0, "non-object direct successor");
                let target = record.reference().as_raw();
                if target != observed {
                    crate::runtime::transaction::read_cost_event!(ShortcutAttempt);
                    // Admission freezes the certificate epoch. Keep source
                    // and tail protection through the optional native CAS:
                    // independent leases or this scope's collective guard.
                    let source_now = self
                        .session
                        .descriptor
                        .0
                        .runtime
                        .direct_chain()
                        .read_certificate(
                            anchor.version_metadata()?.publication,
                            anchor.reference().as_raw(),
                            identity,
                        )?;
                    if source_now.position.epoch() == anchor_position.epoch()
                        && source_now.position.ordinal() == anchor_position.ordinal()
                        && record
                            .read_certificate()?
                            .position
                            .strictly_after(&source_now.position)?
                    {
                        let descriptor = &self.session.descriptor.0;
                        let owner = descriptor.runtime.storage_execution_owner()?;
                        descriptor
                            .source
                            .try_replace_rebuildable_forward_cell_with_owner(
                                anchor.forward_cell_offset()?,
                                observed,
                                target,
                                &owner,
                            )?;
                    }
                }
                return Ok(Some(record));
            };
            if !take_navigation_step(budget) {
                return Ok(None);
            }
            crate::runtime::transaction::read_cost_event!(ForwardHop);
            let successor = self.resolve_with_cached_identity(next, identity)?;
            if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
                ensure!(
                    successor
                        .read_certificate()?
                        .position
                        .strictly_after(&record.read_certificate()?.position)?,
                    "direct successor does not advance the authenticated chain"
                );
            }
            record = successor;
        }
    }
}

fn take_navigation_step(budget: Option<&Cell<usize>>) -> bool {
    match budget {
        Some(budget) if budget.get() == 0 => false,
        Some(budget) => {
            budget.set(budget.get() - 1);
            true
        }
        None => true,
    }
}

fn validate_block(meta: DirectBlockMeta, key: SourceKey) -> Result<()> {
    ensure!(
        meta.is_active_or_sealed()?
            && meta.kind()? == GcBlockKind::ObjectData
            && meta.chunk_start == key.chunk
            && meta.chunk_blocks == key.span_blocks
            && meta.generation == key.generation,
        "direct record span generation changed"
    );
    Ok(())
}

impl DirectUserRecord<'_> {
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

    pub(crate) fn version_metadata(&self) -> Result<VersionMetadata> {
        if let Some(metadata) = self.metadata.get() {
            return Ok(*metadata);
        }
        let at = self
            .end
            .checked_sub(AUX_ALLOCATION_BYTES)
            .context("direct auxiliary offset underflow")?;
        let metadata =
            direct_chain_format::metadata_from_aux(self.outer, &self.read_exact::<64>(at)?)?;
        let _ = self.metadata.set(metadata);
        self.memo_fresh.set(false);
        Ok(metadata)
    }

    fn read_certificate(&self) -> Result<&DirectChainReadCertificate> {
        if let Some(certificate) = self.certificate.get() {
            return Ok(certificate);
        }
        crate::runtime::transaction::read_cost_event!(CertificateLookup);
        let certificate = self
            .session
            .descriptor
            .0
            .runtime
            .direct_chain()
            .read_certificate(
                self.version_metadata()?.publication,
                self.reference.as_raw(),
                self.identity(),
            )?;
        let _ = self.certificate.set(certificate);
        // Carry the newly looked-up certificate (and metadata) to later
        // same-generation segments, e.g. for an anchor that is never exported.
        self.memo_fresh.set(false);
        self.memoize_collective();
        Ok(self.certificate.get().unwrap())
    }

    pub(crate) fn forward_cell_offset(&self) -> Result<usize> {
        self.version_metadata()?;
        let aux_base = self
            .end
            .checked_sub(AUX_ALLOCATION_BYTES)
            .context("direct auxiliary offset underflow")?;
        direct_chain_format::forward_cell_offset(aux_base)
    }

    pub(crate) fn successor(&self) -> Result<u64> {
        crate::runtime::transaction::read_cost_event!(ForwardLoad);
        let at = self.forward_cell_offset()?;
        self.validate_range(at, 8)?;
        let raw = self
            .session
            .descriptor
            .0
            .source
            .load_rebuildable_forward_cell(at)?;
        self.copied(8);
        if !crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            ensure!(
                matches!(
                    DirectRef::decode_durable(raw)?,
                    DirectRef::Null | DirectRef::Persistent(_)
                ),
                "invalid direct successor word"
            );
        }
        Ok(raw)
    }

    fn check_extent(&self, absolute: usize, len: usize) -> Result<()> {
        let end = absolute.checked_add(len).context("direct range overflow")?;
        ensure!(
            absolute >= self.start && end <= self.end && end <= self.chunk_tail,
            "direct record outside durable chunk tail"
        );
        Ok(())
    }

    fn validate_range(&self, absolute: usize, len: usize) -> Result<()> {
        self.check_extent(absolute, len)?;
        // Unchecked diagnostics keep the extent bound but skip block proofs.
        if len == 0 || crate::runtime::transaction::UNCHECKED_DIRECT_AUTHENTICATION {
            return Ok(());
        }
        let last = absolute
            .checked_add(len - 1)
            .context("direct range overflow")?
            / BLOCK_SIZE;
        for block in absolute / BLOCK_SIZE..=last {
            crate::runtime::transaction::read_cost_event!(RangeBlockCheck);
            let block = u32::try_from(block)?;
            if self.blocks.borrow().contains(&Some(block)) {
                continue;
            }
            validate_block(self.session.block_meta(block)?, self.protection.key())?;
            let slot = self.next_block.get();
            self.blocks.borrow_mut()[slot] = Some(block);
            self.next_block.set((slot + 1) % 4);
        }
        Ok(())
    }

    fn copied(&self, len: usize) {
        #[cfg(test)]
        {
            let counters = &self.session.descriptor.0.counters;
            counters.record_ranges.fetch_add(1, Ordering::Relaxed);
            counters
                .record_bytes
                .fetch_add(len as u64, Ordering::Relaxed);
        }
        #[cfg(not(test))]
        let _ = len;
    }

    pub(crate) fn read_exact<const N: usize>(&self, absolute: usize) -> Result<[u8; N]> {
        self.validate_range(absolute, N)?;
        copy_exact(&*self.session.descriptor.0.source, absolute, |n| {
            self.copied(n)
        })
    }

    fn inner_absolute(&self, offset: usize, len: usize) -> Result<usize> {
        let end = offset
            .checked_add(len)
            .context("direct object range overflow")?;
        ensure!(
            end <= usize::try_from(self.header.record_len)?,
            "direct object range out of bounds"
        );
        self.start
            .checked_add(OUTER_BYTES)
            .and_then(|n| n.checked_add(offset))
            .context("direct object range offset overflow")
    }

    pub(crate) fn read_range_exact<const N: usize>(&self, offset: usize) -> Result<[u8; N]> {
        self.read_exact(self.inner_absolute(offset, N)?)
    }

    pub(crate) fn read_range(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        let absolute = self.inner_absolute(offset, len)?;
        self.validate_range(absolute, len)?;
        copy_range(&*self.session.descriptor.0.source, absolute, len, |n| {
            self.copied(n)
        })
    }

    /// A copy of the record's whole object frame (what an in-place image of
    /// it holds), for a validated read (`VersionStore::current_read`).
    pub(crate) fn frame_bytes(&self) -> Result<Vec<u8>> {
        self.read_range(0, usize::try_from(self.header.record_len)?)
    }

    /// [`Self::read`] answered from `image` instead of the mapped home: the
    /// object frame of this record's newest committed version when the home
    /// lags it (delayed install, `VersionStore::CURRENT_IN_STORE`). The image
    /// is the durable encoding the install will write (references are direct
    /// slots), and it keeps the home's object and array headers.
    pub(crate) fn read_image(
        &self,
        image: &[u8],
        request: ObjectRead,
    ) -> Result<DirectObjectReadResult> {
        ensure!(
            u64::try_from(image.len())? == self.header.record_len
                && TxObjectHeader::read_from_prefix(image)? == self.header,
            "in-place object image does not match its home"
        );
        let slice = |offset: usize, len: usize| {
            offset
                .checked_add(len)
                .and_then(|end| image.get(offset..end))
                .context("in-place object image range out of bounds")
        };
        match project_object_record(self.header, self.array_length, request)? {
            ObjectRecordProjection::Value { offset } => Ok(DirectObjectReadResult::Value(
                decode_direct_value(slice(offset, VALUE_BYTES)?)?,
            )),
            ObjectRecordProjection::ArrayLen { offset, length } => {
                let actual = u32::from_le_bytes(slice(offset, 4)?.try_into().unwrap());
                ensure!(
                    usize::try_from(actual)? == length,
                    "direct array length changed"
                );
                Ok(DirectObjectReadResult::Len(length))
            }
            ObjectRecordProjection::Payload { offset, elements } => {
                let len = elements
                    .checked_mul(VALUE_BYTES)
                    .context("direct payload size overflow")?;
                let mut values = Vec::new();
                values.try_reserve_exact(elements)?;
                for bytes in slice(offset, len)?.chunks_exact(VALUE_BYTES) {
                    values.push(decode_direct_value(bytes)?);
                }
                Ok(DirectObjectReadResult::Payload(values))
            }
        }
    }

    pub(crate) fn read(&self, request: ObjectRead) -> Result<DirectObjectReadResult> {
        match project_object_record(self.header, self.array_length, request)? {
            ObjectRecordProjection::Value { offset } => {
                let value = decode_direct_value(&self.read_range_exact::<VALUE_BYTES>(offset)?)?;
                #[cfg(test)]
                self.session
                    .descriptor
                    .0
                    .counters
                    .projected_slots
                    .fetch_add(1, Ordering::Relaxed);
                Ok(DirectObjectReadResult::Value(value))
            }
            ObjectRecordProjection::ArrayLen { offset, length } => {
                let actual = u32::from_le_bytes(self.read_range_exact::<4>(offset)?);
                ensure!(
                    usize::try_from(actual)? == length,
                    "direct array length changed"
                );
                Ok(DirectObjectReadResult::Len(length))
            }
            ObjectRecordProjection::Payload { offset, elements } => {
                let len = elements
                    .checked_mul(VALUE_BYTES)
                    .context("direct payload size overflow")?;
                let bytes = self.read_range(offset, len)?;
                let mut values = Vec::new();
                values.try_reserve_exact(elements)?;
                for bytes in bytes.chunks_exact(VALUE_BYTES) {
                    values.push(decode_direct_value(bytes)?);
                }
                Ok(DirectObjectReadResult::Payload(values))
            }
        }
    }
}
