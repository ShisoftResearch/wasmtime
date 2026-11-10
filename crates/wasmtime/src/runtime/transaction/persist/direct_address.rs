//! Direct reads from one authenticated native storage image, without resident
//! object slots, record cells, winner installation, or logical-ID lookup.
//!
//! This is a storage boundary, not publication or permission authority. Callers
//! must admit references from committed graphs and acquire object permissions
//! using the returned stable identity before exposing payloads to Wasm. A valid
//! header/tail alone does not prove that a publication's LP committed.

use crate::prelude::*;
use crate::runtime::transaction::direct_address::{
    DIRECT_OBJECT_RECORD_FLAG, DirectRef, PersistentDirectRef,
};
use crate::runtime::transaction::object_heap::{
    ObjectRecordProjection, TxArrayHeader, TxObjectHeader, project_object_record,
};
use crate::runtime::transaction::object_value::{
    OBJECT_VALUE_ABI_TAG_REF, ObjectRead, ObjectValueAbi,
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
    /// Build the production read boundary from this backend's actual native
    /// mappings. Neither a composite source nor a caller-selected first region
    /// can bypass the single-region check in the constructor.
    pub(crate) fn direct_address_space(
        &self,
        runtime: TransactionRegionRuntime,
    ) -> Result<DirectAddressSpace> {
        DirectAddressSpace::from_mapped_regions(
            self.storage.gc_reader_regions()?,
            self.storage.gc_storage_incarnation(0)?,
            runtime,
        )
    }
}

impl DirectAddressSpace {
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
            header.flags & DIRECT_OBJECT_RECORD_FLAG != 0,
            "persistent object uses the old non-direct record format"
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
    pub(crate) fn kind(&self) -> ObjectKind {
        if self.array_length.is_some() {
            ObjectKind::Array
        } else {
            ObjectKind::Struct
        }
    }
    pub(crate) fn record_version(&self) -> u32 {
        self.header().version
    }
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

    fn read_absolute(&self, absolute: usize, len: usize) -> Result<Vec<u8>> {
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

#[cfg(test)]
mod tests {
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
        let mut publisher = StreamPublisher::new(&mut sink, binding.stream_id(), txid);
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
        let record_bytes = (OUTER_BYTES + size_of::<TxObjectHeader>() + VALUE_BYTES) as u64;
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
        assert!(error.to_string().contains("old non-direct record format"));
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
