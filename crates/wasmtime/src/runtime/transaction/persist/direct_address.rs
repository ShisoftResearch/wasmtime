//! Direct reads from one authenticated native storage image, without resident
//! object slots, record cells, winner installation, or logical-ID lookup.
//!
//! This is a storage boundary, not publication or permission authority. Callers
//! must admit references from committed graphs and acquire object permissions
//! using the returned stable identity before exposing payloads to Wasm. A valid
//! header/tail alone does not prove that a publication's LP committed.
#![allow(dead_code)]

mod read_bytes;
pub(crate) mod user_read;

use crate::prelude::*;
use crate::runtime::transaction::direct_address::{
    DIRECT_OBJECT_RECORD_FLAG, DirectRef, PersistentDirectRef,
};
use crate::runtime::transaction::direct_chain::DirectChainPosition;
use crate::runtime::transaction::object_heap::{
    ObjectRecordProjection, TxArrayHeader, TxObjectHeader, project_object_record,
};
use crate::runtime::transaction::object_value::{
    OBJECT_VALUE_ABI_TAG_F32, OBJECT_VALUE_ABI_TAG_F64, OBJECT_VALUE_ABI_TAG_I32,
    OBJECT_VALUE_ABI_TAG_I64, OBJECT_VALUE_ABI_TAG_REF, OBJECT_VALUE_ABI_TAG_V128, ObjectRead,
    ObjectValueAbi,
};
use crate::runtime::transaction::region_runtime::{
    PersistentGcRegionPermit, SourceKey, SourceLease, TransactionRegionRuntime,
    UserTransactionRegionPermit,
};
use crate::runtime::transaction::type_layout::TypeLayoutId;
use crate::runtime::transaction::{ObjectId, ObjectKind, ObjectValue};
use crate::runtime::vm::block_region::{
    BLOCK_SIZE, BlockRegionBackendView, GcBlockKind, GcDataRecordRole, MappedGcReadBackend,
    MappedRegionSource, StorageCoordinationKey,
};
use crate::runtime::vm::{
    PackedGranuleDomain, StorageIncarnation, TxDataRecordHeader, unpack_object_granule_id,
};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::mem::{size_of, size_of_val};
#[cfg(test)]
use core::sync::atomic::{AtomicU64, Ordering};

/// Direct transactional references use an explicit value tag. Persistent
/// objects carry (physical raw reference, stable ObjectId+1). The cached ID is
/// tracing/CC metadata and must NEVER supply the address. Null/i31 use high=0.
/// The old tag-5 logical-reference format is rejected, not reinterpreted.
pub(crate) const DIRECT_OBJECT_VALUE_ABI_TAG_REF: u32 = 9;
const VALUE_BYTES: usize = 20;
const OUTER_BYTES: usize = size_of::<TxDataRecordHeader>();

#[derive(Clone, Copy)]
pub(crate) enum DirectSourceAdmission<'a> {
    User(&'a UserTransactionRegionPermit),
    Gc(&'a PersistentGcRegionPermit),
}

#[derive(Clone, Debug)]
pub(crate) struct DirectAddressSpace(Arc<AddressSpace>);

#[derive(Debug)]
struct AddressSpace {
    backend: MappedGcReadBackend,
    source: Arc<dyn MappedRegionSource>,
    storage_key: StorageCoordinationKey,
    incarnation: StorageIncarnation,
    runtime: TransactionRegionRuntime,
    #[cfg(test)]
    counters: ReadCounters,
}

#[cfg(test)]
#[derive(Debug, Default)]
struct ReadCounters {
    resolved: AtomicU64,
    record_ranges: AtomicU64,
    record_bytes: AtomicU64,
    projected_slots: AtomicU64,
}

#[cfg(test)]
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct DirectReadCounters {
    pub(crate) resolved: u64,
    pub(crate) record_ranges: u64,
    pub(crate) record_bytes: u64,
    pub(crate) projected_slots: u64,
}

impl super::TxDurableLog {
    /// Cache only the native adapter, scoped to this log/backend instance.
    /// Never hold its mutex across native callbacks or admission/registry locks.
    pub(crate) fn direct_user_address_space(
        &self,
        runtime: TransactionRegionRuntime,
    ) -> Result<user_read::DirectUserAddressSpace> {
        let cached = self
            .direct_user_reader
            .lock()
            .map_err(|_| crate::format_err!("direct reader cache poisoned"))?
            .clone();
        if let Some(cached) = cached {
            if cached.matches_runtime(&runtime) {
                return Ok(cached);
            }
        }
        let reader =
            user_read::DirectUserAddressSpace::from_strict(self.direct_address_space(runtime)?);
        *self
            .direct_user_reader
            .lock()
            .map_err(|_| crate::format_err!("direct reader cache poisoned"))? = Some(reader.clone());
        Ok(reader)
    }

    /// Build the production read boundary from this backend's actual native
    /// mappings. Neither a composite source nor a caller-selected first region
    /// can bypass the single-region check in the constructor.
    ///
    /// Cached per log and runtime, as `direct_user_address_space` caches its
    /// reader. Building takes the storage operation lock, drains in-flight
    /// commits and locks every arena (`gc_reader_regions`), which a direct
    /// commit did up to three times (admission, chain plan, member install):
    /// 64 us per call at 1 worker and 270 us at 8 on a 16 GiB region, and a
    /// point where every worker's commit waited for every other's. Reuse is as safe as the
    /// reader cache: the space holds only the mapped source, its identity
    /// and geometry, and every resolve revalidates the execution owner, the
    /// incarnation and the mapped region header against that geometry. A hit
    /// is rebuilt when the runtime or incarnation differs or the header no
    /// longer matches (a remapped region).
    pub(crate) fn direct_address_space(
        &self,
        runtime: TransactionRegionRuntime,
    ) -> Result<DirectAddressSpace> {
        let incarnation = self.storage.gc_storage_incarnation(0)?;
        let cached = self
            .direct_strict_space
            .lock()
            .map_err(|_| crate::format_err!("direct address space cache poisoned"))?
            .clone();
        if let Some(cached) = cached {
            if cached.still_describes(&runtime, incarnation) {
                return Ok(cached);
            }
        }
        let space = DirectAddressSpace::from_mapped_regions(
            self.storage.gc_reader_regions()?,
            incarnation,
            runtime,
        )?;
        *self
            .direct_strict_space
            .lock()
            .map_err(|_| crate::format_err!("direct address space cache poisoned"))? =
            Some(space.clone());
        Ok(space)
    }
}

impl DirectAddressSpace {
    /// Walk physical successors, including aborted versions. Source admission
    /// stays live for the entire walk, and each successor is pinned before its
    /// predecessor is released. Keep only the anchor, current and next leases;
    /// authenticated ordinals replace an unbounded visited-address set. This
    /// never consults an ObjectId address index.
    pub(crate) fn tail(
        &self,
        reference: PersistentDirectRef,
        admission: DirectSourceAdmission<'_>,
    ) -> Result<PinnedPersistentRecord> {
        let anchor = self.resolve(reference, admission)?;
        let identity = anchor.identity();
        // Authenticate the initial member even when its forward cell is zero.
        let anchor_position = anchor.navigation_position()?;
        ensure!(
            anchor_position.ordinal().is_some(),
            "detached E member cannot navigate a current chain"
        );
        let observed = anchor.successor()?;
        let DirectRef::Persistent(first) = DirectRef::decode_durable(observed)? else {
            ensure!(observed == 0, "non-object direct successor");
            return Ok(anchor);
        };
        let mut record = self.resolve_with_cached_identity(first, identity, admission)?;
        let mut position = record.navigation_position()?;
        ensure!(
            position.strictly_after(&anchor_position)?,
            "direct first successor does not advance the authenticated chain"
        );
        loop {
            let raw = record.successor()?;
            let DirectRef::Persistent(next) = DirectRef::decode_durable(raw)? else {
                ensure!(raw == 0, "non-object direct successor");
                let target = record.reference().as_raw();
                if observed != target {
                    // The same user/GC permit that admitted these records stays
                    // borrowed throughout proof validation and CAS. User
                    // admission excludes control installs; GC is exclusive.
                    // Leases alone would not freeze the topology epoch.
                    let source_now = anchor.navigation_position()?;
                    let target_now = record.navigation_position()?;
                    if source_now.epoch() == anchor_position.epoch()
                        && source_now.ordinal() == anchor_position.ordinal()
                        && target_now.strictly_after(&source_now)?
                    {
                        anchor.space.validate_binding()?;
                        record.space.validate_binding()?;
                        let owner = self.0.runtime.storage_execution_owner()?;
                        // No slice callbacks are live here. Capture exclusion
                        // or a concurrent hint replacement merely skips this
                        // optimization; actual storage/admission errors escape.
                        self.0
                            .source
                            .try_replace_rebuildable_forward_cell_with_owner(
                                anchor.forward_cell_offset()?,
                                observed,
                                target,
                                &owner,
                            )?;
                    }
                }
                return Ok(record);
            };
            let successor = self.resolve_with_cached_identity(next, identity, admission)?;
            let successor_position = successor.navigation_position()?;
            ensure!(
                successor_position.strictly_after(&position)?,
                "direct successor does not advance the authenticated chain"
            );
            record = successor;
            position = successor_position;
        }
    }

    /// The reference tail of an object a publication only references (rule
    /// `RefDecided` of `WriteSetChain.tla`): as `tail`, but the walk stops
    /// before the first member whose publication is still pending. Under
    /// per-object gates another commit may be appending to this object; its
    /// member is registered before its forward cell is installed, so a
    /// reachable member always has an outcome to check. A pending member
    /// found decided a moment later is merely skipped: the stop point is
    /// still a decided member of the chain, and readers walk on from it.
    /// Kept apart from `tail` (and cold) so the strict walk's code stays as
    /// it was; it does not shorten forward cells.
    #[cold]
    #[inline(never)]
    pub(crate) fn tail_before_pending(
        &self,
        reference: PersistentDirectRef,
        admission: DirectSourceAdmission<'_>,
    ) -> Result<PinnedPersistentRecord> {
        let mut record = self.resolve(reference, admission)?;
        let identity = record.identity();
        let mut position = record.navigation_position()?;
        ensure!(
            position.ordinal().is_some(),
            "detached E member cannot navigate a current chain"
        );
        loop {
            let raw = record.successor()?;
            let DirectRef::Persistent(next) = DirectRef::decode_durable(raw)? else {
                ensure!(raw == 0, "non-object direct successor");
                return Ok(record);
            };
            let successor = self.resolve_with_cached_identity(next, identity, admission)?;
            if successor.publication_pending()? {
                return Ok(record);
            }
            let successor_position = successor.navigation_position()?;
            ensure!(
                successor_position.strictly_after(&position)?,
                "direct successor does not advance the authenticated chain"
            );
            record = successor;
            position = successor_position;
        }
    }

    #[cfg(test)]
    pub(crate) fn select_version(
        &self,
        reference: PersistentDirectRef,
        snapshot: u64,
        admission: DirectSourceAdmission<'_>,
    ) -> Result<Option<PinnedPersistentRecord>> {
        use crate::runtime::transaction::commit_record::CommitState;
        let mut record = self.tail(reference, admission)?;
        let identity = record.identity();
        let mut position = record.navigation_position()?;
        loop {
            let raw = record.reference().as_raw();
            let version = record.version_metadata()?;
            ensure!(
                position.ordinal().is_some(),
                "detached E member cannot navigate a current chain"
            );
            match self
                .0
                .runtime
                .direct_chain()
                .outcome(version.publication, raw)?
            {
                CommitState::Committed(timestamp) => {
                    ensure!(
                        timestamp == version.timestamp,
                        "direct version timestamp differs from shared decision"
                    );
                    if timestamp <= snapshot {
                        return Ok(Some(record));
                    }
                }
                CommitState::Pending | CommitState::Aborted => {}
            }
            let DirectRef::Persistent(previous) = DirectRef::decode_durable(version.predecessor)?
            else {
                ensure!(version.predecessor == 0, "non-object direct predecessor");
                return Ok(None);
            };
            let predecessor = self.resolve_with_cached_identity(previous, identity, admission)?;
            let predecessor_position = predecessor.navigation_position()?;
            ensure!(
                position.strictly_after(&predecessor_position)?,
                "direct predecessor does not decrease the authenticated chain"
            );
            record = predecessor;
            position = predecessor_position;
        }
    }

    /// Require an already execution-owned, single native region. This does not
    /// claim another runtime's storage, collapse a composite mapping, or remap
    /// a virtual offset. The expected incarnation comes from storage admission.
    pub(crate) fn from_mapped_regions(
        mut regions: Vec<MappedGcReadBackend>,
        expected_incarnation: StorageIncarnation,
        runtime: TransactionRegionRuntime,
    ) -> Result<Self> {
        ensure!(
            regions.len() == 1,
            "direct addressing requires exactly one storage region"
        );
        let backend = regions.pop().unwrap();
        let view = BlockRegionBackendView::new(&backend);
        ensure!(
            view.block_size() == BLOCK_SIZE,
            "unsupported direct storage block size"
        );
        ensure!(
            view.num_blocks() <= u32::MAX as usize,
            "direct storage exceeds u32 block space"
        );
        ensure!(
            expected_incarnation.is_valid() && view.storage_incarnation()? == expected_incarnation,
            "direct storage incarnation mismatch"
        );
        let source = view
            .mapped_region_source()
            .context("direct storage is not mapped")?;
        let storage_key = source.storage_coordination_key()?;
        let (actual_key, local_offset) = source
            .storage_coordination_key_for_range(0, view.bytes_len())?
            .context("direct storage lacks authenticated range identity")?;
        ensure!(
            actual_key == storage_key && local_offset == 0,
            "direct storage is not a single region-local mapping"
        );
        runtime.storage_execution_owner()?.validate(&storage_key)?;
        Ok(Self(Arc::new(AddressSpace {
            backend,
            source,
            storage_key,
            incarnation: expected_incarnation,
            runtime,
            #[cfg(test)]
            counters: ReadCounters::default(),
        })))
    }

    fn view(&self) -> BlockRegionBackendView<'_> {
        BlockRegionBackendView::new(&self.0.backend)
    }

    /// Whether a cached space still describes `runtime`'s storage at
    /// `incarnation`: same runtime and incarnation, and the mapped region
    /// header still matches the captured geometry (`block_meta` rechecks it).
    fn still_describes(
        &self,
        runtime: &TransactionRegionRuntime,
        incarnation: StorageIncarnation,
    ) -> bool {
        self.0.runtime.same_instance(runtime)
            && self.0.incarnation == incarnation
            && self.view().block_meta(0).is_ok()
    }

    fn validate_binding(&self) -> Result<()> {
        self.0
            .runtime
            .storage_execution_owner()?
            .validate(&self.0.storage_key)?;
        ensure!(
            self.view().storage_incarnation()? == self.0.incarnation,
            "direct storage incarnation changed"
        );
        Ok(())
    }

    /// Construct a reference from a newly admitted record's physical offset.
    /// Sample only native block metadata, then use the normal leased resolver
    /// to revalidate generation, ownership, framing and bounds before use.
    /// This neither establishes commitment nor refreshes an existing stale raw
    /// reference: callers with a known generation must preserve it in resolve.
    pub(crate) fn reference_at_record_offset(
        &self,
        offset: u64,
        admission: DirectSourceAdmission<'_>,
    ) -> Result<PinnedPersistentRecord> {
        self.validate_binding()?;
        let absolute = usize::try_from(offset).context("direct offset exceeds usize")?;
        let view = self.view();
        ensure!(absolute < view.bytes_len(), "direct offset outside storage");
        let block = u32::try_from(absolute / BLOCK_SIZE)?;
        let generation = view.block_meta(block)?.generation;
        let reference = PersistentDirectRef::new(offset, generation)?;
        self.resolve(reference, admission)
    }

    pub(crate) fn resolve(
        &self,
        reference: PersistentDirectRef,
        admission: DirectSourceAdmission<'_>,
    ) -> Result<PinnedPersistentRecord> {
        self.validate_binding()?;
        let absolute =
            usize::try_from(reference.file_offset()).context("direct offset exceeds usize")?;
        let view = self.view();
        ensure!(absolute < view.bytes_len(), "direct offset outside storage");
        let block = u32::try_from(absolute / BLOCK_SIZE)?;
        // Only physical allocation metadata is observed before pinning. The
        // entire provisional chunk is pinned, then all these facts are reread.
        let span = view.block_meta(block)?;
        ensure!(
            span.is_active_or_sealed()?
                && span.kind()? == GcBlockKind::ObjectData
                && span.generation == reference.generation(),
            "stale direct block generation or kind"
        );
        let head = view.block_meta(span.chunk_start)?;
        let key = SourceKey {
            incarnation_high: self.0.incarnation.high,
            incarnation_low: self.0.incarnation.low,
            region: 0,
            chunk: span.chunk_start,
            span_blocks: head.chunk_blocks,
            generation: reference.generation(),
        };
        key.validate()?;
        let lease = match admission {
            DirectSourceAdmission::User(permit) => {
                self.0.runtime.acquire_source_lease(key, permit)?
            }
            DirectSourceAdmission::Gc(permit) => self
                .0
                .runtime
                .acquire_direct_source_lease_for_gc(key, permit)?,
        };
        let mut record = PinnedPersistentRecord {
            space: self.clone(),
            reference,
            lease,
            header: None,
            array_length: None,
        };
        let outer = TxDataRecordHeader::from_bytes(&record.read_absolute(absolute, OUTER_BYTES)?)?;
        let (domain, object) = unpack_object_granule_id(outer.logical_id)?;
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
        record.validate_extent(
            absolute,
            OUTER_BYTES
                .checked_add(outer.payload_len as usize)
                .context("direct outer record length overflow")?,
        )?;
        let start = absolute
            .checked_add(OUTER_BYTES)
            .context("direct object header offset overflow")?;
        let header = TxObjectHeader::read_from_prefix(
            &record.read_absolute(start, size_of::<TxObjectHeader>())?,
        )?;
        ensure!(
            header.flags & DIRECT_OBJECT_RECORD_FLAG != 0
                && header.flags & super::direct_chain_format::CHAIN_RECORD_FLAG != 0,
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
            (domain == PackedGranuleDomain::TStruct && header.kind == ObjectKind::Struct as u16)
                || (domain == PackedGranuleDomain::TArray
                    && header.kind == ObjectKind::Array as u16),
            "direct object kind mismatch"
        );
        TypeLayoutId::new(header.type_layout_id).context("direct object layout cannot be zero")?;
        // Validate the WHOLE declared extent against native capacity/durable
        // tail without reading its body or scanning records to find this one.
        let total = OUTER_BYTES
            .checked_add(usize::try_from(header.record_len)?)
            .and_then(|len| len.checked_add(super::direct_chain_format::AUX_ALLOCATION_BYTES))
            .context("direct record length overflow")?;
        record.validate_extent(absolute, total)?;
        if domain == PackedGranuleDomain::TArray {
            ensure!(
                header.record_len >= size_of::<TxArrayHeader>() as u64,
                "direct array record is shorter than its header"
            );
            let length_at = start
                .checked_add(size_of::<TxObjectHeader>())
                .context("direct array length offset overflow")?;
            record.array_length = Some(u32::from_le_bytes(
                record.read_absolute(length_at, 4)?.try_into().unwrap(),
            ));
        }
        project_object_record(header, record.array_length, ObjectRead::Payload)?;
        record.header = Some(header);
        #[cfg(test)]
        self.0.counters.resolved.fetch_add(1, Ordering::Relaxed);
        Ok(record)
    }

    /// Resolve ONLY the physical pointer, then crosscheck the optional durable
    /// slot's identity cache against the pinned native header. On mismatch the
    /// real lease is dropped before returning an error; no child payload is
    /// read and no ID-to-address lookup or alternate source is attempted.
    pub(crate) fn resolve_with_cached_identity(
        &self,
        reference: PersistentDirectRef,
        cached_identity: ObjectId,
        admission: DirectSourceAdmission<'_>,
    ) -> Result<PinnedPersistentRecord> {
        let record = self.resolve(reference, admission)?;
        ensure!(
            record.identity() == cached_identity,
            "direct reference cached identity does not match child header"
        );
        Ok(record)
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

/// One whole-chunk guard per exact extent in a single backing/runtime.
/// Every incoming record is already resolved and validated normally; retaining
/// a representative changes only guard ownership, never record authority.
#[derive(Debug, Default)]
pub(crate) struct DirectSourcePins {
    binding: Option<DirectAddressSpace>,
    records: alloc::collections::BTreeMap<(u64, u64, u32, u32, u32, u32), PinnedPersistentRecord>,
}
impl DirectSourcePins {
    pub(crate) fn retain(&mut self, record: PinnedPersistentRecord) -> Result<()> {
        if let Some(space) = &self.binding {
            ensure!(
                space.0.storage_key == record.space.0.storage_key
                    && space.0.runtime.is_shared_with(&record.space.0.runtime),
                "direct source pins cross a backing or runtime authority"
            );
        } else {
            self.binding = Some(record.space.clone());
        }
        let key = record.lease.key();
        self.records
            .entry((
                key.incarnation_high,
                key.incarnation_low,
                key.region,
                key.chunk,
                key.span_blocks,
                key.generation,
            ))
            .or_insert(record);
        Ok(())
    }

    pub(crate) fn extend(&mut self, other: Self) -> Result<()> {
        for record in other.records.into_values() {
            self.retain(record)?;
        }
        Ok(())
    }

    pub(crate) fn clear(&mut self) {
        self.records.clear();
        self.binding = None;
    }
}

/// The real registry guard prevents overlapping retirement/reuse after the
/// admission permit is dropped. Mapping ownership alone would not do so.
#[derive(Debug)]
pub(crate) struct PinnedPersistentRecord {
    space: DirectAddressSpace,
    reference: PersistentDirectRef,
    lease: SourceLease,
    header: Option<TxObjectHeader>,
    array_length: Option<u32>,
}

impl PinnedPersistentRecord {
    /// Whether this member's publication is registered and still pending.
    fn publication_pending(&self) -> Result<bool> {
        use crate::runtime::transaction::commit_record::CommitState;
        Ok(self
            .space
            .0
            .runtime
            .direct_chain()
            .publication_outcome(self.version_metadata()?.publication)?
            .is_some_and(|outcome| outcome.state() == CommitState::Pending))
    }

    fn navigation_position(&self) -> Result<DirectChainPosition> {
        self.space.0.runtime.direct_chain().navigation_position(
            self.version_metadata()?.publication,
            self.reference().as_raw(),
            self.identity(),
        )
    }

    pub(crate) fn version_metadata(&self) -> Result<super::direct_chain_format::VersionMetadata> {
        use super::direct_chain_format::{
            AUX_ALLOCATION_BYTES, AUX_IMMUTABLE_BYTES, CHAIN_RECORD_FLAG,
        };
        ensure!(
            self.header().flags & CHAIN_RECORD_FLAG != 0,
            "direct object lacks version-chain metadata"
        );
        let base = usize::try_from(self.reference.file_offset())?;
        let object_end = base
            .checked_add(OUTER_BYTES)
            .and_then(|n| n.checked_add(self.header().record_len as usize))
            .context("direct version metadata offset overflow")?;
        self.validate_extent(
            base,
            OUTER_BYTES
                .checked_add(self.header().record_len as usize)
                .and_then(|n| n.checked_add(AUX_ALLOCATION_BYTES))
                .context("direct version allocation overflow")?,
        )?;
        let outer = TxDataRecordHeader::from_bytes(&self.read_absolute(base, OUTER_BYTES)?)?;
        super::direct_chain_format::metadata_from_aux(
            outer,
            &self.read_absolute(object_end, AUX_IMMUTABLE_BYTES)?,
        )
    }

    pub(crate) fn forward_cell_offset(&self) -> Result<usize> {
        self.version_metadata()?;
        let aux_base = usize::try_from(self.reference.file_offset())?
            .checked_add(OUTER_BYTES)
            .and_then(|n| n.checked_add(self.header().record_len as usize))
            .context("direct auxiliary offset overflow")?;
        super::direct_chain_format::forward_cell_offset(aux_base)
    }

    fn successor_at(&self, offset: usize) -> Result<u64> {
        // Keep all strict extent/span/backing checks, but never create a byte
        // slice overlapping the live atomic word. Native mapping code pins the
        // current base under its mapping lock for the duration of the Acquire.
        self.validate_read_range(offset, 8)?;
        let raw = self.space.0.source.load_rebuildable_forward_cell(offset)?;
        #[cfg(test)]
        {
            self.space
                .0
                .counters
                .record_ranges
                .fetch_add(1, Ordering::Relaxed);
            self.space
                .0
                .counters
                .record_bytes
                .fetch_add(8, Ordering::Relaxed);
        }
        ensure!(
            matches!(
                DirectRef::decode_durable(raw)?,
                DirectRef::Null | DirectRef::Persistent(_)
            ),
            "invalid direct successor word"
        );
        Ok(raw)
    }

    pub(crate) fn successor(&self) -> Result<u64> {
        self.successor_at(self.forward_cell_offset()?)
    }

    /// Append publication changes only a null tail, after target bytes and
    /// registry membership were authenticated under the publication gate.
    /// An unexpected CAS failure is not rank rollback or a benign shortcut
    /// miss: it must reach the caller's partial-install quarantine path.
    pub(crate) fn install_successor(&self, raw: u64) -> Result<()> {
        ensure!(
            matches!(DirectRef::decode_durable(raw)?, DirectRef::Persistent(_)),
            "invalid direct append successor target"
        );
        let offset = self.forward_cell_offset()?;
        let previous = self.successor_at(offset)?;
        if previous == raw {
            return Ok(());
        }
        ensure!(
            previous == 0,
            "direct version already has another successor"
        );
        let owner = self.space.0.runtime.storage_execution_owner()?;
        ensure!(
            self.space
                .0
                .source
                .compare_exchange_rebuildable_forward_cell_with_owner(offset, 0, raw, &owner,)?,
            "direct append successor CAS failed after registration"
        );
        Ok(())
    }

    pub(crate) fn reference(&self) -> PersistentDirectRef {
        self.reference
    }
    pub(crate) fn header(&self) -> TxObjectHeader {
        self.header.unwrap()
    }
    pub(crate) fn identity(&self) -> ObjectId {
        ObjectId {
            object_index: self.header().object_id,
        }
    }
    #[cfg(test)]
    pub(crate) fn kind(&self) -> ObjectKind {
        if self.array_length.is_some() {
            ObjectKind::Array
        } else {
            ObjectKind::Struct
        }
    }
    #[cfg(test)]
    pub(crate) fn record_version(&self) -> u32 {
        self.header().version
    }
    #[cfg(test)]
    pub(crate) fn type_layout_id(&self) -> TypeLayoutId {
        TypeLayoutId::new(self.header().type_layout_id).unwrap()
    }

    fn validate_extent(&self, absolute: usize, len: usize) -> Result<()> {
        self.space.validate_binding()?;
        let key = self.lease.key();
        let view = self.space.view();
        let head = view.block_meta(key.chunk)?;
        ensure!(
            head.is_active_or_sealed()?
                && head.kind()? == GcBlockKind::ObjectData
                && head.chunk_start == key.chunk
                && head.chunk_blocks == key.span_blocks
                && head.generation == key.generation,
            "direct pinned chunk generation changed"
        );
        let chunk_end = u64::from(key.chunk)
            .checked_add(u64::from(key.span_blocks))
            .context("direct chunk extent overflow")?;
        ensure!(
            chunk_end <= view.num_blocks() as u64,
            "direct chunk outside storage"
        );
        let base = (key.chunk as usize)
            .checked_mul(BLOCK_SIZE)
            .context("direct chunk offset overflow")?;
        let capacity = (key.span_blocks as usize)
            .checked_mul(BLOCK_SIZE)
            .context("direct chunk capacity overflow")?;
        let end = absolute.checked_add(len).context("direct range overflow")?;
        let chunk_header = view
            .valid_data_chunk_header(key.chunk)?
            .context("invalid direct data chunk header")?;
        let tail = (chunk_header.tail_block_delta as usize)
            .checked_mul(BLOCK_SIZE)
            .and_then(|n| n.checked_add(chunk_header.tail_in_block as usize))
            .context("direct tail overflow")?;
        let relative = absolute
            .checked_sub(base)
            .context("direct range precedes chunk")?;
        ensure!(
            chunk_header.chunk_blocks == key.span_blocks
                && (chunk_header.tail_in_block as usize) < BLOCK_SIZE
                && tail <= capacity
                && relative >= size_of_val(&chunk_header)
                && relative.checked_add(len).is_some_and(|n| n <= tail)
                && end <= view.bytes_len(),
            "direct record outside durable chunk tail"
        );
        Ok(())
    }

    fn validate_read_range(&self, absolute: usize, len: usize) -> Result<()> {
        self.validate_extent(absolute, len)?;
        if len != 0 {
            let view = self.space.view();
            let key = self.lease.key();
            let end = absolute.checked_add(len).context("direct read overflow")?;
            for block in absolute / BLOCK_SIZE..=(end - 1) / BLOCK_SIZE {
                let meta = view.block_meta(u32::try_from(block)?)?;
                ensure!(
                    meta.is_active_or_sealed()?
                        && meta.kind()? == GcBlockKind::ObjectData
                        && meta.chunk_start == key.chunk
                        && meta.chunk_blocks == key.span_blocks
                        && meta.generation == key.generation,
                    "direct record span generation changed"
                );
            }
        }
        let (key, local) = self
            .space
            .0
            .source
            .storage_coordination_key_for_range(absolute, len)?
            .context("direct range lacks backing identity")?;
        ensure!(
            key == self.space.0.storage_key && local == absolute,
            "direct range changed backing"
        );
        Ok(())
    }

    fn read_absolute(&self, absolute: usize, len: usize) -> Result<Vec<u8>> {
        self.validate_read_range(absolute, len)?;
        let mut result = None;
        self.space
            .0
            .source
            .with_mapped_slice(absolute, len, &mut |bytes| {
                ensure!(
                    result.is_none() && bytes.len() == len,
                    "invalid direct mapping callback"
                );
                result = Some(bytes.to_vec());
                Ok(())
            })?;
        let bytes = result.context("direct mapping callback missing")?;
        #[cfg(test)]
        {
            self.space
                .0
                .counters
                .record_ranges
                .fetch_add(1, Ordering::Relaxed);
            self.space
                .0
                .counters
                .record_bytes
                .fetch_add(len as u64, Ordering::Relaxed);
        }
        Ok(bytes)
    }

    /// Read a checked inner-record range. No caller can access a neighbouring
    /// record merely because it shares this pin's physical chunk.
    #[cfg(test)]
    pub(crate) fn read_range(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        let end = offset
            .checked_add(len)
            .context("direct object range overflow")?;
        ensure!(
            end <= usize::try_from(self.header().record_len)?,
            "direct object range out of bounds"
        );
        let absolute = usize::try_from(self.reference.file_offset())?
            .checked_add(OUTER_BYTES)
            .and_then(|n| n.checked_add(offset))
            .context("direct object range offset overflow")?;
        self.read_absolute(absolute, len)
    }

    #[cfg(test)]
    pub(crate) fn read(&self, request: ObjectRead) -> Result<DirectObjectReadResult> {
        match project_object_record(self.header(), self.array_length, request)? {
            ObjectRecordProjection::Value { offset } => {
                let value = decode_direct_value(&self.read_range(offset, VALUE_BYTES)?)?;
                #[cfg(test)]
                self.space
                    .0
                    .counters
                    .projected_slots
                    .fetch_add(1, Ordering::Relaxed);
                Ok(DirectObjectReadResult::Value(value))
            }
            ObjectRecordProjection::ArrayLen { offset, length } => {
                let actual = u32::from_le_bytes(self.read_range(offset, 4)?.try_into().unwrap());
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

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DirectObjectValue {
    Reference {
        reference: DirectRef,
        /// Required for persistent object pointers; absent for null and i31.
        /// This is metadata, never an address-resolution key.
        identity: Option<ObjectId>,
    },
    /// Scalars and durable leaf identities retain their existing ABI. This
    /// variant NEVER contains ObjectValue::Ref / a logical object address.
    Value(ObjectValue),
}

#[derive(Debug, PartialEq)]
pub(crate) enum DirectObjectReadResult {
    Value(DirectObjectValue),
    Len(usize),
    /// Struct/array kind remains available on the pinned record.
    Payload(Vec<DirectObjectValue>),
}

fn decode_direct_value(bytes: &[u8]) -> Result<DirectObjectValue> {
    crate::runtime::transaction::read_cost_event!(DirectDecode);
    ensure!(
        bytes.len() == VALUE_BYTES,
        "invalid direct object value size"
    );
    let tag = u32::from_le_bytes(bytes[..4].try_into().unwrap());
    let low = u64::from_le_bytes(bytes[4..12].try_into().unwrap());
    let high = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
    if tag == DIRECT_OBJECT_VALUE_ABI_TAG_REF {
        return decode_direct_reference_words(low, high);
    }
    ensure!(
        tag != OBJECT_VALUE_ABI_TAG_REF,
        "legacy object-ID reference in direct record"
    );
    Ok(DirectObjectValue::Value(
        ObjectValueAbi::from_parts(tag, low, high)?.to_object_value()?,
    ))
}

/// Plain numeric slots only. Their validated durable ABI is bit-identical to
/// the live ABI that `ObjectValueAbi::from_object_value` would rebuild from the
/// decoded value, so a reader may return it without that round trip. Every
/// other tag (references, i31, durable identities, unknown) yields `None` and
/// keeps the general decoder with its own validation and errors.
fn decode_direct_numeric_abi(bytes: &[u8]) -> Result<Option<ObjectValueAbi>> {
    ensure!(
        bytes.len() == VALUE_BYTES,
        "invalid direct object value size"
    );
    let tag = u32::from_le_bytes(bytes[..4].try_into().unwrap());
    if !matches!(
        tag,
        OBJECT_VALUE_ABI_TAG_I32
            | OBJECT_VALUE_ABI_TAG_I64
            | OBJECT_VALUE_ABI_TAG_F32
            | OBJECT_VALUE_ABI_TAG_F64
            | OBJECT_VALUE_ABI_TAG_V128
    ) {
        return Ok(None);
    }
    crate::runtime::transaction::read_cost_event!(DirectDecode);
    let low = u64::from_le_bytes(bytes[4..12].try_into().unwrap());
    let high = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
    Ok(Some(ObjectValueAbi::from_parts(tag, low, high)?))
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod numeric_abi_tests {
    use super::*;
    use crate::runtime::transaction::ObjectValue;
    use crate::runtime::transaction::object_value::{
        OBJECT_VALUE_ABI_TAG_EXTERNREF, OBJECT_VALUE_ABI_TAG_F32, OBJECT_VALUE_ABI_TAG_F64,
        OBJECT_VALUE_ABI_TAG_FUNCREF, OBJECT_VALUE_ABI_TAG_I31, OBJECT_VALUE_ABI_TAG_I32,
        OBJECT_VALUE_ABI_TAG_I64, OBJECT_VALUE_ABI_TAG_REF, OBJECT_VALUE_ABI_TAG_V128,
    };

    fn slot(tag: u32, low: u64, high: u64) -> [u8; 20] {
        let mut bytes = [0; 20];
        bytes[..4].copy_from_slice(&tag.to_le_bytes());
        bytes[4..12].copy_from_slice(&low.to_le_bytes());
        bytes[12..].copy_from_slice(&high.to_le_bytes());
        bytes
    }

    /// The shortcut must equal the decode-then-rebuild round trip it replaces,
    /// and must decline every tag whose live ABI differs from its stored one.
    #[test]
    fn numeric_abi_equals_value_round_trip_and_declines_other_tags() -> Result<()> {
        for (tag, low, high, value) in [
            (OBJECT_VALUE_ABI_TAG_I32, u64::from(u32::MAX), 0, ObjectValue::I32(-1)),
            (OBJECT_VALUE_ABI_TAG_I64, u64::MAX - 6, 0, ObjectValue::I64(-7)),
            (OBJECT_VALUE_ABI_TAG_F32, 0x7fc0_0001, 0, ObjectValue::F32(0x7fc0_0001)),
            (OBJECT_VALUE_ABI_TAG_F64, 1 << 63, 0, ObjectValue::F64(1 << 63)),
            (OBJECT_VALUE_ABI_TAG_V128, 3, u64::MAX, {
                let mut bytes = [0xff; 16];
                bytes[..8].copy_from_slice(&3u64.to_le_bytes());
                ObjectValue::V128(bytes)
            }),
        ] {
            let abi = decode_direct_numeric_abi(&slot(tag, low, high))?.expect("numeric tag takes the shortcut");
            assert_eq!(abi, ObjectValueAbi::from_object_value(&value)?);
            assert_eq!(abi.to_object_value()?, value);
        }
        // Non-canonical numeric payloads keep the general decoder's rejection.
        assert!(decode_direct_numeric_abi(&slot(OBJECT_VALUE_ABI_TAG_I32, 1 << 32, 0)).is_err());
        assert!(decode_direct_numeric_abi(&slot(OBJECT_VALUE_ABI_TAG_I64, 1, 1)).is_err());
        for tag in [
            OBJECT_VALUE_ABI_TAG_REF,
            OBJECT_VALUE_ABI_TAG_FUNCREF,
            OBJECT_VALUE_ABI_TAG_EXTERNREF,
            OBJECT_VALUE_ABI_TAG_I31,
            9,
            u32::MAX,
        ] {
            assert!(decode_direct_numeric_abi(&slot(tag, 0, 0))?.is_none());
        }
        assert!(decode_direct_numeric_abi(&[0; 19]).is_err());
        Ok(())
    }
}

#[cfg(feature = "transaction-read-cost")]
pub(crate) fn read_cost_decode(bytes: &[u8]) -> Result<u64> {
    match decode_direct_value(bytes)? {
        DirectObjectValue::Value(ObjectValue::I64(value)) => Ok(value as u64),
        _ => bail!("read-cost scalar kernel got a non-scalar"),
    }
}

/// Strict direct root slot, preserving the physical word for live-root binding.
/// There is no eight-byte legacy root decoder in the offset build.
pub(crate) fn decode_direct_root_slot(bytes: &[u8]) -> Result<DirectObjectValue> {
    ensure!(
        bytes.len() == 16,
        "direct root slot must contain two u64 words"
    );
    decode_direct_reference_words(
        u64::from_le_bytes(bytes[..8].try_into().unwrap()),
        u64::from_le_bytes(bytes[8..].try_into().unwrap()),
    )
}

fn decode_direct_reference_words(low: u64, high: u64) -> Result<DirectObjectValue> {
    crate::runtime::transaction::read_cost_event!(ReferenceDecode);
    let reference = DirectRef::decode_durable(low)?;
    let identity = match reference {
        DirectRef::Persistent(_) => {
            let object_index = high
                .checked_sub(1)
                .context("direct object reference is missing cached identity")?;
            ensure!(
                object_index < (1 << 60),
                "direct cached identity exceeds object namespace"
            );
            Some(ObjectId { object_index })
        }
        DirectRef::Null | DirectRef::I31(_) => {
            ensure!(
                high == 0,
                "null/i31 direct reference has cached object identity"
            );
            None
        }
        DirectRef::Volatile(_) | DirectRef::Extern(_) => unreachable!(),
    };
    Ok(DirectObjectValue::Reference {
        reference,
        identity,
    })
}

#[cfg(all(test, feature = "transaction-address-offset"))]
mod tests {
    mod mechanism;
    mod scoped;
    use super::*;
    use crate::runtime::transaction::ObjectPayload;
    use crate::runtime::transaction::object_heap::{
        decode_record_calls_for_test, encode_object_record_for_test,
        reset_decode_record_calls_for_test,
    };
    use crate::runtime::transaction::object_value::{
        object_read_counters_for_test, reset_object_read_counters_for_test,
    };
    use crate::runtime::transaction::persist::{
        PendingCommitLogEntry, PendingPublication, StreamPublisher, TxDurableLog,
    };
    use crate::runtime::transaction::region_runtime::RegionStoreAttachment;
    use crate::runtime::vm::block_region::FileBackedMemoryBlockRegion;
    use std::path::PathBuf;

    struct Fixture {
        _dir: tempfile::TempDir,
        path: PathBuf,
        log: TxDurableLog,
        runtime: TransactionRegionRuntime,
        _attachment: RegionStoreAttachment,
        space: DirectAddressSpace,
        pointer: PersistentDirectRef,
        marker: PendingCommitLogEntry,
    }

    fn publication(id: u64, payload: &ObjectPayload) -> PendingPublication {
        let domain = match payload {
            ObjectPayload::Struct(_) => PackedGranuleDomain::TStruct,
            ObjectPayload::Array(_) => PackedGranuleDomain::TArray,
        };
        let bytes = encode_object_record_for_test(id, 3, 101, payload).unwrap();
        PendingPublication::persistent_object(domain, id, 3, 101, bytes).unwrap()
    }

    fn publish_batch(
        log: &mut TxDurableLog,
        runtime: &TransactionRegionRuntime,
        txid: u32,
        publications: &[PendingPublication],
    ) -> Vec<PendingCommitLogEntry> {
        let target = log.prepare_publication_target(runtime).unwrap();
        let segment = runtime.acquire_log_segment().unwrap();
        let binding = target.bind(runtime, segment, txid).unwrap().1;
        let mut sink = log.bound_stream_sink(&binding).unwrap();
        let mut publisher = StreamPublisher::new(&mut sink, binding.stream_id(), txid)
            .with_direct_chain(super::super::DirectPublicationPlan {
                timestamp: u64::from(txid).max(1),
                ..Default::default()
            });
        let markers = publisher
            .publish_object_publications_before_commit_with_markers(publications)
            .unwrap();
        publisher
            .publish_commit_lp(*markers.last().unwrap())
            .unwrap();
        markers
    }

    impl Fixture {
        fn new(payload: ObjectPayload) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("direct-native");
            let runtime = TransactionRegionRuntime::default();
            let attachment = runtime.attach_store();
            let mut log = TxDurableLog::create_file_backed_for_execution(
                &path,
                32,
                None,
                runtime.storage_execution_owner().unwrap(),
            )
            .unwrap();
            // Read the genuine first record at the native 28-byte chunk
            // header's tail. Direct storage needs only four-byte alignment.
            let marker = publish_batch(&mut log, &runtime, 7, &[publication(7, &payload)])[0];
            let pointer = PersistentDirectRef::new(
                u64::from(marker.data_block) * BLOCK_SIZE as u64 + u64::from(marker.data_offset),
                marker.data_block_generation,
            )
            .unwrap();
            let space = log.direct_address_space(runtime.clone()).unwrap();
            Self {
                _dir: dir,
                path,
                log,
                runtime,
                _attachment: attachment,
                space,
                pointer,
                marker,
            }
        }

        fn native(&self) -> FileBackedMemoryBlockRegion {
            FileBackedMemoryBlockRegion::open_with_execution_owner(
                &self.path,
                Some(self.runtime.storage_execution_owner().unwrap()),
            )
            .unwrap()
        }

        fn write(&self, relative: usize, bytes: &[u8]) {
            self.native()
                .write(self.pointer.file_offset() as usize + relative, bytes)
                .unwrap();
        }
    }

    fn slot(tag: u32, low: u64, high: u64) -> Vec<u8> {
        let mut bytes = tag.to_le_bytes().to_vec();
        bytes.extend_from_slice(&low.to_le_bytes());
        bytes.extend_from_slice(&high.to_le_bytes());
        bytes
    }

    struct ChainFixture {
        _directory: tempfile::TempDir,
        _attachment: RegionStoreAttachment,
        region: FileBackedMemoryBlockRegion,
        runtime: TransactionRegionRuntime,
        space: DirectAddressSpace,
        words: Vec<PersistentDirectRef>,
    }

    #[derive(Debug)]
    struct LeaseObservingSource {
        source: Arc<dyn MappedRegionSource>,
        runtime: TransactionRegionRuntime,
        peak: Arc<AtomicU64>,
    }

    impl LeaseObservingSource {
        fn observe(&self) -> Result<()> {
            let live = self.runtime.source_lease_usage()?.unwrap().live_leases as u64;
            self.peak.fetch_max(live, Ordering::Relaxed);
            ensure!(live <= 3, "direct walk retained more than three leases");
            Ok(())
        }
    }

    impl MappedRegionSource for LeaseObservingSource {
        fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
            self.source.storage_coordination_key()
        }

        fn storage_coordination_key_for_range(
            &self,
            offset: usize,
            len: usize,
        ) -> Result<Option<(StorageCoordinationKey, usize)>> {
            self.source.storage_coordination_key_for_range(offset, len)
        }

        fn with_mapped_slice(
            &self,
            offset: usize,
            len: usize,
            callback: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            self.observe()?;
            self.source.with_mapped_slice(offset, len, callback)
        }

        fn load_rebuildable_forward_cell(&self, offset: usize) -> Result<u64> {
            self.observe()?;
            self.source.load_rebuildable_forward_cell(offset)
        }

        fn compare_exchange_rebuildable_forward_cell_with_owner(
            &self,
            offset: usize,
            expected: u64,
            replacement: u64,
            owner: &Arc<crate::runtime::vm::block_region::StorageExecutionOwner>,
        ) -> Result<bool> {
            self.observe()?;
            self.source
                .compare_exchange_rebuildable_forward_cell_with_owner(
                    offset,
                    expected,
                    replacement,
                    owner,
                )
        }

        fn try_replace_rebuildable_forward_cell_with_owner(
            &self,
            offset: usize,
            expected: u64,
            replacement: u64,
            owner: &Arc<crate::runtime::vm::block_region::StorageExecutionOwner>,
        ) -> Result<bool> {
            self.observe()?;
            self.source.try_replace_rebuildable_forward_cell_with_owner(
                offset,
                expected,
                replacement,
                owner,
            )
        }
    }

    impl ChainFixture {
        fn new(length: u32, aborted: Option<u32>) -> Result<Self> {
            use crate::runtime::transaction::direct_chain::DirectPublicationKey;
            use crate::runtime::transaction::persist::direct_chain_format::{
                self, VersionMetadata,
            };
            use crate::runtime::transaction::state::TransactionState;
            use crate::runtime::transaction::type_layout::{
                PersistentTypeLayout, StructTraceField, TraceSlotKind,
            };
            use crate::runtime::vm::block_region::recover_file_backed_region_snapshot;
            use crate::runtime::vm::{TxLogEntry, pack_object_granule_id};

            let directory = tempfile::tempdir()?;
            let mut region = FileBackedMemoryBlockRegion::create_for_test(
                &directory.path().join("shortening"),
                128,
            )?;
            region.append_type_layout_metadata(&PersistentTypeLayout::Struct {
                id: TypeLayoutId::new(101).unwrap(),
                fingerprint: 1,
                body_size: VALUE_BYTES as u32,
                fields: vec![StructTraceField {
                    field_index: 0,
                    field_offset: 0,
                    value_size: VALUE_BYTES as u32,
                    kind: TraceSlotKind::Scalar,
                }],
            })?;
            let mut words: Vec<PersistentDirectRef> = Vec::new();
            for transaction in 1..=length {
                let body = encode_object_record_for_test(
                    7,
                    transaction,
                    101,
                    &ObjectPayload::Struct(vec![ObjectValue::I32(transaction as i32)]),
                )?;
                let outer = TxDataRecordHeader {
                    logical_id: pack_object_granule_id(PackedGranuleDomain::TStruct, 7)?,
                    version: transaction,
                    kind: PackedGranuleDomain::TStruct as u16,
                    role: 0,
                    payload_len: u32::try_from(body.len())?,
                    type_info: 101,
                };
                let allocation = direct_chain_format::encode_version_record(
                    [outer.as_bytes().as_slice(), body.as_slice()].concat(),
                    VersionMetadata {
                        predecessor: words.last().map_or(0, |word| word.as_raw()),
                        timestamp: u64::from(transaction),
                        publication: DirectPublicationKey {
                            stream: 7,
                            transaction,
                        },
                    },
                )?;
                let stream = region.stream_cursor(0x4000_0007);
                let at = region.append_data_record(stream, &allocation)?;
                region.flush_data_chunk(at.chunk_start_block)?;
                words.push(PersistentDirectRef::new(
                    u64::from(at.data_block) * BLOCK_SIZE as u64 + u64::from(at.data_offset),
                    region.block_generation(at.data_block)?,
                )?);
                if aborted != Some(transaction) {
                    let mut entry = TxLogEntry::new(
                        outer.logical_id,
                        transaction,
                        (transaction << 1) | 1,
                        at.data_block,
                        at.data_offset,
                    );
                    entry.set_data_block_generation(region.block_generation(at.data_block)?)?;
                    entry.seal_crc32();
                    let stream = region.stream_cursor(7);
                    let block = region.append_log_entry(stream, entry)?;
                    region.flush_log_block(block)?;
                }
            }
            region.fence()?;
            let recovered = recover_file_backed_region_snapshot(&region)?;
            let mut state = TransactionState::default();
            state.recovery_gc_reader = Some(super::super::GcPageReader::from_region_view(
                &region.view(),
            )?);
            let prepared = state.prepare_recovered_direct_chain_install(&recovered)?;
            let runtime = TransactionRegionRuntime::default();
            let attachment = runtime.attach_store_for_test();
            let source = region.view().mapped_region_source().unwrap();
            runtime
                .storage_execution_owner()?
                .claim(vec![source.backing_lifetime_pin()?])?;
            let permit = runtime.begin_storage_recovery()?;
            let staged = TransactionRegionRuntime::default();
            prepared.install_staging(&runtime, &staged, &permit)?;
            runtime
                .prepare_recovered_runtime_install(staged, false, false, &permit)?
                .commit_with_local(&permit, || ())?;
            let space = DirectAddressSpace::from_mapped_regions(
                vec![MappedGcReadBackend::from_view(&region.view())?],
                region.view().storage_incarnation()?,
                runtime.clone(),
            )?;
            // Recovery may already install direct-to-tail cells. Explicitly
            // seed immediate valid edges so this fixture measures live reads.
            let owner = runtime.storage_execution_owner()?;
            for (index, &word) in words.iter().enumerate() {
                let record = space.resolve(word, DirectSourceAdmission::Gc(&permit))?;
                source.store_rebuildable_forward_cell_with_owner(
                    record.forward_cell_offset()?,
                    words.get(index + 1).map_or(0, |word| word.as_raw()),
                    &owner,
                )?;
            }
            drop(permit);
            Ok(Self {
                _directory: directory,
                _attachment: attachment,
                region,
                runtime,
                space,
                words,
            })
        }

        fn set_successor(
            &self,
            index: usize,
            raw: u64,
            admission: DirectSourceAdmission<'_>,
        ) -> Result<()> {
            let record = self.space.resolve(self.words[index], admission)?;
            self.space
                .0
                .source
                .store_rebuildable_forward_cell_with_owner(
                    record.forward_cell_offset()?,
                    raw,
                    &self.runtime.storage_execution_owner()?,
                )
        }

        fn replace_predecessor(
            &self,
            index: usize,
            predecessor: u64,
            admission: DirectSourceAdmission<'_>,
        ) -> Result<()> {
            let record = self.space.resolve(self.words[index], admission)?;
            let at = usize::try_from(record.reference().file_offset())?;
            let len = OUTER_BYTES
                + record.header().record_len as usize
                + super::super::direct_chain_format::AUX_IMMUTABLE_BYTES;
            let mut immutable = self.region.view().read(at, len)?;
            super::super::direct_chain_format::replace_metadata(
                &mut immutable,
                super::super::direct_chain_format::VersionMetadata {
                    predecessor,
                    ..record.version_metadata()?
                },
            )?;
            FileBackedMemoryBlockRegion::open_with_execution_owner(
                &self._directory.path().join("shortening"),
                Some(self.runtime.storage_execution_owner()?),
            )?
            .write(at, &immutable)
        }

        fn install_test_topology(
            &self,
            current: &[bool],
            permit: &PersistentGcRegionPermit,
        ) -> Result<()> {
            use crate::runtime::transaction::direct_chain::{DirectChain, DirectChainMember};
            self.runtime.validate_capture_admission(permit)?;
            ensure!(
                current.len() == self.words.len(),
                "test topology count mismatch"
            );
            let mut publications = Vec::new();
            for (&word, &current_chain) in self.words.iter().zip(current) {
                let record = self
                    .space
                    .resolve(word, DirectSourceAdmission::Gc(permit))?;
                let metadata = record.version_metadata()?;
                let outcome = self
                    .runtime
                    .direct_chain()
                    .publication_outcome(metadata.publication)?
                    .context("test member lacks an outcome")?;
                publications.push((
                    metadata.publication,
                    outcome,
                    vec![DirectChainMember {
                        object: record.identity(),
                        raw: word.as_raw(),
                        predecessor: metadata.predecessor,
                        current_chain,
                    }],
                ));
            }
            let prepared =
                DirectChain::prepare_recovered_state(self.words.len() as u64, publications)?;
            let displaced = self
                .runtime
                .direct_chain()
                .lock_recovered_install()?
                .install_recovered(prepared);
            drop(displaced);
            Ok(())
        }
    }

    #[test]
    fn native_tail_shortens_actual_cells_and_preserves_snapshot_predecessors() -> Result<()> {
        let fixture = ChainFixture::new(3, None)?;
        let permit = fixture.runtime.begin_user_transaction_region()?;
        let admission = DirectSourceAdmission::User(&permit);
        let before = fixture.space.counters();
        let tail = fixture.space.tail(fixture.words[0], admission)?;
        assert_eq!(tail.reference(), fixture.words[2]);
        assert_eq!(
            tail.version_metadata()?.predecessor,
            fixture.words[1].as_raw()
        );
        assert_eq!(fixture.space.counters().resolved - before.resolved, 3);
        drop(tail);
        let anchor = fixture.space.resolve(fixture.words[0], admission)?;
        assert_eq!(anchor.successor()?, fixture.words[2].as_raw());
        drop(anchor);
        let before = fixture.space.counters();
        drop(fixture.space.tail(fixture.words[0], admission)?);
        assert_eq!(fixture.space.counters().resolved - before.resolved, 2);
        let selected = fixture
            .space
            .select_version(fixture.words[0], 2, admission)?
            .unwrap();
        assert_eq!(selected.reference(), fixture.words[1]);
        assert_eq!(
            selected.read(ObjectRead::StructField(0))?,
            DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(2)))
        );
        drop(selected);
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            0
        );
        Ok(())
    }

    #[test]
    fn native_shortcut_keeps_aborted_middle_for_backward_visibility() -> Result<()> {
        let fixture = ChainFixture::new(3, Some(2))?;
        let permit = fixture.runtime.begin_user_transaction_region()?;
        let admission = DirectSourceAdmission::User(&permit);
        let selected = fixture
            .space
            .select_version(fixture.words[0], 2, admission)?
            .unwrap();
        assert_eq!(selected.reference(), fixture.words[0]);
        let tail = fixture.space.resolve(fixture.words[2], admission)?;
        assert_eq!(
            tail.version_metadata()?.predecessor,
            fixture.words[1].as_raw()
        );
        Ok(())
    }

    #[test]
    fn native_navigation_rejects_bad_first_and_later_hops_without_leaking_pins() -> Result<()> {
        let fixture = ChainFixture::new(3, None)?;
        let permit = fixture.runtime.begin_user_transaction_region()?;
        let admission = DirectSourceAdmission::User(&permit);
        fixture.set_successor(0, fixture.words[0].as_raw(), admission)?;
        assert!(fixture.space.tail(fixture.words[0], admission).is_err());
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            0
        );
        fixture.set_successor(0, fixture.words[1].as_raw(), admission)?;
        fixture.set_successor(1, fixture.words[0].as_raw(), admission)?;
        assert!(fixture.space.tail(fixture.words[0], admission).is_err());
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            0
        );
        Ok(())
    }

    #[test]
    fn native_live_reads_reject_same_identity_detached_e_even_with_zero_links() -> Result<()> {
        let fixture = ChainFixture::new(2, None)?;
        let permit = fixture.runtime.begin_persistent_gc()?;
        let admission = DirectSourceAdmission::Gc(&permit);
        fixture.set_successor(0, 0, admission)?;
        fixture.replace_predecessor(1, 0, admission)?;
        fixture.install_test_topology(&[false, true], &permit)?;
        let current = fixture.space.resolve(fixture.words[1], admission)?;
        let historical = fixture.space.resolve(fixture.words[0], admission)?;
        assert_eq!(current.identity(), historical.identity());
        assert_eq!(historical.successor()?, 0);
        assert_eq!(historical.version_metadata()?.predecessor, 0);
        assert!(historical.navigation_position()?.ordinal().is_none());
        // Exact retained-record reads remain available; live selection must not
        // turn the historical member's committed outcome into current authority.
        assert_eq!(
            historical.read(ObjectRead::StructField(0))?,
            DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(1)))
        );
        drop((current, historical));
        assert!(fixture.space.tail(fixture.words[0], admission).is_err());
        assert!(
            fixture
                .space
                .select_version(fixture.words[0], u64::MAX, admission)
                .is_err()
        );
        assert_eq!(
            fixture
                .space
                .select_version(fixture.words[1], u64::MAX, admission)?
                .unwrap()
                .reference(),
            fixture.words[1]
        );
        fixture.set_successor(1, fixture.words[0].as_raw(), admission)?;
        assert!(fixture.space.tail(fixture.words[1], admission).is_err());
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            0
        );
        Ok(())
    }

    #[test]
    fn native_backscan_rejects_nondecreasing_authenticated_predecessor() -> Result<()> {
        let fixture = ChainFixture::new(3, None)?;
        let permit = fixture.runtime.begin_user_transaction_region()?;
        let admission = DirectSourceAdmission::User(&permit);
        fixture.replace_predecessor(2, fixture.words[2].as_raw(), admission)?;
        assert!(
            fixture
                .space
                .select_version(fixture.words[0], 1, admission)
                .is_err()
        );
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            0
        );
        Ok(())
    }

    #[test]
    fn native_tail_authenticates_even_an_initial_zero_cell() -> Result<()> {
        let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(9)]));
        let permit = fixture.runtime.begin_user_transaction_region()?;
        let admission = DirectSourceAdmission::User(&permit);
        // This fixture deliberately publishes bytes without registry admission.
        assert_eq!(
            fixture
                .space
                .resolve(fixture.pointer, admission)?
                .successor()?,
            0
        );
        assert!(fixture.space.tail(fixture.pointer, admission).is_err());
        assert!(
            fixture
                .space
                .select_version(fixture.pointer, u64::MAX, admission)
                .is_err()
        );
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            0
        );
        Ok(())
    }

    #[test]
    fn native_gc_admission_can_shorten_without_changing_immutable_history() -> Result<()> {
        let fixture = ChainFixture::new(3, None)?;
        let permit = fixture.runtime.begin_persistent_gc()?;
        let admission = DirectSourceAdmission::Gc(&permit);
        drop(fixture.space.tail(fixture.words[0], admission)?);
        let anchor = fixture.space.resolve(fixture.words[0], admission)?;
        assert_eq!(anchor.successor()?, fixture.words[2].as_raw());
        Ok(())
    }

    #[test]
    fn native_long_walk_uses_at_most_three_leases_and_backscan_releases_them() -> Result<()> {
        let mut fixture = ChainFixture::new(96, None)?;
        let peak = Arc::new(AtomicU64::new(0));
        let source = Arc::new(LeaseObservingSource {
            source: fixture.space.0.source.clone(),
            runtime: fixture.runtime.clone(),
            peak: peak.clone(),
        });
        Arc::get_mut(&mut fixture.space.0).unwrap().source = source;
        let permit = fixture.runtime.begin_user_transaction_region()?;
        let admission = DirectSourceAdmission::User(&permit);
        let selected = fixture
            .space
            .select_version(fixture.words[0], 1, admission)?
            .unwrap();
        assert_eq!(selected.reference(), fixture.words[0]);
        assert_eq!(peak.load(Ordering::Relaxed), 3);
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            1
        );
        drop(selected);
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            0
        );
        Ok(())
    }

    #[test]
    fn retained_pins_share_exact_extent_without_weakening_validation_or_authority() -> Result<()> {
        let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(9)]));
        let user = fixture.runtime.begin_user_transaction_region()?;
        let mut pins = DirectSourcePins::default();
        // More aliases than the registry's total independent lease capacity.
        for _ in 0..8200 {
            pins.retain(fixture.space.resolve_with_cached_identity(
                fixture.pointer,
                ObjectId { object_index: 7 },
                DirectSourceAdmission::User(&user),
            )?)?;
        }
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            1
        );
        let key = pins.records.values().next().unwrap().lease.key();
        assert!(
            fixture
                .space
                .resolve_with_cached_identity(
                    fixture.pointer,
                    ObjectId { object_index: 8 },
                    DirectSourceAdmission::User(&user),
                )
                .is_err(),
            "a retained chunk does not authenticate another identity"
        );
        let foreign = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(9)]));
        let other_user = foreign.runtime.begin_user_transaction_region()?;
        assert!(
            pins.retain(
                foreign
                    .space
                    .resolve(foreign.pointer, DirectSourceAdmission::User(&other_user),)?
            )
            .is_err(),
            "a pin set cannot merge another backing/runtime"
        );
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            1
        );
        drop(user);
        fixture.runtime.set_durable_gc_pending(true)?;
        let _maintenance = fixture.runtime.begin_durable_gc_with_policy()?;
        assert!(fixture.runtime.source_span_is_pinned(key)?);
        pins.clear();
        assert!(!fixture.runtime.source_span_is_pinned(key)?);
        assert_eq!(
            fixture.runtime.source_lease_usage()?.unwrap().live_leases,
            0
        );
        Ok(())
    }

    #[test]
    fn native_projection_reads_no_heap_cells_or_whole_payloads() {
        let fixture = Fixture::new(ObjectPayload::Array(
            (0..8192).map(ObjectValue::I32).collect(),
        ));
        reset_object_read_counters_for_test();
        reset_decode_record_calls_for_test();
        let user = fixture.runtime.begin_user_transaction_region().unwrap();
        let record = fixture
            .space
            .resolve(fixture.pointer, DirectSourceAdmission::User(&user))
            .unwrap();
        assert_eq!(record.identity(), ObjectId { object_index: 7 });
        assert_eq!(record.kind(), ObjectKind::Array);
        assert_eq!(record.record_version(), 3);
        assert_eq!(record.type_layout_id().get(), 101);
        let before = fixture.space.counters();
        for index in [0, 4095, 8191] {
            assert_eq!(
                record.read(ObjectRead::ArrayElement(index)).unwrap(),
                DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(
                    index as i32
                )))
            );
        }
        assert_eq!(
            record.read(ObjectRead::ArrayLen).unwrap(),
            DirectObjectReadResult::Len(8192)
        );
        let after = fixture.space.counters();
        assert_eq!(after.resolved, 1);
        assert_eq!(after.record_ranges - before.record_ranges, 4);
        assert_eq!(after.record_bytes - before.record_bytes, 64);
        assert_eq!(after.projected_slots, 3);
        assert_eq!(decode_record_calls_for_test(), 0);
        let counts = object_read_counters_for_test();
        assert_eq!(
            (
                counts.payload_clone_calls,
                counts.payload_decode_allocations,
                counts.payload_decoded_values,
                counts.admission_validated_values
            ),
            (0, 0, 0, 0)
        );
        assert!(record.read(ObjectRead::ArrayElement(8192)).is_err());
        assert!(record.read(ObjectRead::StructField(0)).is_err());
        assert!(record.read_range(usize::MAX, 20).is_err());
        assert!(
            record
                .read_range(record.header().record_len as usize, 1)
                .is_err()
        );
        assert_eq!(fixture.space.counters(), after);
    }

    #[test]
    fn native_odd_field_records_need_no_padding_or_eight_byte_alignment() {
        let mut fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(7)]));
        let markers = publish_batch(
            &mut fixture.log,
            &fixture.runtime,
            8,
            &(8..=10)
                .map(|id| {
                    publication(
                        id,
                        &ObjectPayload::Struct(vec![ObjectValue::I32(id as i32)]),
                    )
                })
                .collect::<Vec<_>>(),
        );
        let offset = |marker: PendingCommitLogEntry| {
            u64::from(marker.data_block) * BLOCK_SIZE as u64 + u64::from(marker.data_offset)
        };
        let first_offset = offset(markers[0]);
        let second_offset = offset(markers[1]);
        let third_offset = offset(markers[2]);
        let record_bytes = (OUTER_BYTES
            + size_of::<TxObjectHeader>()
            + VALUE_BYTES
            + super::super::direct_chain_format::AUX_ALLOCATION_BYTES)
            as u64;
        assert_eq!(second_offset - first_offset, record_bytes);
        assert_eq!(third_offset - second_offset, record_bytes);
        assert_eq!(
            (first_offset & 7, second_offset & 7, third_offset & 7),
            (4, 0, 4)
        );
        let user = fixture.runtime.begin_user_transaction_region().unwrap();
        for (offset, id) in [(first_offset, 8), (second_offset, 9), (third_offset, 10)] {
            let record = fixture
                .space
                .reference_at_record_offset(offset, DirectSourceAdmission::User(&user))
                .unwrap();
            assert_eq!(record.identity(), ObjectId { object_index: id });
            assert_eq!(record.reference().file_offset(), offset);
            assert_eq!(record.forward_cell_offset().unwrap() % 8, 0);
            assert_eq!(record.successor().unwrap(), 0);
            assert_eq!(
                record.read(ObjectRead::StructField(0)).unwrap(),
                DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(
                    id as i32
                )))
            );
        }
    }

    #[test]
    fn native_header_mismatch_and_extent_bounds_release_the_lease() {
        for fault in 0..4 {
            let fixture = Fixture::new(ObjectPayload::Array(vec![ObjectValue::I32(17)]));
            match fault {
                0 => fixture.write(OUTER_BYTES + 8, &999u64.to_le_bytes()),
                1 => fixture.write(16, &u32::MAX.to_le_bytes()),
                2 => fixture.write(
                    OUTER_BYTES + size_of::<TxObjectHeader>(),
                    &2u32.to_le_bytes(),
                ),
                _ => fixture.write(OUTER_BYTES + 22, &0u16.to_le_bytes()),
            }
            let user = fixture.runtime.begin_user_transaction_region().unwrap();
            assert!(
                fixture
                    .space
                    .resolve(fixture.pointer, DirectSourceAdmission::User(&user))
                    .is_err()
            );
            assert_eq!(
                fixture
                    .runtime
                    .source_lease_usage()
                    .unwrap()
                    .unwrap()
                    .live_leases,
                0
            );
            assert_eq!(fixture.space.counters().resolved, 0);
            if fault == 1 {
                assert_eq!(fixture.space.counters().record_bytes, OUTER_BYTES as u64);
            }
        }
    }

    #[test]
    fn native_reference_at_offset_checks_alignment_bounds_and_generation_cap() {
        let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
        let user = fixture.runtime.begin_user_transaction_region().unwrap();
        let record = fixture
            .space
            .reference_at_record_offset(
                fixture.pointer.file_offset(),
                DirectSourceAdmission::User(&user),
            )
            .unwrap();
        assert_eq!(record.reference(), fixture.pointer);
        assert_eq!(record.identity(), ObjectId { object_index: 7 });
        assert_eq!(
            record.read(ObjectRead::StructField(0)).unwrap(),
            DirectObjectReadResult::Value(DirectObjectValue::Value(ObjectValue::I32(17)))
        );
        drop(record);
        let before = fixture.space.counters();
        for offset in [
            fixture.pointer.file_offset() + 2,
            fixture.space.view().bytes_len() as u64,
            u64::MAX,
        ] {
            assert!(
                fixture
                    .space
                    .reference_at_record_offset(offset, DirectSourceAdmission::User(&user))
                    .is_err()
            );
        }
        assert_eq!(fixture.space.counters(), before);

        // Inject unencodable native metadata; construction must reject rather
        // than truncate or wrap generation bits. Allocator policy owns avoiding
        // this state during actual allocation/reuse.
        let mut native = fixture.native();
        let prefix = native.view().read(0, 48).unwrap();
        let table = u32::from_le_bytes(prefix[12..16].try_into().unwrap()) as usize * BLOCK_SIZE;
        let mut meta = native.view().block_meta(fixture.marker.data_block).unwrap();
        meta.generation = crate::runtime::transaction::direct_address::MAX_DIRECT_GENERATION + 1;
        native
            .write(
                table + fixture.marker.data_block as usize * meta.as_bytes().len(),
                &meta.as_bytes(),
            )
            .unwrap();
        let error = fixture
            .space
            .reference_at_record_offset(
                fixture.pointer.file_offset(),
                DirectSourceAdmission::User(&user),
            )
            .unwrap_err();
        assert!(error.to_string().contains("13 bits"));
        assert_eq!(fixture.space.counters(), before);
        assert_eq!(
            fixture
                .runtime
                .source_lease_usage()
                .unwrap()
                .unwrap()
                .live_leases,
            0
        );
    }

    #[test]
    fn native_stale_generation_and_incarnation_are_refused() {
        let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
        let user = fixture.runtime.begin_user_transaction_region().unwrap();
        let stale = PersistentDirectRef::new(
            fixture.pointer.file_offset(),
            fixture.pointer.generation() + 1,
        )
        .unwrap();
        assert!(
            fixture
                .space
                .resolve(stale, DirectSourceAdmission::User(&user))
                .is_err()
        );
        assert_eq!(fixture.space.counters().record_bytes, 0);
        let record = fixture
            .space
            .resolve(fixture.pointer, DirectSourceAdmission::User(&user))
            .unwrap();
        let mut native = fixture.native();
        let region_prefix = native.view().read(0, 48).unwrap();
        let table =
            u32::from_le_bytes(region_prefix[12..16].try_into().unwrap()) as usize * BLOCK_SIZE;
        let mut meta = native
            .view()
            .block_meta(fixture.marker.chunk_start_block)
            .unwrap();
        meta.generation += 1;
        // Deliberate native metadata corruption, not a permitted retirement.
        native
            .write(
                table + fixture.marker.chunk_start_block as usize * meta.as_bytes().len(),
                &meta.as_bytes(),
            )
            .unwrap();
        assert!(record.read(ObjectRead::StructField(0)).is_err());
        meta.generation -= 1;
        native
            .write(
                table + fixture.marker.chunk_start_block as usize * meta.as_bytes().len(),
                &meta.as_bytes(),
            )
            .unwrap();
        let changed = fixture.space.0.incarnation.low ^ 1;
        native.write(40, &changed.to_le_bytes()).unwrap();
        assert!(record.read(ObjectRead::StructField(0)).is_err());
        assert!(
            fixture
                .space
                .resolve(fixture.pointer, DirectSourceAdmission::User(&user))
                .is_err()
        );
    }

    #[test]
    fn scalar_only_old_record_format_is_rejected_before_payload_access() {
        let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
        fixture.write(OUTER_BYTES + 22, &0u16.to_le_bytes());
        let user = fixture.runtime.begin_user_transaction_region().unwrap();
        let error = fixture
            .space
            .resolve(fixture.pointer, DirectSourceAdmission::User(&user))
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("persistent object requires the direct-offset chain format")
        );
        assert_eq!(
            fixture.space.counters().record_bytes,
            (OUTER_BYTES + size_of::<TxObjectHeader>()) as u64
        );
        assert_eq!(
            fixture
                .runtime
                .source_lease_usage()
                .unwrap()
                .unwrap()
                .live_leases,
            0
        );
    }

    #[test]
    fn real_pin_outlives_user_admission_and_blocks_reuse() {
        let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
        let user = fixture.runtime.begin_user_transaction_region().unwrap();
        let record = fixture
            .space
            .resolve(fixture.pointer, DirectSourceAdmission::User(&user))
            .unwrap();
        let key = record.lease.key();
        drop(user);
        let gc = fixture.runtime.begin_persistent_gc().unwrap();
        fixture.runtime.set_durable_gc_pending(true).unwrap();
        let reused = SourceKey {
            generation: key.generation + 1,
            ..key
        };
        assert!(
            fixture
                .runtime
                .begin_source_retirement(reused, &gc)
                .is_err()
        );
        assert!(record.read(ObjectRead::StructField(0)).is_ok());
        drop(record);
        fixture
            .runtime
            .begin_source_retirement(reused, &gc)
            .unwrap()
            .finish_rejected()
            .unwrap();
        let record = fixture
            .space
            .resolve(fixture.pointer, DirectSourceAdmission::Gc(&gc))
            .unwrap();
        assert!(fixture.runtime.begin_source_retirement(key, &gc).is_err());
        drop(record);
        fixture
            .runtime
            .begin_source_retirement(key, &gc)
            .unwrap()
            .finish_rejected()
            .unwrap();
    }

    #[test]
    fn retirement_intent_refuses_a_pin_before_any_record_bytes_are_read() {
        let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I32(17)]));
        let gc = fixture.runtime.begin_persistent_gc().unwrap();
        fixture.runtime.set_durable_gc_pending(true).unwrap();
        let view = fixture.space.view();
        let head = view.block_meta(fixture.marker.chunk_start_block).unwrap();
        let key = SourceKey {
            incarnation_high: fixture.space.0.incarnation.high,
            incarnation_low: fixture.space.0.incarnation.low,
            region: 0,
            chunk: fixture.marker.chunk_start_block,
            span_blocks: head.chunk_blocks,
            generation: head.generation,
        };
        let intent = fixture.runtime.begin_source_retirement(key, &gc).unwrap();
        assert!(
            fixture
                .space
                .reference_at_record_offset(
                    fixture.pointer.file_offset(),
                    DirectSourceAdmission::Gc(&gc)
                )
                .is_err()
        );
        assert_eq!(fixture.space.counters().record_bytes, 0);
        assert_eq!(
            fixture
                .runtime
                .source_lease_usage()
                .unwrap()
                .unwrap()
                .live_leases,
            0
        );
        intent.finish_rejected().unwrap();
        assert!(
            fixture
                .space
                .resolve(fixture.pointer, DirectSourceAdmission::Gc(&gc))
                .is_ok()
        );
    }

    #[test]
    fn region_count_incarnation_and_foreign_admission_are_checked() {
        let fixture = Fixture::new(ObjectPayload::Struct(vec![]));
        let regions = fixture.log.storage.gc_reader_regions().unwrap();
        assert!(
            DirectAddressSpace::from_mapped_regions(
                vec![regions[0].clone(), regions[0].clone()],
                fixture.space.0.incarnation,
                fixture.runtime.clone()
            )
            .is_err()
        );
        assert!(
            DirectAddressSpace::from_mapped_regions(
                regions.clone(),
                StorageIncarnation { high: 0, low: 0 },
                fixture.runtime.clone()
            )
            .is_err()
        );
        let foreign = TransactionRegionRuntime::default();
        assert!(
            DirectAddressSpace::from_mapped_regions(
                regions,
                fixture.space.0.incarnation,
                foreign.clone()
            )
            .is_err()
        );
        let user = foreign.begin_user_transaction_region().unwrap();
        assert!(
            fixture
                .space
                .resolve(fixture.pointer, DirectSourceAdmission::User(&user))
                .is_err()
        );
        assert_eq!(fixture.space.counters().record_bytes, 0);
    }

    #[test]
    fn direct_slots_never_decode_as_logical_ids_or_rewrite_scalars() {
        let pointer = PersistentDirectRef::new(4, 8191).unwrap();
        assert_eq!(
            decode_direct_value(&slot(DIRECT_OBJECT_VALUE_ABI_TAG_REF, pointer.as_raw(), 42))
                .unwrap(),
            DirectObjectValue::Reference {
                reference: DirectRef::Persistent(pointer),
                identity: Some(ObjectId { object_index: 41 }),
            }
        );
        assert!(decode_direct_value(&slot(OBJECT_VALUE_ABI_TAG_REF, pointer.as_raw(), 0)).is_err());
        assert!(
            decode_direct_value(&slot(OBJECT_VALUE_ABI_TAG_REF, pointer.as_raw(), 42)).is_err()
        );
        assert!(
            decode_direct_value(&slot(DIRECT_OBJECT_VALUE_ABI_TAG_REF, pointer.as_raw(), 0))
                .is_err()
        );
        assert!(decode_direct_value(&slot(DIRECT_OBJECT_VALUE_ABI_TAG_REF, 0, 1)).is_err());
        assert!(
            decode_direct_value(&slot(
                DIRECT_OBJECT_VALUE_ABI_TAG_REF,
                DirectRef::Volatile(7).as_raw().unwrap(),
                0
            ))
            .is_err()
        );
        assert_eq!(
            decode_direct_value(&slot(
                crate::runtime::transaction::object_value::OBJECT_VALUE_ABI_TAG_I64,
                pointer.as_raw(),
                0
            ))
            .unwrap(),
            DirectObjectValue::Value(ObjectValue::I64(pointer.as_raw() as i64))
        );
    }

    #[test]
    fn direct_cached_identity_null_and_i31_have_strict_canonical_forms() {
        let pointer = PersistentDirectRef::new(8, 1).unwrap();
        for object_index in [0, (1 << 60) - 1] {
            assert_eq!(
                decode_direct_value(&slot(
                    DIRECT_OBJECT_VALUE_ABI_TAG_REF,
                    pointer.as_raw(),
                    object_index + 1
                ))
                .unwrap(),
                DirectObjectValue::Reference {
                    reference: DirectRef::Persistent(pointer),
                    identity: Some(ObjectId { object_index }),
                }
            );
        }
        for high in [(1 << 60) + 1, u64::MAX] {
            assert!(
                decode_direct_value(&slot(
                    DIRECT_OBJECT_VALUE_ABI_TAG_REF,
                    pointer.as_raw(),
                    high
                ))
                .is_err()
            );
        }
        for reference in [
            DirectRef::Null,
            DirectRef::I31(0),
            DirectRef::I31(-1),
            DirectRef::I31(-0x4000_0000),
        ] {
            assert_eq!(
                decode_direct_value(&slot(
                    DIRECT_OBJECT_VALUE_ABI_TAG_REF,
                    reference.as_raw().unwrap(),
                    0
                ))
                .unwrap(),
                DirectObjectValue::Reference {
                    reference,
                    identity: None
                }
            );
            assert!(
                decode_direct_value(&slot(
                    DIRECT_OBJECT_VALUE_ABI_TAG_REF,
                    reference.as_raw().unwrap(),
                    1
                ))
                .is_err()
            );
        }
        assert!(
            decode_direct_value(&slot(
                DIRECT_OBJECT_VALUE_ABI_TAG_REF,
                DirectRef::Extern(7).as_raw().unwrap(),
                8
            ))
            .is_err()
        );
        assert_eq!(
            decode_direct_value(&slot(
                crate::runtime::transaction::object_value::OBJECT_VALUE_ABI_TAG_I31,
                0x7fff_ffff,
                0
            ))
            .unwrap(),
            DirectObjectValue::Value(ObjectValue::I31(-1))
        );
    }

    #[test]
    fn native_child_resolution_uses_the_pointer_and_crosschecks_cached_identity() {
        let fixture = Fixture::new(ObjectPayload::Struct(vec![ObjectValue::I64(0)]));
        // Install an encoded self-reference before read admission. Publication
        // serialization is owned by the caller; this test drives native reads.
        fixture.write(
            OUTER_BYTES + size_of::<TxObjectHeader>(),
            &slot(DIRECT_OBJECT_VALUE_ABI_TAG_REF, fixture.pointer.as_raw(), 8),
        );
        let user = fixture.runtime.begin_user_transaction_region().unwrap();
        let parent = fixture
            .space
            .resolve(fixture.pointer, DirectSourceAdmission::User(&user))
            .unwrap();
        let value = parent.read(ObjectRead::StructField(0)).unwrap();
        let DirectObjectReadResult::Value(DirectObjectValue::Reference {
            reference: DirectRef::Persistent(pointer),
            identity: Some(identity),
        }) = value
        else {
            panic!("direct pointer and cached identity were not preserved")
        };
        assert_eq!(pointer.as_raw(), fixture.pointer.as_raw());
        assert_eq!(identity, ObjectId { object_index: 7 });
        let before = fixture.space.counters();
        let mismatch = fixture
            .space
            .resolve_with_cached_identity(
                pointer,
                ObjectId { object_index: 8 },
                DirectSourceAdmission::User(&user),
            )
            .unwrap_err();
        assert!(mismatch.to_string().contains("cached identity"));
        let after = fixture.space.counters();
        assert_eq!(
            after.record_bytes - before.record_bytes,
            (OUTER_BYTES + size_of::<TxObjectHeader>()) as u64
        );
        assert_eq!(after.projected_slots, before.projected_slots);
        assert_eq!(
            fixture
                .runtime
                .source_lease_usage()
                .unwrap()
                .unwrap()
                .live_leases,
            1
        );
        let child = fixture
            .space
            .resolve_with_cached_identity(pointer, identity, DirectSourceAdmission::User(&user))
            .unwrap();
        assert_eq!(child.reference().as_raw(), pointer.as_raw());
        assert_eq!(child.identity(), identity);
        assert_eq!(
            child.read(ObjectRead::StructField(0)).unwrap(),
            DirectObjectReadResult::Value(DirectObjectValue::Reference {
                reference: DirectRef::Persistent(pointer),
                identity: Some(identity),
            })
        );
        drop(child);

        // A correct cache never rescues a stale/out-of-bounds physical source.
        let before = fixture.space.counters();
        let stale =
            PersistentDirectRef::new(pointer.file_offset(), pointer.generation() + 1).unwrap();
        let outside = PersistentDirectRef::new(
            fixture.space.view().bytes_len() as u64,
            pointer.generation(),
        )
        .unwrap();
        for pointer in [stale, outside] {
            assert!(
                fixture
                    .space
                    .resolve_with_cached_identity(
                        pointer,
                        identity,
                        DirectSourceAdmission::User(&user)
                    )
                    .is_err()
            );
        }
        assert_eq!(fixture.space.counters(), before);
        assert_eq!(
            fixture
                .runtime
                .source_lease_usage()
                .unwrap()
                .unwrap()
                .live_leases,
            1
        );
    }
}
