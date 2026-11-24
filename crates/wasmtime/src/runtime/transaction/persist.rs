use super::region_runtime::SourceRetirementAuthority;
use crate::prelude::*;
#[cfg(test)]
use crate::runtime::transaction::PersistentObjectRefRaw;
use crate::runtime::transaction::PersistentRecoveredRecordLocation;
#[cfg(test)]
use crate::runtime::transaction::config::TMemoryRegionConfig;
use crate::runtime::transaction::type_layout::{
    PersistentTypeLayout, TypeLayoutId, TypeLayoutRegistry,
};
pub(crate) use crate::runtime::vm::block_region::RecoveredGcRecord;
use crate::runtime::vm::block_region::{
    BlockRegionBackendView, ControlRegionWriter, ControlReservationRegion, ControlSuccessorRequest,
    DaxPmemBlockRegion, FileBackedMemoryBlockRegion, NativeLogAppendReceipt, PreparationExclusion,
    RawCopyReservation, StorageBackingPin, StorageCoordinationKey, StorageExecutionOwner,
    StreamCursor,
};
#[cfg(test)]
use crate::runtime::vm::unpack_object_granule_id;
use crate::runtime::vm::{
    PackedGranuleDomain, StorageIncarnation, TMemory, TxLogEntry, TxLogEntryRole,
    pack_object_granule_id, pack_tmemory_size_logical_id,
};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

mod source;
pub(crate) use source::ObjectSourceRef;
mod gc_pages;
pub(crate) use gc_pages::*;
mod gc_retirement;
#[cfg(test)]
pub(crate) use gc_retirement::protection_measurement;
pub(crate) use gc_retirement::*;
pub(crate) mod direct_address;
pub(crate) mod direct_append;
pub(crate) mod direct_chain_format;
pub(crate) mod direct_chain_recovery;
pub(crate) mod direct_graph;
#[cfg(feature = "transaction-gc-offset-moving")]
pub(crate) mod direct_move;
#[cfg(feature = "transaction-gc-offset-moving")]
pub(crate) mod direct_move_graph;
#[cfg(feature = "transaction-gc-offset-moving")]
pub(crate) mod direct_trace_rebind;
mod gc_copy;
pub(crate) use gc_copy::*;
pub(crate) mod control_initialization;
pub(crate) use control_initialization::{
    ControlInitializationCursor, ControlInitializationOwners, InitializedControlCapture,
};
mod control_forget;
mod control_linear;
mod control_publication;
mod control_retirement;
mod pending_recovery;
pub(crate) use control_forget::{
    AutomaticForgetControl, ForgetDeferred, ForgetProgress, ForgetStart,
};
pub(crate) use control_linear::ReconciledLinearCapture;
pub(crate) use control_retirement::{
    ControlRetirementCursor, ControlRetirementExtent, ControlRetirementReport,
};
pub(crate) mod gc_control;
pub(crate) mod gc_control_writer;
pub(crate) use control_publication::ControlPublicationProgress;
pub(super) mod publication_binding;
#[cfg(test)]
mod receipt_tests;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) use publication_binding::{BoundPublication, RawControlInitializationParts};

#[cfg(test)]
use super::persist_region_set::MultiRegionDurableLogBackend;

#[derive(Debug, Clone)]
pub(crate) struct PendingPublication {
    pub(crate) logical_id: u64,
    pub(crate) version: u32,
    pub(crate) kind: u16,
    pub(crate) type_layout_id: u32,
    pub(crate) payload: Vec<u8>,
    /// Whether installing this object record represents a semantic write to
    /// the object's transaction granule. This is runtime-only commit metadata
    /// and is deliberately not part of the durable record encoding.
    pub(crate) bumps_object_granule_version: bool,
}

pub(crate) fn encode_data_record(pub_: &PendingPublication) -> Result<Vec<u8>> {
    TMemory::encode_publication_data_record(
        pub_.logical_id,
        pub_.version,
        pub_.kind,
        pub_.type_layout_id,
        &pub_.payload,
    )
}

#[derive(Debug, Clone)]
pub(crate) struct PendingGranuleUndo {
    pub(crate) logical_id: u64,
    pub(crate) version: u32,
    pub(crate) kind: u16,
    pub(crate) type_info: u32,
    pub(crate) old_granule_bytes: Vec<u8>,
}

/// A Redo after-image of one tmemory granule, logged before the commit point
/// and installed in place after it.
#[derive(Debug, Clone)]
pub(crate) struct PendingGranuleRedo {
    pub(crate) logical_id: u64,
    pub(crate) version: u32,
    pub(crate) kind: u16,
    pub(crate) type_info: u32,
    pub(crate) new_granule_bytes: Vec<u8>,
}

impl PendingGranuleRedo {
    pub(crate) fn tmemory(logical_id: u64, version: u32, new_granule_bytes: Vec<u8>) -> Self {
        Self {
            logical_id,
            version,
            kind: PackedGranuleDomain::TMemory as u16,
            type_info: 0,
            new_granule_bytes,
        }
    }
}

pub(crate) fn encode_redo_data_record(redo: &PendingGranuleRedo) -> Result<Vec<u8>> {
    TMemory::encode_granule_redo_data_record(
        redo.logical_id,
        redo.version,
        redo.kind,
        redo.type_info,
        &redo.new_granule_bytes,
    )
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct PendingCommitLogEntry {
    pub(crate) receipt: LogAppendReceipt,
    pub(crate) logical_id: u64,
    pub(crate) version: u32,
    pub(crate) chunk_start_block: u32,
    pub(crate) data_block: u32,
    pub(crate) data_offset: u32,
    pub(crate) data_block_generation: u32,
    pub(crate) durable_region_index: u32,
    pub(crate) role: TxLogEntryRole,
}

/// Append-time mutation identity, never durable commitment or replay authority.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct LogAppendReceipt {
    region: u32,
    identity: AppendIdentity,
}
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum AppendIdentity {
    Native(NativeLogAppendReceipt),
    Volatile {
        instance: u64,
        ordinal: u64,
        stream: u32,
        preimage: TxLogEntry,
    },
}
impl LogAppendReceipt {
    fn native(receipt: NativeLogAppendReceipt) -> Self {
        Self {
            region: 0,
            identity: AppendIdentity::Native(receipt),
        }
    }
    pub(super) fn region(self) -> u32 {
        self.region
    }
    pub(super) fn in_region(mut self, region: u32) -> Self {
        self.region = region;
        self
    }
    fn stream(self) -> u32 {
        match self.identity {
            AppendIdentity::Native(r) => r.stream(),
            AppendIdentity::Volatile { stream, .. } => stream,
        }
    }
    fn preimage(self) -> TxLogEntry {
        match self.identity {
            AppendIdentity::Native(r) => r.preimage(),
            AppendIdentity::Volatile { preimage, .. } => preimage,
        }
    }
    pub(super) fn native_receipt(self) -> Result<NativeLogAppendReceipt> {
        match self.identity {
            AppendIdentity::Native(r) => Ok(r),
            AppendIdentity::Volatile { .. } => {
                bail!("volatile append receipt cannot mutate native storage")
            }
        }
    }
    fn txid(self) -> u32 {
        self.preimage().tx_meta >> 1
    }
    fn validate_preimage(self, mut actual: TxLogEntry) -> Result<()> {
        ensure!(actual.validate_crc32(), "corrupt commit LP entry");
        let mut expected = self.preimage();
        actual.tx_meta &= !1;
        expected.tx_meta &= !1;
        ensure!(
            actual == expected,
            "commit LP differs from append receipt preimage (including txid)"
        );
        Ok(())
    }
}
impl PendingCommitLogEntry {
    pub(super) fn validate_receipt(self, stream: u32) -> Result<()> {
        let entry = self.receipt.preimage();
        ensure!(
            self.receipt.stream() == stream
                && self.receipt.region() == self.durable_region_index
                && entry.logical_id == self.logical_id
                && entry.version == self.version
                && entry.data_block == self.data_block
                && entry.data_offset == self.data_offset
                && entry.data_block_generation() == self.data_block_generation
                && entry.role()? == self.role,
            "commit marker differs from append receipt or actual data/log region"
        );
        Ok(())
    }
}

/// Explicit volatile append actor. Ordinals never restart when a stream is
/// removed/recreated, and cannot be mistaken for native allocation identities.
#[derive(Debug)]
struct VolatileAppendIssuer {
    instance: u64,
    next: u64,
    latest: BTreeMap<u32, LogAppendReceipt>,
}
impl Default for VolatileAppendIssuer {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let instance = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("volatile append actor identity exhausted");
        Self {
            instance,
            next: 0,
            latest: BTreeMap::new(),
        }
    }
}
impl VolatileAppendIssuer {
    fn appended(&mut self, stream: u32, preimage: TxLogEntry) -> Result<LogAppendReceipt> {
        self.next = self
            .next
            .checked_add(1)
            .context("volatile append ordinal exhausted")?;
        let receipt = LogAppendReceipt {
            region: 0,
            identity: AppendIdentity::Volatile {
                instance: self.instance,
                ordinal: self.next,
                stream,
                preimage,
            },
        };
        self.latest.insert(stream, receipt);
        Ok(receipt)
    }
    fn validate(&self, stream: u32, marker: PendingCommitLogEntry) -> Result<()> {
        marker.validate_receipt(stream)?;
        // Multi-region wrappers supply the actual external region separately.
        let local = marker.receipt.in_region(0);
        ensure!(
            self.latest.get(&stream) == Some(&local),
            "commit receipt belongs to another volatile append or actor"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct LinearUndoChunkId {
    pub(crate) chunk_start_block: u32,
    pub(crate) generation: u32,
    pub(crate) durable_region_index: u32,
}

#[derive(Debug, Clone, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum DurableLogCleanupIdentity {
    Instance(u64),
    SharedFileBacked(StorageIncarnation),
    Reopenable {
        backend: DurableLogCleanupBackend,
        storage_incarnations: Vec<StorageIncarnation>,
    },
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum DurableLogCleanupBackend {
    DaxPmem,
    CxlPmem,
    DaxPmemRegions,
    FileBackedRegions,
}

static NEXT_DURABLE_LOG_CLEANUP_IDENTITY: AtomicU64 = AtomicU64::new(1);
static SHARED_DURABLE_ALLOCATOR_LOCKS: OnceLock<
    Mutex<BTreeMap<StorageCoordinationKey, Weak<Mutex<()>>>>,
> = OnceLock::new();

pub(crate) fn shared_allocator_lock_for_storage(
    storage_key: StorageCoordinationKey,
    preferred: Option<Arc<Mutex<()>>>,
) -> Result<Arc<Mutex<()>>> {
    let registry = SHARED_DURABLE_ALLOCATOR_LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut registry = registry
        .lock()
        .map_err(|_| crate::format_err!("shared durable allocator registry lock poisoned"))?;
    if let Some(lock) = registry.get(&storage_key).and_then(Weak::upgrade) {
        return Ok(lock);
    }
    let lock = preferred.unwrap_or_else(|| Arc::new(Mutex::new(())));
    registry.insert(storage_key, Arc::downgrade(&lock));
    Ok(lock)
}

const STORAGE_BIND_RETRY_LIMIT: usize = 8;

pub(super) fn bind_region_allocator_lock<R>(
    region: R,
    preferred: Option<Arc<Mutex<()>>>,
) -> Result<DurableRegionLog<R>>
where
    R: DurableRegionStorage,
{
    for _ in 0..STORAGE_BIND_RETRY_LIMIT {
        let storage_key = region.storage_coordination_key()?;
        let allocator_lock =
            shared_allocator_lock_for_storage(storage_key.clone(), preferred.clone())?;
        let guard = allocator_lock
            .lock()
            .map_err(|_| crate::format_err!("shared durable log allocator lock poisoned"))?;
        if region.storage_coordination_key()? != storage_key {
            continue;
        }
        let storage_incarnation = region.storage_incarnation()?;
        drop(guard);
        return Ok(DurableRegionLog::new_bound(
            region,
            storage_incarnation,
            allocator_lock,
        ));
    }
    bail!("durable storage identity changed repeatedly while binding its operation lock")
}

pub(super) fn bind_opened_file_backed_region(
    mut region: FileBackedMemoryBlockRegion,
    preferred: Option<Arc<Mutex<()>>>,
) -> Result<DurableRegionLog<FileBackedMemoryBlockRegion>> {
    for _ in 0..STORAGE_BIND_RETRY_LIMIT {
        let storage_key = region.storage_coordination_key()?;
        let storage_incarnation = region.storage_incarnation()?;
        let allocator_lock =
            shared_allocator_lock_for_storage(storage_key.clone(), preferred.clone())?;
        let guard = allocator_lock
            .lock()
            .map_err(|_| crate::format_err!("shared durable log allocator lock poisoned"))?;
        if region.storage_coordination_key()? != storage_key
            || region.storage_incarnation()? != storage_incarnation
        {
            continue;
        }
        region.refresh_from_image()?;
        if region.storage_coordination_key()? != storage_key
            || region.storage_incarnation()? != storage_incarnation
        {
            continue;
        }
        drop(guard);
        return Ok(DurableRegionLog::new_bound(
            region,
            storage_incarnation,
            allocator_lock,
        ));
    }
    bail!("durable storage identity changed repeatedly while opening the transaction log")
}

pub(super) fn create_bound_file_backed_region<R>(
    path: &Path,
    preferred: Option<Arc<Mutex<()>>>,
    create: impl FnOnce() -> Result<R>,
) -> Result<DurableRegionLog<R>>
where
    R: DurableRegionStorage,
{
    let mut create = Some(create);
    for _ in 0..STORAGE_BIND_RETRY_LIMIT {
        let observed_key =
            crate::runtime::vm::block_region::file_backed_region_storage_coordination_key(path)?;
        let operation_lock =
            shared_allocator_lock_for_storage(observed_key.clone(), preferred.clone())?;
        let guard = operation_lock
            .lock()
            .map_err(|_| crate::format_err!("shared durable log operation lock poisoned"))?;
        if crate::runtime::vm::block_region::file_backed_region_storage_coordination_key(path)?
            != observed_key
        {
            continue;
        }
        let region = create
            .take()
            .expect("file-backed durable region creator consumed more than once")(
        )?;
        let actual_key = region.storage_coordination_key()?;
        let actual_lock =
            shared_allocator_lock_for_storage(actual_key, Some(operation_lock.clone()))?;
        ensure!(
            Arc::ptr_eq(&actual_lock, &operation_lock),
            "new durable storage was concurrently bound to a different operation lock"
        );
        let storage_incarnation = region.storage_incarnation()?;
        drop(guard);
        return Ok(DurableRegionLog::new_bound(
            region,
            storage_incarnation,
            operation_lock,
        ));
    }
    bail!("durable storage identity changed repeatedly while creating the transaction log")
}

fn open_bound_file_backed_region(
    path: &Path,
    preferred: Option<Arc<Mutex<()>>>,
) -> Result<DurableRegionLog<FileBackedMemoryBlockRegion>> {
    open_bound_file_backed_region_with_execution_owner(path, preferred, None)
}

fn open_bound_file_backed_region_with_execution_owner(
    path: &Path,
    preferred: Option<Arc<Mutex<()>>>,
    owner: Option<Arc<StorageExecutionOwner>>,
) -> Result<DurableRegionLog<FileBackedMemoryBlockRegion>> {
    if let Some(owner) = &owner {
        owner.claim(vec![StorageBackingPin::open_existing(path)?])?;
    }
    for _ in 0..STORAGE_BIND_RETRY_LIMIT {
        let observed_key =
            crate::runtime::vm::block_region::file_backed_region_storage_coordination_key(path)?;
        let operation_lock =
            shared_allocator_lock_for_storage(observed_key.clone(), preferred.clone())?;
        let guard = operation_lock
            .lock()
            .map_err(|_| crate::format_err!("shared durable log operation lock poisoned"))?;
        if crate::runtime::vm::block_region::file_backed_region_storage_coordination_key(path)?
            != observed_key
        {
            continue;
        }

        // Opening reconstructs stream cursors and repairs orphaned block
        // reservations. It must run under the same lock as live publishers or
        // it can mistake an in-flight allocation for a recovery-time orphan.
        let mut region =
            FileBackedMemoryBlockRegion::open_with_execution_owner(path, owner.clone())?;
        let actual_key = region.storage_coordination_key()?;
        let actual_lock =
            shared_allocator_lock_for_storage(actual_key.clone(), Some(operation_lock.clone()))?;
        if actual_key != observed_key || !Arc::ptr_eq(&actual_lock, &operation_lock) {
            continue;
        }
        let storage_incarnation = region.storage_incarnation()?;
        drop(guard);
        return Ok(DurableRegionLog::new_bound(
            region,
            storage_incarnation,
            operation_lock,
        ));
    }
    bail!("durable storage identity changed repeatedly while opening the transaction log")
}

impl DurableLogCleanupIdentity {
    fn unique_instance() -> Self {
        Self::Instance(NEXT_DURABLE_LOG_CLEANUP_IDENTITY.fetch_add(1, Ordering::Relaxed))
    }

    pub(super) fn shared_file_backed(storage_incarnation: StorageIncarnation) -> Self {
        Self::SharedFileBacked(storage_incarnation)
    }

    pub(super) fn shared_file_backed_path(path: &Path) -> Result<Self> {
        Ok(Self::shared_file_backed(
            crate::runtime::vm::block_region::file_backed_region_storage_incarnation(path)?,
        ))
    }

    fn reopenable_path(
        backend: DurableLogCleanupBackend,
        storage_incarnation: StorageIncarnation,
    ) -> Self {
        Self::Reopenable {
            backend,
            storage_incarnations: vec![storage_incarnation],
        }
    }

    fn reopenable_regions(
        backend: DurableLogCleanupBackend,
        storage_incarnations: Vec<StorageIncarnation>,
    ) -> Self {
        Self::Reopenable {
            backend,
            storage_incarnations,
        }
    }
}

impl LinearUndoChunkId {
    pub(crate) fn from_marker(marker: PendingCommitLogEntry) -> Self {
        Self {
            chunk_start_block: marker.chunk_start_block,
            generation: marker.data_block_generation,
            durable_region_index: marker.durable_region_index,
        }
    }
}

pub(crate) fn encode_undo_data_record(undo: &PendingGranuleUndo) -> Result<Vec<u8>> {
    TMemory::encode_granule_undo_data_record(
        undo.logical_id,
        undo.version,
        undo.kind,
        undo.type_info,
        &undo.old_granule_bytes,
    )
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum DurableDataStream {
    ObjectPublication,
    TMemoryUndo,
    /// After-images written before a Redo commit point.
    RedoImage,
}

impl DurableDataStream {
    /// The stream's role tag, bits 30-31 of its physical data stream id.
    pub(crate) const fn stream_tag(self) -> u32 {
        const OBJECT_DATA_STREAM_TAG: u32 = 0x4000_0000;
        const TMEMORY_UNDO_DATA_STREAM_TAG: u32 = 0x8000_0000;
        // The one remaining value of the 2-bit tag; transaction stream ids
        // stay below 0x4000_0000, so it cannot collide with them.
        const REDO_IMAGE_DATA_STREAM_TAG: u32 = 0xC000_0000;
        match self {
            DurableDataStream::ObjectPublication => OBJECT_DATA_STREAM_TAG,
            DurableDataStream::TMemoryUndo => TMEMORY_UNDO_DATA_STREAM_TAG,
            DurableDataStream::RedoImage => REDO_IMAGE_DATA_STREAM_TAG,
        }
    }

    /// The kind of the chunks this stream allocates.
    pub(crate) const fn block_kind(self) -> crate::runtime::vm::block_region::GcBlockKind {
        use crate::runtime::vm::block_region::GcBlockKind;
        match self {
            DurableDataStream::ObjectPublication => GcBlockKind::ObjectData,
            DurableDataStream::TMemoryUndo => GcBlockKind::LinearUndo,
            DurableDataStream::RedoImage => GcBlockKind::RedoLog,
        }
    }

    fn file_backed_stream_id(self, transaction_stream_id: u32) -> Result<u32> {
        const DATA_STREAM_ID_MASK: u32 = 0x3fff_ffff;

        ensure!(
            transaction_stream_id <= DATA_STREAM_ID_MASK,
            "transaction stream id is too large for file-backed role data stream"
        );

        Ok(self.stream_tag() | transaction_stream_id)
    }
}

impl PendingPublication {
    pub(crate) fn tmemory_size(
        owner_instance: Option<u32>,
        memory_index: u32,
        version: u32,
        new_pages: u64,
    ) -> Result<Self> {
        Ok(Self {
            logical_id: pack_tmemory_size_logical_id(owner_instance, memory_index)?,
            version,
            kind: PackedGranuleDomain::TMemorySize as u16,
            type_layout_id: 0,
            payload: new_pages.to_le_bytes().to_vec(),
            bumps_object_granule_version: false,
        })
    }

    fn persistent_root(
        domain: PackedGranuleDomain,
        root_index: u64,
        version: u32,
        roots: impl IntoIterator<Item = Option<u64>>,
    ) -> Result<Self> {
        ensure!(
            matches!(
                domain,
                PackedGranuleDomain::TGlobal | PackedGranuleDomain::TTable
            ),
            "persistent root publication domain must be TGlobal or TTable"
        );
        ensure!(
            root_index < (1u64 << 60),
            "persistent root index does not fit in packed granule id payload"
        );
        let logical_id = ((domain as u64) << 60) | root_index;
        let mut payload = Vec::new();
        for root in roots {
            let encoded = match root {
                Some(object_id) => object_id
                    .checked_add(1)
                    .context("persistent root object id encoding overflow")?,
                None => 0,
            };
            payload.extend_from_slice(&encoded.to_le_bytes());
        }
        Ok(Self {
            logical_id,
            version,
            kind: domain as u16,
            type_layout_id: 0,
            payload,
            bumps_object_granule_version: false,
        })
    }

    pub(crate) fn persistent_global_root(
        global_index: u64,
        version: u32,
        roots: impl IntoIterator<Item = Option<u64>>,
    ) -> Result<Self> {
        Self::persistent_root(PackedGranuleDomain::TGlobal, global_index, version, roots)
    }

    pub(crate) fn persistent_table_root(
        table_index: u64,
        version: u32,
        roots: impl IntoIterator<Item = Option<u64>>,
    ) -> Result<Self> {
        Self::persistent_root(PackedGranuleDomain::TTable, table_index, version, roots)
    }

    pub(crate) fn persistent_object(
        domain: PackedGranuleDomain,
        object_id: u64,
        version: u32,
        type_layout_id: u32,
        payload: Vec<u8>,
    ) -> Result<Self> {
        ensure!(
            matches!(
                domain,
                PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray
            ),
            "persistent object publication domain must be a durable object domain"
        );
        Ok(Self {
            logical_id: pack_object_granule_id(domain, object_id)?,
            version,
            kind: domain as u16,
            type_layout_id,
            payload,
            bumps_object_granule_version: true,
        })
    }

    pub(crate) fn persistent_object_type_layout_id(&self) -> Result<Option<TypeLayoutId>> {
        if self.kind == PackedGranuleDomain::TStruct as u16
            || self.kind == PackedGranuleDomain::TArray as u16
        {
            return Ok(Some(TypeLayoutId::new(self.type_layout_id).context(
                "persistent object publication type layout id cannot be zero",
            )?));
        }
        Ok(None)
    }
}

impl PendingGranuleUndo {
    pub(crate) fn tmemory(logical_id: u64, version: u32, old_granule_bytes: Vec<u8>) -> Self {
        Self {
            logical_id,
            version,
            kind: PackedGranuleDomain::TMemory as u16,
            type_info: 0,
            old_granule_bytes,
        }
    }
}

#[cfg(test)]
impl PendingPublication {
    fn tmemory_for_test(logical_id: u64, version: u32, payload: &[u8]) -> Self {
        Self {
            logical_id,
            version,
            kind: 1,
            type_layout_id: 0,
            payload: payload.to_vec(),
            bumps_object_granule_version: false,
        }
    }

    fn persistent_object_for_test(
        domain: PackedGranuleDomain,
        object_id: u64,
        version: u32,
        type_layout_id: u32,
        payload: &[u8],
    ) -> Self {
        Self::persistent_object(domain, object_id, version, type_layout_id, payload.to_vec())
            .unwrap()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DurableDataRecordPointer {
    pub(crate) chunk_start_block: u32,
    pub(crate) data_block: u32,
    pub(crate) data_offset: u32,
    pub(crate) data_block_generation: u32,
    pub(crate) durable_region_index: u32,
}

/// One publication's view of the durable log: the calls a commit's
/// [`StreamPublisher`] makes to append its data records and log entries,
/// flush and fence them, set the commit point and overwrite in-place homes
/// (manual M02 2.3.2, 2.3.4). The sink decides nothing about order; it
/// carries one stream's (and, when bound, one transaction's) calls to the
/// backend.
///
/// Implemented by [`TxDurableLogSink`] (production), which routes every call
/// to the bound region's backend (`TxDurableLogPublication::publication_backend`),
/// and by the test sinks `RecordingDurability` and
/// `RetirementFailingDurability`. A `TxDurableLogSink` comes from
/// `TxDurableLog::stream_sink` (unbound) or `TxDurableLog::bound_stream_sink`
/// (bound to a `BoundPublication`, which every routed call revalidates).
/// Callers are generic over `S: DurableSink` ([`StreamPublisher`], the
/// `publish_object_publications` of the commit-staging impls), so calls are
/// statically dispatched; there is no `Selected*` alias.
///
/// Contract: an append is visible at once and durable only after its flush
/// and a later `fence` (or after the flush alone where `flush_orders_writes`
/// is true). The caller orders the steps: data flush and fence before the
/// log entries that name the data, log flush and fence before the commit
/// point.
///
/// # Implementing
///
/// Provide the core members (`append_data_record`, `append_log_entry`,
/// `mark_last_log_entry_committed`, `flush_data`, `flush_log`, `fence`); the
/// rest are provided for a sink with no bound publication (no direct
/// records, no in-place homes, no validation). Durability order is the
/// caller's: a record is durable only after its flush and a later fence,
/// unless `flush_orders_writes` says the flush itself is synchronous.
pub(crate) trait DurableSink {
    // ---- Publication binding ----
    /// True when the log behind the sink is volatile (`InMemoryTxDurableLog`):
    /// nothing becomes durable and there is no native region. Read by
    /// `StreamPublisher::publish_object_publications_before_commit_with_markers`
    /// under `transaction-address-offset`, which then appends object records
    /// as plain data records instead of reserving direct records. An explicit
    /// capability: a durable sink whose region is missing returns false and
    /// fails later, so a missing region never selects the in-memory path.
    /// `TxDurableLogSink` forwards `TxDurableLog::is_volatile`; the default
    /// is false.
    fn publication_is_volatile(&self) -> bool {
        false
    }

    // ---- Direct records (persistent offsets) ----
    /// Persistent offsets: reserve space for one commit's direct
    /// (version-chain) object records of `lengths` in the sink's stream, so
    /// their pointers are known before the records are serialized. Called
    /// once per object-publishing commit on a non-volatile log by
    /// `StreamPublisher::publish_object_publications_before_commit_with_markers`;
    /// the batch then goes to `write_direct_records`. `TxDurableLogSink`
    /// requires a bound publication and a single native region, and reserves
    /// through the top-level backend
    /// ([`TxDurableLogDirectRecords::prepare_direct_records`],
    /// `persist/direct_append.rs`). The default refuses.
    fn prepare_direct_records(
        &mut self,
        _lengths: &[usize],
    ) -> Result<direct_append::DirectRecordBatch> {
        bail!("backend does not support direct record reservations")
    }
    /// Write the records of a batch `prepare_direct_records` reserved and
    /// return their pointers; the publisher checks they equal the reserved
    /// ones. On a native region the records are durable on return (the
    /// region writer flushes and fences them). `TxDurableLogSink` refuses a
    /// batch reserved under another binding or stream; the default refuses.
    fn write_direct_records(
        &mut self,
        _batch: direct_append::DirectRecordBatch,
        _records: &[Vec<u8>],
    ) -> Result<Vec<DurableDataRecordPointer>> {
        bail!("backend does not support direct record reservations")
    }

    /// Check that `stream` and `txid` are the publication this sink is bound
    /// to: the sink's stream, a txid within the commit-point encoding's 31
    /// bits, the binding's txid, and a binding that still validates.
    /// `StreamPublisher` calls it at the start of each pre-commit step (undo
    /// image, redo image, object publications), and the direct-record calls
    /// before they reserve or write. The commit point does not call it;
    /// `TxDurableLogSink` revalidates its binding on every routed call
    /// instead. `Err` aborts the step before anything is appended. The
    /// default accepts.
    fn validate_publication(&self, _stream: u32, _txid: u32) -> Result<()> {
        Ok(())
    }
    /// After a failed commit point (`mark_last_log_entry_committed`,
    /// `flush_log_for` or `fence_for` returned `Err`), whose entry may still
    /// have become durable: mark the bound publication as needing recovery
    /// (`BoundPublication::mark_recovery_required`), so releasing its writer
    /// never lets a fresh transaction assume the commit aborted. Called only
    /// by `StreamPublisher::publish_commit_lp_deferred_retirement`; an `Err`
    /// from it replaces the commit error. The default (unbound and test
    /// sinks) does nothing.
    fn quarantine_uncertain_commit(&mut self) -> Result<()> {
        Ok(())
    }

    // ---- In-place object homes (Undo, Redo) ----
    /// Undo/Redo logging: overwrite a committed object's home record in place
    /// and make it durable before returning. Called through a bound sink by
    /// `TransactionState::write_object_home` (Undo before the commit point,
    /// after the undo image is durable; Redo after it, when no home version
    /// store installs the homes) and `TransactionState::restore_object_home`
    /// (Undo and MVCC rollback). `TxDurableLogSink` forwards to
    /// [`TxDurableLogObjectHomes::overwrite_object_home`]; the default
    /// refuses.
    fn overwrite_object_home(&mut self, _write: &ObjectHomeWrite<'_>) -> Result<()> {
        bail!("this durable sink does not support in-place object homes")
    }

    // ---- Core: append, commit point, flush, fence ----
    /// Append one data record (an object publication, undo or redo image) to
    /// `data_stream` of the sink's stream and return where it landed; the
    /// pointer goes into the log entry that names it. Visible at once,
    /// durable after `flush_data` and `fence`. `TxDurableLogSink` stamps the
    /// bound region's index into the pointer.
    fn append_data_record(
        &mut self,
        record: &[u8],
        data_stream: DurableDataStream,
    ) -> Result<DurableDataRecordPointer>;
    /// Append one log entry, naming a data record by its pointer fields, to
    /// `stream_id`, which must be the sink's stream. `tx_meta` is `txid << 1`
    /// (commit bit clear); `role` says what the record is. Returns the
    /// receipt the commit point and `flush_log_for` / `fence_for` use. Durable
    /// after `flush_log` (or `flush_log_for`) and `fence`. `TxDurableLogSink`
    /// builds and seals the entry and refuses a txid other than the
    /// binding's.
    fn append_log_entry(
        &mut self,
        stream_id: u32,
        logical_id: u64,
        version: u32,
        tx_meta: u32,
        data_block: u32,
        data_offset: u32,
        data_block_generation: u32,
        is_final: bool,
        role: TxLogEntryRole,
    ) -> Result<LogAppendReceipt>;
    /// Set the commit bit on the stream's last log entry, which `marker`
    /// names: the commit point (manual M02 2.3.2). Called by
    /// `StreamPublisher::publish_commit_lp_deferred_retirement` after every
    /// entry of the transaction is durable, followed by `flush_log_for` and
    /// `fence_for`; the transaction is committed once those return. A bound
    /// sink refuses a marker from another region or transaction.
    fn mark_last_log_entry_committed(&mut self, marker: PendingCommitLogEntry) -> Result<()>;
    /// Start write-back of the log block that holds the entry `receipt`
    /// names (the commit point's block). Native logs flush only that block
    /// and refuse a stale receipt; the default flushes the whole log.
    fn flush_log_for(&mut self, _receipt: LogAppendReceipt) -> Result<()> {
        self.flush_log()
    }
    /// Complete and order the flushes `receipt` needs (after
    /// `flush_log_for`, at the commit point). Native logs check the receipt
    /// is current and fence; the default fences everything.
    fn fence_for(&mut self, _receipt: LogAppendReceipt) -> Result<()> {
        self.fence()
    }
    /// Start write-back of every data record appended since the last data
    /// flush; durable after `fence`. The
    /// publisher calls it, then `fence`, before appending the log entries
    /// that name the records.
    fn flush_data(&mut self) -> Result<()>;
    /// Start write-back of every log entry appended since the last log
    /// flush; durable after `fence`, unless `flush_orders_writes` is true.
    /// The publisher calls it after each step's log entries, before the
    /// commit point.
    fn flush_log(&mut self) -> Result<()>;
    /// Complete and order every earlier flush (`DurableMappedBytes::fence`
    /// on a native region; a no-op on a volatile log). Writes issued after it
    /// cannot reach media before the flushed bytes.
    fn fence(&mut self) -> Result<()>;
    /// True when `flush_*` returns only after the flushed bytes are durable
    /// (file-backed `msync(MS_SYNC)`), so no fence is needed to order them
    /// before a later write. False on DAX/CXL, where a flush only starts
    /// write-back; the default keeps the fence. The bound region's
    /// `TxDurableLogFlushOrdering::flush_orders_writes`, that is its
    /// `DurableRegionAppend::flush_is_synchronous`; `Err` when the sink
    /// cannot reach its publication's region. Read once per object
    /// publication step, to skip the fence after the last log flush before
    /// the commit point; the undo and redo image steps always fence.
    fn flush_orders_writes(&mut self) -> Result<bool> {
        Ok(false)
    }
    /// Retire a committed transaction's linear-memory undo chunk (the chunk
    /// of the commit marker's undo image) once the commit point is durable.
    /// Called by `StreamPublisher::publish_commit_lp` for a `TMemoryUndo`
    /// marker, best effort: the result is ignored, and deferred retirement
    /// retries through `TxDurableLog::retire_committed_linear_undo_chunk`.
    /// `TxDurableLogSink` forwards to the bound backend; the default retires
    /// nothing.
    fn retire_committed_linear_undo_chunk(&mut self, _chunk: LinearUndoChunkId) -> Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct TxDurableLog {
    storage: Box<dyn TxDurableLogBackend>,
    cleanup_identity: DurableLogCleanupIdentity,
    publication_instance: u64,
    publication_revision: AtomicU64,
    // Storage identity is fixed for this log lifetime. Replace the entire log
    // to change backends; any future in-place replacement must clear this cache.
    // Type-erased so this struct compiles without the offset-only reader type;
    // only the offset direct-read path stores and downcasts it.
    direct_user_reader: Mutex<Option<Box<dyn ErasedReaderCache>>>,
}

/// Object-safe holder for the offset reader cache entry.
pub(crate) trait ErasedReaderCache: core::any::Any + core::fmt::Debug + Send + Sync {
    fn as_any(&self) -> &dyn core::any::Any;
}

impl<T: core::any::Any + core::fmt::Debug + Send + Sync> ErasedReaderCache for T {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

/// Storage backend for the transaction-owned durable log.
///
/// `TxDurableLog` owns transaction ordering and commit protocol decisions; a
/// backend provides type-layout metadata persistence plus append, flush, and
/// fence primitives for log entries and role-specific data records. File-backed
/// storage is one implementation of this trait, not a separate commit path.
///
/// Implemented by `InMemoryTxDurableLog` (volatile), `DurableRegionLog<R>`
/// (one file-backed or DAX region) and `MultiRegionDurableLogBackend<R>` (a
/// region set), plus the test backend `RecordingTxDurableLogBackend`. The
/// backend is chosen at run time per Store (`TransactionStorageConfig`,
/// manual M04 4.4), so there is no `Selected*` alias. Called by the
/// [`TxDurableLog`] methods (commit publication, GC, recovery, control
/// records) and, for a publication's appends, flushes and fences, by
/// [`TxDurableLogSink`] through the region that
/// `TxDurableLogPublication::publication_backend` returns.
///
/// # Groups
///
/// The members are split by capability into the supertraits below; this
/// trait is their union and the one object-safe type the log holds
/// (`Box<dyn TxDurableLogBackend>`). Each group but `TxDurableLogGcPages`
/// has a `DurableRegion*` counterpart of the same suffix on
/// `DurableRegionStorage`, the per-region storage a native log forwards to
/// (`TxDurableLogFlushOrdering`'s is `DurableRegionAppend::flush_is_synchronous`).
///
/// 1. `TxDurableLogFlushOrdering` (1): whether flushes are synchronous.
/// 2. `TxDurableLogObjectHomes` (5): in-place object homes and image logs
///   (Undo, Redo).
/// 3. `TxDurableLogDirectRecords` (3): direct records (persistent offsets,
///   moving GC).
/// 4. `TxDurableLogControl` (6): control records of a control publication.
/// 5. `TxDurableLogPublication` (6): publication binding and execution
///   ownership.
/// 6. `TxDurableLogAppend` (9): data and log appends, the commit point,
///   flushes and fences.
/// 7. `TxDurableLogTypeLayouts` (2): type-layout metadata.
/// 8. `TxDurableLogRecovery` (4): the recovery snapshot.
/// 9. `TxDurableLogGcStream` (8): the GC record stream.
/// 10. `TxDurableLogGcPages` (5): addressed GC pages and manifests.
/// 11. `TxDurableLogGcCopy` (10): GC object scans, validation and copies.
/// 12. `TxDurableLogGcRetirement` (4): GC history and object chunk retirement.
/// 13. `TxDurableLogTestHooks` (9): test hooks (test builds only).
///
/// Each group names the one before it as its only supertrait (the first
/// names `core::fmt::Debug + Send + Sync`), and this trait names them all,
/// last first. The chain claims no dependency: only `TxDurableLogGcStream`
/// and `TxDurableLogTestHooks` call earlier groups. It keeps the trait
/// object's vtable one prefix chain, as long as the flat trait's and with the
/// same members in the slots a call reaches with an 8-bit displacement.
/// Groups named side by side instead add an upcasting pointer per group and
/// a vtable per group and type, which moves the Zero code layout (Selene
/// A/B of 2026-11-22: up to +5.5% on Zero warm reads).
///
/// # Implementing
///
/// Implement every group; the blanket impl below then makes the type a
/// `TxDurableLogBackend`. Required: the core append, flush and fence members
/// of `TxDurableLogAppend` (`append_data_record`, `append_log_entry`,
/// `mark_last_log_entry_committed`, `flush_data`, `flush_log`, `fence`), the
/// type-layout pair (`ensure_type_layout`, `has_type_layout`),
/// `publication_backend` (`self` for a single-region backend) and, in test
/// builds, `log_entries_for_test` and
/// `data_chunk_stream_id_for_data_block_for_test`. Every other member is
/// provided, so an empty `impl` takes a group's defaults: they describe a
/// backend with no native region (no in-place homes, direct records,
/// control records, mapped GC readers or recovery snapshot) and refuse with
/// `bail!` where one is needed, so a backend overrides exactly the
/// capabilities it has. A native medium does not implement these traits
/// itself: it implements `DurableRegionStorage` and is wrapped in
/// `DurableRegionLog<R>`, which implements all of them;
/// `MultiRegionDurableLogBackend<R>` routes a region set's calls to one such
/// log. `TxDurableLog` holds the backend as `Box<dyn TxDurableLogBackend>`
/// (manual M00 0.1.2): keep members object-safe and reorder neither the
/// groups nor the members within a group (together they are the vtable
/// layout). Checklist: component manual M04 4.7.
pub(crate) trait TxDurableLogBackend:
    TxDurableLogTestHooks
    + TxDurableLogGcRetirement
    + TxDurableLogGcCopy
    + TxDurableLogGcPages
    + TxDurableLogGcStream
    + TxDurableLogRecovery
    + TxDurableLogTypeLayouts
    + TxDurableLogAppend
    + TxDurableLogPublication
    + TxDurableLogControl
    + TxDurableLogDirectRecords
    + TxDurableLogObjectHomes
    + TxDurableLogFlushOrdering
{
}

/// Blanket impl: any `Debug + Send + Sync` type that implements all thirteen
/// `TxDurableLog*` groups is a `TxDurableLogBackend`. The umbrella adds no
/// members. Selected by: no setting; it covers `InMemoryTxDurableLog`,
/// `DurableRegionLog<R>`, `MultiRegionDurableLogBackend<R>` and the recording
/// test backend. The bound list repeats the trait's group order, last first.
impl<T> TxDurableLogBackend for T where
    T: core::fmt::Debug
        + Send
        + Sync
        + TxDurableLogTestHooks
        + TxDurableLogGcRetirement
        + TxDurableLogGcCopy
        + TxDurableLogGcPages
        + TxDurableLogGcStream
        + TxDurableLogRecovery
        + TxDurableLogTypeLayouts
        + TxDurableLogAppend
        + TxDurableLogPublication
        + TxDurableLogControl
        + TxDurableLogDirectRecords
        + TxDurableLogObjectHomes
        + TxDurableLogFlushOrdering
{
}

/// Flush ordering: whether the backend's flushes are synchronous, so a flush
/// already orders a later write and the sink can skip that fence
/// (`DurableSink::flush_orders_writes`). The default (false) suits DAX/CXL and
/// volatile backends. First in the chain: with the object-home, direct-record
/// and control groups after it, it holds the vtable slots the flat trait gave
/// these members. Region counterpart: `DurableRegionAppend::flush_is_synchronous`.
///
/// `DurableRegionLog<R>` overrides it; `InMemoryTxDurableLog`,
/// `MultiRegionDurableLogBackend<R>` and the recording test backend keep the
/// default. Read only through `TxDurableLogSink`'s `flush_orders_writes`:
/// a bound sink asks the leaf region's log, so a region set's default (false,
/// keep the fence) applies only to an unbound sink.
///
/// # Implementing
///
/// Return true only if every `flush_*` of the backend is durable on return;
/// a wrong true lets the commit bit reach media before the entries it
/// commits.
pub(crate) trait TxDurableLogFlushOrdering: core::fmt::Debug + Send + Sync {
    /// The backend's flushes are synchronous: `flush_*` returns only after
    /// the flushed bytes are durable (file-backed `msync(MS_SYNC)`), so no
    /// fence is needed to order them before a later write. False on DAX/CXL,
    /// where a flush only starts write-back, and by default. The same fact as
    /// `DurableRegionAppend::flush_is_synchronous`, which `DurableRegionLog`
    /// forwards here; `TxDurableLogSink` forwards it as
    /// `DurableSink::flush_orders_writes`, which the object publication step
    /// reads to skip its last fence before the commit point.
    fn flush_orders_writes(&self) -> bool {
        false
    }
}

/// In-place object homes and their image logs (Undo, Redo logging): the
/// overwrite of a committed object's home, the home repairs recovery found,
/// and image chunk liveness and retirement. The defaults describe a backend
/// without in-place homes, which keeps publishing new versions (Zero).
/// Paired with `DurableRegionObjectHomes`.
///
/// `DurableRegionLog<R>` overrides every member (forwarding to the region
/// under its commit handle or storage lock); `InMemoryTxDurableLog`,
/// `MultiRegionDurableLogBackend<R>` and the recording test backend take the
/// defaults, so a region set and a volatile log publish new versions. Called
/// through `TxDurableLog` (`supports_in_place_object_homes`,
/// `overwrite_object_home`, `repair_object_homes`, `has_live_image_chunks`,
/// `retire_committed_image_log_block`) and through a bound sink's
/// `DurableSink::overwrite_object_home`. Manual M02 2.2 (in-place homes).
///
/// # Implementing
///
/// Override all five together or none: `supports_in_place_object_homes`
/// returning true promises a durable `overwrite_object_home` and the
/// recovery repairs that undo it.
pub(crate) trait TxDurableLogObjectHomes: TxDurableLogFlushOrdering {
    /// Undo/Redo logging: overwrite a committed object's home record in
    /// place, validating the record's identity, and make it durable before
    /// returning. Reached through a bound sink (Undo writes and rollbacks,
    /// Redo without a home version store) and unbound through
    /// `TxDurableLog::overwrite_object_home` (Redo installs from the home
    /// version store, `TransactionState::install_home_image`, after the
    /// commit point). The default refuses.
    fn overwrite_object_home(&mut self, _write: &ObjectHomeWrite<'_>) -> Result<()> {
        bail!("this durable log backend does not support in-place object homes")
    }
    /// Whether `overwrite_object_home` is supported. Only single-region
    /// native logs (`DurableRegionLog<R>`) say true; the others keep
    /// publishing new versions (Zero). Read through
    /// `TxDurableLog::supports_in_place_object_homes`, which also requires a
    /// non-volatile backend, when a commit stages object payloads
    /// (`commit_object_payloads_into_with_homes`, which refuses an addressing
    /// that needs homes on a log without them) and before committed image
    /// logs are retired. Fixed for the backend's lifetime.
    fn supports_in_place_object_homes(&self) -> bool {
        false
    }
    /// Retire log block `block` of `stream`, the log of a committed
    /// transaction that holds only undo or redo images whose chunks are
    /// already retired; `Ok(false)`, changing nothing, when the block does
    /// not qualify (conditions: `FileBackedMemoryBlockRegion::retire_committed_image_log_block`).
    /// Called best effort by `TransactionState::retire_committed_image_logs`
    /// after a commit. Others retire nothing.
    fn retire_committed_image_log_block(&mut self, _block: u32, _stream: u32) -> Result<bool> {
        Ok(false)
    }
    /// Whether any undo or redo image chunk is still live in the region.
    /// After reopen every live one is a leftover of an interrupted
    /// retirement: the region runtime's reopen then records it
    /// (`note_leftover_image_chunks`), which the image-log retirement of
    /// later commits consults. `DurableRegionLog<R>` answers true when it
    /// cannot take its lock (conservative); others say false.
    fn has_live_image_chunks(&self) -> bool {
        false
    }
    /// Undo/Redo logging: write the object home repairs `recovered` found
    /// (images of homes a crashed transaction was overwriting) and return
    /// how many were applied. Called once on open, before anything reads
    /// object bodies (`TxDurableLog::repair_object_homes`, the region
    /// runtime's recovery). Backends without in-place homes have none to
    /// write and return 0.
    fn repair_object_homes(
        &mut self,
        _recovered: &crate::runtime::vm::RecoveredRegion,
    ) -> Result<usize> {
        Ok(0)
    }
}

/// Direct records (persistent offsets): reserve space for a commit's records,
/// or a moving GC cycle's, then write them and return their pointers
/// (`persist/direct_append.rs`, `persist/direct_move.rs`). Native regions
/// only; the defaults refuse. Paired with `DurableRegionDirectRecords`.
///
/// `DurableRegionLog<R>` implements all three (`persist/direct_append.rs`);
/// `MultiRegionDurableLogBackend<R>` forwards to its region only when the
/// set has exactly one; `InMemoryTxDurableLog` and the recording test
/// backend take the defaults. Callers check `publication_bootstrap_regions`
/// has one entry before they reserve. A reservation returns the records'
/// final pointers, so a commit's version-chain graph can be serialized
/// before it is written (manual M04 4.5, persistent offsets).
///
/// # Implementing
///
/// `write_direct_records` must write exactly at the pointers its batch
/// reserved and make the records durable before it returns; reserve and
/// write are a pair, so override both or neither.
pub(crate) trait TxDurableLogDirectRecords: TxDurableLogObjectHomes {
    /// Moving GC: reserve space in the GC copy stream for direct records of
    /// `lengths` under the cycle's preparation exclusion, which the batch
    /// retains. Called by `TxDurableLog::prepare_direct_move_records`
    /// (`persist/direct_move.rs`) for a moving cycle's relocated records;
    /// written with `write_direct_records`. Native single-region logs only;
    /// the default refuses.
    #[cfg(feature = "transaction-gc-offset-moving")]
    fn prepare_gc_direct_records(
        &mut self,
        _preparation: &PreparationExclusion,
        _lengths: &[usize],
    ) -> Result<direct_append::DirectRecordBatch> {
        bail!("backend does not support moving GC reservations")
    }

    /// Persistent offsets: reserve space in `stream` for one commit's direct
    /// records of `lengths`, before they are written, under a publication
    /// lease on region 0 that the batch holds. Called by a bound sink's
    /// `DurableSink::prepare_direct_records` (`persist/direct_append.rs`),
    /// which calls the top-level backend so a region set cannot hand the
    /// reservation to another target. Native single-region logs only; the
    /// default refuses.
    fn prepare_direct_records(
        &mut self,
        _stream: u32,
        _lengths: &[usize],
    ) -> Result<direct_append::DirectRecordBatch> {
        bail!("backend does not support direct record reservations")
    }
    /// Write the records of a batch `prepare_direct_records` or
    /// `prepare_gc_direct_records` reserved, under the storage lock, and
    /// return their pointers; the batch's lease is revalidated first. The
    /// native writer flushes and fences the record bodies, then the chunk
    /// tails, so the records are durable on return (the chunks also join
    /// the pending data flush). Called by a bound sink's
    /// `DurableSink::write_direct_records` and, for a moving cycle,
    /// `TxDurableLog::write_direct_move_records`.
    /// Native single-region logs only; the default refuses.
    fn write_direct_records(
        &mut self,
        _batch: direct_append::DirectRecordBatch,
        _records: &[Vec<u8>],
    ) -> Result<Vec<DurableDataRecordPointer>> {
        bail!("backend does not support direct record reservations")
    }
}

/// Control records: the participants, writers and preparation binding of a
/// control publication (`persist/control_publication.rs`), the retirement of
/// superseded control extents (`persist/control_retirement.rs`) and the block
/// numbers GC reports use. Native regions only; the defaults refuse. Paired
/// with `DurableRegionControl`.
///
/// `DurableRegionLog<R>` (region 0 only) and `MultiRegionDurableLogBackend<R>`
/// (every region of the set, routed by region index) implement it;
/// `InMemoryTxDurableLog` and the recording test backend take the defaults,
/// so a volatile log has no control records. Called by the `TxDurableLog`
/// control publication, initialization and retirement code
/// (`persist/control_publication.rs`, `persist/control_initialization.rs`,
/// `persist/control_retirement.rs`) for persistent GC's control capture and
/// control retirement (manual M03 3.4.3, 3.4.7).
///
/// # Implementing
///
/// Region numbers are the backend's own (0 for a leaf); a region set maps
/// them to its member logs. The writers and participants borrow the
/// region, so no other call on it runs while they are held.
pub(crate) trait TxDurableLogControl: TxDurableLogDirectRecords {
    /// The backend-wide block number of `block` in `region`, for the block a
    /// control retirement report names (`retire_control_history_step`). A
    /// leaf has region 0 only and returns `block`; a region set adds the
    /// block counts of the regions before `region` and refuses a block
    /// outside it.
    fn gc_global_block(&self, region: u32, block: u32) -> Result<u32> {
        ensure!(region == 0, "GC report region is out of bounds");
        Ok(block)
    }
    /// Retire one control-record extent that a later seal superseded, under
    /// the storage lock (`PersistentGcRegion::retire_control_extent`);
    /// `Ok(false)` when the region refuses it now: the step then rejects the
    /// attempt and reports itself blocked. Called once per candidate by
    /// `retire_control_history_step`
    /// (`persist/control_retirement.rs`); a region set routes by the
    /// extent's region. The default refuses.
    fn retire_control_extent(&mut self, _: ControlRetirementExtent) -> Result<bool> {
        bail!("control retirement requires native durable storage")
    }
    /// The regions taking part in a control publication, each with its
    /// successor requests (`reserve_control_publication`,
    /// `persist/control_publication.rs`): one `ControlReservationRegion` per
    /// region of the backend, refusing a successor request for a region it
    /// does not have. The default refuses.
    fn control_participants<'a>(
        &'a self,
        _: &'a BTreeMap<u32, Vec<ControlSuccessorRequest>>,
    ) -> Result<Vec<ControlReservationRegion<'a>>> {
        bail!("control capture requires native durable regions")
    }
    /// The control-record writer of `region`, for one step of a control
    /// publication (publish, seal, retry, final-seal stabilization;
    /// `persist/control_publication.rs`). `Err` for a region the backend
    /// does not have; the default refuses.
    fn control_writer(&mut self, _: u32) -> Result<ControlRegionWriter<'_>> {
        bail!("control publication requires native durable regions")
    }
    /// Every region's control-record writer, in region order, to restore,
    /// join or install a control publication across the whole backend
    /// (`persist/control_publication.rs`). The default refuses.
    fn control_writers(&mut self) -> Result<Vec<ControlRegionWriter<'_>>> {
        bail!("control installation requires native durable regions")
    }
    /// Bind every region to a control preparation's exclusion before control
    /// records are reserved (`begin_control_preparation`, control
    /// initialization's `persist/control_initialization.rs`). A region set
    /// binds each member; the default refuses.
    fn bind_control_preparation(&mut self, _: &PreparationExclusion) -> Result<()> {
        bail!("control preparation requires native durable regions")
    }
}

/// Publication binding and execution ownership
/// (`persist/publication_binding.rs`): whether publications are volatile, the
/// execution owner every native mutation checks, the state publication
/// allocators and control initialization start from, publication leases, and
/// the leaf backend that owns a region. `publication_backend` is required.
/// Paired with `DurableRegionPublication`.
///
/// Implemented by `InMemoryTxDurableLog` (volatile: no leases, region 0 is
/// itself), `DurableRegionLog<R>` (region 0, one lease) and
/// `MultiRegionDurableLogBackend<R>` (one lease per region, the selected
/// region named), and the recording test backend. Called by
/// `persist/publication_binding.rs` (allocator bootstrap, publication
/// binding, control initialization), the direct-record paths, and every
/// routed call of a bound [`TxDurableLogSink`] (`publication_backend`).
/// Manual M04 4.1 (Execution ownership), M02 2.3.1 (publication owner).
///
/// # Implementing
///
/// A durable backend overrides every provided member: the defaults accept
/// only when `publication_is_volatile` is true. `publication_backend` must
/// return a leaf whose own `publication_backend(0)` is itself, since the
/// sink sends appends and the commit point there.
pub(crate) trait TxDurableLogPublication: TxDurableLogControl {
    /// The backend keeps no durable publications (volatile memory); the
    /// provided binding members then accept without a native region. True
    /// only for `InMemoryTxDurableLog`. Read through `TxDurableLog::is_volatile`
    /// (and `DurableSink::publication_is_volatile`) by the commit path (the
    /// offset direct-reference modes, in-place home checks) and by the
    /// defaults below. Fixed for the backend's lifetime.
    fn publication_is_volatile(&self) -> bool {
        false
    }
    /// Bind the Store's storage execution owner, which every native mutation
    /// checks (manual M04 4.1, Execution ownership); called when a publication
    /// allocator or control initialization is bootstrapped
    /// (`bootstrap_publication_allocator`, `begin_control_initialization_parts`),
    /// after the owner has claimed every region's backing. A region set binds
    /// each member; the default accepts only a volatile backend.
    fn bind_execution_owner(&self, _owner: Arc<StorageExecutionOwner>) -> Result<()> {
        ensure!(
            self.publication_is_volatile(),
            "durable backend does not support execution ownership"
        );
        Ok(())
    }
    /// Per region, the state a publication allocator is bootstrapped from:
    /// its control scope (incarnation, region), backing key, append-policy
    /// slot, operation lock and mapped view; empty when volatile. Read by
    /// `bootstrap_publication_allocator`, which runs when a durable log is
    /// opened and before every publication is prepared (a per-transaction
    /// path, so `DurableRegionLog` builds it without the storage lock), and
    /// as a region count (exactly one) before direct records are prepared.
    /// The default accepts only a volatile backend.
    fn publication_bootstrap_regions(
        &self,
    ) -> Result<Vec<publication_binding::PublicationBootstrapRegion>> {
        ensure!(
            self.publication_is_volatile(),
            "durable backend does not support publication allocator bootstrap"
        );
        Ok(Vec::new())
    }
    /// Per region, the state control initialization starts from: the same
    /// descriptor as `publication_bootstrap_regions`, with the
    /// control-initialization slot (`begin_control_initialization_parts`,
    /// `persist/publication_binding.rs`). Non-empty for a native backend;
    /// the default refuses.
    fn control_initialization_regions(
        &self,
    ) -> Result<Vec<publication_binding::PublicationBootstrapRegion>> {
        bail!("control initialization requires native durable regions")
    }
    /// Acquire the publication leases a commit or maintenance publication binds
    /// to, and name the selected region (`prepare_publication_target`,
    /// `prepare_maintenance_publication`). Called once per publication before
    /// its first append; the leases live in the `BoundPublication` and are
    /// revalidated by every bound sink call. A volatile backend returns
    /// `PreparedRegions::volatile()`; the default refuses.
    fn prepare_publication_regions(&self) -> Result<publication_binding::PreparedRegions> {
        bail!("backend does not support authenticated publication binding")
    }
    /// The leaf backend that owns `region` (`self` for a single-region
    /// backend); the sink routes a bound publication's appends, flushes and
    /// fences through it, once per call, after revalidating the binding.
    /// `Err` for a region the backend does not have. Required: every
    /// backend names its own leaves.
    fn publication_backend(&mut self, region: u32) -> Result<&mut dyn TxDurableLogBackend>;
}

/// Data and log appends, the commit point, flushes and fences of the
/// durable log, and the post-commit retirement of linear-memory undo chunks:
/// with `TxDurableLogFlushOrdering`, the whole Zero commit path. A record or entry is visible at once and
/// durable only after its flush and a `fence`. Paired with
/// `DurableRegionAppend` (whose `flush_is_synchronous` is
/// `TxDurableLogFlushOrdering`'s counterpart).
///
/// Implemented by `InMemoryTxDurableLog` (records kept in memory; flushes
/// and fences are no-ops), `DurableRegionLog<R>` (forwards to the region
/// under its commit handle, which admits the call past maintenance and
/// tracks the pending data chunks and log blocks), `MultiRegionDurableLogBackend<R>`
/// (appends to the selected region; receipt-addressed calls go to the
/// receipt's region) and the recording test backend. Called by
/// [`TxDurableLogSink`] for a commit's publication (manual M02 2.3.2,
/// 2.3.4), by the GC record writers (`append_gc_record_to_backend`,
/// `gc_pages.rs`) and by `TxDurableLog` post-commit retirement.
///
/// # Implementing
///
/// A flush must cover everything appended since the previous one, and
/// `fence` must order every earlier flush before any later write; the
/// callers rely on exactly that order for crash consistency. A receipt
/// names the region and block of its entry; the receipt-addressed members
/// refuse one that is no longer current rather than flush another block.
pub(crate) trait TxDurableLogAppend: TxDurableLogPublication {
    /// Append one data record to `data_stream` of the transaction's stream
    /// (`DurableDataStream::file_backed_stream_id` maps it to the native
    /// stream) and return its pointer, with the region index a region set
    /// selected. Visible at once, durable only after `flush_data` and
    /// `fence`. Mirrors [`DurableSink::append_data_record`].
    fn append_data_record(
        &mut self,
        transaction_stream_id: u32,
        data_stream: DurableDataStream,
        record: &[u8],
    ) -> Result<DurableDataRecordPointer>;
    /// Append one sealed log entry to the transaction's stream and return
    /// its receipt. A GC-role entry takes the exclusive GC path
    /// (`append_gc_log_entry`), which checks the GC transaction boundary and
    /// records the last committed GC position. Durable only after
    /// `flush_log` (or `flush_log_for`) and `fence`.
    fn append_log_entry(
        &mut self,
        transaction_stream_id: u32,
        entry: TxLogEntry,
    ) -> Result<LogAppendReceipt>;
    /// Set the commit bit on the transaction's last log entry, which
    /// `marker` must match exactly: the commit point (manual M02 2.3.2).
    /// Refuses a marker whose receipt is from another stream or is stale.
    /// Mirrors [`DurableSink::mark_last_log_entry_committed`]; a region set
    /// routes it to the receipt's region.
    fn mark_last_log_entry_committed(
        &mut self,
        transaction_stream_id: u32,
        marker: PendingCommitLogEntry,
    ) -> Result<()>;
    /// Start write-back of the log block an append's `receipt` names;
    /// native logs refuse a receipt that is no longer current. The default
    /// flushes the whole log. Called at the commit point.
    fn flush_log_for(&mut self, _receipt: LogAppendReceipt) -> Result<()> {
        self.flush_log()
    }
    /// Order the flushes an append's `receipt` needs (after `flush_log_for`
    /// at the commit point); native logs check the receipt and fence. The
    /// default fences everything.
    fn fence_for(&mut self, _receipt: LogAppendReceipt) -> Result<()> {
        self.fence()
    }
    /// Start write-back of every data chunk appended to since the last data
    /// flush (durable after `fence`). A region set flushes its selected
    /// region.
    fn flush_data(&mut self) -> Result<()>;
    /// Start write-back of every log block appended to since the last log
    /// flush (durable after `fence`). A region set flushes its selected
    /// region.
    fn flush_log(&mut self) -> Result<()>;
    /// Complete and order every earlier flush (`DurableMappedBytes::fence`);
    /// a no-op on a volatile log. A region set fences its selected region.
    fn fence(&mut self) -> Result<()>;
    /// Retire a committed transaction's linear-memory undo chunk after its
    /// commit point (`publish_commit_lp` and the deferred retirement retries
    /// of `TransactionState`). Native logs retire only if the chunk's
    /// generation still matches and return `Err` otherwise, which leaves the
    /// chunk for a later retry; a region set routes by the chunk's region.
    /// The default retires nothing.
    fn retire_committed_linear_undo_chunk(&mut self, _chunk: LinearUndoChunkId) -> Result<()> {
        Ok(())
    }
}

/// Type-layout metadata: the layout of every published object is durable
/// before the object. Both members are required. Paired with
/// `DurableRegionTypeLayouts`.
///
/// Implemented by `InMemoryTxDurableLog` (a registry in memory),
/// `DurableRegionLog<R>` (the region's append-only type-layout block, with a
/// per-handle cache of layouts already durable), `MultiRegionDurableLogBackend<R>`
/// (every region holds every layout) and the recording test backend.
/// Recovery reads the layouts back to decode object records
/// (`DurableRegionTypeLayouts::load_type_layout_metadata`).
///
/// # Implementing
///
/// `ensure_type_layout` must be durable on return and idempotent; a
/// conflicting layout for a known id is an error.
pub(crate) trait TxDurableLogTypeLayouts: TxDurableLogAppend {
    /// Persist the metadata of `layout` unless it is already held, durable
    /// on return; called before an object of that layout is published
    /// (`TxDurableLog::ensure_type_layout_for` under the commit's binding,
    /// GC maintenance publications, the Store's root layouts). Every
    /// object-publishing commit calls it, so `DurableRegionLog<R>` returns
    /// early for a layout it already saw durable. A region set writes it to
    /// every region.
    fn ensure_type_layout(&mut self, layout: &PersistentTypeLayout) -> Result<()>;
    /// Whether the backend holds the metadata of layout `id` (for a region
    /// set: every region does). Read only by tests and by the region set's
    /// test hooks; no production path asks.
    fn has_type_layout(&self, id: TypeLayoutId) -> Result<bool>;
}

/// The recovery snapshot: the recovered region's metadata, a run over it with
/// its mapped source, the object chunk that holds a data block, and a shared
/// handle to the mapped source. The defaults describe a backend without
/// durable recovery. Paired with `DurableRegionRecovery`.
///
/// `DurableRegionLog<R>` recovers its region under the storage lock;
/// `MultiRegionDurableLogBackend<R>` merges the regions' snapshots into one
/// with a composite mapped source and virtual block numbers;
/// `InMemoryTxDurableLog` and the recording test backend take the defaults
/// (nothing to recover). Called through `TxDurableLog` on Store open and
/// reopen, by persistent GC (chunk inventory, retained views, control
/// capture) and by the moving GC (manual M02 2.4, M03 3.5).
///
/// # Implementing
///
/// A snapshot is one consistent read of the image, taken under the
/// backend's exclusive lock. Override `recover_region_snapshot` and
/// `with_recovered_region_snapshot` together, so callers that need record
/// bytes get the mapped source.
pub(crate) trait TxDurableLogRecovery: TxDurableLogTypeLayouts {
    /// Run `f` on the recovered region and, where the backend has one, its
    /// mapped source; `false` when there is nothing to recover. Recovery and
    /// GC use it to read object record bytes (control capture, retained
    /// views, chunk inventory, moving GC). The default passes no mapped
    /// source; native backends always pass one and return true.
    fn with_recovered_region_snapshot(
        &self,
        f: &mut dyn FnMut(
            &crate::runtime::vm::RecoveredRegion,
            Option<Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>>,
        ) -> Result<()>,
    ) -> Result<bool> {
        let Some(recovered) = self.recover_region_snapshot()? else {
            return Ok(false);
        };
        f(&recovered, None)?;
        Ok(true)
    }
    // This returns recovered metadata and may carry a mapped source when the
    // backend supports one. Callers that need object record bytes must use a
    // mapped source from the returned region or `with_recovered_region_snapshot`.
    /// The recovered region's metadata (streams and winners, object
    /// metadata, type layouts, GC records, the selected control seal);
    /// `None` for a backend without durable recovery. Read on Store open
    /// and reopen (before home repair and any body read), by `vm/libcalls.rs`
    /// recovery and by GC tests; a region set returns the merged snapshot.
    /// The default is `None`.
    fn recover_region_snapshot(&self) -> Result<Option<crate::runtime::vm::RecoveredRegion>> {
        Ok(None)
    }
    /// The start block of the object data chunk that contains `data_block`,
    /// or `None` when no object chunk holds it
    /// (`TransactionState::persistent_object_chunk_inventory`, which groups
    /// winners by chunk for compaction). A region set takes and returns
    /// virtual block numbers. The default is `None`.
    fn object_data_chunk_start_for_block(&self, _data_block: u32) -> Result<Option<u32>> {
        Ok(None)
    }
    /// A shared handle to the backend's mapped region source, for reads
    /// outside the log (retained views, the home store, recovery's retained
    /// reads); `None` without a mapping. A region set returns its selected
    /// region's source.
    fn cloned_mapped_region_source(
        &self,
    ) -> Option<Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>> {
        None
    }
}

/// The GC record stream: GC record appends to a region, relocation
/// publication checks and identities, the last committed position, durable
/// manifest dependencies, history stabilization and refresh after a failed
/// GC step, and the recovered GC records. Its defaults call the append,
/// publication and recovery groups, which come before it in the chain. Paired with
/// `DurableRegionGcStream`.
///
/// Implemented by `DurableRegionLog<R>` (relocation identities,
/// stabilization, refresh and the last commit position, over its region),
/// `MultiRegionDurableLogBackend<R>` (routes by region; stabilization,
/// refresh and dependency flushes run on every region) and
/// `InMemoryTxDurableLog` (commit positions and recovered records from its
/// in-memory streams); the recording test backend takes the defaults.
/// Called by persistent GC's record writers: the paged GC pages
/// (`gc_pages.rs`), the copy-group publisher (`persist/gc_copy/publisher.rs`)
/// and the GC entry points in `TransactionState` (manual M03 3.4, 3.5).
///
/// # Implementing
///
/// A GC record is a data record plus a GC-role log entry with the commit
/// bit set, appended only after the data is durable; a durable backend
/// must override the stabilization and refresh members, whose defaults
/// accept only a volatile log or refuse.
pub(crate) trait TxDurableLogGcStream: TxDurableLogRecovery {
    /// Append one GC record (payload under `stream`, `txid`, `epoch`,
    /// `sequence`) to `region` and make it durable: data append, data flush
    /// and fence, then a committed GC log entry, log flush and fence
    /// (`append_gc_record_to_backend`). Called by the copy-group publisher
    /// for a relocation group; `TxDurableLog::append_gc_record` (tests) uses
    /// the same helper on region 0. Leaf backends have only region zero; a
    /// region set routes the entire publication, durability operations
    /// included, to the named region.
    fn append_gc_record_in_region(
        &mut self,
        region: u32,
        stream: u32,
        txid: u32,
        epoch: u64,
        sequence: u64,
        payload: &[u8],
    ) -> Result<()> {
        ensure!(region == 0, "GC publication region is missing");
        append_gc_record_to_backend(self, stream, txid, epoch, sequence, payload)
    }

    /// Check that `region` may receive GC relocation publications (it exists
    /// in the backend; a leaf accepts only region 0); called before a copy
    /// group publishes (`persist/gc_copy/publisher.rs`) and, in a region set,
    /// before a copy or small-copy batch starts in that region. The default
    /// refuses.
    fn ensure_gc_relocation_region(&self, _: u32) -> Result<()> {
        bail!("durable backend does not support relocation publication")
    }
    /// The next transaction id of `region`'s GC relocation stream (the last
    /// entry's id plus one, at most 31 bits), refusing a tail whose outcome
    /// is unresolved (not a committed GC entry). Called by the copy-group
    /// publisher right before `append_gc_record_in_region`, under the
    /// storage lock. The default refuses.
    fn gc_next_relocation_txid(&mut self, _: u32) -> Result<u32> {
        bail!("durable backend does not support relocation identities")
    }
    /// The position (incarnation, region, stream, log block, generation,
    /// sequence, entry) of the last committed GC entry of `stream`, read by
    /// the paged GC writer (`gc_pages.rs`) right after it publishes a
    /// manifest, as the anchor later retirement verifies. `Err` when no GC
    /// entry was committed through this handle or it was on another stream.
    /// A region set reports its selected region's. The default refuses.
    fn gc_last_commit_position(&self, _stream: u32) -> Result<GcCommittedPosition> {
        bail!("durable backend does not expose GC commit positions")
    }
    /// Make every page a GC manifest depends on durable before the manifest's
    /// log entry is appended (`append_gc_record_ref_impl`): flush data, fence.
    /// A region set flushes and fences every region, since a manifest's
    /// pages may lie in any of them.
    fn flush_gc_dependencies(&mut self) -> Result<()> {
        self.flush_data()?;
        self.fence()
    }
    /// Reflush the observed GC log prefix (no bytes rewritten), so a count a
    /// failed final fence left visible is durable before it authorizes a cut;
    /// called at the start of a durable GC call (when no paged cycle or
    /// capture is in progress, through `TxDurableLog::stabilize_gc_log_history`)
    /// and after a GC failure (`refresh_after_gc_failure`). Native logs flush the headers
    /// of the paged-GC and relocation streams' log blocks and fence. The
    /// default accepts only a volatile log.
    fn stabilize_gc_log_history(&mut self) -> Result<()> {
        ensure!(
            self.publication_is_volatile(),
            "durable backend does not support GC history stabilization"
        );
        Ok(())
    }
    /// After a failed GC step: rebuild the allocator view from the image and
    /// stabilize the GC log history (`recover_gc_maintenance_objects`, under
    /// quiescent GC admission once the failed cursor is dropped). The
    /// rebuild releases abandoned raw-copy reservations only. A region set
    /// refreshes every region; the default refuses.
    fn refresh_after_gc_failure(&mut self) -> Result<()> {
        bail!("durable backend does not support GC failure recovery")
    }
    /// Every committed GC record of the recovered region
    /// (`recover_region_snapshot`), read through
    /// `TxDurableLog::recover_gc_records`, whose callers are tests.
    /// `InMemoryTxDurableLog` decodes its own streams; the default refuses a
    /// backend without a snapshot.
    fn recover_gc_records(&self) -> Result<Vec<RecoveredGcRecord>> {
        Ok(self
            .recover_region_snapshot()?
            .context("durable backend does not support GC recovery")?
            .gc_records)
    }
}

/// Addressed GC pages and manifests (`gc_pages.rs`): the mapped readers and
/// storage incarnations GC page references and direct addresses are bound
/// to, the bytes a reference names, and the bounded discovery and
/// verification of GC manifests. The defaults refuse. No region counterpart:
/// `DurableRegionLog` reads the region's block view directly.
///
/// Implemented by `DurableRegionLog<R>` (region 0, reads under the storage
/// lock), `MultiRegionDurableLogBackend<R>` (routes a reference by its
/// region and maps it to region 0 of that member) and `InMemoryTxDurableLog`
/// (pages are its paged-GC stream's data records; no mapped readers). The
/// recording test backend takes the defaults. Called by the paged GC store
/// and reader (`persist/gc_pages.rs`), GC history retirement
/// (`persist/gc_retirement.rs`), publication binding and the offset
/// address space (`persist/direct_address.rs`). Manual M03 3.4.
///
/// # Implementing
///
/// A `GcPageRef` carries the storage incarnation, region, chunk, block,
/// generation and checksum it was written with; reads must refuse a
/// reference whose identity no longer matches rather than return other
/// bytes.
pub(crate) trait TxDurableLogGcPages: TxDurableLogGcStream {
    /// Mapped readers of every region, in region order, for GC page reads
    /// (`TxDurableLog::gc_page_reader`: paged GC, control capture and
    /// retirement, the cleaner) and the offset address space
    /// (`direct_address.rs`). `DurableRegionLog<R>` builds its reader under
    /// the storage lock. The default refuses (also for the volatile log).
    fn gc_reader_regions(
        &self,
    ) -> Result<Vec<crate::runtime::vm::block_region::MappedGcReadBackend>> {
        bail!("durable backend does not expose mapped GC readers")
    }
    /// The storage incarnation of `region`, which GC page references and
    /// direct addresses are bound to; checked before GC appends, retirement and
    /// publication binding. Fixed for the log's lifetime, so
    /// `DurableRegionLog<R>` answers without its storage lock (every sink
    /// operation validates its binding against it). The default refuses.
    fn gc_storage_incarnation(&self, _region: u32) -> Result<StorageIncarnation> {
        bail!("durable backend does not support addressed GC pages")
    }
    /// The bytes of the GC record `reference` names, after checking the
    /// reference's incarnation, generation and length (GC page reads through
    /// `TxDurableLog::read_gc_record_ref`, manifest verification). The
    /// default refuses.
    fn read_gc_record_bytes(&self, _reference: GcPageRef) -> Result<Vec<u8>> {
        bail!("durable backend does not support addressed GC reads")
    }
    /// Advance the bounded discovery of GC manifests by at most `work` units
    /// (log entries scanned), returning the committed manifest candidates found and
    /// whether the scan is done (`TxDurableLog::scan_gc_manifests_step`,
    /// `gc_pages.rs`). A region set scans its regions in order and stamps
    /// each candidate with its region. Only tests call the `TxDurableLog`
    /// wrapper today. The default refuses.
    fn scan_gc_manifests_step(
        &self,
        _cursor: &mut GcManifestScanCursor,
        _work: usize,
    ) -> Result<GcManifestScan> {
        bail!("durable backend does not support bounded GC manifest discovery")
    }
    /// Check that a GC manifest candidate names a committed GC entry this
    /// backend still holds, at the recorded position, with the reference's
    /// identity (epoch, txid, block, offset). Called by
    /// `TxDurableLog::retire_gc_history_step` on the cursor's anchor before
    /// each history retirement step (`persist/gc_retirement.rs`), so history
    /// is retired only under a manifest that is still durable. A region set
    /// requires the reference and position to name the same region. The
    /// default refuses.
    fn verify_gc_manifest_candidate(&self, _candidate: GcManifestCandidate) -> Result<()> {
        bail!("durable backend cannot verify a GC publication address")
    }
}

/// GC object scans, validation and copies (`persist/gc_copy.rs`, the
/// mixed-chunk cleaner `durable_gc/cleaner.rs`): the bounded scan of object
/// chunks, extent and source descriptions of recovered records, validation
/// against the block metadata, and incremental copies of single objects and
/// batches of small records. The defaults refuse. Paired with
/// `DurableRegionGcCopy`.
///
/// Implemented by `DurableRegionLog<R>` (under the storage lock, over the
/// region's raw-copy members, `persist/gc_copy.rs`) and
/// `MultiRegionDurableLogBackend<R>` (routes by the reference's region,
/// maps it to region 0 of the member and back; a copy never crosses
/// regions). `InMemoryTxDurableLog` and the recording test backend take the
/// defaults: a volatile log has nothing to copy. Called through the
/// `TxDurableLog` wrappers in `persist/gc_copy.rs` by the mixed-chunk
/// cleaner, the control capture (`state/control_capture.rs`), the copy-group
/// publisher and the moving GC. A copy is: describe the source, validate it
/// step by step, then begin, step and finish the copy; the wrapper refuses
/// to begin one under `transaction-address-offset`, where records move only
/// in the moving epoch (manual M03 3.4.7).
///
/// # Implementing
///
/// Every step is bounded by its budget argument and resumable from its
/// cursor; a step that fails leaves the cursor so the caller can drop the
/// cycle, and `finish_gc_object_copy` must make the destination durable
/// before it returns the new record source.
pub(crate) trait TxDurableLogGcCopy: TxDurableLogGcPages {
    /// Advance the bounded scan of object data chunks by at most `work` steps
    /// and return the next candidate chunk, if one was found, and whether the
    /// scan is done (the mixed-chunk cleaner, `durable_gc/cleaner.rs`).
    /// Writable stream tails are skipped. A region set scans its regions in
    /// order. The default refuses.
    fn next_gc_object_chunk(
        &self,
        _: &mut GcObjectChunkScanCursor,
        _: usize,
    ) -> Result<GcObjectChunkScan> {
        bail!("durable backend does not support bounded mixed chunk selection")
    }
    /// Read the record at the given offset (the second argument) of a chunk
    /// the scan returned: the record and the next offset, the chunk's end, or
    /// a verdict to retain the whole chunk (for example an oversize record),
    /// for the cleaner's liveness decision (`durable_gc/cleaner.rs`). The
    /// default refuses.
    fn gc_object_chunk_record(&self, _: GcObjectChunkRef, _: u64) -> Result<GcObjectChunkRead> {
        bail!("durable backend does not support bounded mixed chunk reads")
    }
    /// The extent (a record address, unvalidated) a recovered object
    /// record occupies, for the cleaner's and the control capture's extent
    /// descriptions (`persist/gc_copy.rs`). A region set takes a virtual
    /// block and returns an extent in that region. The default refuses.
    fn describe_gc_object_extent(
        &self,
        _: PersistentRecoveredRecordLocation,
    ) -> Result<GcObjectExtent> {
        bail!("durable backend does not support GC source extents")
    }
    /// A copyable reference to a recovered object record, the input of
    /// validation and copies (the copy publisher, the moving collection,
    /// the retained view, `direct_move_install.rs`). A region set takes a
    /// virtual block and stamps the reference with its region. The default
    /// refuses.
    fn describe_gc_object_source(
        &self,
        _: PersistentRecoveredRecordLocation,
    ) -> Result<GcObjectRecordRef> {
        bail!("durable backend does not support bounded object copies")
    }
    /// Validate a whole object record reference in one call. Read only by
    /// tests (directly and through the region set's forward); copies validate
    /// incrementally through `gc_validate_object_step`. Not `#[cfg(test)]`:
    /// see `ConcurrencyControl::write_granules_for_transaction`, with which it
    /// was gated and measured (Zero code layout).
    fn validate_gc_object_ref(&self, _: GcObjectRecordRef) -> Result<()> {
        bail!("durable backend does not support object copy validation")
    }
    /// Advance validation of an object record by at most `bytes` and `blocks`
    /// against the physical block metadata read from the mapping, not the
    /// allocator's cached entries (`TxDurableLog::validate_gc_object_step`,
    /// which requires at least the 56-byte header and one block;
    /// `persist/gc_copy.rs`). The finished validation yields the
    /// `GcValidatedObject` a copy starts from. The default refuses.
    fn gc_validate_object_step(
        &self,
        _: &mut GcObjectValidation,
        _: usize,
        _: usize,
    ) -> Result<GcValidationProgress> {
        bail!("durable backend does not support ranged object validation")
    }
    /// Allocate the destination of one validated object copy (a raw-copy
    /// reservation in the source's region) and return the copy cursor (the
    /// cleaner, the control capture, the copy publisher). A region set
    /// checks the region may receive relocations. The default refuses.
    fn begin_gc_object_copy(&mut self, _: GcValidatedObject) -> Result<GcObjectCopy> {
        bail!("durable backend does not support object copy allocation")
    }
    /// Copy at most `work` bytes (the wrapper caps it at
    /// `MAX_GC_COPY_INCREMENT`, 4 KiB) of a started object copy; `true` when
    /// the copy is complete. Same callers. On `Err` the copy is abandoned;
    /// `refresh_after_gc_failure` later releases its reservation.
    fn gc_copy_object_step(&mut self, _: &mut GcObjectCopy, _: usize) -> Result<bool> {
        bail!("durable backend does not support object copy increments")
    }
    /// Finish a complete copy: make the destination durable (flush and
    /// fence, consuming the reservation) and return the validated object and
    /// its new record source. A failed finish is recovered, never retried.
    /// Same callers. The default refuses.
    fn finish_gc_object_copy(
        &mut self,
        _: &mut GcObjectCopy,
    ) -> Result<(GcValidatedObject, super::PersistentObjectRecordSource)> {
        bail!("durable backend does not support object copy publication")
    }
    /// Copy a batch of small object-table records, at most `bytes` per call,
    /// into one private raw-copy reservation whose destinations stay
    /// unpublished until the whole tail is durable (the control capture's small-copy step,
    /// `state/control_capture/small_copy.rs`, over
    /// `persist/gc_copy/small_batch.rs`). A region set routes by the batch's
    /// region. The default refuses.
    fn gc_small_copy_step(
        &mut self,
        _: &mut GcSmallCopyBatch,
        _: usize,
    ) -> Result<GcSmallCopyProgress> {
        bail!("durable backend does not support batched raw copies")
    }
}

/// GC retirement (`persist/gc_retirement.rs`): bounded retirement of mixed
/// object chunks, superseded GC history pages and dead object chunks, and
/// object-chunk compaction's whole-chunk retirement. Paired with
/// `DurableRegionGcRetirement`.
///
/// Implemented by `DurableRegionLog<R>` (under the storage lock, retiring
/// through `DurableRegionGcRetirement::gc_retire_generation`) and
/// `MultiRegionDurableLogBackend<R>` (routes by the cursor's or the
/// records' region and advances its cursors region by region).
/// `InMemoryTxDurableLog` and the recording test backend take the defaults:
/// the three steps refuse and whole-chunk retirement retires nothing.
/// Called by persistent GC's post-mark maintenance
/// (`TransactionState::advance_paged_postmark`), the mixed-chunk cleaner and
/// object-chunk compaction (manual M03 3.4.7).
///
/// # Implementing
///
/// Retirement is irreversible: retire a chunk only at the generation the
/// caller observed (so a reused block is never matched), never a writable
/// stream tail, and only when the caller's liveness (`retain`, or the
/// `reachable` list) releases everything in it. The caller decides
/// liveness; the backend decides nothing about it.
pub(crate) trait TxDurableLogGcRetirement: TxDurableLogGcCopy {
    /// Advance retirement of one mixed (live and dead) chunk by at most
    /// `work` records, asking `retain` about each record's extent: the step
    /// stops, retiring nothing, at the first extent `retain` keeps (or a
    /// chunk the read says to keep whole), and retires the chunk at its
    /// observed generation once every record was released. Called by the
    /// mixed-chunk cleaner after it copied the survivors out
    /// (`durable_gc/cleaner.rs`). The default refuses.
    fn retire_mixed_object_chunk_step(
        &mut self,
        _: &mut GcMixedRetirementCursor,
        _: usize,
        _: &mut dyn FnMut(GcObjectExtent) -> Result<bool>,
    ) -> Result<GcMixedRetirementReport> {
        bail!("durable backend does not support bounded mixed chunk retirement")
    }
    /// Advance retirement of superseded GC history pages (paged-GC log
    /// blocks and data chunks) by at most `work`, keeping every page
    /// `retain` returns true for (post-mark maintenance,
    /// `advance_paged_postmark`). Reached through
    /// `TxDurableLog::retire_gc_history_step`, which first verifies the
    /// cursor's manifest anchor. The default refuses.
    fn retire_gc_history_step(
        &mut self,
        _cursor: &mut GcHistoryRetirementCursor,
        _work: usize,
        _retain: &mut dyn FnMut(GcPageRef) -> Result<bool>,
    ) -> Result<GcRetirementReport> {
        bail!("durable backend does not support GC history retirement")
    }
    /// Advance retirement of dead object chunks by at most `work`, under the
    /// source-retirement `authority`: a chunk is kept when `retain` returns
    /// true for the object id of any record in it, which keeps every
    /// physical version of a retained identity (post-mark maintenance,
    /// `advance_paged_postmark`). `retain(id) == false` must rest on
    /// completed liveness evidence. Reached through
    /// `TxDurableLog::retire_dead_object_chunks_step`, which checks the
    /// cursor's region first. The default refuses.
    fn retire_dead_object_chunks_step(
        &mut self,
        _cursor: &mut GcObjectRetirementCursor,
        _work: usize,
        _retain: &mut dyn FnMut(u64) -> Result<bool>,
        _authority: &SourceRetirementAuthority<'_>,
    ) -> Result<GcRetirementReport> {
        bail!("durable backend does not support bounded object retirement")
    }
    /// Retire the object chunks that hold records in `unreachable` and none
    /// in `reachable`, returning their start blocks (object-chunk compaction,
    /// `compact_persistent_object_chunks_with_liveness`, through
    /// `TxDurableLog::retire_whole_dead_object_chunks`). `DurableRegionLog<R>` runs it under the
    /// allocator lock and rebuilds its view after; a region set splits the
    /// records by region and returns virtual block numbers. The default
    /// retires nothing.
    fn retire_whole_dead_object_chunks(
        &mut self,
        _reachable: &[PersistentRecoveredRecordLocation],
        _unreachable: &[PersistentRecoveredRecordLocation],
    ) -> Result<Vec<u32>> {
        Ok(Vec::new())
    }
}

/// Test hooks, compiled in test builds only (outside them the empty
/// stand-in below takes the group's place): log entries and blocks, recovery planning and timing, region
/// counts and per-region lookups, and GC stream rollover.
/// `log_entries_for_test` and `data_chunk_stream_id_for_data_block_for_test`
/// are required. Its defaults read type layouts (earlier in the chain).
/// Paired with `DurableRegionTestHooks`.
///
/// Implemented by `InMemoryTxDurableLog`, `DurableRegionLog<R>`,
/// `MultiRegionDurableLogBackend<R>` and the recording test backend; called
/// only by tests, mostly through the matching `TxDurableLog` `*_for_test`
/// wrappers. Nothing in a production build reads these members.
///
/// # Implementing
///
/// Provide the two required readers; override a provided hook only when
/// the backend has the state it reports (regions, recovery plans, native
/// log blocks).
#[cfg(test)]
pub(crate) trait TxDurableLogTestHooks: TxDurableLogGcRetirement {
    /// Test hook: force the GC stream `stream` onto a new log block (first
    /// flag) and/or data chunk (second flag), so tests reach block
    /// boundaries. Native logs forward to the region's hook under the
    /// storage lock; a region set needs exactly one region; the default
    /// refuses.
    fn force_gc_stream_rollover_for_test(&mut self, _: u32, _: bool, _: bool) -> Result<()> {
        bail!("rollover hook requires native backend")
    }
    /// Test hook: every log entry of `stream_id`, in append order (native
    /// logs scan every log block of the stream; a region set reads its
    /// selected region). Required.
    fn log_entries_for_test(&self, stream_id: u32) -> Vec<TxLogEntry>;

    /// Test hook: the number of active or sealed log blocks in the region,
    /// to check log retirement; overridden by `DurableRegionLog<R>` only,
    /// 0 otherwise.
    fn live_log_blocks_for_test(&self) -> usize {
        0
    }

    /// Test hook: the worker counts, one per region, the last parallel
    /// recovery planned; overridden by `MultiRegionDurableLogBackend<R>`,
    /// empty otherwise.
    fn latest_planned_recovery_worker_counts_for_test(&self) -> Vec<usize> {
        Vec::new()
    }

    /// Test hook: the last multi-region recovery's per-region, merge and
    /// total timings; overridden by `MultiRegionDurableLogBackend<R>`,
    /// `None` otherwise.
    fn latest_multi_region_recovery_timing_for_test(
        &self,
    ) -> Option<MultiRegionRecoveryTimingForTest> {
        None
    }

    /// Test hook: the number of regions the backend spans (1 for a leaf or a
    /// volatile log; a region set reports its member count).
    fn region_count_for_test(&self) -> usize {
        1
    }

    /// Test hook: `log_entries_for_test` of one region; the default answers
    /// for region 0 and is empty for any other.
    fn log_entries_for_region_for_test(
        &self,
        region_index: usize,
        stream_id: u32,
    ) -> Vec<TxLogEntry> {
        if region_index == 0 {
            return self.log_entries_for_test(stream_id);
        }
        Vec::new()
    }

    /// Test hook: `has_type_layout` of one region; the default answers for
    /// region 0 and says false for any other.
    fn has_type_layout_for_region_for_test(
        &self,
        region_index: usize,
        id: TypeLayoutId,
    ) -> Result<bool> {
        if region_index == 0 {
            return self.has_type_layout(id);
        }
        Ok(false)
    }

    /// Test hook: the stream id in the header of the data chunk that holds
    /// `data_block`, to check which stream a record went to; `Err` when no
    /// chunk holds it (always on the volatile log, which has no chunk
    /// headers). Required.
    fn data_chunk_stream_id_for_data_block_for_test(&self, data_block: u32) -> Result<u32>;
}

/// Outside test builds the test hooks are compiled out: the group is
/// empty and every type has it.
#[cfg(not(test))]
pub(crate) trait TxDurableLogTestHooks {}
/// Blanket impl outside test builds (`cfg(not(test))`): every type has the
/// empty test-hook group, so the `TxDurableLogBackend` bound holds without a
/// per-backend impl. In test builds each backend implements the real group.
#[cfg(not(test))]
impl<T> TxDurableLogTestHooks for T {}

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MultiRegionRecoveryTimingForTest {
    pub(crate) region_recovery_elapsed: Vec<std::time::Duration>,
    pub(crate) region_worker_nodes: Vec<Vec<Option<i32>>>,
    pub(crate) merge_elapsed: std::time::Duration,
    pub(crate) total_elapsed: std::time::Duration,
}

/// The log storage of one native durable region: streams, appends, commit
/// marking, GC raw copies, retirement and the recovery snapshot, over a
/// block region (`FileBackedMemoryBlockRegion`, `DaxPmemBlockRegion`).
/// `DurableRegionLog<R>` is generic over it, so every call is statically
/// dispatched, and implements `TxDurableLogBackend` on top of it.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (identical but for `flush_is_synchronous`, true only for the file-backed
/// region, and their recovery and preparation entry points) and by the test
/// region `RecordingRegion` (`persist_region_set.rs`). Called only by
/// `DurableRegionLog<R>` and the GC helpers generic over
/// `R: DurableRegionStorage` (`persist/gc_copy.rs`, `persist/gc_retirement.rs`,
/// `persist/direct_append.rs`, `persist/publication_binding.rs`), which take
/// the log's commit handle or storage lock first. The medium is chosen per
/// Store at run time (manual M04 4.4), so there is no `Selected*` alias.
///
/// # Groups
///
/// The members are split by capability into the supertraits below; this
/// trait is their union and the one bound `DurableRegionLog<R>` and the GC
/// helpers take (`R: DurableRegionStorage`). Each group but
/// `DurableRegionArenas` and `DurableRegionImage` has a `TxDurableLog*`
/// counterpart of the same suffix on `TxDurableLogBackend`.
///
/// - `DurableRegionAppend` (12): stream cursors, appends, the commit point,
///   flushes and fence, and linear-memory undo retirement.
/// - `DurableRegionTypeLayouts` (2): type-layout metadata.
/// - `DurableRegionObjectHomes` (4): in-place object homes and image logs
///   (Undo, Redo).
/// - `DurableRegionDirectRecords` (2): direct records (persistent offsets).
/// - `DurableRegionControl` (4): control records of a control publication.
/// - `DurableRegionPublication` (4): append policy coordination and
///   execution ownership.
/// - `DurableRegionArenas` (4): arenas and commit admission.
/// - `DurableRegionImage` (4): storage identity and the mapped image.
/// - `DurableRegionGcStream` (2): the GC log stream.
/// - `DurableRegionGcCopy` (4): GC raw copies.
/// - `DurableRegionGcRetirement` (2): generation-bound and whole-chunk
///   retirement.
/// - `DurableRegionRecovery` (3): the recovery snapshot.
/// - `DurableRegionTestHooks` (1): test hooks, empty outside test builds.
///
/// # Implementing
///
/// Implement every group; the blanket impl below then makes the type a
/// `DurableRegionStorage`. Provide the required members (incarnation and
/// coordination key, stream cursors, image refresh, type-layout metadata,
/// appends, commit marking, flushes and fence, linear-undo retirement,
/// the GC log header flush, recovery snapshot, chunk lookup and
/// retirement, `view`); the provided
/// ones describe a region without arenas, in-place homes, direct records,
/// control records or GC raw copies and refuse with `bail!` where those are
/// needed, so an empty `impl` takes a group's defaults. A new region type
/// normally also implements `BlockRegionBackend` and `PersistentGcRegion`
/// (`vm/memory/tmemory/block_region.rs`). Checklist: component manual M04
/// 4.7, case B.
pub(super) trait DurableRegionStorage:
    core::fmt::Debug
    + Send
    + Sync
    + DurableRegionAppend
    + DurableRegionTypeLayouts
    + DurableRegionObjectHomes
    + DurableRegionDirectRecords
    + DurableRegionControl
    + DurableRegionPublication
    + DurableRegionArenas
    + DurableRegionImage
    + DurableRegionGcStream
    + DurableRegionGcCopy
    + DurableRegionGcRetirement
    + DurableRegionRecovery
    + DurableRegionTestHooks
{
}

/// Blanket impl: any `Debug + Send + Sync` type that implements all thirteen
/// `DurableRegion*` groups is a `DurableRegionStorage`. Selected by: no
/// setting; it covers `FileBackedMemoryBlockRegion`, `DaxPmemBlockRegion` and
/// the test `RecordingRegion`, the types `DurableRegionLog<R>` is built over.
impl<T> DurableRegionStorage for T where
    T: core::fmt::Debug
        + Send
        + Sync
        + DurableRegionAppend
        + DurableRegionTypeLayouts
        + DurableRegionObjectHomes
        + DurableRegionDirectRecords
        + DurableRegionControl
        + DurableRegionPublication
        + DurableRegionArenas
        + DurableRegionImage
        + DurableRegionGcStream
        + DurableRegionGcCopy
        + DurableRegionGcRetirement
        + DurableRegionRecovery
        + DurableRegionTestHooks
{
}

/// Stream cursors, appends, the commit point, flushes and fence of one
/// region, and the retirement of linear-memory undo chunks after their
/// commit. All required but `flush_is_synchronous`. Paired with
/// `TxDurableLogAppend`; `flush_is_synchronous` with
/// `TxDurableLogFlushOrdering`.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (each mutation runs as a trusted image operation over the region's own
/// stream bookkeeping) and the test `RecordingRegion`. Called by
/// `DurableRegionLog<R>`'s `TxDurableLogAppend` members, which keep the
/// sets of data chunks and log blocks still to flush, and by the GC helpers.
///
/// # Implementing
///
/// An append changes only bytes of its stream's current chunk or block (or
/// allocates a new one) and must be visible to the region's own reads at
/// once; durability comes only from the flush members and `fence`, which
/// must follow the media's rules (manual M04 4.1, `DurableMappedBytes`).
pub(super) trait DurableRegionAppend {
    /// The region's flushes are synchronous: `flush_*` returns only after the
    /// flushed bytes are durable (file-backed `msync(MS_SYNC)`), so no fence
    /// is needed to order them before a later write. False on DAX/CXL, where
    /// a flush only starts write-back, and by default. The fact
    /// `TxDurableLogFlushOrdering::flush_orders_writes` and
    /// `DurableSink::flush_orders_writes` report for this region. True for
    /// `FileBackedMemoryBlockRegion` only.
    fn flush_is_synchronous(&self) -> bool {
        false
    }
    /// The append cursor of `stream_id` (creating the stream's bookkeeping on
    /// first use); `DurableRegionLog<R>` asks for it before every append and
    /// commit-point call and caches the cursor per stream.
    fn stream_cursor(&mut self, stream_id: u32) -> StreamCursor;
    /// Append one data record at `stream`'s current data chunk, allocating a
    /// new chunk when it does not fit, and return its pointer (region index
    /// 0); durable after `flush_data_chunk` of the returned chunk and
    /// `fence`.
    fn append_data_record(
        &mut self,
        stream: StreamCursor,
        record: &[u8],
    ) -> Result<DurableDataRecordPointer>;
    /// Whether appending `record` at `stream` would need a new data chunk.
    /// No caller reaches it through this trait (tests call the regions'
    /// inherent methods of the same name); `DurableRegionLog<R>` uses only
    /// the log-entry check.
    fn append_data_record_requires_allocation(
        &self,
        stream: StreamCursor,
        record: &[u8],
    ) -> Result<bool>;
    /// Append one log entry at `stream`'s current log block, allocating a new
    /// block when it is full, and return the receipt (region identity,
    /// stream, block, generation, sequence, entry and the entry's preimage)
    /// the commit point and receipt-addressed flushes use; durable after
    /// `flush_log_block` and `fence`.
    fn append_log_entry(
        &mut self,
        stream: StreamCursor,
        entry: TxLogEntry,
    ) -> Result<NativeLogAppendReceipt>;
    /// Whether the next log entry of `stream` needs a new log block. The GC
    /// log append of `DurableRegionLog<R>` asks first and refreshes the
    /// handle's allocator view from the image when it does.
    fn append_log_entry_requires_allocation(&self, stream: StreamCursor) -> Result<bool>;
    /// Set the commit bit on the stream's last entry (the commit point),
    /// which `marker`'s receipt must name; returns the log block to flush.
    /// The file-backed and DAX regions refresh the stream and verify the
    /// append policy before taking the block's arena lock (lock order).
    fn mark_last_log_entry_committed(
        &mut self,
        stream: StreamCursor,
        marker: PendingCommitLogEntry,
    ) -> Result<u32>;
    /// Start write-back of the data chunk at `chunk_start_block`; durable
    /// after `fence` (on return for a synchronous region). Called by
    /// `DurableRegionLog<R>`'s `flush_data` once per chunk appended to since
    /// the last data flush.
    fn flush_data_chunk(&self, chunk_start_block: u32) -> Result<()>;
    /// Start write-back of log block `log_block`; durable after `fence` (on
    /// return for a synchronous region). Called by `DurableRegionLog<R>`'s
    /// `flush_log` once per pending block, and by `flush_log_for` for the
    /// receipt's block only.
    fn flush_log_block(&self, log_block: u32) -> Result<()>;
    /// Complete and order every earlier flush of the region
    /// (`DurableMappedBytes::fence`; an `fdatasync` on the file-backed
    /// region). Called by `DurableRegionLog<R>`'s `fence` and `fence_for`
    /// and after GC history stabilization.
    fn fence(&self) -> Result<()>;
    /// Retire the linear-memory undo chunks at `chunk_starts` and return the
    /// start blocks retired. No caller reaches it through this trait: the
    /// regions' inherent methods of the same name are called directly
    /// (`retire_completed_linear_undo_chunks`, `vm/memory/tmemory/block_region.rs`).
    fn retire_linear_undo_chunks<I>(&mut self, chunk_starts: I) -> Result<Vec<u32>>
    where
        I: IntoIterator<Item = u32>;
    /// Retire one linear-memory undo chunk if its generation still matches
    /// `expected_generation`; `Ok(false)` when it does not (the chunk was
    /// retired or reused). Post-commit retirement:
    /// `DurableRegionLog<R>`'s `retire_committed_linear_undo_chunk` turns
    /// `false` into an error.
    fn retire_linear_undo_chunk_generation(
        &mut self,
        chunk_start_block: u32,
        expected_generation: u32,
    ) -> Result<bool>;
}

/// Type-layout metadata of the region. Both members are required. Paired
/// with `TxDurableLogTypeLayouts`.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (the region's reserved, append-only type-layout block) and the test
/// `RecordingRegion` (keeps nothing). Called by `DurableRegionLog<R>`
/// (`ensure_type_layout`, `has_type_layout`, recovery input) and the region
/// set's merged recovery.
///
/// # Implementing
///
/// The block is append-only: never rewrite or drop a layout, refuse a
/// conflicting layout for a known id, and keep the block out of rebuilds,
/// repair, GC and growth relocation, so a cached "already durable" answer
/// cannot go stale within one storage incarnation.
pub(super) trait DurableRegionTypeLayouts {
    /// Persist one type layout's metadata, durable on return (write, flush,
    /// fence); a layout already present is not written again.
    /// `DurableRegionLog<R>` calls it
    /// under the allocator lock, after an image refresh, only for a layout
    /// its handle has not seen durable.
    fn append_type_layout_metadata(&mut self, layout: &PersistentTypeLayout) -> Result<()>;
    /// Every persisted type layout, read from the image. Read by recovery
    /// (the snapshot's `type_layouts`, which object decoding needs) and by
    /// `has_type_layout`.
    fn load_type_layout_metadata(&self) -> Result<TypeLayoutRegistry>;
}

/// In-place object homes and their image logs (Undo, Redo logging): the
/// overwrite of a committed object's home record, the home repairs recovery
/// found, and image chunk liveness and retirement. The defaults describe a
/// region without in-place homes. Paired with `TxDurableLogObjectHomes`.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (every member, the writes as trusted image operations); the test
/// `RecordingRegion` takes the defaults. Called only by `DurableRegionLog<R>`'s
/// `TxDurableLogObjectHomes` members; the open paths call the regions'
/// inherent methods and the free `repair_object_homes` directly.
///
/// # Implementing
///
/// `overwrite_object_home` must validate the home's record identity before
/// it writes (`overwrite_object_home_in_region` does) and take the block's
/// arena lock only after any call that may take every arena (lock order).
pub(super) trait DurableRegionObjectHomes {
    /// Whether any undo or redo image chunk (linear undo or redo log kind)
    /// is still active or sealed in the region. Read through
    /// `TxDurableLogObjectHomes::has_live_image_chunks` (reopen notes such
    /// chunks as leftovers of an interrupted retirement).
    fn has_live_image_chunks(&self) -> bool {
        false
    }
    /// Retire the log block of a committed transaction whose log holds only
    /// images whose chunks are already retired; `Ok(false)`, changing
    /// nothing, unless the block is exactly that (conditions:
    /// `FileBackedMemoryBlockRegion::retire_committed_image_log_block`).
    /// The default retires nothing.
    fn retire_committed_image_log_block(&mut self, _block: u32, _stream: u32) -> Result<bool> {
        Ok(false)
    }
    /// Write the object home repairs in `recovered` (`repair_object_homes`:
    /// each repair targets the object's selected committed record and is
    /// skipped when a newer compaction copy superseded the image) and return
    /// how many were applied; regions without in-place homes have none.
    fn repair_object_homes(
        &mut self,
        _recovered: &crate::runtime::vm::RecoveredRegion,
    ) -> Result<usize> {
        Ok(0)
    }
    /// Undo/Redo logging: overwrite a committed object's home record in place
    /// and make it durable. See `overwrite_object_home_in_region`, which
    /// validates the home frame first. The regions verify the append policy,
    /// then hold the home block's arena while it is rewritten, keeping GC
    /// readers of that chunk out. The default refuses.
    fn overwrite_object_home(&mut self, _: &ObjectHomeWrite<'_>) -> Result<()> {
        bail!("in-place object homes require a native region")
    }
}

/// Direct records (persistent offsets): reserve space in a stream, then
/// write the reserved batch. The defaults refuse. Paired with
/// `TxDurableLogDirectRecords`.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (the native direct-append writer, `block_region/direct_append.rs`); the
/// test `RecordingRegion` takes the defaults. Called by `DurableRegionLog<R>`
/// (`persist/direct_append.rs`) for commits and moving GC cycles, and by GC
/// test helpers.
///
/// # Implementing
///
/// The reserved pointers are final: `write_direct_records` writes there and
/// nowhere else, validating the whole batch before the first byte, and
/// persists the record bodies before it exposes any chunk tail.
pub(super) trait DurableRegionDirectRecords {
    /// Reserve space in `stream` for direct records of `lengths`, fixing
    /// their pointers before any byte is written
    /// (`DurableRegionLog::prepare_native_direct_records`, or the GC copy
    /// stream for a moving cycle). The default refuses.
    fn prepare_direct_records(
        &mut self,
        _stream: StreamCursor,
        _lengths: &[usize],
    ) -> Result<crate::runtime::vm::block_region::direct_append::DirectRecordBatch> {
        bail!("region does not support direct record reservations")
    }
    /// Write a reserved batch and return the records' pointers: bodies
    /// flushed and fenced first, then the chunk tails flushed and fenced, so
    /// an interrupted write leaves valid empty or complete chunks. Called by
    /// `DurableRegionLog::write_native_direct_records` under the storage
    /// lock. The default refuses.
    fn write_direct_records(
        &mut self,
        _batch: crate::runtime::vm::block_region::direct_append::DirectRecordBatch,
        _records: &[Vec<u8>],
    ) -> Result<Vec<DurableDataRecordPointer>> {
        bail!("region does not support direct record reservations")
    }
}

/// Control records: the region as a participant of a control publication,
/// its control-record writer and preparation binding, and the retirement of
/// superseded control extents. The defaults refuse. Paired with
/// `TxDurableLogControl`.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`,
/// each wrapping itself in the `File` or `Dax` variant of
/// `ControlReservationRegion` / `ControlRegionWriter`; the test
/// `RecordingRegion` takes the defaults. Called by `DurableRegionLog<R>`'s
/// and `MultiRegionDurableLogBackend<R>`'s `TxDurableLogControl` members,
/// which supply the region number.
///
/// # Implementing
///
/// A new region type needs its own writer and participant variants, since
/// the control code matches on them; the region itself carries no region
/// number (the caller passes it).
pub(super) trait DurableRegionControl {
    /// Retire one superseded control-record extent
    /// (`PersistentGcRegion::retire_control_extent` with the extent's key,
    /// kind and owner); `Ok(false)` when it cannot be retired now. Called
    /// under the log's storage lock. The default refuses.
    fn retire_control_extent(&mut self, _: ControlRetirementExtent) -> Result<bool> {
        bail!("control retirement requires a native region")
    }
    /// This region, numbered by the first argument, as a participant of a
    /// control publication, with its successor requests (borrowed for the
    /// reservation, `reserve_control_publication`). The default refuses.
    fn control_participant<'a>(
        &'a self,
        _: u32,
        _: &'a [ControlSuccessorRequest],
    ) -> Result<ControlReservationRegion<'a>> {
        bail!("control capture requires a native region")
    }
    /// The region's control-record writer, borrowing the region for one
    /// control publication step or installation. The default refuses.
    fn control_writer(&mut self) -> Result<ControlRegionWriter<'_>> {
        bail!("control publication requires a native region")
    }
    /// Bind the region to a control preparation's exclusion
    /// (`PreparationExclusion::bind_primary_file` / `bind_primary_dax`),
    /// before control records are reserved. The default refuses.
    fn bind_control_preparation(&mut self, _: &PreparationExclusion) -> Result<()> {
        bail!("control preparation requires a native region")
    }
}

/// Publication binding: the shared slots that coordinate the region's
/// append policy and control initialization's raw writes between handles,
/// whether a control capture changed the policy since this handle's last
/// rebuild, and the execution owner every native mutation checks. Paired
/// with `TxDurableLogPublication`.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (forwarding to their inherent methods, `block_region/append_policy.rs`);
/// the test `RecordingRegion` takes the defaults (no policy, no owner).
/// Called by `DurableRegionLog<R>`: its commit handle, and the publication
/// bootstrap and lease descriptors in `persist/publication_binding.rs`.
///
/// # Implementing
///
/// The slots are shared by every handle of the same backing. Verifying an
/// unverified slot may take every arena, so a region fetches it before it
/// takes any single arena (as its commit marking and home writes do).
pub(super) trait DurableRegionPublication {
    /// The shared slot that coordinates the region's append policy between
    /// handles, read into the publication bootstrap and lease descriptors.
    /// The default refuses.
    fn append_policy_slot(
        &self,
    ) -> Result<Arc<crate::runtime::vm::block_region::AppendPolicySlot>> {
        bail!("durable backend does not support append policy coordination")
    }
    /// A control capture installed a new append policy since this handle's
    /// last rebuild. `DurableRegionLog<R>`'s commit handle checks it on every
    /// commit call and then rebuilds once, under the storage lock. The
    /// default is false.
    fn policy_refresh_needed(&self) -> Result<bool> {
        Ok(false)
    }
    /// The shared slot that coordinates control initialization's raw writes,
    /// read into the descriptor of `control_initialization_regions`. It
    /// grants neither append nor preparation authority. The default refuses.
    fn control_initialization_slot(
        &self,
    ) -> Result<Arc<crate::runtime::vm::block_region::AppendPolicySlot>> {
        bail!("durable backend does not support raw initialization coordination")
    }
    /// Bind (or, with `None`, clear) the storage execution owner every native
    /// mutation checks (manual M04 4.1, Execution ownership). Called through
    /// `TxDurableLogPublication::bind_execution_owner` (always `Some`). The
    /// default refuses.
    fn bind_execution_owner(&self, _owner: Option<Arc<StorageExecutionOwner>>) -> Result<()> {
        bail!("region does not support execution ownership")
    }
}

/// Arenas and commit admission (`arenas::CommitGate`): exclusive arena
/// guards for maintenance, and the admission and draining of commit
/// operations. The defaults describe a region without arenas. No log-side
/// counterpart.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (every member returns `Some`); the test `RecordingRegion` takes the
/// defaults (`None`: no locking). Called only by `DurableRegionLog<R>`'s
/// lock helpers: commits enter through `admit_commit`
/// (`with_commit_handle`, `with_commit_handle_ref`), and exclusive
/// maintenance (`with_shared_storage_lock`, `..._ref`) drains commits, then
/// takes every arena. This is how commits run in parallel without a global
/// lock while GC and recovery steps see stable metadata (manual M04 4.1).
///
/// # Implementing
///
/// Guards release on drop. Take every arena in ascending order and never
/// while this handle holds a single arena; drain commits before taking the
/// arenas, as the lock helpers do.
pub(super) trait DurableRegionArenas {
    /// Every arena locked, and this handle's view of changed arenas re-read;
    /// the guard releases them on drop. Taken by exclusive maintenance after
    /// `drain_commits`. `None` for a region without arenas.
    fn exclusive_arenas(
        &mut self,
    ) -> Result<Option<crate::runtime::vm::block_region::arenas::ArenaGuard>> {
        Ok(None)
    }
    /// Every arena locked, for read-only exclusive maintenance (no view
    /// refresh, so it takes `&self`). Taken in ascending order and never
    /// while this handle holds a single arena. `None` without arenas.
    fn exclusive_arenas_ref(
        &self,
    ) -> Result<Option<crate::runtime::vm::block_region::arenas::ArenaGuard>> {
        Ok(None)
    }
    /// Admit one commit operation (see `arenas::CommitGate`): the returned
    /// admission is held for the call and makes `drain_commits` wait for it.
    /// Taken by `DurableRegionLog<R>` at the start of every commit-path
    /// call. `None` without arenas.
    fn admit_commit(&self) -> Option<crate::runtime::vm::block_region::arenas::CommitAdmission> {
        None
    }
    /// Hold commit operations of this backing off for exclusive maintenance:
    /// waits for admitted commits to leave and blocks new ones while the
    /// returned drain lives. `None` without arenas.
    fn drain_commits(&self) -> Option<crate::runtime::vm::block_region::arenas::CommitDrain> {
        None
    }
}

/// Storage identity and the mapped image: the storage incarnation and
/// coordination key, the rebuild of this handle's allocator view from the
/// image, and a read view of the block metadata. All required. No log-side
/// counterpart: `DurableRegionLog` builds its GC pages and binding checks on
/// these.
///
/// Implemented by `FileBackedMemoryBlockRegion`, `DaxPmemBlockRegion` and
/// the test `RecordingRegion` (whose refresh does nothing). Called by
/// `DurableRegionLog<R>` (incarnation check on every locked or commit call,
/// image refreshes, the views its GC pages, recovery and binding checks
/// read), the region set (one coordination key per member) and the GC
/// helpers.
///
/// # Implementing
///
/// `storage_incarnation` and `storage_coordination_key` are fixed for an
/// image. `refresh_from_image` rebuilds the allocator's RAM state (free
/// lists, block metadata, stream tails) and repairs interrupted
/// allocations and retirements; it may skip the rebuild when only this
/// handle touched the backing since the last one.
pub(super) trait DurableRegionImage {
    /// The region's storage incarnation (changes with a fresh image).
    /// `DurableRegionLog<R>` records it at open and refuses every later call
    /// once it differs (`ensure_storage_incarnation`); GC page references
    /// and direct addresses carry it.
    fn storage_incarnation(&self) -> Result<StorageIncarnation>;
    /// The key that identifies the region's storage across handles and
    /// processes (allocator locks, region sets, reader checks). Read into
    /// publication descriptors and to reject a region set that names one
    /// backing twice.
    fn storage_coordination_key(&self) -> Result<StorageCoordinationKey>;
    /// Rebuild this handle's allocator view from the mapped image, picking
    /// up other handles' allocations. Called by `DurableRegionLog<R>` before
    /// a GC log append that needs a new block, under the allocator lock
    /// (type layouts, whole-chunk retirement), after a control capture
    /// changed the append policy, and after a GC failure.
    fn refresh_from_image(&mut self) -> Result<()>;
    /// A read view of the region's block metadata and bytes, through which
    /// `DurableRegionLog<R>` reads log blocks, GC pages and the mapped source
    /// for recovery.
    fn view(&self) -> BlockRegionBackendView<'_>;
}

/// The GC log stream: a stream's last log entry (GC transaction boundaries)
/// and the flush of a GC log block's header (history stabilization).
/// `flush_gc_log_header` is required. Paired with `TxDurableLogGcStream`.
///
/// Implemented by `FileBackedMemoryBlockRegion`, `DaxPmemBlockRegion` and
/// the test `RecordingRegion` (header flush only). Called by
/// `DurableRegionLog<R>`'s GC log appends, `gc_next_relocation_txid` and
/// `stabilize_gc_log_history`.
///
/// # Implementing
///
/// `flush_gc_log_header` rewrites nothing; it only makes the header bytes
/// already in the mapping durable (with a later `fence`).
pub(super) trait DurableRegionGcStream {
    /// The last log entry of `stream`, or `None` for an empty stream, to
    /// check a GC transaction boundary before a GC log append and to derive
    /// the next relocation txid (`gc_next_relocation_txid`). The default
    /// refuses.
    fn last_log_entry(&self, _stream: StreamCursor) -> Result<Option<TxLogEntry>> {
        bail!("durable region does not support checking GC transaction boundaries")
    }
    /// Start write-back of a GC log block's header (GC history
    /// stabilization: `stabilize_gc_log_history` flushes the header of every
    /// paged-GC and relocation log block, then fences once). Required.
    fn flush_gc_log_header(&self, log_block: u32) -> Result<()>;
}

/// GC raw copies (`persist/gc_copy.rs`): whether a data chunk is still a
/// writable stream tail, and the reservation, writes and completion of a raw
/// copy. The defaults refuse. Paired with `TxDurableLogGcCopy`.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (`block_region/gc_copy.rs`); the test `RecordingRegion` takes the
/// defaults. Called by the GC copy helpers generic over the region
/// (`persist/gc_copy.rs`, `persist/gc_copy/small_batch.rs`) under
/// `DurableRegionLog<R>`'s storage lock.
///
/// # Implementing
///
/// A reservation is unique and consumed by `gc_finish_raw_copy`; a failed
/// write marks it failed, and an abandoned one is released by the next
/// successful `refresh_from_image`.
pub(super) trait DurableRegionGcCopy {
    /// Whether data chunk `block` is still a stream's writable tail (its
    /// stream's current data chunk); the GC chunk scan skips it then. The
    /// default says true, so a region without the check never offers a
    /// chunk.
    fn gc_chunk_is_writable(&self, _: u32) -> Result<bool> {
        Ok(true)
    }
    /// Reserve `len` bytes (the argument) for a GC raw copy, the destination
    /// of one object copy (`persist/gc_copy.rs`) or of a small-copy batch.
    /// The default refuses.
    fn gc_reserve_raw_copy(&mut self, _: u32) -> Result<RawCopyReservation> {
        bail!("durable region does not support raw copy reservation")
    }
    /// Write bytes at an offset of a reserved raw copy, inside the
    /// reservation; not durable until `gc_finish_raw_copy`. The default
    /// refuses.
    fn gc_write_raw_copy(&mut self, _: &mut RawCopyReservation, _: usize, _: &[u8]) -> Result<()> {
        bail!("durable region does not support raw copy writes")
    }
    /// Make a raw copy durable (flush, fence) and complete its reservation,
    /// consuming it. A failed finish is recovered, never retried. The
    /// default refuses.
    fn gc_finish_raw_copy(&mut self, _: RawCopyReservation) -> Result<()> {
        bail!("durable region does not support raw copy completion")
    }
}

/// GC retirement: generation-bound retirement of a chunk and object-chunk
/// compaction's whole-chunk retirement (required). Paired with
/// `TxDurableLogGcRetirement`.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (over `PersistentGcRegion` and their inherent whole-chunk retirement);
/// the test `RecordingRegion` retires nothing. Called by the retirement
/// helpers (`persist/gc_retirement.rs`, the mixed-chunk retirement in
/// `persist/gc_copy.rs`) and `DurableRegionLog<R>`'s
/// `retire_whole_dead_object_chunks`.
///
/// # Implementing
///
/// Retire only at the generation the caller observed, never a writable
/// tail; retirement authority comes from a durable replacement and its
/// dependency checks, not from this trait.
pub(super) trait DurableRegionGcRetirement {
    /// Retire the chunk at `block` if its generation is still `generation`
    /// (`PersistentGcRegion::gc_retire_generation`); `log` selects a log chunk.
    /// `Ok(false)` when the generation moved on (the address was reused).
    /// The default refuses.
    fn gc_retire_generation(&mut self, _block: u32, _generation: u32, _log: bool) -> Result<bool> {
        bail!("durable region does not support generation-bound GC retirement")
    }
    /// Retire the object chunks that hold records in `unreachable` and none
    /// in `reachable`, returning their start blocks. Required; the caller
    /// refreshes the allocator view afterwards.
    fn retire_whole_dead_object_chunks(
        &mut self,
        reachable: &[PersistentRecoveredRecordLocation],
        unreachable: &[PersistentRecoveredRecordLocation],
    ) -> Result<Vec<u32>>;
}

/// The recovery snapshot: the region's committed state recovered from the
/// image (with or without recovery options) and the object chunk that
/// holds a data block. `recover_region_snapshot` and
/// `object_data_chunk_start_for_block` are required. Paired with
/// `TxDurableLogRecovery`.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (their `recover_*_region_snapshot` entry points in
/// `vm/memory/tmemory/block_region.rs`) and the test `RecordingRegion`
/// (unimplemented recovery). Called by `DurableRegionLog<R>`'s
/// `TxDurableLogRecovery` members under the storage lock (manual M02 2.4).
///
/// # Implementing
///
/// Recovery takes `&self` and returns metadata; home repairs are a
/// separate step (`DurableRegionObjectHomes::repair_object_homes`), run
/// before anything reads object bodies.
pub(super) trait DurableRegionRecovery {
    /// Recover the region's committed state from the image: the
    /// `RecoveredRegion` that `TxDurableLogRecovery::recover_region_snapshot`
    /// returns, read by `DurableRegionLog<R>` under its storage lock so no
    /// commit changes metadata meanwhile. Required.
    fn recover_region_snapshot(&self) -> Result<crate::runtime::vm::RecoveredRegion>;
    /// `recover_region_snapshot` with recovery options; the default ignores
    /// them. Both native regions override it, but no caller reaches it
    /// through this trait: `DurableRegionLog<R>`'s option-taking recovery
    /// input calls the block-region recovery functions directly.
    fn recover_region_snapshot_with_options(
        &self,
        options: crate::runtime::vm::RecoveryOptions,
    ) -> Result<crate::runtime::vm::RecoveredRegion> {
        let _ = options;
        self.recover_region_snapshot()
    }
    /// The start block of the object data chunk that contains `data_block`,
    /// or `None` when no object chunk holds it, in region-local blocks; the
    /// backing of `TxDurableLogRecovery::object_data_chunk_start_for_block`.
    /// Required.
    fn object_data_chunk_start_for_block(&self, data_block: u32) -> Result<Option<u32>>;
}

/// Test hooks, compiled in test builds only (outside them the empty
/// stand-in below takes the group's place). Paired with
/// `TxDurableLogTestHooks`.
///
/// Implemented by `FileBackedMemoryBlockRegion` and `DaxPmemBlockRegion`
/// (forwarding to their inherent hooks); the test `RecordingRegion` takes
/// the default. Called by `DurableRegionLog<R>`'s
/// `TxDurableLogTestHooks::force_gc_stream_rollover_for_test`.
///
/// # Implementing
///
/// Override only if the region can roll a stream over on demand.
#[cfg(test)]
pub(super) trait DurableRegionTestHooks {
    /// Test hook: force GC stream `stream` (the first argument) onto a new
    /// log block (second) and/or data chunk (third), so tests reach block
    /// boundaries. The default refuses.
    fn force_gc_stream_rollover_for_test(&mut self, _: u32, _: bool, _: bool) -> Result<()> {
        bail!("rollover hook requires native region")
    }
}

/// Outside test builds the test hooks are compiled out: the group is
/// empty and every type has it.
#[cfg(not(test))]
pub(super) trait DurableRegionTestHooks {}
/// Blanket impl outside test builds (`cfg(not(test))`): every type has the
/// empty region test-hook group, so the `DurableRegionStorage` bound holds
/// without a per-region impl. In test builds each region implements it.
#[cfg(not(test))]
impl<T> DurableRegionTestHooks for T {}

/// The volatile log backend: it keeps every data record and log entry in
/// process memory and makes nothing durable. Implements every `TxDurableLog*`
/// group of `TxDurableLogBackend`, most of them by their defaults.
///
/// **Selected by:** `TxDurableLog::default()`, which `TransactionState::default()`
/// installs. It is the log of every Store that has not configured persistent
/// storage, including `TransactionStorageConfig::Volatile` (for which
/// `Store::configure_transaction_components` configures no storage). It is
/// replaced when the Store creates or opens persistent storage. The default.
///
/// **Compared with siblings:** `DurableRegionLog<R>` (one file-backed or DAX
/// region) and `MultiRegionDurableLogBackend<R>` (a region set) write a
/// block-region image and recover it after a crash. This log has no image:
/// no recovery snapshot, control records, direct records, in-place homes, GC
/// copies or GC retirement (those groups keep their refusing or empty
/// defaults). `publication_is_volatile` is true, so publication binding takes
/// no leases. Trade-off: no restart recovery, in exchange for no flush, fence,
/// lock or image bookkeeping.
///
/// **State:** per transaction stream, the appended data records and log
/// entries; a type-layout registry; the append issuer, whose latest receipt per
/// stream the commit point must match; a storage incarnation unique in the
/// process. Nothing removes records or entries: the streams grow with every
/// append for the log's lifetime.
///
/// **Hot path:** per append, one `BTreeMap` lookup and one `Vec` push (a data
/// record is copied into a new `Vec<u8>`). Flushes and fences return `Ok` and do
/// nothing. This is the commit path of a volatile Store. It is not the
/// measured Zero path, whose A/B harness runs on file-backed storage (manual
/// M00 0.1.2).
///
/// Manual: M04 4.1 (Layers and key types), 4.4 (Backend comparison).
#[derive(Debug)]
struct InMemoryTxDurableLog {
    /// Issues the volatile append receipts (one actor instance per log; its
    /// ordinals never restart) and keeps each stream's latest receipt.
    /// `mark_last_log_entry_committed` accepts only a marker for that receipt.
    append_issuer: VolatileAppendIssuer,
    /// Per transaction stream id, its data records and log entries in append
    /// order. A stream is created on its first append and is never removed.
    streams: BTreeMap<u32, TxDurableStreamState>,
    /// The layouts `ensure_type_layout` registered. `TypeLayoutRegistry::insert`
    /// refuses a conflicting layout for a known id.
    type_layouts: TypeLayoutRegistry,
    /// This log's storage incarnation: high word `u64::MAX`, low word from a
    /// process-wide counter, so it is unique per log. GC page references and
    /// commit positions carry it, and `read_gc_record_bytes` checks it.
    incarnation: StorageIncarnation,
}

impl Default for InMemoryTxDurableLog {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            append_issuer: VolatileAppendIssuer::default(),
            streams: BTreeMap::new(),
            type_layouts: TypeLayoutRegistry::default(),
            incarnation: StorageIncarnation {
                high: u64::MAX,
                low: NEXT.fetch_add(1, Ordering::Relaxed),
            },
        }
    }
}

/// One transaction stream of `InMemoryTxDurableLog`.
#[derive(Debug, Default)]
struct TxDurableStreamState {
    /// Data records in append order, from every `DurableDataStream` of the
    /// stream in one vector. A record's `data_block` is its index here.
    data_records: Vec<Vec<u8>>,
    /// Log entries in append order. The commit point sets the commit bit
    /// (bit 0 of `tx_meta`) on the last one.
    log_entries: Vec<TxLogEntry>,
    /// The `data_block` the next data record gets. It equals
    /// `data_records.len()`; overflow is an error.
    next_data_block: u32,
}

/// The log backend over one native durable region `R`
/// (`FileBackedMemoryBlockRegion` or `DaxPmemBlockRegion`). It implements every
/// `TxDurableLog*` group of `TxDurableLogBackend` by forwarding to `R`'s
/// `DurableRegion*` groups under the matching lock, and keeps this handle's
/// flush bookkeeping.
///
/// **Selected by:** the run-time `TransactionStorageConfig` passed to
/// `Store::configure_transaction_components`, or `Store::create_transaction_storage`
/// / `open_transaction_storage`, which pass `FileBacked`. `persistent_parts()`
/// maps the config to a `PersistentStorageBackend`. Then
/// `TxDurableLog::create_persistent_for_execution` (create),
/// `open_persistent_for_execution` (a further participant) and
/// `open_persistent_transition_for_runtime` (open with recovery) build
/// `DurableRegionLog<FileBackedMemoryBlockRegion>` for `FileBacked` and
/// `DurableRegionLog<DaxPmemBlockRegion>` for `OptanePmem` and `CxlPmem`.
/// Those two need the cargo features `transaction-storage-optane` and
/// `transaction-storage-cxl`; `validate_available` refuses a missing feature.
/// Not the default: a Store starts on `InMemoryTxDurableLog`.
///
/// **Compared with siblings:** unlike `InMemoryTxDurableLog`, it writes a
/// recoverable block-region image and has every capability: recovery
/// snapshot, control records, direct records, in-place homes (Undo, Redo), GC
/// pages, copies and retirement. Unlike `MultiRegionDurableLogBackend<R>`, it
/// owns exactly one region (region 0) and is the leaf that a bound
/// publication's calls reach. It is generic over `R`, so the calls below the
/// trait object are static. The two media differ only in `R`:
/// `flush_orders_writes` is true only for the file-backed region.
///
/// **State:** the region; the storage incarnation recorded at bind time
/// (every locked call or commit call refuses once the region's incarnation
/// differs); the data chunks and log blocks appended to and not yet
/// flushed by `flush_data` or `flush_log`; the process-wide operation lock of the
/// backing; the last GC commit position appended through this handle; the
/// type layouts this handle saw durable.
///
/// **Hot path:** on the Zero commit path with persistent storage. A commit
/// call (`with_commit_handle`) takes no shared lock. It admits itself through
/// the region's `CommitGate` (`admit_commit`: one per-thread stripe increment,
/// a load of the drain flag, an `Arc` clone), compares the incarnation and
/// checks `policy_refresh_needed`. A rebuild under the storage lock happens
/// only after a control capture has changed the append policy. It then
/// appends as a trusted image operation and inserts the touched chunk or
/// block into a `BTreeSet`. `flush_data` and `flush_log` flush each pending
/// chunk or block once: a
/// `msync` on a file, a write-back of dirty lines on DAX. `fence` is an
/// `fdatasync` on a file and the `PersistEngine` fence on DAX. A type layout
/// this handle already knows returns without a lock. GC steps, recovery and
/// type-layout writes take exclusive maintenance (`with_shared_storage_lock`):
/// the operation lock, then a commit drain, then every arena.
///
/// Manual: M04 4.1 (Layers and key types), 4.4 (Backend selection).
#[derive(Debug)]
pub(super) struct DurableRegionLog<R> {
    /// The region this log writes. `pub(super)` for the open and recovery
    /// paths in this module and for `persist_region_set.rs`, which use its
    /// inherent methods and views directly.
    pub(super) region: R,
    /// The region's storage incarnation, read once under the operation lock
    /// when the log was bound. `ensure_storage_incarnation` compares it on
    /// every locked call and commit call. `gc_storage_incarnation` returns it
    /// without a lock.
    storage_incarnation: StorageIncarnation,
    /// The last cursor `stream_cursor` returned for each stream id. It is
    /// written before every append and commit-point call; nothing in this
    /// crate reads it back (each call asks the region again).
    streams: BTreeMap<u32, StreamCursor>,
    /// Start blocks of the data chunks appended to and not yet flushed.
    /// `flush_data` drains the set (one `flush_data_chunk` per chunk); when it
    /// fails it puts back the chunk that failed and every later one. Per
    /// handle, not shared with other handles of the backing.
    pending_data_chunks: BTreeSet<u32>,
    /// Log blocks appended to, or committed in, and not yet flushed.
    /// `flush_log` drains the set and, when it fails, puts back the block that
    /// failed and every later one. `flush_log_for` removes only its receipt's
    /// block; a retired image log block is removed too.
    pending_log_blocks: BTreeSet<u32>,
    /// Serializes durable image mutations across independent mappings and
    /// storage recreation. Allocation additionally refreshes shared metadata.
    /// It is the backing's operation lock, one per `StorageCoordinationKey`
    /// in the process (`shared_allocator_lock_for_storage`). Exclusive
    /// maintenance and publication leases take it; commits do not. Every
    /// constructor (`new_bound`) sets it to `Some`.
    shared_allocator_lock: Option<Arc<Mutex<()>>>,
    /// Position of the last committed GC-role entry appended through this
    /// handle (`append_gc_log_entry`), returned by `gc_last_commit_position`.
    /// `None` until this handle commits a GC entry.
    last_gc_commit: Option<GcCommittedPosition>,
    /// Layouts an `ensure_type_layout` of this handle returned for, under the
    /// operation lock, in this storage incarnation. The type-layout block is
    /// append-only: a layout is never removed or rewritten, and nothing but
    /// a fresh image moves the block (see `ensure_type_layout`).
    durable_type_layouts: BTreeMap<TypeLayoutId, PersistentTypeLayout>,
}

/// The production `DurableSink`: one stream's view of a `TxDurableLog`. A
/// commit's `StreamPublisher` uses it to append, flush, fence, set the commit
/// point and overwrite in-place homes.
///
/// **Selected by:** it is the only production `DurableSink`. It comes from
/// `TxDurableLog::bound_stream_sink`, which every production commit and
/// maintenance publication uses (`MaintenancePublication::stream_sink`), or
/// from `TxDurableLog::stream_sink` (unbound; only tests call it). Callers are
/// generic over `S: DurableSink`, so calls into the sink are static. The
/// backend calls behind it go through `Box<dyn TxDurableLogBackend>`.
///
/// **Compared with siblings:** the test sinks `RecordingDurability` and
/// `RetirementFailingDurability` record or fail calls and have no log. This
/// sink owns no storage. It checks the stream and txid against its binding and
/// routes each call to the leaf backend of the bound region
/// (`TxDurableLogPublication::publication_backend`).
///
/// **State:** the borrowed log, the stream id and an optional binding. Bound:
/// every routed call first revalidates the binding (`BoundPublication::validate`)
/// and goes to the leaf of the binding's selected region; data pointers and
/// receipts are stamped with that region. Unbound: calls go to the top-level
/// backend (for a region set, its selected region) and are not stamped.
///
/// **Hot path:** on the Zero commit path. Each routed call costs one binding
/// validation (an instance compare, plus one `gc_storage_incarnation` vtable
/// call per lease), one `publication_backend` vtable call and the call to the
/// backend member. `append_log_entry` also builds the entry and seals its CRC.
///
/// Manual: M02 2.3.2 (Steps and their contracts), M00 0.1.2 (Dispatch).
pub(crate) struct TxDurableLogSink<'a> {
    /// The log, borrowed exclusively while the sink lives.
    log: &'a mut TxDurableLog,
    /// The transaction stream every append goes to. `append_log_entry` and
    /// `validate_publication` refuse another stream.
    stream_id: u32,
    /// The bound publication (txid, leases, selected region), validated when
    /// the sink is created and again on every routed call. `None` for an
    /// unbound `stream_sink`.
    binding: Option<Arc<BoundPublication>>,
}

impl Default for TxDurableLog {
    fn default() -> Self {
        Self::with_backend(InMemoryTxDurableLog::default())
    }
}

fn append_gc_record_to_backend<B: TxDurableLogAppend + ?Sized>(
    storage: &mut B,
    stream_id: u32,
    txid: u32,
    epoch: u64,
    sequence: u64,
    payload: &[u8],
) -> Result<()> {
    DurableDataStream::ObjectPublication.file_backed_stream_id(stream_id)?;
    let record = RecoveredGcRecord {
        stream_id,
        txid,
        epoch,
        sequence,
        payload: payload.to_vec(),
    }
    .encode()?;
    let pointer =
        storage.append_data_record(stream_id, DurableDataStream::ObjectPublication, &record)?;
    storage.flush_data()?;
    storage.fence()?;
    let mut entry = TxLogEntry::new(
        epoch,
        txid,
        (txid << 1) | 1,
        pointer.data_block,
        pointer.data_offset,
    );
    entry.set_role(TxLogEntryRole::Gc);
    entry.set_data_block_generation(pointer.data_block_generation)?;
    entry.seal_crc32();
    storage.append_log_entry(stream_id, entry)?;
    storage.flush_log()?;
    storage.fence()
}

impl TxDurableLog {
    pub(crate) fn is_volatile(&self) -> bool {
        self.storage.publication_is_volatile()
    }

    /// Whether committed objects can be overwritten in their homes
    /// (Undo/Redo logging); otherwise they publish new versions.
    /// Whether any undo or redo image chunk is live; see
    /// `TransactionState::retire_committed_image_logs`.
    pub(crate) fn has_live_image_chunks(&self) -> bool {
        self.storage.has_live_image_chunks()
    }

    /// Redo: overwrite a committed object's home with its committed image and
    /// make it durable, outside any publication binding (the commit point is
    /// already durable; the write validates the record identity itself).
    pub(crate) fn overwrite_object_home(&mut self, write: &ObjectHomeWrite<'_>) -> Result<()> {
        self.storage.overwrite_object_home(write)
    }

    /// Retire a committed image-only transaction's log
    /// block. False when the block does not qualify or the backend cannot.
    pub(crate) fn retire_committed_image_log_block(
        &mut self,
        block: u32,
        stream: u32,
    ) -> Result<bool> {
        self.storage.retire_committed_image_log_block(block, stream)
    }

    /// Undo/Redo logging: repair in-place object homes from a recovery
    /// snapshot of this log, before anything reads object bodies.
    pub(crate) fn repair_object_homes(
        &mut self,
        recovered: &crate::runtime::vm::RecoveredRegion,
    ) -> Result<usize> {
        self.storage.repair_object_homes(recovered)
    }

    pub(crate) fn supports_in_place_object_homes(&self) -> bool {
        !self.storage.publication_is_volatile() && self.storage.supports_in_place_object_homes()
    }

    /// Identifies this backend instance across prepared/parked commits.
    pub(crate) fn publication_plan_identity(&self) -> u64 {
        self.publication_instance
    }

    pub(crate) fn append_gc_record(
        &mut self,
        stream_id: u32,
        txid: u32,
        epoch: u64,
        sequence: u64,
        payload: &[u8],
    ) -> Result<()> {
        append_gc_record_to_backend(
            self.storage.as_mut(),
            stream_id,
            txid,
            epoch,
            sequence,
            payload,
        )
    }

    pub(crate) fn recover_gc_records(&self) -> Result<Vec<RecoveredGcRecord>> {
        self.storage.recover_gc_records()
    }

    pub(crate) fn with_backend<B>(backend: B) -> Self
    where
        B: TxDurableLogBackend + 'static,
    {
        Self {
            storage: Box::new(backend),
            cleanup_identity: DurableLogCleanupIdentity::unique_instance(),
            publication_instance: publication_binding::next_instance(),
            publication_revision: AtomicU64::new(0),
            direct_user_reader: Mutex::new(None),
        }
    }

    pub(crate) fn stream_sink(&mut self, stream_id: u32) -> TxDurableLogSink<'_> {
        TxDurableLogSink {
            log: self,
            stream_id,
            binding: None,
        }
    }

    pub(crate) fn retire_committed_linear_undo_chunk(
        &mut self,
        chunk: LinearUndoChunkId,
    ) -> Result<()> {
        self.storage.retire_committed_linear_undo_chunk(chunk)
    }

    pub(crate) fn cleanup_identity(&self) -> &DurableLogCleanupIdentity {
        &self.cleanup_identity
    }

    #[cfg(test)]
    pub(crate) fn set_cleanup_identity_for_test(&mut self, identity: DurableLogCleanupIdentity) {
        self.cleanup_identity = identity;
    }

    // This returns recovered metadata and may carry a mapped source when the
    // backend supports one. Callers that need object record bytes must use a
    // mapped source from the returned region or `with_recovered_region_snapshot`.
    pub(crate) fn recover_region_snapshot(
        &self,
    ) -> Result<Option<crate::runtime::vm::RecoveredRegion>> {
        self.storage.recover_region_snapshot()
    }

    pub(crate) fn with_recovered_region_snapshot(
        &self,
        f: &mut dyn FnMut(
            &crate::runtime::vm::RecoveredRegion,
            Option<Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>>,
        ) -> Result<()>,
    ) -> Result<bool> {
        self.storage.with_recovered_region_snapshot(f)
    }

    pub(crate) fn object_data_chunk_start_for_block(&self, data_block: u32) -> Result<Option<u32>> {
        self.storage.object_data_chunk_start_for_block(data_block)
    }

    pub(crate) fn cloned_mapped_region_source(
        &self,
    ) -> Option<Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>> {
        self.storage.cloned_mapped_region_source()
    }

    pub(crate) fn retire_whole_dead_object_chunks(
        &mut self,
        reachable: &[PersistentRecoveredRecordLocation],
        unreachable: &[PersistentRecoveredRecordLocation],
    ) -> Result<Vec<u32>> {
        self.storage
            .retire_whole_dead_object_chunks(reachable, unreachable)
    }

    pub(crate) fn ensure_type_layout(&mut self, layout: &PersistentTypeLayout) -> Result<()> {
        self.storage.ensure_type_layout(layout)
    }

    pub(crate) fn has_type_layout(&self, id: TypeLayoutId) -> Result<bool> {
        self.storage.has_type_layout(id)
    }

    #[cfg(test)]
    pub(crate) fn log_entries_for_test(&self, stream_id: u32) -> Vec<TxLogEntry> {
        self.storage.log_entries_for_test(stream_id)
    }

    #[cfg(test)]
    pub(crate) fn live_log_blocks_for_test(&self) -> usize {
        self.storage.live_log_blocks_for_test()
    }

    #[cfg(test)]
    pub(crate) fn latest_planned_recovery_worker_counts_for_test(&self) -> Vec<usize> {
        self.storage
            .latest_planned_recovery_worker_counts_for_test()
    }

    #[cfg(test)]
    pub(crate) fn latest_multi_region_recovery_timing_for_test(
        &self,
    ) -> Option<MultiRegionRecoveryTimingForTest> {
        self.storage.latest_multi_region_recovery_timing_for_test()
    }

    #[cfg(test)]
    pub(crate) fn region_count_for_test(&self) -> usize {
        self.storage.region_count_for_test()
    }

    #[cfg(test)]
    pub(crate) fn log_entries_for_region_for_test(
        &self,
        region_index: usize,
        stream_id: u32,
    ) -> Vec<TxLogEntry> {
        self.storage
            .log_entries_for_region_for_test(region_index, stream_id)
    }

    #[cfg(test)]
    pub(crate) fn has_type_layout_for_region_for_test(
        &self,
        region_index: usize,
        id: TypeLayoutId,
    ) -> Result<bool> {
        self.storage
            .has_type_layout_for_region_for_test(region_index, id)
    }

    #[cfg(test)]
    pub(crate) fn data_chunk_stream_id_for_data_block_for_test(
        &self,
        data_block: u32,
    ) -> Result<u32> {
        self.storage
            .data_chunk_stream_id_for_data_block_for_test(data_block)
    }

    pub(crate) fn create_file_backed(path: &Path, num_blocks: u32) -> Result<Self> {
        Self::create_file_backed_with_shared_allocator_lock(path, num_blocks, None)
    }

    pub(crate) fn create_file_backed_with_allocator_lock(
        path: &Path,
        num_blocks: u32,
        shared_allocator_lock: Arc<Mutex<()>>,
    ) -> Result<Self> {
        Self::create_file_backed_with_shared_allocator_lock(
            path,
            num_blocks,
            Some(shared_allocator_lock),
        )
    }

    fn create_file_backed_with_shared_allocator_lock(
        path: &Path,
        num_blocks: u32,
        shared_allocator_lock: Option<Arc<Mutex<()>>>,
    ) -> Result<Self> {
        let backend = create_bound_file_backed_region(path, shared_allocator_lock, || {
            FileBackedMemoryBlockRegion::create_for_test(path, num_blocks)
        })?;
        Ok(Self::from_file_backed_backend(backend))
    }

    pub(crate) fn create_persistent_for_execution(
        backend_kind: super::storage::PersistentStorageBackend,
        path: &Path,
        num_blocks: u32,
        preferred: Option<Arc<Mutex<()>>>,
        owner: Arc<StorageExecutionOwner>,
    ) -> Result<Self> {
        use super::storage::PersistentStorageBackend as Kind;
        backend_kind.validate_available()?;
        if backend_kind == Kind::FileBacked {
            return Self::create_file_backed_for_execution(path, num_blocks, preferred, owner);
        }
        let backend = create_bound_file_backed_region(path, preferred, || {
            DaxPmemBlockRegion::create_persistent_log_for_execution(
                path.to_path_buf(),
                num_blocks as usize,
                owner,
                backend_kind,
            )
        })?;
        Ok(Self::from_native_pmem_backend(backend, backend_kind))
    }

    fn from_native_pmem_backend(
        backend: DurableRegionLog<DaxPmemBlockRegion>,
        kind: super::storage::PersistentStorageBackend,
    ) -> Self {
        let incarnation = backend.storage_incarnation;
        let identity = match kind {
            super::storage::PersistentStorageBackend::CxlPmem => DurableLogCleanupBackend::CxlPmem,
            super::storage::PersistentStorageBackend::OptanePmem => {
                DurableLogCleanupBackend::DaxPmem
            }
            super::storage::PersistentStorageBackend::FileBacked => {
                unreachable!("native PMEM backend")
            }
        };
        let mut log = Self::with_backend(backend);
        log.cleanup_identity = DurableLogCleanupIdentity::reopenable_path(identity, incarnation);
        log
    }

    fn open_bound_native_pmem(
        kind: super::storage::PersistentStorageBackend,
        path: &Path,
        preferred: Option<Arc<Mutex<()>>>,
        owner: Arc<StorageExecutionOwner>,
    ) -> Result<DurableRegionLog<DaxPmemBlockRegion>> {
        kind.validate_available()?;
        for _ in 0..STORAGE_BIND_RETRY_LIMIT {
            let key =
                crate::runtime::vm::block_region::file_backed_region_storage_coordination_key(
                    path,
                )?;
            let lock = shared_allocator_lock_for_storage(key.clone(), preferred.clone())?;
            let guard = lock
                .lock()
                .map_err(|_| crate::format_err!("shared PMEM operation lock poisoned"))?;
            if crate::runtime::vm::block_region::file_backed_region_storage_coordination_key(path)?
                != key
            {
                continue;
            }
            // Recovery may repair allocation metadata: acquire the shared
            // operation lock BEFORE opening/refreshing this native region.
            let region = DaxPmemBlockRegion::open_persistent_log_for_execution(
                path.to_path_buf(),
                owner.clone(),
                kind,
            )?;
            if region.storage_coordination_key()? != key {
                continue;
            }
            let incarnation = region.storage_incarnation()?;
            drop(guard);
            return Ok(DurableRegionLog::new_bound(region, incarnation, lock));
        }
        bail!("PMEM storage identity changed repeatedly during open")
    }

    /// Open a shared runtime's log for a further participant (a Store or
    /// worker attaching to the runtime). Its writer authority is joined: other
    /// participants may commit throughout, and the open neither fails nor waits
    /// for them. An open that finds no authority held restores it cold.
    pub(crate) fn open_persistent_for_execution(
        kind: super::storage::PersistentStorageBackend,
        path: &Path,
        preferred: Option<Arc<Mutex<()>>>,
        owner: Arc<StorageExecutionOwner>,
    ) -> Result<Self> {
        if kind == super::storage::PersistentStorageBackend::FileBacked {
            let backend =
                open_bound_file_backed_region_with_execution_owner(path, preferred, Some(owner))?;
            let mut log = Self::from_file_backed_backend(backend);
            log.join_control_writer_authority()?;
            return Ok(log);
        }
        let backend = Self::open_bound_native_pmem(kind, path, preferred, owner)?;
        let mut log = Self::from_native_pmem_backend(backend, kind);
        log.join_control_writer_authority()?;
        Ok(log)
    }

    pub(crate) fn open_persistent_transition_for_runtime<T>(
        kind: super::storage::PersistentStorageBackend,
        path: &Path,
        lock: Arc<Mutex<()>>,
        runtime: &super::TransactionRegionRuntime,
        transition: impl FnOnce(
            Self,
            &crate::runtime::vm::RecoveredRegion,
            Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
            u32,
            GcPageReader,
        ) -> Result<T>,
    ) -> Result<T> {
        if kind == super::storage::PersistentStorageBackend::FileBacked {
            return Self::open_file_backed_transition_for_runtime(path, lock, runtime, transition);
        }
        let mut backend = Self::open_bound_native_pmem(
            kind,
            path,
            Some(lock),
            runtime.storage_execution_owner()?,
        )?;
        let reader = GcPageReader::from_region_view(&backend.region.view())?;
        crate::runtime::vm::block_region::restore_control_cohort(
            &reader,
            vec![ControlRegionWriter::Dax(&mut backend.region)],
        )?;
        publication_binding::bootstrap_region_metadata(
            runtime,
            backend.publication_bootstrap_regions()?,
            GcPageReader::from_region_view(&backend.region.view())?,
        )?;
        let operation = backend
            .shared_allocator_lock
            .clone()
            .context("PMEM log lacks operation lock")?;
        let _guard = operation
            .lock()
            .map_err(|_| crate::format_err!("shared PMEM operation lock poisoned"))?;
        backend.ensure_storage_incarnation()?;
        backend.region.refresh_from_image()?;
        let recovered =
            crate::runtime::vm::block_region::recover_dax_pmem_region_snapshot(&backend.region)?;
        // As on the file-backed path: in-place object homes are repaired
        // before the transition reads any object body.
        repair_object_homes(&mut backend.region, &recovered)?;
        if backend.region.has_live_image_chunks() {
            runtime.note_leftover_image_chunks();
        }
        let source = backend
            .region
            .view()
            .mapped_region_source()
            .context("PMEM log lacks mapped source")?;
        let blocks = backend.mapped_block_len()?;
        let reader = GcPageReader::from_region_view(&backend.region.view())?;
        let log = Self::from_native_pmem_backend(backend, kind);
        transition(log, &recovered, source, blocks, reader)
    }

    pub(crate) fn create_file_backed_for_execution(
        path: &Path,
        num_blocks: u32,
        preferred: Option<Arc<Mutex<()>>>,
        owner: Arc<StorageExecutionOwner>,
    ) -> Result<Self> {
        let region = FileBackedMemoryBlockRegion::create_for_execution_owner(
            path,
            num_blocks,
            owner.clone(),
        )?;
        let backend = bind_region_allocator_lock(region, preferred)?;
        owner.claim(vec![
            backend
                .region
                .view()
                .mapped_region_source()
                .context("created execution log lacks mapped storage")?
                .backing_lifetime_pin()?,
        ])?;
        Ok(Self::from_file_backed_backend(backend))
    }

    pub(crate) fn open_file_backed(path: &Path) -> Result<Self> {
        Self::open_file_backed_with_shared_allocator_lock(path, None)
    }

    pub(crate) fn open_file_backed_for_execution(
        path: &Path,
        owner: Arc<StorageExecutionOwner>,
    ) -> Result<Self> {
        let backend = open_bound_file_backed_region_with_execution_owner(path, None, Some(owner))?;
        let mut log = Self::from_file_backed_backend(backend);
        log.restore_control_writer_authority()?;
        Ok(log)
    }

    pub(crate) fn open_file_backed_with_allocator_lock_for_execution(
        path: &Path,
        lock: Arc<Mutex<()>>,
        owner: Arc<StorageExecutionOwner>,
    ) -> Result<Self> {
        let backend =
            open_bound_file_backed_region_with_execution_owner(path, Some(lock), Some(owner))?;
        let mut log = Self::from_file_backed_backend(backend);
        log.restore_control_writer_authority()?;
        Ok(log)
    }

    pub(crate) fn open_file_backed_with_allocator_lock(
        path: &Path,
        shared_allocator_lock: Arc<Mutex<()>>,
    ) -> Result<Self> {
        Self::open_file_backed_with_shared_allocator_lock(path, Some(shared_allocator_lock))
    }

    pub(crate) fn open_file_backed_with_allocator_lock_during_transition<T>(
        path: &Path,
        shared_allocator_lock: Arc<Mutex<()>>,
        owner: Arc<StorageExecutionOwner>,
        transition: impl FnOnce(
            Self,
            &crate::runtime::vm::RecoveredRegion,
            Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
            u32,
            GcPageReader,
        ) -> Result<T>,
    ) -> Result<T> {
        Self::open_file_backed_transition_inner(
            path,
            shared_allocator_lock,
            owner,
            None,
            transition,
        )
    }

    pub(crate) fn open_file_backed_transition_for_runtime<T>(
        path: &Path,
        lock: Arc<Mutex<()>>,
        runtime: &crate::runtime::transaction::TransactionRegionRuntime,
        transition: impl FnOnce(
            Self,
            &crate::runtime::vm::RecoveredRegion,
            Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
            u32,
            GcPageReader,
        ) -> Result<T>,
    ) -> Result<T> {
        Self::open_file_backed_transition_inner(
            path,
            lock,
            runtime.storage_execution_owner()?,
            Some(runtime),
            transition,
        )
    }

    fn open_file_backed_transition_inner<T>(
        path: &Path,
        shared_allocator_lock: Arc<Mutex<()>>,
        owner: Arc<StorageExecutionOwner>,
        runtime: Option<&crate::runtime::transaction::TransactionRegionRuntime>,
        transition: impl FnOnce(
            Self,
            &crate::runtime::vm::RecoveredRegion,
            Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
            u32,
            GcPageReader,
        ) -> Result<T>,
    ) -> Result<T> {
        let mut backend = open_bound_file_backed_region_with_execution_owner(
            path,
            Some(shared_allocator_lock),
            Some(owner),
        )?;
        let reader = GcPageReader::from_region_view(&backend.region.view())?;
        crate::runtime::vm::block_region::restore_control_cohort(
            &reader,
            vec![ControlRegionWriter::File(&mut backend.region)],
        )?;
        if let Some(runtime) = runtime {
            publication_binding::bootstrap_region_metadata(
                runtime,
                backend.publication_bootstrap_regions()?,
                GcPageReader::from_region_view(&backend.region.view())?,
            )?;
        }
        let operation_lock = backend
            .shared_allocator_lock
            .clone()
            .context("file-backed durable log has no shared operation lock")?;
        let _guard = operation_lock
            .lock()
            .map_err(|_| crate::format_err!("shared durable log operation lock poisoned"))?;
        backend.ensure_storage_incarnation()?;
        backend.region.refresh_from_image()?;
        let recovered =
            crate::runtime::vm::block_region::recover_file_backed_region_snapshot(&backend.region)?;
        // In-place object homes are repaired before the transition reads any
        // object body (Undo/Redo logging; a no-op otherwise).
        repair_object_homes(&mut backend.region, &recovered)?;
        // Every image chunk still live right after reopen is a leftover of an
        // interrupted or failed retirement; log retirement waits for it (see
        // `TransactionState::retire_committed_image_logs`). The operation
        // lock is held here, so ask the region directly.
        if let Some(runtime) = runtime
            && backend.region.has_live_image_chunks()
        {
            runtime.note_leftover_image_chunks();
        }
        let mapped_source = backend
            .region
            .view()
            .mapped_region_source()
            .context("recovered file-backed region does not expose a mapped region source")?;
        let mapped_blocks = backend.mapped_block_len()?;
        let reader = GcPageReader::from_region_view(&backend.region.view())?;
        let log = Self::from_file_backed_backend(backend);
        transition(log, &recovered, mapped_source, mapped_blocks, reader)
    }

    fn open_file_backed_with_shared_allocator_lock(
        path: &Path,
        shared_allocator_lock: Option<Arc<Mutex<()>>>,
    ) -> Result<Self> {
        let backend = open_bound_file_backed_region(path, shared_allocator_lock)?;
        let mut log = Self::from_file_backed_backend(backend);
        log.restore_control_writer_authority()?;
        Ok(log)
    }

    fn from_file_backed_region(
        region: FileBackedMemoryBlockRegion,
        shared_allocator_lock: Option<Arc<Mutex<()>>>,
    ) -> Result<Self> {
        let backend = bind_region_allocator_lock(region, shared_allocator_lock)?;
        Ok(Self::from_file_backed_backend(backend))
    }

    fn from_file_backed_backend(backend: DurableRegionLog<FileBackedMemoryBlockRegion>) -> Self {
        let storage_incarnation = backend.storage_incarnation;
        let mut log = Self::with_backend(backend);
        log.cleanup_identity = DurableLogCleanupIdentity::shared_file_backed(storage_incarnation);
        log
    }

    #[cfg(test)]
    pub(crate) fn recover_file_backed_for_test(
        path: &Path,
    ) -> Result<crate::runtime::vm::block_region::TransactionPersistenceRecoveredRegion> {
        crate::runtime::vm::block_region::reopen_and_inspect_file_backed_publications_for_test(path)
    }

    #[cfg(test)]
    pub(crate) fn create_dax_pmem_research_for_test(payload_blocks: usize) -> Result<Self> {
        let region = DaxPmemBlockRegion::new_for_test(payload_blocks)?;
        Ok(Self::with_backend(DurableRegionLog::new(region, None)?))
    }

    #[cfg(test)]
    pub(crate) fn create_dax_pmem_fsdax_for_test(
        path: &Path,
        payload_blocks: usize,
    ) -> Result<Self> {
        let backend = create_bound_file_backed_region(path, None, || {
            DaxPmemBlockRegion::create_fsdax_path(path.to_path_buf(), payload_blocks)
        })?;
        let storage_incarnation = backend.storage_incarnation;
        let mut log = Self::with_backend(backend);
        log.cleanup_identity = DurableLogCleanupIdentity::reopenable_path(
            DurableLogCleanupBackend::DaxPmem,
            storage_incarnation,
        );
        Ok(log)
    }

    #[cfg(test)]
    pub(crate) fn open_dax_pmem_fsdax_for_test(path: &Path, payload_blocks: usize) -> Result<Self> {
        let region = DaxPmemBlockRegion::open_fsdax_path(path.to_path_buf(), payload_blocks)?;
        let backend = bind_region_allocator_lock(region, None)?;
        let storage_incarnation = backend.storage_incarnation;
        let mut log = Self::with_backend(backend);
        log.cleanup_identity = DurableLogCleanupIdentity::reopenable_path(
            DurableLogCleanupBackend::DaxPmem,
            storage_incarnation,
        );
        log.restore_control_writer_authority()?;
        Ok(log)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn create_dax_pmem_fsdax_regions_for_test(
        regions: Vec<TMemoryRegionConfig>,
    ) -> Result<Self> {
        let backend = MultiRegionDurableLogBackend::create_fsdax_regions_for_test(regions)?;
        let cleanup_identity = DurableLogCleanupIdentity::reopenable_regions(
            DurableLogCleanupBackend::DaxPmemRegions,
            backend.storage_incarnations()?,
        );
        let mut log = Self::with_backend(backend);
        log.cleanup_identity = cleanup_identity;
        Ok(log)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn open_dax_pmem_fsdax_regions_for_test(
        regions: Vec<TMemoryRegionConfig>,
    ) -> Result<Self> {
        let backend = MultiRegionDurableLogBackend::open_fsdax_regions_for_test(regions)?;
        let cleanup_identity = DurableLogCleanupIdentity::reopenable_regions(
            DurableLogCleanupBackend::DaxPmemRegions,
            backend.storage_incarnations()?,
        );
        let mut log = Self::with_backend(backend);
        log.cleanup_identity = cleanup_identity;
        log.restore_control_writer_authority()?;
        Ok(log)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn create_file_backed_regions_for_test(
        regions: Vec<TMemoryRegionConfig>,
    ) -> Result<Self> {
        let backend = MultiRegionDurableLogBackend::create_file_backed_regions_for_test(regions)?;
        let cleanup_identity = DurableLogCleanupIdentity::reopenable_regions(
            DurableLogCleanupBackend::FileBackedRegions,
            backend.storage_incarnations()?,
        );
        let mut log = Self::with_backend(backend);
        log.cleanup_identity = cleanup_identity;
        Ok(log)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn open_file_backed_regions_for_test(
        regions: Vec<TMemoryRegionConfig>,
    ) -> Result<Self> {
        let backend = MultiRegionDurableLogBackend::open_file_backed_regions_for_test(regions)?;
        let cleanup_identity = DurableLogCleanupIdentity::reopenable_regions(
            DurableLogCleanupBackend::FileBackedRegions,
            backend.storage_incarnations()?,
        );
        let mut log = Self::with_backend(backend);
        log.cleanup_identity = cleanup_identity;
        log.restore_control_writer_authority()?;
        Ok(log)
    }

    #[cfg(test)]
    pub(crate) fn recording_backend_for_test() -> (Self, Arc<Mutex<Vec<RecordingBackendEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        (
            Self::with_backend(RecordingTxDurableLogBackend::new(events.clone())),
            events,
        )
    }

    #[cfg(test)]
    pub(crate) fn recording_backend_with_retire_failure_for_test()
    -> (Self, Arc<Mutex<Vec<RecordingBackendEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        (
            Self::with_backend(RecordingTxDurableLogBackend::new_with_retire_failure(
                events.clone(),
            )),
            events,
        )
    }

    #[cfg(test)]
    pub(crate) fn recording_backend_with_retire_failures_for_test(
        failures_remaining: u32,
    ) -> (Self, Arc<Mutex<Vec<RecordingBackendEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        (
            Self::with_backend(RecordingTxDurableLogBackend::new_with_retire_failures(
                events.clone(),
                failures_remaining,
            )),
            events,
        )
    }

    #[cfg(test)]
    pub(crate) fn recording_backend_with_flush_log_failure_for_test()
    -> (Self, Arc<Mutex<Vec<RecordingBackendEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        (
            Self::with_backend(RecordingTxDurableLogBackend::new_with_flush_log_failure(
                events.clone(),
            )),
            events,
        )
    }
}

fn validate_gc_transaction_boundary(entry: TxLogEntry, previous: Option<TxLogEntry>) -> Result<()> {
    if entry.role()? != TxLogEntryRole::Gc || entry.tx_meta & 1 == 0 {
        return Ok(());
    }
    if let Some(previous) = previous {
        ensure!(
            previous.validate_crc32(),
            "corrupt preceding GC transaction boundary"
        );
        ensure!(
            previous.tx_meta & 1 != 0 || previous.tx_meta >> 1 != entry.tx_meta >> 1,
            "GC transaction id collides with an incomplete transaction"
        );
    }
    Ok(())
}

impl TxDurableLogFlushOrdering for InMemoryTxDurableLog {}

impl TxDurableLogObjectHomes for InMemoryTxDurableLog {}

impl TxDurableLogDirectRecords for InMemoryTxDurableLog {}

impl TxDurableLogControl for InMemoryTxDurableLog {}

impl TxDurableLogPublication for InMemoryTxDurableLog {
    fn publication_is_volatile(&self) -> bool {
        true
    }
    fn prepare_publication_regions(&self) -> Result<publication_binding::PreparedRegions> {
        Ok(publication_binding::PreparedRegions::volatile())
    }
    fn publication_backend(&mut self, region: u32) -> Result<&mut dyn TxDurableLogBackend> {
        ensure!(region == 0, "volatile publication region is missing");
        Ok(self)
    }
}

impl TxDurableLogAppend for InMemoryTxDurableLog {
    /// Ignores `data_stream`: every data stream of the transaction stream
    /// shares one vector. The pointer gives the record's index as both chunk
    /// start and data block, with offset 0, generation 0 and region 0.
    fn append_data_record(
        &mut self,
        transaction_stream_id: u32,
        _data_stream: DurableDataStream,
        record: &[u8],
    ) -> Result<DurableDataRecordPointer> {
        let state = self.streams.entry(transaction_stream_id).or_default();
        state.data_records.push(record.to_vec());
        let data_block = state.next_data_block;
        state.next_data_block = state
            .next_data_block
            .checked_add(1)
            .context("transaction durable data block overflow")?;
        Ok(DurableDataRecordPointer {
            chunk_start_block: data_block,
            data_block,
            data_offset: 0,
            data_block_generation: 0,
            durable_region_index: 0,
        })
    }

    /// Checks a committed GC entry's transaction boundary against the
    /// stream's last entry (`validate_gc_transaction_boundary`, as the native
    /// GC path does), then issues a volatile receipt and pushes the entry.
    fn append_log_entry(
        &mut self,
        transaction_stream_id: u32,
        entry: TxLogEntry,
    ) -> Result<LogAppendReceipt> {
        let state = self.streams.entry(transaction_stream_id).or_default();
        validate_gc_transaction_boundary(entry, state.log_entries.last().copied())?;
        let receipt = self.append_issuer.appended(transaction_stream_id, entry)?;
        state.log_entries.push(entry);
        Ok(receipt)
    }

    /// Accepts only a marker for the stream's latest receipt
    /// (`VolatileAppendIssuer::validate`), checks it against the receipt's preimage
    /// and the last entry's fields, then sets bit 0 of that entry's `tx_meta`.
    fn mark_last_log_entry_committed(
        &mut self,
        transaction_stream_id: u32,
        marker: PendingCommitLogEntry,
    ) -> Result<()> {
        self.append_issuer.validate(transaction_stream_id, marker)?;
        let state = self
            .streams
            .get_mut(&transaction_stream_id)
            .with_context(|| format!("transaction stream {transaction_stream_id} has no log"))?;
        let entry = state
            .log_entries
            .last_mut()
            .context("transaction commit LP requires a log entry")?;
        marker.receipt.validate_preimage(*entry)?;
        ensure!(
            entry.logical_id == marker.logical_id
                && entry.version == marker.version
                && entry.data_block == marker.data_block
                && entry.data_offset == marker.data_offset
                && entry.data_block_generation() == marker.data_block_generation
                && entry.role()? == marker.role,
            "transactional commit LP marker does not match the last log entry"
        );
        entry.tx_meta |= 1;
        Ok(())
    }

    fn flush_data(&mut self) -> Result<()> {
        Ok(())
    }

    fn flush_log(&mut self) -> Result<()> {
        Ok(())
    }

    fn fence(&mut self) -> Result<()> {
        Ok(())
    }
}

impl TxDurableLogTypeLayouts for InMemoryTxDurableLog {
    /// Registers the layout in memory (nothing is durable). A layout already
    /// held is accepted again; a conflicting one for a known id is refused.
    fn ensure_type_layout(&mut self, layout: &PersistentTypeLayout) -> Result<()> {
        self.type_layouts.insert(layout.clone())
    }

    fn has_type_layout(&self, id: TypeLayoutId) -> Result<bool> {
        Ok(self.type_layouts.contains(id))
    }
}

impl TxDurableLogRecovery for InMemoryTxDurableLog {}

impl TxDurableLogGcStream for InMemoryTxDurableLog {
    /// The stream's last entry, whatever its role or commit bit, as entry index
    /// in block 0 (generation 0, sequence 0, region 0); `Err` for a missing or
    /// empty stream. It does not track the last committed GC entry as
    /// `DurableRegionLog<R>` does: its callers ask right after a GC commit.
    fn gc_last_commit_position(&self, stream: u32) -> Result<GcCommittedPosition> {
        let entries = &self
            .streams
            .get(&stream)
            .context("missing GC log stream")?
            .log_entries;
        let index = entries
            .len()
            .checked_sub(1)
            .context("empty GC log stream")?;
        Ok(GcCommittedPosition {
            incarnation_high: self.incarnation.high,
            incarnation_low: self.incarnation.low,
            region: 0,
            stream,
            log_block: 0,
            log_generation: 0,
            block_sequence: 0,
            entry: u32::try_from(index)?,
        })
    }
    /// Decodes its own streams, with no snapshot: entries are grouped by txid,
    /// and each committed transaction's GC-role entries name their data record by
    /// index (`data_block`). A duplicate (epoch, sequence) pair is refused.
    fn recover_gc_records(&self) -> Result<Vec<RecoveredGcRecord>> {
        let mut records = Vec::new();
        let mut identities = BTreeSet::new();
        for (&stream_id, stream) in &self.streams {
            let mut pending = Vec::<TxLogEntry>::new();
            for &entry in &stream.log_entries {
                ensure!(entry.validate_crc32(), "corrupt transaction log entry");
                if pending
                    .last()
                    .is_some_and(|last| last.tx_meta >> 1 != entry.tx_meta >> 1)
                {
                    pending.clear();
                }
                pending.push(entry);
                if entry.tx_meta & 1 == 0 {
                    continue;
                }
                for committed in pending.drain(..) {
                    if committed.role()? != TxLogEntryRole::Gc {
                        continue;
                    }
                    ensure!(
                        committed.data_offset == 0 && committed.data_block_generation() == 0,
                        "GC data location mismatch"
                    );
                    let bytes = stream
                        .data_records
                        .get(usize::try_from(committed.data_block)?)
                        .context("missing GC data record")?;
                    let record = RecoveredGcRecord::decode_record(bytes, stream_id, committed)?;
                    ensure!(
                        identities.insert((record.epoch, record.sequence)),
                        "duplicate committed GC record"
                    );
                    records.push(record);
                }
            }
        }
        Ok(records)
    }
}

impl TxDurableLogGcPages for InMemoryTxDurableLog {
    /// Looks the entry up by index in `PAGED_GC_STREAM` and checks region 0, the
    /// stream, CRC, commit bit, GC role and the reference's epoch, txid, block and
    /// offset, then reads the referenced bytes.
    fn verify_gc_manifest_candidate(&self, candidate: GcManifestCandidate) -> Result<()> {
        let entry = self
            .streams
            .get(&PAGED_GC_STREAM)
            .and_then(|stream| stream.log_entries.get(candidate.position.entry as usize))
            .context("GC manifest commit no longer exists")?;
        ensure!(
            candidate.position.region == 0
                && candidate.position.stream == PAGED_GC_STREAM
                && entry.validate_crc32()
                && entry.tx_meta & 1 != 0
                && entry.role()? == TxLogEntryRole::Gc
                && entry.logical_id == candidate.reference.epoch
                && entry.version == candidate.reference.txid
                && entry.data_block == candidate.reference.block
                && entry.data_offset == candidate.reference.offset,
            "GC manifest commit identity mismatch"
        );
        self.read_gc_record_bytes(candidate.reference).map(|_| ())
    }
    fn gc_storage_incarnation(&self, region: u32) -> Result<StorageIncarnation> {
        ensure!(region == 0, "in-memory GC region is out of bounds");
        Ok(self.incarnation)
    }

    /// Accepts only region 0, this log's incarnation, generation 0, offset 0 and
    /// `chunk == block`, then returns a copy of data record `block` of the
    /// reference's stream after a length check.
    fn read_gc_record_bytes(&self, reference: GcPageRef) -> Result<Vec<u8>> {
        reference.validate()?;
        ensure!(
            reference.region == 0
                && reference.incarnation_high == self.incarnation.high
                && reference.incarnation_low == self.incarnation.low
                && reference.generation == 0
                && reference.offset == 0
                && reference.chunk == reference.block,
            "in-memory GC page storage identity mismatch"
        );
        let bytes = self
            .streams
            .get(&reference.stream)
            .and_then(|stream| stream.data_records.get(reference.block as usize))
            .context("missing addressed in-memory GC page")?;
        ensure!(
            bytes.len() == reference.len as usize,
            "in-memory GC page length mismatch"
        );
        Ok(bytes.clone())
    }

    /// Scans only `PAGED_GC_STREAM`, one work unit per entry, from
    /// `cursor.entry`. An entry that is not a committed GC entry is an error, not
    /// skipped. A missing stream finishes the scan at once.
    fn scan_gc_manifests_step(
        &self,
        cursor: &mut GcManifestScanCursor,
        work: usize,
    ) -> Result<GcManifestScan> {
        let mut result = GcManifestScan::default();
        let Some(stream) = self.streams.get(&PAGED_GC_STREAM) else {
            cursor.done = true;
            result.done = true;
            return Ok(result);
        };
        while !cursor.done && result.work < work {
            let Some(&entry) = stream.log_entries.get(cursor.entry as usize) else {
                cursor.done = true;
                break;
            };
            let index = cursor.entry;
            cursor.entry = cursor
                .entry
                .checked_add(1)
                .context("GC scan entry overflow")?;
            result.work += 1;
            ensure!(
                entry.validate_crc32()
                    && entry.role()? == TxLogEntryRole::Gc
                    && entry.tx_meta & 1 != 0,
                "invalid in-memory paged GC commit"
            );
            let bytes = stream
                .data_records
                .get(entry.data_block as usize)
                .context("missing GC manifest data")?;
            let reference = gc_pages::in_memory_manifest_ref(self.incarnation, entry, bytes)?;
            result.candidates.push(GcManifestCandidate {
                reference,
                position: GcCommittedPosition {
                    incarnation_high: self.incarnation.high,
                    incarnation_low: self.incarnation.low,
                    region: 0,
                    stream: PAGED_GC_STREAM,
                    log_block: 0,
                    log_generation: 0,
                    block_sequence: 0,
                    entry: index,
                },
            });
        }
        result.done = cursor.done;
        Ok(result)
    }
}

impl TxDurableLogGcCopy for InMemoryTxDurableLog {}

impl TxDurableLogGcRetirement for InMemoryTxDurableLog {}

#[cfg(test)]
impl TxDurableLogTestHooks for InMemoryTxDurableLog {
    fn log_entries_for_test(&self, stream_id: u32) -> Vec<TxLogEntry> {
        self.streams
            .get(&stream_id)
            .map(|stream| stream.log_entries.clone())
            .unwrap_or_default()
    }

    fn data_chunk_stream_id_for_data_block_for_test(&self, _data_block: u32) -> Result<u32> {
        bail!("in-memory transaction log has no file-backed data chunk headers")
    }
}

/// One in-place home write: the home's data record offset, the identity its
/// header must still have, and the new object record bytes.
pub(crate) struct ObjectHomeWrite<'a> {
    pub(crate) data_record_offset: u64,
    pub(crate) logical_id: u64,
    pub(crate) home_version: u32,
    pub(crate) record: &'a [u8],
}

/// Validate that `write` targets a live committed object record with the same
/// identity, length and object header, then overwrite only that record, flush
/// it and fence. Nothing else in the region is touched.
fn overwrite_object_home_in_region<R>(region: &mut R, write: &ObjectHomeWrite<'_>) -> Result<()>
where
    R: crate::runtime::vm::block_region::BlockRegionBackend,
{
    use crate::runtime::vm::block_region::{
        GcBlockKind as BlockKind, GcDataRecordHeader as TxDataRecordHeader,
        GcDataRecordRole as TxDataRecordRole,
    };
    use super::object_heap::TxObjectHeader;
    let header_offset =
        usize::try_from(write.data_record_offset).context("object home offset overflow")?;
    let header_len = size_of::<TxDataRecordHeader>();
    let header = TxDataRecordHeader::from_bytes(region.read(header_offset, header_len)?)?;
    ensure!(
        header.logical_id == write.logical_id
            && header.version == write.home_version
            && header.role()? == TxDataRecordRole::TObjectPub
            && usize::try_from(header.payload_len)? == write.record.len(),
        "object home record identity changed"
    );
    let block = u32::try_from(header_offset / region.block_size())
        .context("object home block index overflow")?;
    let meta = BlockRegionBackendView::new(&*region).block_meta(block)?;
    ensure!(
        meta.is_active_or_sealed()? && meta.kind()? == BlockKind::ObjectData,
        "object home is not inside a live object data chunk"
    );
    let record_offset = header_offset
        .checked_add(header_len)
        .context("object home record offset overflow")?;
    let object_header_len = size_of::<TxObjectHeader>();
    ensure!(
        write.record.len() >= object_header_len
            && region.read(record_offset, object_header_len)? == write.record[..object_header_len],
        "in-place object update must keep the object record header"
    );
    <super::SelectedAddressing as super::addressing::HomeAddressing>::validate_home_frame(
        &mut |offset, len| region.read(offset, len),
        header_offset,
        write.record.len(),
    )?;
    region.write(record_offset, write.record)?;
    region.flush(record_offset, write.record.len())?;
    region.fence()
}

/// Offsets (`HomeAddressing::validate_home_frame`): the record at
/// `header_offset`, whose object frame is `record_len` bytes, is a home under
/// design D1, a singleton version chain. Its object header carries the chain
/// flag, its offset version metadata names no predecessor, and its forward
/// cell is null. In-place writes cover only the object frame, so the metadata
/// and the cell checked here are the bytes no home write ever touches.
pub(crate) fn validate_direct_home_frame(
    read: &mut dyn FnMut(usize, usize) -> Result<Vec<u8>>,
    header_offset: usize,
    record_len: usize,
) -> Result<()> {
    use super::object_heap::TxObjectHeader;
    use crate::runtime::vm::block_region::GcDataRecordHeader as TxDataRecordHeader;
    let outer_len = size_of::<TxDataRecordHeader>();
    let outer = TxDataRecordHeader::from_bytes(&read(header_offset, outer_len)?)?;
    ensure!(
        usize::try_from(outer.payload_len)? == record_len,
        "offset home frame length differs from the home write"
    );
    let record_offset = header_offset
        .checked_add(outer_len)
        .context("offset home record offset overflow")?;
    let inner = TxObjectHeader::read_from_prefix(&read(record_offset, size_of::<TxObjectHeader>())?)?;
    ensure!(
        inner.flags & direct_chain_format::CHAIN_RECORD_FLAG != 0,
        "an offset home must be a version-chain record"
    );
    let aux_base = record_offset
        .checked_add(record_len)
        .context("offset home metadata offset overflow")?;
    let aux = read(aux_base, direct_chain_format::AUX_IMMUTABLE_BYTES)?;
    let metadata = direct_chain_format::metadata_from_aux(outer, &aux)?;
    ensure!(
        metadata.predecessor == 0,
        "an offset home must be its object's only record (it has a predecessor)"
    );
    let cell = direct_chain_format::forward_cell_offset(aux_base)?;
    ensure!(
        read(cell, 8)? == [0u8; 8],
        "an offset home must be its object's only record (it has a successor)"
    );
    Ok(())
}

/// Undo/Redo logging: write every object home repair recovery found, before
/// anything reads object bodies. Each repair targets the object's selected
/// committed record (its home), with the same validation a commit uses.
pub(crate) fn repair_object_homes<R>(
    region: &mut R,
    recovered: &crate::runtime::vm::RecoveredRegion,
) -> Result<usize>
where
    R: crate::runtime::vm::block_region::BlockRegionBackend,
{
    let repairs = recovered.object_home_repairs(&BlockRegionBackendView::new(&*region))?;
    if repairs.is_empty() {
        return Ok(0);
    }
    let ids = repairs.iter().map(|r| r.object_id).collect::<Vec<_>>();
    let homes = recovered
        .object_metadata
        .materialize_selected_records(&ids)?
        .into_iter()
        .map(|home| (home.object_id, home))
        .collect::<BTreeMap<_, _>>();
    let mut applied = 0;
    for repair in &repairs {
        let home = homes
            .get(&repair.object_id)
            .context("object image has no committed home")?;
        // An image records the full object record it was taken from, whose
        // header version in-place updates never change. If the selected home
        // is a newer record (a compaction copy), the image is superseded: no
        // collection runs while its transaction is in flight, so recovery had
        // already applied it before that copy was taken from the repaired home.
        let image_version = super::object_heap::TxObjectHeader::read_from_prefix(&repair.record)
            .context("object image has no object header")?
            .version;
        if image_version < home.version {
            continue;
        }
        applied += 1;
        overwrite_object_home_in_region(
            region,
            &ObjectHomeWrite {
                data_record_offset: u64::try_from(home.data_record_offset)?,
                logical_id: repair.logical_id,
                home_version: home.version,
                record: &repair.record,
            },
        )?;
    }
    Ok(applied)
}

impl DurableRegionAppend for FileBackedMemoryBlockRegion {
    /// True: the file-backed `flush` is `msync(MS_SYNC)` over the range, durable
    /// on return. `DaxPmemBlockRegion` keeps the default (false).
    fn flush_is_synchronous(&self) -> bool {
        // `flush` is `msync(MS_SYNC)` over the range.
        true
    }

    fn stream_cursor(&mut self, stream_id: u32) -> StreamCursor {
        FileBackedMemoryBlockRegion::stream_cursor(self, stream_id)
    }

    /// Runs the append as a `trusted_image_op` on the stream (journaled, so the
    /// next refresh of any handle replays it instead of rebuilding), then reads
    /// the data block's generation for the pointer; region index 0.
    fn append_data_record(
        &mut self,
        stream: StreamCursor,
        record: &[u8],
    ) -> Result<DurableDataRecordPointer> {
        let location = self.trusted_image_op(&[stream.stream_id()], |r| {
            FileBackedMemoryBlockRegion::append_data_record(r, stream, record)
        })?;
        Ok(DurableDataRecordPointer {
            chunk_start_block: location.chunk_start_block,
            data_block: location.data_block,
            data_offset: location.data_offset,
            data_block_generation: FileBackedMemoryBlockRegion::block_generation(
                self,
                location.data_block,
            )?,
            durable_region_index: 0,
        })
    }

    fn append_data_record_requires_allocation(
        &self,
        stream: StreamCursor,
        record: &[u8],
    ) -> Result<bool> {
        FileBackedMemoryBlockRegion::append_data_record_requires_allocation(self, stream, record)
    }

    fn append_log_entry(
        &mut self,
        stream: StreamCursor,
        entry: TxLogEntry,
    ) -> Result<NativeLogAppendReceipt> {
        self.trusted_image_op(&[stream.stream_id()], |r| {
            FileBackedMemoryBlockRegion::append_log_entry_with_receipt(r, stream, entry)
        })
    }

    fn append_log_entry_requires_allocation(&self, stream: StreamCursor) -> Result<bool> {
        FileBackedMemoryBlockRegion::append_log_entry_requires_allocation(self, stream)
    }

    fn mark_last_log_entry_committed(
        &mut self,
        stream: StreamCursor,
        marker: PendingCommitLogEntry,
    ) -> Result<u32> {
        let receipt = marker.receipt.native_receipt()?;
        // Refresh the stream and verify the append policy first: both may
        // take every arena, which must never happen while holding one.
        self.refresh_stream_before_use(stream.stream_id())?;
        self.append_policy_slot()?;
        let _arena = self.lock_blocks(receipt.block() as usize, 1)?;
        self.trusted_image_op(&[stream.stream_id()], |r| {
            FileBackedMemoryBlockRegion::mark_last_log_entry_committed(r, stream, receipt)
        })
    }

    fn flush_data_chunk(&self, chunk_start_block: u32) -> Result<()> {
        FileBackedMemoryBlockRegion::flush_data_chunk(self, chunk_start_block)
    }

    fn flush_log_block(&self, log_block: u32) -> Result<()> {
        FileBackedMemoryBlockRegion::flush_log_block(self, log_block)
    }

    fn fence(&self) -> Result<()> {
        FileBackedMemoryBlockRegion::fence(self)
    }

    fn retire_linear_undo_chunks<I>(&mut self, chunk_starts: I) -> Result<Vec<u32>>
    where
        I: IntoIterator<Item = u32>,
    {
        FileBackedMemoryBlockRegion::retire_linear_undo_chunks(self, chunk_starts)
    }

    /// Runs `retire_image_chunk_generation_consistently` as a trusted image
    /// operation; `Ok(false)` when the chunk's generation moved on.
    fn retire_linear_undo_chunk_generation(
        &mut self,
        chunk_start_block: u32,
        expected_generation: u32,
    ) -> Result<bool> {
        self.trusted_image_op(&[], |r| {
            r.retire_image_chunk_generation_consistently(chunk_start_block, expected_generation)
        })
    }
}

impl DurableRegionTypeLayouts for FileBackedMemoryBlockRegion {
    fn append_type_layout_metadata(&mut self, layout: &PersistentTypeLayout) -> Result<()> {
        FileBackedMemoryBlockRegion::append_type_layout_metadata(self, layout)
    }

    fn load_type_layout_metadata(&self) -> Result<TypeLayoutRegistry> {
        FileBackedMemoryBlockRegion::load_type_layout_metadata(self)
    }
}

impl DurableRegionObjectHomes for FileBackedMemoryBlockRegion {
    fn has_live_image_chunks(&self) -> bool {
        FileBackedMemoryBlockRegion::has_live_image_chunks(self)
    }
    fn retire_committed_image_log_block(&mut self, block: u32, stream: u32) -> Result<bool> {
        self.trusted_image_op(&[], |r| FileBackedMemoryBlockRegion::retire_committed_image_log_block(r, block, stream))
    }
    fn repair_object_homes(
        &mut self,
        recovered: &crate::runtime::vm::RecoveredRegion,
    ) -> Result<usize> {
        repair_object_homes(self, recovered)
    }
    fn overwrite_object_home(&mut self, write: &ObjectHomeWrite<'_>) -> Result<()> {
        // Only record bytes change; no allocator state reads them. The home's
        // arena keeps GC readers of that chunk out while it is rewritten.
        let block = usize::try_from(write.data_record_offset)?
            / crate::runtime::vm::block_region::BLOCK_SIZE;
        // Verify the append policy first: an unverified slot takes every
        // arena, which must never happen while holding one (lock order).
        self.append_policy_slot()?;
        let _arena = self.lock_blocks(block, 1)?;
        self.trusted_image_op(&[], |r| overwrite_object_home_in_region(r, write))
    }
}

impl DurableRegionDirectRecords for FileBackedMemoryBlockRegion {
    fn prepare_direct_records(
        &mut self,
        stream: StreamCursor,
        lengths: &[usize],
    ) -> Result<crate::runtime::vm::block_region::direct_append::DirectRecordBatch> {
        FileBackedMemoryBlockRegion::prepare_direct_records(self, stream, lengths)
    }
    /// Returns the pointers the batch reserved (`direct_append::native_pointers`),
    /// taken before the write; the region's writer itself returns none.
    fn write_direct_records(
        &mut self,
        batch: crate::runtime::vm::block_region::direct_append::DirectRecordBatch,
        records: &[Vec<u8>],
    ) -> Result<Vec<DurableDataRecordPointer>> {
        let pointers = direct_append::native_pointers(&batch);
        FileBackedMemoryBlockRegion::write_direct_records(self, batch, records)?;
        Ok(pointers)
    }
}

impl DurableRegionControl for FileBackedMemoryBlockRegion {
    fn retire_control_extent(&mut self, extent: ControlRetirementExtent) -> Result<bool> {
        crate::runtime::vm::block_region::PersistentGcRegion::retire_control_extent(
            self,
            extent.key,
            extent.kind,
            extent.owner,
        )
    }
    fn control_participant<'a>(
        &'a self,
        region: u32,
        successors: &'a [ControlSuccessorRequest],
    ) -> Result<ControlReservationRegion<'a>> {
        Ok(ControlReservationRegion::File {
            region,
            native: self,
            successors,
        })
    }
    fn control_writer(&mut self) -> Result<ControlRegionWriter<'_>> {
        Ok(ControlRegionWriter::File(self))
    }
    fn bind_control_preparation(&mut self, preparation: &PreparationExclusion) -> Result<()> {
        preparation.bind_primary_file(self)
    }
}

impl DurableRegionPublication for FileBackedMemoryBlockRegion {
    fn policy_refresh_needed(&self) -> Result<bool> {
        FileBackedMemoryBlockRegion::policy_refresh_needed(self)
    }
    fn bind_execution_owner(&self, owner: Option<Arc<StorageExecutionOwner>>) -> Result<()> {
        FileBackedMemoryBlockRegion::bind_execution_owner(self, owner)
    }

    fn append_policy_slot(
        &self,
    ) -> Result<Arc<crate::runtime::vm::block_region::AppendPolicySlot>> {
        FileBackedMemoryBlockRegion::append_policy_slot(self)
    }
    fn control_initialization_slot(
        &self,
    ) -> Result<Arc<crate::runtime::vm::block_region::AppendPolicySlot>> {
        FileBackedMemoryBlockRegion::control_initialization_slot(self)
    }
}

impl DurableRegionArenas for FileBackedMemoryBlockRegion {
    fn exclusive_arenas(
        &mut self,
    ) -> Result<Option<crate::runtime::vm::block_region::arenas::ArenaGuard>> {
        FileBackedMemoryBlockRegion::exclusive_arenas(self).map(Some)
    }
    fn exclusive_arenas_ref(
        &self,
    ) -> Result<Option<crate::runtime::vm::block_region::arenas::ArenaGuard>> {
        FileBackedMemoryBlockRegion::exclusive_arenas_ref(self).map(Some)
    }
    fn admit_commit(&self) -> Option<crate::runtime::vm::block_region::arenas::CommitAdmission> {
        Some(FileBackedMemoryBlockRegion::admit_commit(self))
    }
    fn drain_commits(&self) -> Option<crate::runtime::vm::block_region::arenas::CommitDrain> {
        Some(FileBackedMemoryBlockRegion::drain_commits(self))
    }
}

impl DurableRegionImage for FileBackedMemoryBlockRegion {
    fn storage_incarnation(&self) -> Result<StorageIncarnation> {
        FileBackedMemoryBlockRegion::storage_incarnation(self)
    }

    fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        FileBackedMemoryBlockRegion::storage_coordination_key(self)
    }

    fn refresh_from_image(&mut self) -> Result<()> {
        FileBackedMemoryBlockRegion::refresh_from_image(self)
    }

    fn view(&self) -> BlockRegionBackendView<'_> {
        FileBackedMemoryBlockRegion::view(self)
    }
}

impl DurableRegionGcStream for FileBackedMemoryBlockRegion {
    fn last_log_entry(&self, stream: StreamCursor) -> Result<Option<TxLogEntry>> {
        FileBackedMemoryBlockRegion::last_log_entry(self, stream)
    }
    /// Flushes only the header bytes at the block's start (`log_block *
    /// BLOCK_SIZE`, the header's length) through the region's `flush`; the
    /// caller fences once afterwards.
    fn flush_gc_log_header(&self, log_block: u32) -> Result<()> {
        self.flush(
            (log_block as usize)
                .checked_mul(crate::runtime::vm::block_region::BLOCK_SIZE)
                .context("GC log header address overflow")?,
            self.log_block_header(log_block)?.as_bytes().len(),
        )
    }
}

impl DurableRegionGcCopy for FileBackedMemoryBlockRegion {
    /// Reads the stream id from the chunk's header and compares `block` with
    /// that stream's current data chunk (`PersistentGcRegion::gc_current_data_chunk`).
    fn gc_chunk_is_writable(&self, block: u32) -> Result<bool> {
        let stream = self.data_chunk_header(block)?.stream_id;
        Ok(
            crate::runtime::vm::block_region::PersistentGcRegion::gc_current_data_chunk(
                self, stream,
            ) == Some(block),
        )
    }
    fn gc_reserve_raw_copy(&mut self, len: u32) -> Result<RawCopyReservation> {
        self.gc_reserve_copy_extent(len)
    }
    fn gc_write_raw_copy(
        &mut self,
        reservation: &mut RawCopyReservation,
        at: usize,
        bytes: &[u8],
    ) -> Result<()> {
        self.gc_write_copy_extent(reservation, at, bytes)
    }
    fn gc_finish_raw_copy(&mut self, reservation: RawCopyReservation) -> Result<()> {
        self.gc_finish_copy_extent(reservation)
    }
}

impl DurableRegionGcRetirement for FileBackedMemoryBlockRegion {
    fn gc_retire_generation(&mut self, block: u32, generation: u32, log: bool) -> Result<bool> {
        crate::runtime::vm::block_region::PersistentGcRegion::gc_retire_generation(
            self, block, generation, log,
        )
    }

    fn retire_whole_dead_object_chunks(
        &mut self,
        reachable: &[PersistentRecoveredRecordLocation],
        unreachable: &[PersistentRecoveredRecordLocation],
    ) -> Result<Vec<u32>> {
        FileBackedMemoryBlockRegion::retire_whole_dead_object_chunks(self, reachable, unreachable)
    }
}

impl DurableRegionRecovery for FileBackedMemoryBlockRegion {
    fn recover_region_snapshot(&self) -> Result<crate::runtime::vm::RecoveredRegion> {
        crate::runtime::vm::block_region::recover_file_backed_region_snapshot(self)
    }

    fn recover_region_snapshot_with_options(
        &self,
        options: crate::runtime::vm::RecoveryOptions,
    ) -> Result<crate::runtime::vm::RecoveredRegion> {
        crate::runtime::vm::block_region::recover_file_backed_region_snapshot_with_options(
            self, options,
        )
    }

    fn object_data_chunk_start_for_block(&self, data_block: u32) -> Result<Option<u32>> {
        FileBackedMemoryBlockRegion::object_data_chunk_start_for_block(self, data_block)
    }
}

#[cfg(test)]
impl DurableRegionTestHooks for FileBackedMemoryBlockRegion {
    fn force_gc_stream_rollover_for_test(
        &mut self,
        stream: u32,
        logs: bool,
        data: bool,
    ) -> Result<()> {
        FileBackedMemoryBlockRegion::force_gc_stream_rollover_for_test(self, stream, logs, data)
    }
}

impl DurableRegionAppend for DaxPmemBlockRegion {
    fn stream_cursor(&mut self, stream_id: u32) -> StreamCursor {
        DaxPmemBlockRegion::stream_cursor(self, stream_id)
    }

    /// Runs the append as a `trusted_image_op` on the stream (journaled, so the
    /// next refresh of any handle replays it instead of rebuilding), then reads
    /// the data block's generation for the pointer; region index 0.
    fn append_data_record(
        &mut self,
        stream: StreamCursor,
        record: &[u8],
    ) -> Result<DurableDataRecordPointer> {
        let location = self.trusted_image_op(&[stream.stream_id()], |r| {
            DaxPmemBlockRegion::append_data_record(r, stream, record)
        })?;
        Ok(DurableDataRecordPointer {
            chunk_start_block: location.chunk_start_block,
            data_block: location.data_block,
            data_offset: location.data_offset,
            data_block_generation: DaxPmemBlockRegion::block_generation(self, location.data_block)?,
            durable_region_index: 0,
        })
    }

    fn append_data_record_requires_allocation(
        &self,
        stream: StreamCursor,
        record: &[u8],
    ) -> Result<bool> {
        DaxPmemBlockRegion::append_data_record_requires_allocation(self, stream, record)
    }

    fn append_log_entry(
        &mut self,
        stream: StreamCursor,
        entry: TxLogEntry,
    ) -> Result<NativeLogAppendReceipt> {
        self.trusted_image_op(&[stream.stream_id()], |r| {
            DaxPmemBlockRegion::append_log_entry_with_receipt(r, stream, entry)
        })
    }

    fn append_log_entry_requires_allocation(&self, stream: StreamCursor) -> Result<bool> {
        DaxPmemBlockRegion::append_log_entry_requires_allocation(self, stream)
    }

    fn mark_last_log_entry_committed(
        &mut self,
        stream: StreamCursor,
        marker: PendingCommitLogEntry,
    ) -> Result<u32> {
        let receipt = marker.receipt.native_receipt()?;
        // Refresh the stream and verify the append policy first: both may
        // take every arena, which must never happen while holding one.
        self.refresh_stream_before_use(stream.stream_id())?;
        self.append_policy_slot()?;
        let _arena = self.lock_blocks(receipt.block() as usize, 1)?;
        self.trusted_image_op(&[stream.stream_id()], |r| {
            DaxPmemBlockRegion::mark_last_log_entry_committed(r, stream, receipt)
        })
    }

    fn flush_data_chunk(&self, chunk_start_block: u32) -> Result<()> {
        DaxPmemBlockRegion::flush_data_chunk(self, chunk_start_block)
    }

    fn flush_log_block(&self, log_block: u32) -> Result<()> {
        DaxPmemBlockRegion::flush_log_block(self, log_block)
    }

    fn fence(&self) -> Result<()> {
        DaxPmemBlockRegion::fence(self)
    }

    fn retire_linear_undo_chunks<I>(&mut self, chunk_starts: I) -> Result<Vec<u32>>
    where
        I: IntoIterator<Item = u32>,
    {
        DaxPmemBlockRegion::retire_linear_undo_chunks(self, chunk_starts)
    }

    /// Runs `retire_image_chunk_generation_consistently` as a trusted image
    /// operation; `Ok(false)` when the chunk's generation moved on.
    fn retire_linear_undo_chunk_generation(
        &mut self,
        chunk_start_block: u32,
        expected_generation: u32,
    ) -> Result<bool> {
        self.trusted_image_op(&[], |r| {
            r.retire_image_chunk_generation_consistently(chunk_start_block, expected_generation)
        })
    }
}

impl DurableRegionTypeLayouts for DaxPmemBlockRegion {
    fn append_type_layout_metadata(&mut self, layout: &PersistentTypeLayout) -> Result<()> {
        DaxPmemBlockRegion::append_type_layout_metadata(self, layout)
    }

    fn load_type_layout_metadata(&self) -> Result<TypeLayoutRegistry> {
        DaxPmemBlockRegion::load_type_layout_metadata(self)
    }
}

impl DurableRegionObjectHomes for DaxPmemBlockRegion {
    fn has_live_image_chunks(&self) -> bool {
        DaxPmemBlockRegion::has_live_image_chunks(self)
    }
    fn retire_committed_image_log_block(&mut self, block: u32, stream: u32) -> Result<bool> {
        self.trusted_image_op(&[], |r| DaxPmemBlockRegion::retire_committed_image_log_block(r, block, stream))
    }
    fn repair_object_homes(
        &mut self,
        recovered: &crate::runtime::vm::RecoveredRegion,
    ) -> Result<usize> {
        repair_object_homes(self, recovered)
    }
    fn overwrite_object_home(&mut self, write: &ObjectHomeWrite<'_>) -> Result<()> {
        // Only record bytes change; no allocator state reads them. The home's
        // arena keeps GC readers of that chunk out while it is rewritten.
        let block = usize::try_from(write.data_record_offset)?
            / crate::runtime::vm::block_region::BLOCK_SIZE;
        // Verify the append policy first: an unverified slot takes every
        // arena, which must never happen while holding one (lock order).
        self.append_policy_slot()?;
        let _arena = self.lock_blocks(block, 1)?;
        self.trusted_image_op(&[], |r| overwrite_object_home_in_region(r, write))
    }
}

impl DurableRegionDirectRecords for DaxPmemBlockRegion {
    fn prepare_direct_records(
        &mut self,
        stream: StreamCursor,
        lengths: &[usize],
    ) -> Result<crate::runtime::vm::block_region::direct_append::DirectRecordBatch> {
        DaxPmemBlockRegion::prepare_direct_records(self, stream, lengths)
    }
    /// Returns the pointers the batch reserved (`direct_append::native_pointers`),
    /// taken before the write; the region's writer itself returns none.
    fn write_direct_records(
        &mut self,
        batch: crate::runtime::vm::block_region::direct_append::DirectRecordBatch,
        records: &[Vec<u8>],
    ) -> Result<Vec<DurableDataRecordPointer>> {
        let pointers = direct_append::native_pointers(&batch);
        DaxPmemBlockRegion::write_direct_records(self, batch, records)?;
        Ok(pointers)
    }
}

impl DurableRegionControl for DaxPmemBlockRegion {
    fn retire_control_extent(&mut self, extent: ControlRetirementExtent) -> Result<bool> {
        crate::runtime::vm::block_region::PersistentGcRegion::retire_control_extent(
            self,
            extent.key,
            extent.kind,
            extent.owner,
        )
    }
    fn control_participant<'a>(
        &'a self,
        region: u32,
        successors: &'a [ControlSuccessorRequest],
    ) -> Result<ControlReservationRegion<'a>> {
        Ok(ControlReservationRegion::Dax {
            region,
            native: self,
            successors,
        })
    }
    fn control_writer(&mut self) -> Result<ControlRegionWriter<'_>> {
        Ok(ControlRegionWriter::Dax(self))
    }
    fn bind_control_preparation(&mut self, preparation: &PreparationExclusion) -> Result<()> {
        preparation.bind_primary_dax(self)
    }
}

impl DurableRegionPublication for DaxPmemBlockRegion {
    fn policy_refresh_needed(&self) -> Result<bool> {
        DaxPmemBlockRegion::policy_refresh_needed(self)
    }
    fn bind_execution_owner(&self, owner: Option<Arc<StorageExecutionOwner>>) -> Result<()> {
        DaxPmemBlockRegion::bind_execution_owner(self, owner)
    }

    fn append_policy_slot(
        &self,
    ) -> Result<Arc<crate::runtime::vm::block_region::AppendPolicySlot>> {
        DaxPmemBlockRegion::append_policy_slot(self)
    }
    fn control_initialization_slot(
        &self,
    ) -> Result<Arc<crate::runtime::vm::block_region::AppendPolicySlot>> {
        DaxPmemBlockRegion::control_initialization_slot(self)
    }
}

impl DurableRegionArenas for DaxPmemBlockRegion {
    fn exclusive_arenas(
        &mut self,
    ) -> Result<Option<crate::runtime::vm::block_region::arenas::ArenaGuard>> {
        DaxPmemBlockRegion::exclusive_arenas(self).map(Some)
    }
    fn exclusive_arenas_ref(
        &self,
    ) -> Result<Option<crate::runtime::vm::block_region::arenas::ArenaGuard>> {
        DaxPmemBlockRegion::exclusive_arenas_ref(self).map(Some)
    }
    fn admit_commit(&self) -> Option<crate::runtime::vm::block_region::arenas::CommitAdmission> {
        Some(DaxPmemBlockRegion::admit_commit(self))
    }
    fn drain_commits(&self) -> Option<crate::runtime::vm::block_region::arenas::CommitDrain> {
        Some(DaxPmemBlockRegion::drain_commits(self))
    }
}

impl DurableRegionImage for DaxPmemBlockRegion {
    fn storage_incarnation(&self) -> Result<StorageIncarnation> {
        DaxPmemBlockRegion::storage_incarnation(self)
    }

    fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        DaxPmemBlockRegion::storage_coordination_key(self)
    }

    fn refresh_from_image(&mut self) -> Result<()> {
        DaxPmemBlockRegion::refresh_from_image(self)
    }

    fn view(&self) -> BlockRegionBackendView<'_> {
        DaxPmemBlockRegion::view(self)
    }
}

impl DurableRegionGcStream for DaxPmemBlockRegion {
    fn last_log_entry(&self, stream: StreamCursor) -> Result<Option<TxLogEntry>> {
        DaxPmemBlockRegion::last_log_entry(self, stream)
    }
    /// Flushes only the header bytes at the block's start (`log_block *
    /// BLOCK_SIZE`, the header's length) through the region's `flush`; the
    /// caller fences once afterwards.
    fn flush_gc_log_header(&self, log_block: u32) -> Result<()> {
        self.flush(
            (log_block as usize)
                .checked_mul(crate::runtime::vm::block_region::BLOCK_SIZE)
                .context("GC log header address overflow")?,
            self.log_block_header(log_block)?.as_bytes().len(),
        )
    }
}

impl DurableRegionGcCopy for DaxPmemBlockRegion {
    /// Reads the stream id from the chunk's header and compares `block` with
    /// that stream's current data chunk (`PersistentGcRegion::gc_current_data_chunk`).
    fn gc_chunk_is_writable(&self, block: u32) -> Result<bool> {
        let stream = self.data_chunk_header(block)?.stream_id;
        Ok(
            crate::runtime::vm::block_region::PersistentGcRegion::gc_current_data_chunk(
                self, stream,
            ) == Some(block),
        )
    }
    fn gc_reserve_raw_copy(&mut self, len: u32) -> Result<RawCopyReservation> {
        self.gc_reserve_copy_extent(len)
    }
    fn gc_write_raw_copy(
        &mut self,
        reservation: &mut RawCopyReservation,
        at: usize,
        bytes: &[u8],
    ) -> Result<()> {
        self.gc_write_copy_extent(reservation, at, bytes)
    }
    fn gc_finish_raw_copy(&mut self, reservation: RawCopyReservation) -> Result<()> {
        self.gc_finish_copy_extent(reservation)
    }
}

impl DurableRegionGcRetirement for DaxPmemBlockRegion {
    fn gc_retire_generation(&mut self, block: u32, generation: u32, log: bool) -> Result<bool> {
        crate::runtime::vm::block_region::PersistentGcRegion::gc_retire_generation(
            self, block, generation, log,
        )
    }

    fn retire_whole_dead_object_chunks(
        &mut self,
        reachable: &[PersistentRecoveredRecordLocation],
        unreachable: &[PersistentRecoveredRecordLocation],
    ) -> Result<Vec<u32>> {
        DaxPmemBlockRegion::retire_whole_dead_object_chunks(self, reachable, unreachable)
    }
}

impl DurableRegionRecovery for DaxPmemBlockRegion {
    fn recover_region_snapshot(&self) -> Result<crate::runtime::vm::RecoveredRegion> {
        crate::runtime::vm::block_region::recover_dax_pmem_region_snapshot(self)
    }

    fn recover_region_snapshot_with_options(
        &self,
        options: crate::runtime::vm::RecoveryOptions,
    ) -> Result<crate::runtime::vm::RecoveredRegion> {
        crate::runtime::vm::block_region::recover_dax_pmem_region_snapshot_with_options(
            self, options,
        )
    }

    fn object_data_chunk_start_for_block(&self, data_block: u32) -> Result<Option<u32>> {
        DaxPmemBlockRegion::object_data_chunk_start_for_block(self, data_block)
    }
}

#[cfg(test)]
impl DurableRegionTestHooks for DaxPmemBlockRegion {
    fn force_gc_stream_rollover_for_test(
        &mut self,
        stream: u32,
        logs: bool,
        data: bool,
    ) -> Result<()> {
        DaxPmemBlockRegion::force_gc_stream_rollover_for_test(self, stream, logs, data)
    }
}

impl<R> DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    pub(super) fn new(region: R, shared_allocator_lock: Option<Arc<Mutex<()>>>) -> Result<Self> {
        bind_region_allocator_lock(region, shared_allocator_lock)
    }

    fn new_bound(
        region: R,
        storage_incarnation: StorageIncarnation,
        shared_allocator_lock: Arc<Mutex<()>>,
    ) -> Self {
        Self {
            region,
            storage_incarnation,
            streams: BTreeMap::new(),
            pending_data_chunks: BTreeSet::new(),
            pending_log_blocks: BTreeSet::new(),
            shared_allocator_lock: Some(shared_allocator_lock),
            last_gc_commit: None,
            durable_type_layouts: BTreeMap::new(),
        }
    }

    fn ensure_storage_incarnation(&self) -> Result<()> {
        ensure!(
            self.region.storage_incarnation()? == self.storage_incarnation,
            "durable storage incarnation changed while the log was open"
        );
        Ok(())
    }

    fn stream_cursor(&mut self, stream_id: u32) -> Result<StreamCursor> {
        let stream = self.region.stream_cursor(stream_id);
        self.streams.insert(stream_id, stream);
        Ok(stream)
    }

    fn with_shared_allocator_lock<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.with_shared_storage_lock(|this| {
            this.region.refresh_from_image()?;
            f(this)
        })
    }

    /// Exclusive maintenance (GC steps, recovery, layout updates): the file's
    /// operation lock plus every arena, so no commit changes metadata while
    /// `f` runs. Commits themselves take neither (`with_commit_handle`).
    fn with_shared_storage_lock<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let shared_allocator_lock = self.shared_allocator_lock.clone();
        if let Some(lock) = shared_allocator_lock {
            let _guard = lock
                .lock()
                .map_err(|_| crate::format_err!("shared durable log operation lock poisoned"))?;
            self.ensure_storage_incarnation()?;
            let _drain = self.region.drain_commits();
            let _arenas = self.region.exclusive_arenas()?;
            return f(self);
        }
        self.ensure_storage_incarnation()?;
        let _drain = self.region.drain_commits();
        let _arenas = self.region.exclusive_arenas()?;
        f(self)
    }

    fn with_shared_storage_lock_ref<T>(&self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        if let Some(lock) = self.shared_allocator_lock.as_ref() {
            let _guard = lock
                .lock()
                .map_err(|_| crate::format_err!("shared durable log operation lock poisoned"))?;
            self.ensure_storage_incarnation()?;
            let _drain = self.region.drain_commits();
            let _arenas = self.region.exclusive_arenas_ref()?;
            return f(self);
        }
        self.ensure_storage_incarnation()?;
        let _drain = self.region.drain_commits();
        let _arenas = self.region.exclusive_arenas_ref()?;
        f(self)
    }

    /// The file's operation lock only, for coordination that touches no
    /// block metadata (publication leases).
    fn with_operation_lock_ref<T>(&self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        if let Some(lock) = self.shared_allocator_lock.as_ref() {
            let _guard = lock
                .lock()
                .map_err(|_| crate::format_err!("shared durable log operation lock poisoned"))?;
            self.ensure_storage_incarnation()?;
            return f(self);
        }
        self.ensure_storage_incarnation()?;
        f(self)
    }

    fn append_gc_log_entry(
        &mut self,
        transaction_stream_id: u32,
        entry: TxLogEntry,
    ) -> Result<LogAppendReceipt> {
        self.with_shared_storage_lock(|this| {
            let stream = this.stream_cursor(transaction_stream_id)?;
            if this.region.append_log_entry_requires_allocation(stream)? {
                this.region.refresh_from_image()?;
            }
            let stream = this.stream_cursor(transaction_stream_id)?;
            if entry.role()? == TxLogEntryRole::Gc && entry.tx_meta & 1 != 0 {
                validate_gc_transaction_boundary(entry, this.region.last_log_entry(stream)?)?;
            }
            let receipt = this.region.append_log_entry(stream, entry)?;
            let log_block = receipt.block();
            this.pending_log_blocks.insert(log_block);
            if entry.role()? == TxLogEntryRole::Gc && entry.tx_meta & 1 != 0 {
                let view = this.region.view();
                let header = view.log_block_header(log_block)?;
                this.last_gc_commit = Some(GcCommittedPosition {
                    incarnation_high: this.storage_incarnation.high,
                    incarnation_low: this.storage_incarnation.low,
                    region: 0,
                    stream: transaction_stream_id,
                    log_block,
                    log_generation: view.block_generation(log_block)?,
                    block_sequence: header.block_seq,
                    entry: header.entry_count - 1,
                });
            }
            Ok(LogAppendReceipt::native(receipt))
        })
    }

    /// Read-only commit-path work on fixed identities (publication setup).
    pub(super) fn with_commit_handle_ref<T>(&self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        let _admitted = self.region.admit_commit();
        self.ensure_storage_incarnation()?;
        f(self)
    }

    /// A transaction's own commit work: appends, commit marker, flushes,
    /// fences, home writes and post-commit retirement. Region metadata writes
    /// take their block's arena lock; nothing here is shared by all workers.
    fn with_commit_handle<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let _admitted = self.region.admit_commit();
        self.ensure_storage_incarnation()?;
        if self.region.policy_refresh_needed()? {
            // A control capture changed the append policy: rebuild once,
            // exclusively.
            self.with_shared_storage_lock(|this| this.region.refresh_from_image())?;
        }
        f(self)
    }

    pub(super) fn mapped_len_bytes(&self) -> usize {
        self.region.view().bytes_len()
    }

    pub(super) fn storage_incarnation(&self) -> Result<StorageIncarnation> {
        Ok(self.storage_incarnation)
    }

    pub(super) fn mapped_block_len(&self) -> Result<u32> {
        let blocks = self.mapped_len_bytes() / crate::runtime::vm::block_region::BLOCK_SIZE;
        u32::try_from(blocks).context("durable region block count overflow")
    }

    pub(super) fn cloned_mapped_region_source(
        &self,
    ) -> Option<Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>> {
        self.region.view().mapped_region_source()
    }

    pub(super) fn recovered_region_input(
        &self,
    ) -> Result<crate::runtime::vm::RecoveredRegionInput> {
        self.recovered_region_input_inner(crate::runtime::vm::RecoveryOptions::default(), 0, false)
    }

    pub(super) fn recovered_region_input_with_options(
        &self,
        options: crate::runtime::vm::RecoveryOptions,
        region_index: u32,
    ) -> Result<crate::runtime::vm::RecoveredRegionInput> {
        self.recovered_region_input_inner(options, region_index, true)
    }

    fn recovered_region_input_inner(
        &self,
        options: crate::runtime::vm::RecoveryOptions,
        region_index: u32,
        defer_nonobjects: bool,
    ) -> Result<crate::runtime::vm::RecoveredRegionInput> {
        self.with_shared_storage_lock_ref(|this| {
            let view = this.region.view();
            let recover = if defer_nonobjects {
                crate::runtime::vm::block_region::recover_region_part
            } else {
                crate::runtime::vm::block_region::recover_region_with_region_index
            };
            let recovered = recover(
                &view,
                this.region.load_type_layout_metadata()?,
                options,
                region_index,
            )?;
            let mapped_source = view
                .mapped_region_source()
                .context("durable region recovery requires mapped source")?;
            Ok(crate::runtime::vm::RecoveredRegionInput {
                recovered,
                mapped_source,
                mapped_len: view.bytes_len(),
            })
        })
    }
}

impl<R> TxDurableLogFlushOrdering for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    /// Forwards `R::flush_is_synchronous`: true for `FileBackedMemoryBlockRegion`,
    /// false for `DaxPmemBlockRegion`.
    fn flush_orders_writes(&self) -> bool {
        self.region.flush_is_synchronous()
    }
}

impl<R> TxDurableLogObjectHomes for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    /// Under the commit handle (no operation lock); the region holds the home
    /// block's arena while it rewrites the record.
    fn overwrite_object_home(&mut self, write: &ObjectHomeWrite<'_>) -> Result<()> {
        self.with_commit_handle(|this| this.region.overwrite_object_home(write))
    }

    /// Always true, on both media; `TxDurableLog::supports_in_place_object_homes`
    /// is where the non-volatile check is made.
    fn supports_in_place_object_homes(&self) -> bool {
        true
    }

    /// Under exclusive maintenance (`with_shared_storage_lock`).
    fn repair_object_homes(
        &mut self,
        recovered: &crate::runtime::vm::RecoveredRegion,
    ) -> Result<usize> {
        self.with_shared_storage_lock(|this| this.region.repair_object_homes(recovered))
    }

    fn has_live_image_chunks(&self) -> bool {
        self.with_shared_storage_lock_ref(|this| Ok(this.region.has_live_image_chunks()))
            .unwrap_or(true)
    }

    /// Under the commit handle. A retired block also leaves `pending_log_blocks`.
    fn retire_committed_image_log_block(&mut self, block: u32, stream: u32) -> Result<bool> {
        self.with_commit_handle(|this| {
            let retired = this.region.retire_committed_image_log_block(block, stream)?;
            if retired {
                this.pending_log_blocks.remove(&block);
            }
            Ok(retired)
        })
    }
}

impl<R> TxDurableLogDirectRecords for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    #[cfg(feature = "transaction-gc-offset-moving")]
    fn prepare_gc_direct_records(
        &mut self,
        preparation: &PreparationExclusion,
        lengths: &[usize],
    ) -> Result<direct_append::DirectRecordBatch> {
        self.prepare_native_gc_direct_records(preparation, lengths)
    }

    fn prepare_direct_records(
        &mut self,
        stream: u32,
        lengths: &[usize],
    ) -> Result<direct_append::DirectRecordBatch> {
        self.prepare_native_direct_records(stream, lengths)
    }
    fn write_direct_records(
        &mut self,
        batch: direct_append::DirectRecordBatch,
        records: &[Vec<u8>],
    ) -> Result<Vec<DurableDataRecordPointer>> {
        self.write_native_direct_records(batch, records)
    }
}

impl<R> TxDurableLogControl for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    fn retire_control_extent(&mut self, extent: ControlRetirementExtent) -> Result<bool> {
        self.with_shared_storage_lock(|this| this.region.retire_control_extent(extent))
    }
    fn control_participants<'a>(
        &'a self,
        successors: &'a BTreeMap<u32, Vec<ControlSuccessorRequest>>,
    ) -> Result<Vec<ControlReservationRegion<'a>>> {
        ensure!(
            successors.keys().all(|&region| region == 0),
            "unknown control successor region"
        );
        Ok(vec![self.region.control_participant(
            0,
            successors.get(&0).map(Vec::as_slice).unwrap_or(&[]),
        )?])
    }
    fn control_writer(&mut self, region: u32) -> Result<ControlRegionWriter<'_>> {
        ensure!(region == 0, "control publication region is missing");
        self.region.control_writer()
    }
    fn control_writers(&mut self) -> Result<Vec<ControlRegionWriter<'_>>> {
        Ok(vec![self.region.control_writer()?])
    }
    fn bind_control_preparation(&mut self, preparation: &PreparationExclusion) -> Result<()> {
        self.region.bind_control_preparation(preparation)
    }
}

impl<R> TxDurableLogPublication for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    fn bind_execution_owner(&self, owner: Arc<StorageExecutionOwner>) -> Result<()> {
        self.region.bind_execution_owner(Some(owner))
    }
    fn publication_bootstrap_regions(
        &self,
    ) -> Result<Vec<publication_binding::PublicationBootstrapRegion>> {
        Ok(vec![self.publication_bootstrap_region(0)?])
    }
    fn control_initialization_regions(
        &self,
    ) -> Result<Vec<publication_binding::PublicationBootstrapRegion>> {
        Ok(vec![self.control_initialization_region(0)?])
    }
    fn prepare_publication_regions(&self) -> Result<publication_binding::PreparedRegions> {
        Ok(publication_binding::PreparedRegions {
            selected: 0,
            leases: vec![self.acquire_publication_lease(0)?],
        })
    }
    fn publication_backend(&mut self, region: u32) -> Result<&mut dyn TxDurableLogBackend> {
        ensure!(region == 0, "publication region is missing");
        Ok(self)
    }
}

/// After `DurableRegionLog::flush_data` or `flush_log` fails on `failed`, one
/// of the chunks or blocks it took from `pending`: put `failed` and the rest
/// of the taken set (`rest`, the members the loop has not reached) back into
/// `pending`, so a retried flush still writes them back, and return `error`.
/// The loop runs in ascending order, so the members below `failed` were
/// flushed and stay out. Cold and out of line, so the hot loop stays the
/// plain consuming loop and a flush that succeeds pays nothing for it.
#[cold]
#[inline(never)]
fn requeue_unflushed(
    pending: &mut BTreeSet<u32>,
    failed: u32,
    rest: &mut alloc::collections::btree_set::IntoIter<u32>,
    error: crate::Error,
) -> crate::Error {
    pending.insert(failed);
    pending.extend(rest);
    error
}

impl<R> TxDurableLogAppend for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    /// Maps `data_stream` to its native stream id (`file_backed_stream_id`) and
    /// appends under the commit handle; the chunk joins `pending_data_chunks`.
    fn append_data_record(
        &mut self,
        transaction_stream_id: u32,
        data_stream: DurableDataStream,
        record: &[u8],
    ) -> Result<DurableDataRecordPointer> {
        let data_stream_id = data_stream.file_backed_stream_id(transaction_stream_id)?;
        self.with_commit_handle(|this| {
            let stream = this.stream_cursor(data_stream_id)?;
            let pointer = this.region.append_data_record(stream, record)?;
            this.pending_data_chunks.insert(pointer.chunk_start_block);
            Ok(pointer)
        })
    }

    /// A GC-role entry goes to `append_gc_log_entry` under exclusive maintenance:
    /// it may refresh the allocator view first and records `last_gc_commit`. Any
    /// other entry appends under the commit handle. Either way its block joins
    /// `pending_log_blocks`.
    fn append_log_entry(
        &mut self,
        transaction_stream_id: u32,
        entry: TxLogEntry,
    ) -> Result<LogAppendReceipt> {
        if entry.role()? == TxLogEntryRole::Gc {
            // GC streams keep their exclusive path (see `with_shared_storage_lock`).
            return self.append_gc_log_entry(transaction_stream_id, entry);
        }
        self.with_commit_handle(|this| {
            let stream = this.stream_cursor(transaction_stream_id)?;
            let receipt = this.region.append_log_entry(stream, entry)?;
            this.pending_log_blocks.insert(receipt.block());
            Ok(LogAppendReceipt::native(receipt))
        })
    }

    /// Checks the receipt's stream first, then marks under the commit handle; the
    /// entry's block joins `pending_log_blocks`.
    fn mark_last_log_entry_committed(
        &mut self,
        transaction_stream_id: u32,
        marker: PendingCommitLogEntry,
    ) -> Result<()> {
        marker.validate_receipt(transaction_stream_id)?;
        self.with_commit_handle(|this| {
            let stream = this.stream_cursor(transaction_stream_id)?;
            let log_block = this.region.mark_last_log_entry_committed(stream, marker)?;
            this.pending_log_blocks.insert(log_block);
            Ok(())
        })
    }

    /// Refuses a receipt that is no longer current (`validate_current` against the
    /// region's view), flushes only its block and drops that block from
    /// `pending_log_blocks`; other pending blocks wait for `flush_log`.
    fn flush_log_for(&mut self, receipt: LogAppendReceipt) -> Result<()> {
        self.with_commit_handle(|this| {
            let native = receipt.native_receipt()?;
            native.validate_current(&this.region.view())?;
            this.region.flush_log_block(native.block())?;
            this.pending_log_blocks.remove(&native.block());
            Ok(())
        })
    }

    /// Refuses a receipt that is no longer current, then fences the whole region.
    fn fence_for(&mut self, receipt: LogAppendReceipt) -> Result<()> {
        self.with_commit_handle(|this| {
            receipt
                .native_receipt()?
                .validate_current(&this.region.view())?;
            this.region.fence()
        })
    }

    /// One `flush_data_chunk` per chunk in `pending_data_chunks`, in ascending
    /// order. The set is taken and consumed as before the fix. When a chunk
    /// fails, it and every chunk the loop has not reached go back into the
    /// set (`requeue_unflushed`), so a retry still flushes them, and the error
    /// is returned; the chunks flushed before it stay out.
    fn flush_data(&mut self) -> Result<()> {
        self.with_commit_handle(|this| {
            let mut chunks = core::mem::take(&mut this.pending_data_chunks).into_iter();
            while let Some(chunk) = chunks.next() {
                if let Err(error) = this.region.flush_data_chunk(chunk) {
                    return Err(requeue_unflushed(
                        &mut this.pending_data_chunks,
                        chunk,
                        &mut chunks,
                        error,
                    ));
                }
            }
            Ok(())
        })
    }

    /// One `flush_log_block` per block in `pending_log_blocks`, in ascending
    /// order. A failure puts the failing block and every later one back, as in
    /// `flush_data`.
    fn flush_log(&mut self) -> Result<()> {
        self.with_commit_handle(|this| {
            let mut blocks = core::mem::take(&mut this.pending_log_blocks).into_iter();
            while let Some(block) = blocks.next() {
                if let Err(error) = this.region.flush_log_block(block) {
                    return Err(requeue_unflushed(
                        &mut this.pending_log_blocks,
                        block,
                        &mut blocks,
                        error,
                    ));
                }
            }
            Ok(())
        })
    }

    fn fence(&mut self) -> Result<()> {
        self.with_commit_handle(|this| this.region.fence())
    }

    fn retire_committed_linear_undo_chunk(&mut self, chunk: LinearUndoChunkId) -> Result<()> {
        self.with_commit_handle(|this| {
            ensure!(
                this.region.retire_linear_undo_chunk_generation(
                    chunk.chunk_start_block,
                    chunk.generation,
                )?,
                "linear undo cleanup target generation no longer matches durable storage"
            );
            Ok(())
        })
    }
}

impl<R> TxDurableLogTypeLayouts for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    /// Every object-publishing commit calls this. A layout this handle already
    /// saw durable returns without the operation lock and image refresh: the
    /// locked path would find it present and write nothing, and after another
    /// Store's writes its refresh is a full rebuild over every block.
    ///
    /// The answer cannot go stale. `append_type_layout_to_block` only appends
    /// and rejects a conflicting layout for a known id; the block sits in the
    /// reserved metadata blocks that rebuilds, repair and GC never touch, and
    /// growth refuses to relocate it. A new image is another storage
    /// incarnation, which `ensure_storage_incarnation` refuses here as on the
    /// locked path, and a reopened handle starts with an empty set.
    fn ensure_type_layout(&mut self, layout: &PersistentTypeLayout) -> Result<()> {
        if self.durable_type_layouts.get(&layout.id()) == Some(layout) {
            return self.ensure_storage_incarnation();
        }
        self.with_shared_allocator_lock(|this| this.region.append_type_layout_metadata(layout))?;
        self.durable_type_layouts.insert(layout.id(), layout.clone());
        Ok(())
    }

    /// Reads the layout block from the image under exclusive maintenance, not the
    /// per-handle cache `ensure_type_layout` uses.
    fn has_type_layout(&self, id: TypeLayoutId) -> Result<bool> {
        self.with_shared_storage_lock_ref(|this| {
            Ok(this.region.load_type_layout_metadata()?.contains(id))
        })
    }
}

impl<R> TxDurableLogRecovery for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    /// Recovers through `recovered_region_input` (`recover_region_with_region_index`,
    /// region 0, default options) under exclusive maintenance and passes the
    /// region's mapped source. Always true.
    fn with_recovered_region_snapshot(
        &self,
        f: &mut dyn FnMut(
            &crate::runtime::vm::RecoveredRegion,
            Option<Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>>,
        ) -> Result<()>,
    ) -> Result<bool> {
        let input = self.recovered_region_input()?;
        f(&input.recovered, Some(input.mapped_source))?;
        Ok(true)
    }

    /// `R::recover_region_snapshot` under exclusive maintenance; never `None`.
    fn recover_region_snapshot(&self) -> Result<Option<crate::runtime::vm::RecoveredRegion>> {
        self.with_shared_storage_lock_ref(|this| Ok(Some(this.region.recover_region_snapshot()?)))
    }

    fn object_data_chunk_start_for_block(&self, data_block: u32) -> Result<Option<u32>> {
        self.with_shared_storage_lock_ref(|this| {
            this.region.object_data_chunk_start_for_block(data_block)
        })
    }

    fn cloned_mapped_region_source(
        &self,
    ) -> Option<Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>> {
        DurableRegionLog::cloned_mapped_region_source(self)
    }
}

impl<R> TxDurableLogGcStream for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    fn ensure_gc_relocation_region(&self, region: u32) -> Result<()> {
        ensure!(region == 0, "GC relocation publication region mismatch");
        Ok(())
    }
    fn gc_next_relocation_txid(&mut self, region: u32) -> Result<u32> {
        ensure!(region == 0, "GC relocation region mismatch");
        self.with_shared_storage_lock(|this| {
            let stream = this.region.stream_cursor(GC_RELOCATION_STREAM);
            let previous = this.region.last_log_entry(stream)?;
            if let Some(entry) = previous {
                ensure!(
                    entry.validate_crc32()
                        && entry.role()? == TxLogEntryRole::Gc
                        && entry.tx_meta & 1 != 0,
                    "GC relocation tail has an unresolved outcome"
                );
            }
            previous
                .map_or(0, |entry| entry.version)
                .checked_add(1)
                .filter(|id| *id <= u32::MAX >> 1)
                .context("GC relocation transaction id exhausted")
        })
    }
    /// Rebuilds the allocator view under exclusive maintenance, then calls
    /// `stabilize_gc_log_history`, which takes it again.
    fn refresh_after_gc_failure(&mut self) -> Result<()> {
        // Rebuild only under the storage lock. An abandoned raw-copy claim is
        // released by successful rebuild; an existing live token stays owned.
        self.with_shared_storage_lock(|this| this.region.refresh_from_image())?;
        self.stabilize_gc_log_history()
    }
    /// Under exclusive maintenance: finds the `PAGED_GC_STREAM` and
    /// `GC_RELOCATION_STREAM` log blocks from a mapped reader of the image,
    /// flushes each block's header and fences once (no fence when there are none).
    fn stabilize_gc_log_history(&mut self) -> Result<()> {
        self.with_shared_storage_lock(|this| {
            // A failed final fence may leave a visible count in the mapping.
            // Data and entry fencing precede that count. Reflush the observed
            // GC log prefix before any recovered count authorizes a new cut,
            // alias installation or source retirement. No bytes are rewritten.
            let blocks = {
                let mapped = crate::runtime::vm::block_region::MappedGcReadBackend::from_view(
                    &this.region.view(),
                )?;
                crate::runtime::vm::block_region::discover_streams(&BlockRegionBackendView::new(
                    &mapped,
                ))?
                .into_iter()
                .filter(|stream| matches!(stream.stream_id, PAGED_GC_STREAM | GC_RELOCATION_STREAM))
                .flat_map(|stream| stream.log_blocks)
                .collect::<Vec<_>>()
            };
            for block in &blocks {
                this.region.flush_gc_log_header(*block)?;
            }
            if !blocks.is_empty() {
                this.region.fence()?;
            }
            Ok(())
        })
    }

    fn gc_last_commit_position(&self, stream: u32) -> Result<GcCommittedPosition> {
        let position = self
            .last_gc_commit
            .context("GC commit position unavailable")?;
        ensure!(
            position.stream == stream,
            "GC commit position stream mismatch"
        );
        Ok(position)
    }
}

impl<R> TxDurableLogGcPages for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    fn verify_gc_manifest_candidate(&self, candidate: GcManifestCandidate) -> Result<()> {
        self.with_shared_storage_lock_ref(|this| {
            gc_retirement::verify_candidate_in_view(
                &this.region.view(),
                this.storage_incarnation,
                candidate,
            )
        })
    }
    fn gc_storage_incarnation(&self, region: u32) -> Result<StorageIncarnation> {
        ensure!(region == 0, "GC durable region is out of bounds");
        // Fixed for this log's lifetime; every sink operation validates its
        // binding against it, so it must not take the storage lock.
        Ok(self.storage_incarnation)
    }

    fn gc_reader_regions(
        &self,
    ) -> Result<Vec<crate::runtime::vm::block_region::MappedGcReadBackend>> {
        self.with_shared_storage_lock_ref(|this| {
            Ok(vec![
                crate::runtime::vm::block_region::MappedGcReadBackend::from_view(
                    &this.region.view(),
                )?,
            ])
        })
    }

    fn read_gc_record_bytes(&self, reference: GcPageRef) -> Result<Vec<u8>> {
        ensure!(reference.region == 0, "GC durable region is out of bounds");
        self.with_shared_storage_lock_ref(|this| {
            read_gc_record_in_view(&this.region.view(), this.storage_incarnation, reference)
        })
    }

    fn scan_gc_manifests_step(
        &self,
        cursor: &mut GcManifestScanCursor,
        work: usize,
    ) -> Result<GcManifestScan> {
        ensure!(
            cursor.region == 0,
            "GC scan durable region is out of bounds"
        );
        self.with_shared_storage_lock_ref(|this| {
            scan_gc_manifests_in_view(
                &this.region.view(),
                this.storage_incarnation,
                0,
                cursor,
                work,
            )
        })
    }
}

impl<R> TxDurableLogGcCopy for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    fn next_gc_object_chunk(
        &self,
        c: &mut GcObjectChunkScanCursor,
        n: usize,
    ) -> Result<GcObjectChunkScan> {
        self.with_shared_storage_lock_ref(|this| gc_copy::next_chunk_in_region(this, c, n))
    }
    fn gc_object_chunk_record(&self, c: GcObjectChunkRef, n: u64) -> Result<GcObjectChunkRead> {
        self.with_shared_storage_lock_ref(|this| gc_copy::chunk_record_in_region(this, c, n))
    }
    fn describe_gc_object_extent(
        &self,
        location: PersistentRecoveredRecordLocation,
    ) -> Result<GcObjectExtent> {
        self.with_shared_storage_lock_ref(|this| gc_copy::describe_extent_in_region(this, location))
    }
    fn describe_gc_object_source(
        &self,
        l: PersistentRecoveredRecordLocation,
    ) -> Result<GcObjectRecordRef> {
        self.with_shared_storage_lock_ref(|this| gc_copy::describe_in_region(this, l))
    }
    fn validate_gc_object_ref(&self, r: GcObjectRecordRef) -> Result<()> {
        ensure!(r.region == 0, "GC raw copy region mismatch");
        self.with_shared_storage_lock_ref(|this| {
            let mut validation = GcObjectValidation::from_reference(r, false)?;
            while !validation
                .step(&this.region.view(), MAX_GC_COPY_INCREMENT, 1)?
                .done
            {}
            validation.finish().map(|_| ())
        })
    }
    fn gc_validate_object_step(
        &self,
        validation: &mut GcObjectValidation,
        bytes: usize,
        blocks: usize,
    ) -> Result<GcValidationProgress> {
        ensure!(
            validation.reference().region == 0,
            "GC validation region mismatch"
        );
        self.with_shared_storage_lock_ref(|this| {
            // Read actual span metadata, not the allocator's cached entries.
            // Only this selected region is mapped; no all-region Vec is built.
            let mapped = crate::runtime::vm::block_region::MappedGcReadBackend::from_view(
                &this.region.view(),
            )?;
            validation.step(&BlockRegionBackendView::new(&mapped), bytes, blocks)
        })
    }
    fn begin_gc_object_copy(&mut self, r: GcValidatedObject) -> Result<GcObjectCopy> {
        ensure!(r.reference().region == 0, "GC raw copy region mismatch");
        self.with_shared_storage_lock(|this| gc_copy::begin_in_region(this, r))
    }
    fn gc_copy_object_step(&mut self, c: &mut GcObjectCopy, n: usize) -> Result<bool> {
        self.with_shared_storage_lock(|this| gc_copy::copy_in_region(this, c, n))
    }
    fn finish_gc_object_copy(
        &mut self,
        c: &mut GcObjectCopy,
    ) -> Result<(GcValidatedObject, super::PersistentObjectRecordSource)> {
        self.with_shared_storage_lock(|this| gc_copy::finish_in_region(this, c))
    }
    fn gc_small_copy_step(
        &mut self,
        batch: &mut GcSmallCopyBatch,
        bytes: usize,
    ) -> Result<GcSmallCopyProgress> {
        ensure!(batch.region() == 0, "GC raw copy batch region mismatch");
        self.gc_small_copy_step_in_region(batch, bytes)
    }
}

impl<R> TxDurableLogGcRetirement for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    fn retire_mixed_object_chunk_step(
        &mut self,
        c: &mut GcMixedRetirementCursor,
        n: usize,
        retain: &mut dyn FnMut(GcObjectExtent) -> Result<bool>,
    ) -> Result<GcMixedRetirementReport> {
        self.with_shared_storage_lock(|this| gc_copy::retire_mixed_in_region(this, c, n, retain))
    }

    fn retire_gc_history_step(
        &mut self,
        cursor: &mut GcHistoryRetirementCursor,
        work: usize,
        retain: &mut dyn FnMut(GcPageRef) -> Result<bool>,
    ) -> Result<GcRetirementReport> {
        self.with_shared_storage_lock(|this| {
            gc_retirement::retire_history_in_region(this, cursor, work, retain)
        })
    }

    fn retire_dead_object_chunks_step(
        &mut self,
        cursor: &mut GcObjectRetirementCursor,
        work: usize,
        retain: &mut dyn FnMut(u64) -> Result<bool>,
        authority: &SourceRetirementAuthority<'_>,
    ) -> Result<GcRetirementReport> {
        self.with_shared_storage_lock(|this| {
            gc_retirement::retire_objects_in_region(this, cursor, work, retain, authority)
        })
    }

    /// Under exclusive maintenance with an image refresh first
    /// (`with_shared_allocator_lock`), and refreshes again after retiring.
    fn retire_whole_dead_object_chunks(
        &mut self,
        reachable: &[PersistentRecoveredRecordLocation],
        unreachable: &[PersistentRecoveredRecordLocation],
    ) -> Result<Vec<u32>> {
        self.with_shared_allocator_lock(|this| {
            let retired = this
                .region
                .retire_whole_dead_object_chunks(reachable, unreachable)?;
            this.region.refresh_from_image()?;
            Ok(retired)
        })
    }
}

#[cfg(test)]
impl<R> TxDurableLogTestHooks for DurableRegionLog<R>
where
    R: DurableRegionStorage,
{
    fn force_gc_stream_rollover_for_test(
        &mut self,
        stream: u32,
        logs: bool,
        data: bool,
    ) -> Result<()> {
        self.with_shared_storage_lock(|this| {
            this.region
                .force_gc_stream_rollover_for_test(stream, logs, data)
        })
    }

    fn live_log_blocks_for_test(&self) -> usize {
        let view = self.region.view();
        (0..view.num_blocks())
            .filter(|&block| {
                u32::try_from(block)
                    .ok()
                    .and_then(|block| view.block_meta(block).ok())
                    .is_some_and(|meta| {
                        meta.is_active_or_sealed().unwrap_or(false)
                            && meta.kind().ok()
                                == Some(crate::runtime::vm::block_region::GcBlockKind::Log)
                    })
            })
            .count()
    }

    fn log_entries_for_test(&self, stream_id: u32) -> Vec<TxLogEntry> {
        let mut entries = Vec::new();
        let view = self.region.view();
        for block in 1..view.num_blocks() {
            let Ok(block) = u32::try_from(block) else {
                break;
            };
            let Ok(header) = view.log_block_header(block) else {
                continue;
            };
            if header.stream_id == stream_id
                && let Ok(block_entries) = view.log_block_entries(block)
            {
                entries.extend(block_entries);
            }
        }
        entries
    }

    fn data_chunk_stream_id_for_data_block_for_test(&self, data_block: u32) -> Result<u32> {
        let view = self.region.view();
        for block in 1..view.num_blocks() {
            let chunk_start =
                u32::try_from(block).context("transaction data block index overflow")?;
            let Ok(Some(header)) = view.valid_data_chunk_header(chunk_start) else {
                continue;
            };
            let chunk_blocks = header.chunk_blocks;
            let chunk_end = chunk_start
                .checked_add(chunk_blocks)
                .context("transaction data chunk range overflow")?;
            if chunk_start <= data_block && data_block < chunk_end {
                return Ok(header.stream_id);
            }
        }
        bail!("transaction data block {data_block} is not inside a data chunk")
    }
}

impl DurableSink for TxDurableLogSink<'_> {
    fn publication_is_volatile(&self) -> bool {
        self.log.is_volatile()
    }

    fn prepare_direct_records(
        &mut self,
        lengths: &[usize],
    ) -> Result<direct_append::DirectRecordBatch> {
        self.prepare_bound_direct_records(lengths)
    }
    fn write_direct_records(
        &mut self,
        batch: direct_append::DirectRecordBatch,
        records: &[Vec<u8>],
    ) -> Result<Vec<DurableDataRecordPointer>> {
        self.write_bound_direct_records(batch, records)
    }

    fn validate_publication(&self, stream: u32, txid: u32) -> Result<()> {
        ensure!(
            stream == self.stream_id,
            "publisher differs from actual append stream"
        );
        ensure!(
            txid <= u32::MAX >> 1,
            "publication transaction ID exceeds LP encoding"
        );
        if let Some(binding) = &self.binding {
            ensure!(
                txid == binding.txid(),
                "publisher differs from bound transaction"
            );
            binding.validate(self.log)?;
        }
        Ok(())
    }
    fn quarantine_uncertain_commit(&mut self) -> Result<()> {
        if let Some(binding) = &self.binding {
            binding.mark_recovery_required()?;
        }
        Ok(())
    }
    fn append_data_record(
        &mut self,
        record: &[u8],
        data_stream: DurableDataStream,
    ) -> Result<DurableDataRecordPointer> {
        let stream = self.stream_id;
        let region = self.publication_region();
        let bound = self.binding.is_some();
        let mut pointer =
            self.publication_backend()?
                .append_data_record(stream, data_stream, record)?;
        if bound {
            pointer.durable_region_index = region;
        }
        Ok(pointer)
    }

    fn append_log_entry(
        &mut self,
        stream_id: u32,
        logical_id: u64,
        version: u32,
        tx_meta: u32,
        data_block: u32,
        data_offset: u32,
        data_block_generation: u32,
        is_final: bool,
        role: TxLogEntryRole,
    ) -> Result<LogAppendReceipt> {
        ensure!(
            stream_id == self.stream_id,
            "publisher differs from actual append stream"
        );
        let mut entry = TMemory::publication_log_entry(
            logical_id,
            version,
            tx_meta,
            data_block,
            data_offset,
            data_block_generation,
            is_final,
        )?;
        entry.set_role(role);
        entry.seal_crc32();
        if let Some(binding) = &self.binding {
            ensure!(
                tx_meta >> 1 == binding.txid(),
                "publication transaction differs from bound transaction"
            );
        }
        let stream = self.stream_id;
        let region = self.publication_region();
        let bound = self.binding.is_some();
        let receipt = self
            .publication_backend()?
            .append_log_entry(stream, entry)?;
        Ok(if bound {
            receipt.in_region(region)
        } else {
            receipt
        })
    }

    fn mark_last_log_entry_committed(&mut self, marker: PendingCommitLogEntry) -> Result<()> {
        let stream = self.stream_id;
        if let Some(binding) = &self.binding {
            ensure!(
                marker.receipt.region() == self.publication_region()
                    && marker.receipt.txid() == binding.txid(),
                "commit marker differs from publication destination or transaction"
            );
        }
        self.publication_backend()?
            .mark_last_log_entry_committed(stream, marker)
    }

    fn flush_log_for(&mut self, receipt: LogAppendReceipt) -> Result<()> {
        self.publication_backend()?.flush_log_for(receipt)
    }

    fn fence_for(&mut self, receipt: LogAppendReceipt) -> Result<()> {
        self.publication_backend()?.fence_for(receipt)
    }

    fn flush_data(&mut self) -> Result<()> {
        self.publication_backend()?.flush_data()
    }

    fn flush_log(&mut self) -> Result<()> {
        self.publication_backend()?.flush_log()
    }

    fn fence(&mut self) -> Result<()> {
        self.publication_backend()?.fence()
    }

    /// Asks the leaf backend the call would go to (bound: the selected region's
    /// `DurableRegionLog<R>`), so a region set answers for its member.
    fn flush_orders_writes(&mut self) -> Result<bool> {
        Ok(self.publication_backend()?.flush_orders_writes())
    }

    fn overwrite_object_home(&mut self, write: &ObjectHomeWrite<'_>) -> Result<()> {
        self.publication_backend()?.overwrite_object_home(write)
    }

    fn retire_committed_linear_undo_chunk(&mut self, chunk: LinearUndoChunkId) -> Result<()> {
        self.publication_backend()?
            .retire_committed_linear_undo_chunk(chunk)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DirectPublicationPlan {
    pub(crate) timestamp: u64,
    pub(crate) predecessors: BTreeMap<super::ObjectId, super::direct_address::PersistentDirectRef>,
    pub(crate) existing: BTreeMap<super::ObjectId, super::direct_address::PersistentDirectRef>,
}

pub(crate) struct StreamPublisher<'a, S> {
    sink: &'a mut S,
    stream_id: u32,
    txid: u32,
    direct_chain: Option<DirectPublicationPlan>,
}

impl<'a, S> StreamPublisher<'a, S>
where
    S: DurableSink,
{
    pub(crate) fn new(sink: &'a mut S, stream_id: u32, txid: u32) -> Self {
        Self {
            sink,
            stream_id,
            txid,
            direct_chain: None,
        }
    }

    pub(crate) fn with_direct_chain(mut self, plan: DirectPublicationPlan) -> Self {
        self.direct_chain = Some(plan);
        self
    }

    pub(crate) fn publish_tmemory_undo_before_in_place_write(
        &mut self,
        undo: &PendingGranuleUndo,
    ) -> Result<PendingCommitLogEntry> {
        self.sink.validate_publication(self.stream_id, self.txid)?;

        let record = encode_undo_data_record(undo)?;
        let pointer = self
            .sink
            .append_data_record(&record, DurableDataStream::TMemoryUndo)?;

        self.sink.flush_data()?;
        self.sink.fence()?;

        let receipt = self.sink.append_log_entry(
            self.stream_id,
            undo.logical_id,
            undo.version,
            self.txid << 1,
            pointer.data_block,
            pointer.data_offset,
            pointer.data_block_generation,
            false,
            TxLogEntryRole::TMemoryUndo,
        )?;
        ensure!(
            receipt.region() == pointer.durable_region_index,
            "data pointer region differs from actual log append region"
        );
        self.sink.flush_log()?;
        self.sink.fence()?;

        Ok(PendingCommitLogEntry {
            receipt,
            logical_id: undo.logical_id,
            version: undo.version,
            chunk_start_block: pointer.chunk_start_block,
            data_block: pointer.data_block,
            data_offset: pointer.data_offset,
            data_block_generation: pointer.data_block_generation,
            durable_region_index: pointer.durable_region_index,
            role: TxLogEntryRole::TMemoryUndo,
        })
    }

    /// Redo: make the after-image durable, then its log entry. The home is
    /// not touched until after the commit point.
    pub(crate) fn publish_tmemory_redo_before_commit(
        &mut self,
        redo: &PendingGranuleRedo,
    ) -> Result<PendingCommitLogEntry> {
        self.sink.validate_publication(self.stream_id, self.txid)?;

        let record = encode_redo_data_record(redo)?;
        let pointer = self
            .sink
            .append_data_record(&record, DurableDataStream::RedoImage)?;

        self.sink.flush_data()?;
        self.sink.fence()?;

        let receipt = self.sink.append_log_entry(
            self.stream_id,
            redo.logical_id,
            redo.version,
            self.txid << 1,
            pointer.data_block,
            pointer.data_offset,
            pointer.data_block_generation,
            false,
            TxLogEntryRole::RedoImage,
        )?;
        ensure!(
            receipt.region() == pointer.durable_region_index,
            "data pointer region differs from actual log append region"
        );
        self.sink.flush_log()?;
        self.sink.fence()?;

        Ok(PendingCommitLogEntry {
            receipt,
            logical_id: redo.logical_id,
            version: redo.version,
            chunk_start_block: pointer.chunk_start_block,
            data_block: pointer.data_block,
            data_offset: pointer.data_offset,
            data_block_generation: pointer.data_block_generation,
            durable_region_index: pointer.durable_region_index,
            role: TxLogEntryRole::RedoImage,
        })
    }

    pub(crate) fn publish_object_publication_before_commit(
        &mut self,
        pub_: &PendingPublication,
    ) -> Result<PendingCommitLogEntry> {
        #[cfg(feature = "transaction-address-offset")]
        {
            return self
                .publish_object_publications_before_commit_with_markers(core::slice::from_ref(
                    pub_,
                ))?
                .pop()
                .context("direct single publication did not produce a marker");
        }
        #[cfg(not(feature = "transaction-address-offset"))]
        {
            self.sink.validate_publication(self.stream_id, self.txid)?;

            let record = encode_data_record(pub_)?;
            let pointer = self
                .sink
                .append_data_record(&record, DurableDataStream::ObjectPublication)?;

            self.sink.flush_data()?;
            self.sink.fence()?;

            let receipt = self.sink.append_log_entry(
                self.stream_id,
                pub_.logical_id,
                pub_.version,
                self.txid << 1,
                pointer.data_block,
                pointer.data_offset,
                pointer.data_block_generation,
                false,
                TxLogEntryRole::TObjectPub,
            )?;
            ensure!(
                receipt.region() == pointer.durable_region_index,
                "data pointer region differs from actual log append region"
            );
            self.sink.flush_log()?;
            self.sink.fence()?;

            Ok(PendingCommitLogEntry {
                receipt,
                logical_id: pub_.logical_id,
                version: pub_.version,
                chunk_start_block: pointer.chunk_start_block,
                data_block: pointer.data_block,
                data_offset: pointer.data_offset,
                data_block_generation: pointer.data_block_generation,
                durable_region_index: pointer.durable_region_index,
                role: TxLogEntryRole::TObjectPub,
            })
        }
    }

    pub(crate) fn publish_object_publications_before_commit(
        &mut self,
        publications: &[PendingPublication],
    ) -> Result<Option<PendingCommitLogEntry>> {
        Ok(self
            .publish_object_publications_before_commit_with_markers(publications)?
            .last()
            .copied())
    }

    pub(crate) fn publish_object_publications_before_commit_with_markers(
        &mut self,
        publications: &[PendingPublication],
    ) -> Result<Vec<PendingCommitLogEntry>> {
        self.sink.validate_publication(self.stream_id, self.txid)?;
        if publications.is_empty() {
            return Ok(Vec::new());
        }

        #[cfg(feature = "transaction-address-offset")]
        let records = if self.sink.publication_is_volatile() {
            let mut records = Vec::with_capacity(publications.len());
            for publication in publications {
                let record = encode_data_record(publication)?;
                let pointer = self
                    .sink
                    .append_data_record(&record, DurableDataStream::ObjectPublication)?;
                records.push((publication, pointer));
            }
            records
        } else {
            let lengths = direct_graph::object_record_lengths(publications)?;
            ensure!(
                lengths.is_empty()
                    || self
                        .direct_chain
                        .as_ref()
                        .is_some_and(|plan| plan.timestamp > 0),
                "native offset objects require a prepared version-chain publication"
            );
            let batch = if lengths.is_empty() {
                None
            } else {
                Some(self.sink.prepare_direct_records(&lengths)?)
            };
            let assigned = batch.as_ref().map_or(&[][..], |batch| batch.pointers());
            let serialized =
                direct_graph::serialize_reserved_graph(publications, assigned, |id| {
                    self.direct_chain
                        .as_ref()
                        .and_then(|plan| plan.existing.get(&id).copied())
                        .with_context(|| {
                            format!(
                                "direct publication lacks a validated existing object {}",
                                id.object_index
                            )
                        })
                })?;
            let object_records = serialized
                .iter()
                .filter(|publication| direct_graph::is_object(publication))
                .map(|publication| {
                    let (_, object_index) =
                        crate::runtime::vm::unpack_object_granule_id(publication.logical_id)?;
                    let object = super::ObjectId { object_index };
                    let metadata = direct_chain_format::VersionMetadata {
                        predecessor: self
                            .direct_chain
                            .as_ref()
                            .and_then(|plan| plan.predecessors.get(&object))
                            .map_or(0, |reference| reference.as_raw()),
                        timestamp: self.direct_chain.as_ref().unwrap().timestamp,
                        publication: super::direct_chain::DirectPublicationKey {
                            stream: self.stream_id,
                            transaction: self.txid,
                        },
                    };
                    direct_chain_format::encode_version_record(
                        encode_data_record(publication)?,
                        metadata,
                    )
                })
                .collect::<Result<Vec<_>>>()?;
            let expected = assigned.to_vec();
            let actual = if let Some(batch) = batch {
                self.sink.write_direct_records(batch, &object_records)?
            } else {
                Vec::new()
            };
            ensure!(
                actual == expected,
                "direct write differs from reserved graph destinations"
            );
            let mut object_pointers = actual.into_iter();
            let mut records = Vec::with_capacity(publications.len());
            for (publication, serialized) in publications.iter().zip(&serialized) {
                let pointer = if direct_graph::is_object(publication) {
                    object_pointers
                        .next()
                        .context("direct graph destination is missing")?
                } else {
                    let record = encode_data_record(serialized)?;
                    self.sink
                        .append_data_record(&record, DurableDataStream::ObjectPublication)?
                };
                records.push((publication, pointer));
            }
            records
        };
        #[cfg(not(feature = "transaction-address-offset"))]
        let records = {
            let mut records = Vec::with_capacity(publications.len());
            for publication in publications {
                let record = encode_data_record(publication)?;
                let pointer = self
                    .sink
                    .append_data_record(&record, DurableDataStream::ObjectPublication)?;
                records.push((publication, pointer));
            }
            records
        };

        self.sink.flush_data()?;
        self.sink.fence()?;

        let mut markers = Vec::with_capacity(records.len());
        for (publication, pointer) in records {
            let receipt = self.sink.append_log_entry(
                self.stream_id,
                publication.logical_id,
                publication.version,
                self.txid << 1,
                pointer.data_block,
                pointer.data_offset,
                pointer.data_block_generation,
                false,
                TxLogEntryRole::TObjectPub,
            )?;
            ensure!(
                receipt.region() == pointer.durable_region_index,
                "data pointer region differs from actual log append region"
            );
            markers.push(PendingCommitLogEntry {
                receipt,
                logical_id: publication.logical_id,
                version: publication.version,
                chunk_start_block: pointer.chunk_start_block,
                data_block: pointer.data_block,
                data_offset: pointer.data_offset,
                data_block_generation: pointer.data_block_generation,
                durable_region_index: pointer.durable_region_index,
                role: TxLogEntryRole::TObjectPub,
            });
        }
        // The commit LP sets a bit in the last of these entries. On DAX and
        // CXL a flush only starts write-back; without this fence the commit
        // bit could reach media before the transaction's other entries. A
        // synchronous file flush is already durable and ordered, and its
        // fence is an fdatasync, so it is skipped there.
        self.sink.flush_log()?;
        if !self.sink.flush_orders_writes()? {
            self.sink.fence()?;
        }

        Ok(markers)
    }

    pub(crate) fn publish_commit_lp(&mut self, marker: PendingCommitLogEntry) -> Result<()> {
        self.publish_commit_lp_deferred_retirement(marker)?;
        if marker.role == TxLogEntryRole::TMemoryUndo {
            let _ = self
                .sink
                .retire_committed_linear_undo_chunk(LinearUndoChunkId::from_marker(marker));
        }

        Ok(())
    }

    pub(crate) fn publish_commit_lp_deferred_retirement(
        &mut self,
        marker: PendingCommitLogEntry,
    ) -> Result<()> {
        marker.validate_receipt(self.stream_id)?;
        ensure!(
            marker.receipt.txid() == self.txid,
            "commit publisher txid differs from append receipt"
        );
        let result = (|| {
            self.sink.mark_last_log_entry_committed(marker)?;
            self.sink.flush_log_for(marker.receipt)?;
            self.sink.fence_for(marker.receipt)
        })();
        if result.is_err() {
            // The final LP may have become durable despite an error. Releasing
            // an owned writer must not let a fresh transaction assume abortion.
            self.sink.quarantine_uncertain_commit()?;
        }
        result
    }

    pub(crate) fn abort_transaction(&mut self, _pubs: &[PendingPublication]) -> Result<()> {
        let _ = self.stream_id;
        Ok(())
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecordingBackendEvent {
    EnsureTypeLayout(u32),
    AppendDataRecord(DurableDataStream),
    AppendLogEntry(TxLogEntryRole),
    MarkLogEntryCommitted(TxLogEntryRole),
    FlushData,
    FlushLog,
    Fence,
    RetireCommittedLinearUndoChunk(u32),
    RetireCommittedLinearUndoChunkFailed(u32),
}

#[cfg(test)]
#[derive(Debug)]
struct RecordingTxDurableLogBackend {
    append_issuer: VolatileAppendIssuer,
    events: Arc<Mutex<Vec<RecordingBackendEvent>>>,
    next_data_block: u32,
    type_layouts: TypeLayoutRegistry,
    retire_committed_linear_undo_failures_remaining: u32,
    fail_flush_log_once: bool,
}

#[cfg(test)]
impl RecordingTxDurableLogBackend {
    fn new(events: Arc<Mutex<Vec<RecordingBackendEvent>>>) -> Self {
        Self {
            append_issuer: VolatileAppendIssuer::default(),
            events,
            next_data_block: 0,
            type_layouts: TypeLayoutRegistry::default(),
            retire_committed_linear_undo_failures_remaining: 0,
            fail_flush_log_once: false,
        }
    }

    fn new_with_retire_failure(events: Arc<Mutex<Vec<RecordingBackendEvent>>>) -> Self {
        Self::new_with_retire_failures(events, u32::MAX)
    }

    fn new_with_retire_failures(
        events: Arc<Mutex<Vec<RecordingBackendEvent>>>,
        failures_remaining: u32,
    ) -> Self {
        Self {
            retire_committed_linear_undo_failures_remaining: failures_remaining,
            ..Self::new(events)
        }
    }

    fn new_with_flush_log_failure(events: Arc<Mutex<Vec<RecordingBackendEvent>>>) -> Self {
        Self {
            fail_flush_log_once: true,
            ..Self::new(events)
        }
    }

    fn push_event(&self, event: RecordingBackendEvent) {
        self.events.lock().unwrap().push(event);
    }
}

#[cfg(test)]
impl TxDurableLogFlushOrdering for RecordingTxDurableLogBackend {}

#[cfg(test)]
impl TxDurableLogObjectHomes for RecordingTxDurableLogBackend {}

#[cfg(test)]
impl TxDurableLogDirectRecords for RecordingTxDurableLogBackend {}

#[cfg(test)]
impl TxDurableLogControl for RecordingTxDurableLogBackend {}

#[cfg(test)]
impl TxDurableLogPublication for RecordingTxDurableLogBackend {
    fn publication_is_volatile(&self) -> bool {
        true
    }
    fn prepare_publication_regions(&self) -> Result<publication_binding::PreparedRegions> {
        Ok(publication_binding::PreparedRegions::volatile())
    }
    fn publication_backend(&mut self, region: u32) -> Result<&mut dyn TxDurableLogBackend> {
        ensure!(region == 0, "recording publication region is missing");
        Ok(self)
    }
}

#[cfg(test)]
impl TxDurableLogAppend for RecordingTxDurableLogBackend {
    fn append_data_record(
        &mut self,
        _transaction_stream_id: u32,
        data_stream: DurableDataStream,
        _record: &[u8],
    ) -> Result<DurableDataRecordPointer> {
        self.push_event(RecordingBackendEvent::AppendDataRecord(data_stream));
        let data_block = self.next_data_block;
        self.next_data_block = self
            .next_data_block
            .checked_add(1)
            .context("recording backend data block overflow")?;
        Ok(DurableDataRecordPointer {
            chunk_start_block: data_block,
            data_block,
            data_offset: 0,
            data_block_generation: 0,
            durable_region_index: 0,
        })
    }

    fn append_log_entry(
        &mut self,
        transaction_stream_id: u32,
        entry: TxLogEntry,
    ) -> Result<LogAppendReceipt> {
        self.push_event(RecordingBackendEvent::AppendLogEntry(entry.role()?));
        self.append_issuer.appended(transaction_stream_id, entry)
    }

    fn mark_last_log_entry_committed(
        &mut self,
        transaction_stream_id: u32,
        marker: PendingCommitLogEntry,
    ) -> Result<()> {
        self.append_issuer.validate(transaction_stream_id, marker)?;
        self.push_event(RecordingBackendEvent::MarkLogEntryCommitted(marker.role));
        Ok(())
    }

    fn flush_data(&mut self) -> Result<()> {
        self.push_event(RecordingBackendEvent::FlushData);
        Ok(())
    }

    fn flush_log(&mut self) -> Result<()> {
        self.push_event(RecordingBackendEvent::FlushLog);
        if core::mem::take(&mut self.fail_flush_log_once) {
            bail!("recording backend flush log failure");
        }
        Ok(())
    }

    fn fence(&mut self) -> Result<()> {
        self.push_event(RecordingBackendEvent::Fence);
        Ok(())
    }

    fn retire_committed_linear_undo_chunk(&mut self, chunk: LinearUndoChunkId) -> Result<()> {
        self.push_event(RecordingBackendEvent::RetireCommittedLinearUndoChunk(
            chunk.chunk_start_block,
        ));
        if self.retire_committed_linear_undo_failures_remaining > 0 {
            self.retire_committed_linear_undo_failures_remaining -= 1;
            self.push_event(RecordingBackendEvent::RetireCommittedLinearUndoChunkFailed(
                chunk.chunk_start_block,
            ));
            bail!("recording backend post-LP cleanup failure")
        }
        Ok(())
    }
}

#[cfg(test)]
impl TxDurableLogTypeLayouts for RecordingTxDurableLogBackend {
    fn ensure_type_layout(&mut self, layout: &PersistentTypeLayout) -> Result<()> {
        self.type_layouts.insert(layout.clone())?;
        self.push_event(RecordingBackendEvent::EnsureTypeLayout(layout.id().get()));
        Ok(())
    }

    fn has_type_layout(&self, id: TypeLayoutId) -> Result<bool> {
        Ok(self.type_layouts.contains(id))
    }
}

#[cfg(test)]
impl TxDurableLogRecovery for RecordingTxDurableLogBackend {}

#[cfg(test)]
impl TxDurableLogGcStream for RecordingTxDurableLogBackend {}

#[cfg(test)]
impl TxDurableLogGcPages for RecordingTxDurableLogBackend {}

#[cfg(test)]
impl TxDurableLogGcCopy for RecordingTxDurableLogBackend {}

#[cfg(test)]
impl TxDurableLogGcRetirement for RecordingTxDurableLogBackend {}

#[cfg(test)]
impl TxDurableLogTestHooks for RecordingTxDurableLogBackend {
    fn log_entries_for_test(&self, _stream_id: u32) -> Vec<TxLogEntry> {
        Vec::new()
    }

    fn data_chunk_stream_id_for_data_block_for_test(&self, _data_block: u32) -> Result<u32> {
        bail!("recording transaction log backend has no file-backed data chunks")
    }
}

#[cfg(test)]
impl<'a, S> StreamPublisher<'a, S>
where
    S: DurableSink,
{
    fn new_for_test(sink: &'a mut S, stream_id: u32, txid: u32) -> Self {
        Self::new(sink, stream_id, txid)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DurabilityEvent {
    DataWrite,
    DataFlush,
    LogWrite,
    LogFlush,
    Fence,
}

#[cfg(test)]
#[derive(Debug, Default)]
struct RecordingDurability {
    append_issuer: VolatileAppendIssuer,
    events: Vec<DurabilityEvent>,
    tx_meta: Vec<u32>,
    roles: Vec<TxLogEntryRole>,
    next_data_block: u32,
}

#[cfg(test)]
impl RecordingDurability {
    fn final_lp_count(&self) -> usize {
        self.tx_meta
            .iter()
            .filter(|entry| (**entry & 1) != 0)
            .count()
    }

    fn non_final_log_entries_before_final_lp(&self) -> bool {
        let Some(final_index) = self.tx_meta.iter().position(|entry| (*entry & 1) != 0) else {
            return false;
        };
        self.tx_meta[..final_index]
            .iter()
            .all(|entry| (*entry & 1) == 0)
    }

    fn events(&self) -> &[DurabilityEvent] {
        &self.events
    }
}

#[cfg(test)]
#[derive(Debug, Default)]
struct RetirementFailingDurability {
    inner: RecordingDurability,
    retired_chunks: Vec<u32>,
}

#[cfg(test)]
impl DurableSink for RetirementFailingDurability {
    fn publication_is_volatile(&self) -> bool {
        self.inner.publication_is_volatile()
    }
    fn append_data_record(
        &mut self,
        record: &[u8],
        data_stream: DurableDataStream,
    ) -> Result<DurableDataRecordPointer> {
        self.inner.append_data_record(record, data_stream)
    }

    fn append_log_entry(
        &mut self,
        stream_id: u32,
        logical_id: u64,
        version: u32,
        tx_meta: u32,
        data_block: u32,
        data_offset: u32,
        data_block_generation: u32,
        is_final: bool,
        role: TxLogEntryRole,
    ) -> Result<LogAppendReceipt> {
        self.inner.append_log_entry(
            stream_id,
            logical_id,
            version,
            tx_meta,
            data_block,
            data_offset,
            data_block_generation,
            is_final,
            role,
        )
    }

    fn mark_last_log_entry_committed(&mut self, marker: PendingCommitLogEntry) -> Result<()> {
        self.inner.mark_last_log_entry_committed(marker)
    }

    fn flush_data(&mut self) -> Result<()> {
        self.inner.flush_data()
    }

    fn flush_log(&mut self) -> Result<()> {
        self.inner.flush_log()
    }

    fn fence(&mut self) -> Result<()> {
        self.inner.fence()
    }

    fn retire_committed_linear_undo_chunk(&mut self, chunk: LinearUndoChunkId) -> Result<()> {
        self.retired_chunks.push(chunk.chunk_start_block);
        bail!("post-LP cleanup failure")
    }
}

#[cfg(test)]
impl DurableSink for RecordingDurability {
    fn publication_is_volatile(&self) -> bool {
        true
    }
    fn append_data_record(
        &mut self,
        _record: &[u8],
        _data_stream: DurableDataStream,
    ) -> Result<DurableDataRecordPointer> {
        self.events.push(DurabilityEvent::DataWrite);
        let data_block = self.next_data_block;
        self.next_data_block = self
            .next_data_block
            .checked_add(1)
            .context("recording durability data block overflow")?;
        Ok(DurableDataRecordPointer {
            chunk_start_block: data_block,
            data_block,
            data_offset: 0,
            data_block_generation: 0,
            durable_region_index: 0,
        })
    }

    fn append_log_entry(
        &mut self,
        stream_id: u32,
        logical_id: u64,
        version: u32,
        tx_meta: u32,
        data_block: u32,
        data_offset: u32,
        data_block_generation: u32,
        is_final: bool,
        role: TxLogEntryRole,
    ) -> Result<LogAppendReceipt> {
        self.events.push(DurabilityEvent::LogWrite);
        let stored_tx_meta = if is_final { tx_meta | 1 } else { tx_meta & !1 };
        self.tx_meta.push(stored_tx_meta);
        self.roles.push(role);
        let mut entry =
            TxLogEntry::new(logical_id, version, stored_tx_meta, data_block, data_offset);
        entry.set_role(role);
        entry.set_data_block_generation(data_block_generation)?;
        entry.seal_crc32();
        self.append_issuer.appended(stream_id, entry)
    }

    fn mark_last_log_entry_committed(&mut self, marker: PendingCommitLogEntry) -> Result<()> {
        self.append_issuer
            .validate(marker.receipt.stream(), marker)?;
        let entry = self
            .tx_meta
            .last_mut()
            .context("recording durability commit LP requires a log entry")?;
        *entry |= 1;
        Ok(())
    }

    fn flush_data(&mut self) -> Result<()> {
        self.events.push(DurabilityEvent::DataFlush);
        Ok(())
    }

    fn flush_log(&mut self) -> Result<()> {
        self.events.push(DurabilityEvent::LogFlush);
        Ok(())
    }

    fn fence(&mut self) -> Result<()> {
        self.events.push(DurabilityEvent::Fence);
        Ok(())
    }
}

#[cfg(test)]
fn sample_publications() -> Vec<PendingPublication> {
    // These ordering fixtures need valid metadata drafts, not fabricated
    // object domains or a native reservation implementation in the recorder.
    vec![
        PendingPublication::tmemory_size(None, 0, 1, 3).unwrap(),
        PendingPublication::persistent_global_root(0, 2, [None]).unwrap(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::{
        ObjectKind, ObjectPayload, ObjectValue, ObjectValueAbi,
        config::TMemoryRegionConfig,
        object_heap::encode_object_record_for_test,
        object_heap::{TxArrayHeader, TxObjectHeader},
        type_layout::{PersistentTypeLayout, StructTraceField, TraceSlotKind, TypeLayoutId},
    };
    use crate::runtime::vm::RecoveredObjectWinner;

    const TEST_STRUCT_TYPE_LAYOUT_ID: u32 = 12;

    #[test]
    fn gc_append_uses_two_persistence_boundaries() {
        let (mut log, events) = TxDurableLog::recording_backend_for_test();
        log.append_gc_record(7, 1, 9, 0, b"batch").unwrap();
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                RecordingBackendEvent::AppendDataRecord(DurableDataStream::ObjectPublication),
                RecordingBackendEvent::FlushData,
                RecordingBackendEvent::Fence,
                RecordingBackendEvent::AppendLogEntry(TxLogEntryRole::Gc),
                RecordingBackendEvent::FlushLog,
                RecordingBackendEvent::Fence,
            ]
        );
    }

    #[test]
    fn gc_in_memory_recovery_preserves_append_order_and_rejects_duplicates() {
        let mut log = TxDurableLog::default();
        log.append_gc_record(7, 1, 9, 4, b"first").unwrap();
        log.append_gc_record(7, 2, 3, 8, b"second").unwrap();
        let records = log.recover_gc_records().unwrap();
        assert_eq!(
            records
                .iter()
                .map(|record| (record.epoch, record.sequence, record.payload.as_slice()))
                .collect::<Vec<_>>(),
            vec![(9, 4, b"first".as_slice()), (3, 8, b"second".as_slice())]
        );
        log.append_gc_record(8, 3, 9, 4, b"duplicate").unwrap();
        assert!(
            log.recover_gc_records()
                .unwrap_err()
                .to_string()
                .contains("duplicate committed GC record")
        );
    }

    #[test]
    fn gc_append_rejects_unencodable_identifiers_before_writing() {
        let (mut log, events) = TxDurableLog::recording_backend_for_test();
        assert!(log.append_gc_record(1 << 30, 1, 0, 0, b"").is_err());
        assert!(log.append_gc_record(7, 1 << 31, 0, 0, b"").is_err());
        assert!(events.lock().unwrap().is_empty());
    }

    fn append_uncommitted_gc_for_test(log: &mut TxDurableLog, stream_id: u32, txid: u32) {
        let record = RecoveredGcRecord {
            stream_id,
            txid,
            epoch: 1,
            sequence: 0,
            payload: b"incomplete".to_vec(),
        }
        .encode()
        .unwrap();
        let pointer = log
            .storage
            .append_data_record(stream_id, DurableDataStream::ObjectPublication, &record)
            .unwrap();
        let mut entry =
            TxLogEntry::new(1, txid, txid << 1, pointer.data_block, pointer.data_offset);
        entry.set_role(TxLogEntryRole::Gc);
        entry
            .set_data_block_generation(pointer.data_block_generation)
            .unwrap();
        entry.seal_crc32();
        log.storage.append_log_entry(stream_id, entry).unwrap();
        log.storage.flush_data().unwrap();
        log.storage.flush_log().unwrap();
        log.storage.fence().unwrap();
    }

    fn assert_gc_txid_collision_is_rejected(log: &mut TxDurableLog) {
        let error = log
            .append_gc_record(7, 3, 1, 1, b"must not commit prior transaction")
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("collides with an incomplete transaction")
        );
        assert_eq!(log.log_entries_for_test(7).len(), 1);
        assert!(log.recover_gc_records().unwrap().is_empty());
        log.append_gc_record(7, 4, 1, 2, b"new transaction")
            .unwrap();
        assert_eq!(
            log.recover_gc_records()
                .unwrap()
                .iter()
                .map(|record| record.sequence)
                .collect::<Vec<_>>(),
            vec![2]
        );
    }

    #[test]
    fn gc_in_memory_append_rejects_uncommitted_txid_collision() {
        let mut log = TxDurableLog::default();
        append_uncommitted_gc_for_test(&mut log, 7, 3);
        assert_gc_txid_collision_is_rejected(&mut log);
    }

    #[test]
    fn gc_file_backed_append_rejects_uncommitted_txid_collision_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("txid-collision.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
        append_uncommitted_gc_for_test(&mut log, 7, 3);
        drop(log);
        let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let empty_tail = region.alloc_log_block(7, 1).unwrap();
        region.flush_log_block(empty_tail).unwrap();
        region.fence().unwrap();
        drop(region);
        let mut reopened = TxDurableLog::open_file_backed(&path).unwrap();
        assert_gc_txid_collision_is_rejected(&mut reopened);
    }

    fn assert_gc_mixed_log_and_cleaner(log: &mut TxDurableLog) -> Vec<RecoveredGcRecord> {
        let mut publication_fixture = test_support::PublicationFixture::default();
        log.ensure_type_layout(&test_struct_type_layout()).unwrap();
        let publication = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &encode_object_record_for_test(
                41,
                7,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
            )
            .unwrap(),
        );
        let marker = {
            let binding = publication_fixture.bind_stream(&log, 7, 1).unwrap();
            #[cfg(feature = "transaction-address-offset")]
            let chain_plan = test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 1);
            #[cfg(feature = "transaction-address-offset")]
            let publisher = publisher.with_direct_chain(chain_plan);
            let mut publisher = publisher;
            let marker = publisher
                .publish_object_publication_before_commit(&publication)
                .unwrap();
            publisher.publish_commit_lp(marker).unwrap();
            marker
        };
        log.append_gc_record(
            publication_fixture.stream_id(7),
            2,
            9,
            4,
            b"graph and frontier",
        )
        .unwrap();
        let entries = log.log_entries_for_test(publication_fixture.stream_id(7));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].role().unwrap(), TxLogEntryRole::TObjectPub);
        assert_eq!(entries[1].role().unwrap(), TxLogEntryRole::Gc);
        assert_eq!(
            log.object_data_chunk_start_for_block(entries[1].data_block)
                .unwrap(),
            Some(marker.chunk_start_block)
        );
        let recovered = log.recover_region_snapshot().unwrap().unwrap();
        assert_eq!(recovered.winners.len(), 1);
        assert_eq!(
            recovered
                .materialize_selected_object_records(&[41])
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            recovered.application_frontier,
            BTreeMap::from([(publication_fixture.stream_id(7), 1)])
        );
        let records = recovered
            .materialize_selected_object_records(&[41])
            .unwrap();
        let winner = &records[0];
        let unreachable = PersistentRecoveredRecordLocation {
            object_id: crate::runtime::transaction::ObjectId { object_index: 41 },
            version: winner.version,
            data_block: winner.data_block,
            data_offset: winner.data_offset,
            record_len: winner.record_len,
        };
        assert!(
            log.retire_whole_dead_object_chunks(&[], &[unreachable])
                .unwrap()
                .is_empty()
        );
        let large = vec![0xa5; 2 * crate::runtime::vm::block_region::BLOCK_SIZE];
        log.append_gc_record(publication_fixture.stream_id(7), 3, 9, 5, &large)
            .unwrap();
        log.append_gc_record(publication_fixture.stream_id(7), 4, 10, 0, b"")
            .unwrap();
        let records = log.recover_gc_records().unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].payload, b"graph and frontier");
        assert_eq!(records[1].payload, large);
        assert!(records[2].payload.is_empty());
        records
    }

    #[test]
    fn gc_file_backed_mixed_log_survives_cleaning_and_mapped_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed-log.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
        let records = assert_gc_mixed_log_and_cleaner(&mut log);
        drop(log);
        let mut reopened = TxDurableLog::open_file_backed(&path).unwrap();
        assert_eq!(reopened.recover_gc_records().unwrap(), records);
        let recovered = reopened.recover_region_snapshot().unwrap().unwrap();
        assert_eq!(recovered.gc_records, records);
        assert_eq!(
            recovered
                .materialize_selected_object_records(&[41])
                .unwrap()
                .len(),
            1
        );
        reopened
            .append_gc_record(records[0].stream_id, 5, 10, 1, b"resumed")
            .unwrap();
        drop(reopened);
        let reopened = TxDurableLog::open_file_backed(&path).unwrap();
        assert_eq!(
            reopened
                .recover_gc_records()
                .unwrap()
                .last()
                .unwrap()
                .payload,
            b"resumed"
        );
    }

    #[test]
    fn gc_dax_mixed_log_survives_object_cleaning() {
        let mut log = TxDurableLog::create_dax_pmem_research_for_test(64).unwrap();
        assert_gc_mixed_log_and_cleaner(&mut log);
    }

    fn publish_record_for_gc_cleaner_test(
        log: &mut TxDurableLog,
        stream_id: u32,
        txid: u32,
        publication: &PendingPublication,
    ) -> PendingCommitLogEntry {
        // Parser/cleaner source construction, not an application admission test.
        test_support::publish_raw_publications_for_test(
            log,
            stream_id,
            txid,
            core::slice::from_ref(publication),
        )
        .unwrap()
        .pop()
        .unwrap()
    }

    fn assert_metadata_chunk_survives_cleaning(
        log: &mut TxDurableLog,
        old: &PendingPublication,
        new: &PendingPublication,
    ) {
        log.ensure_type_layout(&test_struct_type_layout()).unwrap();
        test_support::publish_raw_publications_for_test(
            log,
            8,
            1,
            &[test_struct_publication(41, 6, 8), old.clone()],
        )
        .unwrap();
        let object = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &encode_object_record_for_test(
                41,
                7,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
            )
            .unwrap(),
        );
        // Native direct reservations start a fresh chunk. Append metadata AFTER
        // this object, through the ordinary stream tail, to test a mixed chunk.
        let marker = publish_record_for_gc_cleaner_test(log, 7, 2, &object);
        let metadata = publish_record_for_gc_cleaner_test(log, 7, 3, new);
        assert_eq!(metadata.chunk_start_block, marker.chunk_start_block);
        let recovered = log.recover_region_snapshot().unwrap().unwrap();
        let records = recovered
            .materialize_selected_object_records(&[41])
            .unwrap();
        let winner = &records[0];
        let unreachable = PersistentRecoveredRecordLocation {
            object_id: crate::runtime::transaction::ObjectId { object_index: 41 },
            version: winner.version,
            data_block: winner.data_block,
            data_offset: winner.data_offset,
            record_len: winner.record_len,
        };
        assert!(
            log.retire_whole_dead_object_chunks(&[], &[unreachable])
                .unwrap()
                .is_empty()
        );
        let recovered = log.recover_region_snapshot().unwrap().unwrap();
        assert_eq!(
            recovered
                .winners
                .iter()
                .find(|winner| winner.logical_id == new.logical_id)
                .unwrap()
                .version,
            new.version
        );
        assert!(recovered.root_object_ids.is_empty());
    }

    #[test]
    fn gc_cleaner_preserves_null_roots_and_size_metadata_after_mapped_restart() {
        let publications = [
            (
                PendingPublication::persistent_global_root(1, 1, [Some(41)]).unwrap(),
                PendingPublication::persistent_global_root(1, 2, [None]).unwrap(),
            ),
            (
                PendingPublication::persistent_table_root(1, 1, [Some(41)]).unwrap(),
                PendingPublication::persistent_table_root(1, 2, [None]).unwrap(),
            ),
            (
                PendingPublication::tmemory_size(None, 0, 1, 3).unwrap(),
                PendingPublication::tmemory_size(None, 0, 2, 5).unwrap(),
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (index, (old, new)) in publications.iter().enumerate() {
            let path = dir.path().join(format!("metadata-{index}.bin"));
            let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
            assert_metadata_chunk_survives_cleaning(&mut log, old, new);
            drop(log);
            let reopened = TxDurableLog::open_file_backed(&path).unwrap();
            let recovered = reopened.recover_region_snapshot().unwrap().unwrap();
            assert_eq!(
                recovered
                    .winners
                    .iter()
                    .find(|winner| winner.logical_id == new.logical_id)
                    .unwrap()
                    .version,
                2
            );
            assert!(recovered.root_object_ids.is_empty());
        }
    }

    /// `flush_data` and `flush_log` keep what they did not flush pending: when
    /// a write-back fails part way, the failing chunk or block and every later
    /// one stay pending, the ones before it do not, and a retry flushes them.
    #[test]
    fn durable_region_flush_failure_keeps_unflushed_work_pending() {
        use crate::runtime::vm::block_region::{
            pmem_flush_counters_for_test as flushes, pmem_flush_fault_for_test,
        };
        let region = DaxPmemBlockRegion::new_for_test(32).unwrap();
        let mut log = DurableRegionLog::new(region, None).unwrap();
        // Three transaction streams: three data chunks and three log blocks.
        for stream in 1..=3u32 {
            let record = RecoveredGcRecord {
                stream_id: stream,
                txid: stream,
                epoch: 1,
                sequence: 0,
                payload: b"pending".to_vec(),
            }
            .encode()
            .unwrap();
            let pointer = log
                .append_data_record(stream, DurableDataStream::ObjectPublication, &record)
                .unwrap();
            let mut entry = TxLogEntry::new(
                u64::from(stream),
                stream,
                stream << 1,
                pointer.data_block,
                pointer.data_offset,
            );
            entry
                .set_data_block_generation(pointer.data_block_generation)
                .unwrap();
            entry.seal_crc32();
            log.append_log_entry(stream, entry).unwrap();
        }
        let chunks = log.pending_data_chunks.iter().copied().collect::<Vec<_>>();
        let blocks = log.pending_log_blocks.iter().copied().collect::<Vec<_>>();
        assert_eq!((chunks.len(), blocks.len()), (3, 3));
        // Write the first chunk and block back directly. They stay pending but
        // clean, so the next flush of each issues no PMEM write-back for them
        // and the injected fault hits the second.
        log.region.flush_data_chunk(chunks[0]).unwrap();
        log.region.flush_log_block(blocks[0]).unwrap();

        let fault = pmem_flush_fault_for_test::fail_nth(1);
        assert!(log.flush_data().is_err());
        drop(fault);
        let pending = log.pending_data_chunks.iter().copied().collect::<Vec<_>>();
        assert_eq!(pending, chunks[1..]);

        let fault = pmem_flush_fault_for_test::fail_nth(1);
        assert!(log.flush_log().is_err());
        drop(fault);
        let pending = log.pending_log_blocks.iter().copied().collect::<Vec<_>>();
        assert_eq!(pending, blocks[1..]);

        // A retry writes back the two chunks and two blocks left.
        let (calls, _) = flushes::snapshot();
        log.flush_data().unwrap();
        log.flush_log().unwrap();
        assert!(flushes::snapshot().0 >= calls + 4);
        assert!(log.pending_data_chunks.is_empty());
        assert!(log.pending_log_blocks.is_empty());
        log.fence().unwrap();
    }

    #[test]
    fn gc_dax_cleaner_preserves_null_root_metadata() {
        let mut log = TxDurableLog::create_dax_pmem_research_for_test(32).unwrap();
        assert_metadata_chunk_survives_cleaning(
            &mut log,
            &PendingPublication::persistent_global_root(1, 1, [Some(41)]).unwrap(),
            &PendingPublication::persistent_global_root(1, 2, [None]).unwrap(),
        );
    }

    #[test]
    fn gc_cleaner_reclaims_chunk_with_superseded_root_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("superseded-root.bin");
        let mut file = TxDurableLog::create_file_backed(&path, 32).unwrap();
        let mut dax = TxDurableLog::create_dax_pmem_research_for_test(32).unwrap();
        for log in [&mut file, &mut dax] {
            log.ensure_type_layout(&test_struct_type_layout()).unwrap();
            let object = PendingPublication::persistent_object_for_test(
                PackedGranuleDomain::TStruct,
                41,
                7,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &encode_object_record_for_test(
                    41,
                    7,
                    TEST_STRUCT_TYPE_LAYOUT_ID,
                    &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
                )
                .unwrap(),
            );
            // Keep the original two source commits and real mixed-chunk
            // geometry: object first, then its physical root in the same tail.
            let marker = publish_record_for_gc_cleaner_test(log, 7, 1, &object);
            let old = publish_record_for_gc_cleaner_test(
                log,
                7,
                2,
                &PendingPublication::persistent_global_root(1, 1, [Some(41)]).unwrap(),
            );
            assert_eq!(old.chunk_start_block, marker.chunk_start_block);
            publish_record_for_gc_cleaner_test(
                log,
                8,
                3,
                &PendingPublication::persistent_global_root(1, 2, [None]).unwrap(),
            );
            let recovered = log.recover_region_snapshot().unwrap().unwrap();
            let records = recovered
                .materialize_selected_object_records(&[41])
                .unwrap();
            let winner = &records[0];
            let unreachable = PersistentRecoveredRecordLocation {
                object_id: crate::runtime::transaction::ObjectId { object_index: 41 },
                version: winner.version,
                data_block: winner.data_block,
                data_offset: winner.data_offset,
                record_len: winner.record_len,
            };
            assert_eq!(
                log.retire_whole_dead_object_chunks(&[], &[unreachable])
                    .unwrap(),
                vec![old.chunk_start_block]
            );
            let recovered = log.recover_region_snapshot().unwrap().unwrap();
            assert!(
                recovered
                    .materialize_reachable_objects()
                    .unwrap()
                    .is_empty()
            );
            assert!(recovered.root_object_ids.is_empty());
            assert_eq!(
                recovered.application_frontier,
                BTreeMap::from([(7, 2), (8, 1)])
            );
        }
        drop(file);
        let reopened = TxDurableLog::open_file_backed(&path).unwrap();
        let recovered = reopened.recover_region_snapshot().unwrap().unwrap();
        assert!(recovered.root_object_ids.is_empty());
        assert!(
            recovered
                .materialize_reachable_objects()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn gc_application_frontier_survives_object_retirement_and_mapped_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frontier.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
        log.ensure_type_layout(&test_struct_type_layout()).unwrap();
        let object = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &encode_object_record_for_test(
                41,
                7,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
            )
            .unwrap(),
        );
        let marker = publish_record_for_gc_cleaner_test(&mut log, 7, 1, &object);
        let recovered = log.recover_region_snapshot().unwrap().unwrap();
        let records = recovered
            .materialize_selected_object_records(&[41])
            .unwrap();
        let winner = &records[0];
        let unreachable = PersistentRecoveredRecordLocation {
            object_id: crate::runtime::transaction::ObjectId { object_index: 41 },
            version: winner.version,
            data_block: winner.data_block,
            data_offset: winner.data_offset,
            record_len: winner.record_len,
        };
        assert_eq!(
            log.retire_whole_dead_object_chunks(&[], &[unreachable])
                .unwrap(),
            vec![marker.chunk_start_block]
        );
        let recovered = log.recover_region_snapshot().unwrap().unwrap();
        assert!(
            recovered
                .materialize_reachable_objects()
                .unwrap()
                .is_empty()
        );
        assert_eq!(recovered.application_frontier, BTreeMap::from([(7, 1)]));
        log.append_gc_record(7, 2, 1, 0, b"checkpoint").unwrap();
        publish_record_for_gc_cleaner_test(
            &mut log,
            7,
            3,
            &PendingPublication::tmemory_size(None, 0, 1, 5).unwrap(),
        );
        publish_record_for_gc_cleaner_test(
            &mut log,
            8,
            4,
            &PendingPublication::persistent_global_root(1, 1, [None]).unwrap(),
        );
        drop(log);
        let reopened = TxDurableLog::open_file_backed(&path).unwrap();
        let recovered = reopened.recover_region_snapshot().unwrap().unwrap();
        assert_eq!(
            recovered.application_frontier,
            BTreeMap::from([(7, 2), (8, 1)])
        );
        assert_eq!(recovered.gc_records.len(), 1);
    }

    #[test]
    fn gc_file_backed_restart_ignores_uncommitted_batch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("uncommitted-log.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
        log.append_gc_record(7, 1, 1, 0, b"committed").unwrap();
        for sequence in 1..=2 {
            let record = RecoveredGcRecord {
                stream_id: 7,
                txid: 2,
                epoch: 1,
                sequence,
                payload: b"unfinished".to_vec(),
            }
            .encode()
            .unwrap();
            let pointer = log
                .storage
                .append_data_record(7, DurableDataStream::ObjectPublication, &record)
                .unwrap();
            let mut entry = TxLogEntry::new(1, 2, 2 << 1, pointer.data_block, pointer.data_offset);
            entry.set_role(TxLogEntryRole::Gc);
            entry
                .set_data_block_generation(pointer.data_block_generation)
                .unwrap();
            entry.seal_crc32();
            log.storage.append_log_entry(7, entry).unwrap();
        }
        log.storage.flush_data().unwrap();
        log.storage.flush_log().unwrap();
        log.storage.fence().unwrap();
        drop(log);
        let mut reopened = TxDurableLog::open_file_backed(&path).unwrap();
        assert_eq!(reopened.recover_gc_records().unwrap().len(), 1);
        reopened
            .append_gc_record(7, 3, 1, 3, b"next batch")
            .unwrap();
        assert_eq!(
            reopened
                .recover_gc_records()
                .unwrap()
                .iter()
                .map(|record| record.sequence)
                .collect::<Vec<_>>(),
            vec![0, 3]
        );
    }

    fn first_active_linear_undo_chunk_for_test(path: &Path) -> (u32, u32) {
        let region =
            crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_for_test(path)
                .unwrap();
        for block in 0..region.view().num_blocks() {
            let block = u32::try_from(block).unwrap();
            let Ok(entries) = region.view().log_block_entries(block) else {
                continue;
            };
            for entry in entries {
                if entry.role().unwrap() != TxLogEntryRole::TMemoryUndo {
                    continue;
                }
                let meta = region.block_meta(entry.data_block).unwrap();
                if meta.is_active_or_sealed().unwrap() {
                    return (meta.chunk_start, meta.generation);
                }
            }
        }
        panic!("expected an active linear undo chunk");
    }

    fn sample_struct_type_layout(id: u32, fingerprint: u64) -> PersistentTypeLayout {
        PersistentTypeLayout::Struct {
            id: TypeLayoutId::new(id).unwrap(),
            fingerprint,
            body_size: 16,
            fields: vec![
                StructTraceField {
                    field_index: 0,
                    field_offset: 0,
                    value_size: 8,
                    kind: TraceSlotKind::ObjectRef,
                },
                StructTraceField {
                    field_index: 1,
                    field_offset: 8,
                    value_size: 4,
                    kind: TraceSlotKind::Scalar,
                },
            ],
        }
    }

    fn scalar_struct_type_layout_for_test(id: u32, body_size: u32) -> PersistentTypeLayout {
        PersistentTypeLayout::Struct {
            id: TypeLayoutId::new(id).unwrap(),
            fingerprint: (u64::from(id) << 32) | u64::from(body_size),
            body_size,
            fields: vec![],
        }
    }

    fn test_struct_type_layout() -> PersistentTypeLayout {
        PersistentTypeLayout::Struct {
            id: TypeLayoutId::new(TEST_STRUCT_TYPE_LAYOUT_ID).unwrap(),
            fingerprint: 0x7478_5f74_6573_740c,
            body_size: 4,
            fields: vec![StructTraceField {
                field_index: 0,
                field_offset: 0,
                value_size: 4,
                kind: TraceSlotKind::Scalar,
            }],
        }
    }

    fn test_struct_publication(object_index: u64, version: u32, value: i32) -> PendingPublication {
        PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            object_index,
            version,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &encode_object_record_for_test(
                object_index,
                version,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &ObjectPayload::Struct(vec![ObjectValue::I32(value)]),
            )
            .unwrap(),
        )
    }

    fn publish_sample_publications_with_lp<S>(publisher: &mut StreamPublisher<'_, S>) -> Result<()>
    where
        S: DurableSink,
    {
        let publications = sample_publications();
        let marker = publisher.publish_object_publications_before_commit(&publications)?;
        if let Some(marker) = marker {
            publisher.publish_commit_lp(marker)?;
        }
        Ok(())
    }

    #[test]
    fn commit_publishes_only_the_last_entry_with_lp() {
        let mut recorder = RecordingDurability::default();
        let mut publisher = StreamPublisher::new_for_test(&mut recorder, 4, 21);
        publish_sample_publications_with_lp(&mut publisher).unwrap();

        assert_eq!(recorder.tx_meta.len(), sample_publications().len());
        assert_eq!(recorder.final_lp_count(), 1);
        assert!(recorder.non_final_log_entries_before_final_lp());
    }

    #[test]
    fn commit_orders_data_before_final_lp() {
        let mut recorder = RecordingDurability::default();
        let mut publisher = StreamPublisher::new_for_test(&mut recorder, 4, 99);
        publish_sample_publications_with_lp(&mut publisher).unwrap();

        let data_write_count = sample_publications().len();
        assert!(
            recorder.events()[..data_write_count]
                .iter()
                .all(|event| *event == DurabilityEvent::DataWrite)
        );
        assert_eq!(
            &recorder.events()[data_write_count..data_write_count + 2],
            &[DurabilityEvent::DataFlush, DurabilityEvent::Fence]
        );
        assert_eq!(recorder.events().last(), Some(&DurabilityEvent::Fence));
    }

    #[test]
    fn abort_does_not_publish_lp() {
        let mut recorder = RecordingDurability::default();
        let mut publisher = StreamPublisher::new_for_test(&mut recorder, 5, 12);
        publisher.abort_transaction(&sample_publications()).unwrap();
        assert_eq!(recorder.final_lp_count(), 0);
    }

    #[test]
    fn tmemory_undo_is_durable_before_in_place_write() {
        let mut recorder = RecordingDurability::default();
        let mut publisher = StreamPublisher::new_for_test(&mut recorder, 5, 12);
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![9, 8, 7, 6]);

        publisher
            .publish_tmemory_undo_before_in_place_write(&undo)
            .unwrap();

        assert_eq!(
            recorder.events(),
            &[
                DurabilityEvent::DataWrite,
                DurabilityEvent::DataFlush,
                DurabilityEvent::Fence,
                DurabilityEvent::LogWrite,
                DurabilityEvent::LogFlush,
                DurabilityEvent::Fence,
            ]
        );
        assert_eq!(recorder.final_lp_count(), 0);
        assert_eq!(recorder.roles, vec![TxLogEntryRole::TMemoryUndo]);
    }

    #[test]
    fn tmemory_undo_only_commit_publishes_final_lp_without_new_data() {
        let mut recorder = RecordingDurability::default();
        let mut publisher = StreamPublisher::new_for_test(&mut recorder, 5, 12);
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![9, 8, 7, 6]);

        let marker = publisher
            .publish_tmemory_undo_before_in_place_write(&undo)
            .unwrap();
        publisher.publish_commit_lp(marker).unwrap();

        assert_eq!(
            recorder.events(),
            &[
                DurabilityEvent::DataWrite,
                DurabilityEvent::DataFlush,
                DurabilityEvent::Fence,
                DurabilityEvent::LogWrite,
                DurabilityEvent::LogFlush,
                DurabilityEvent::Fence,
                DurabilityEvent::LogFlush,
                DurabilityEvent::Fence,
            ]
        );
        assert_eq!(recorder.final_lp_count(), 1);
        assert_eq!(recorder.roles, vec![TxLogEntryRole::TMemoryUndo]);
    }

    #[test]
    fn publish_commit_lp_succeeds_when_post_lp_linear_undo_retirement_fails() {
        let mut durability = RetirementFailingDurability::default();
        let mut publisher = StreamPublisher::new_for_test(&mut durability, 5, 12);
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![9, 8, 7, 6]);

        let marker = publisher
            .publish_tmemory_undo_before_in_place_write(&undo)
            .unwrap();
        assert!(publisher.publish_commit_lp(marker).is_ok());
        assert_eq!(durability.retired_chunks, vec![marker.chunk_start_block]);
        assert_eq!(durability.inner.final_lp_count(), 1);
    }

    #[test]
    fn object_publication_before_commit_does_not_publish_lp() {
        let mut recorder = RecordingDurability::default();
        let mut publisher = StreamPublisher::new_for_test(&mut recorder, 5, 12);
        let publication = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            12,
            &encode_object_record_for_test(
                41,
                7,
                12,
                &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
            )
            .unwrap(),
        );

        let marker = publisher
            .publish_object_publication_before_commit(&publication)
            .unwrap();

        assert_eq!(marker.logical_id, publication.logical_id);
        assert_eq!(marker.version, publication.version);
        assert_eq!(marker.role, TxLogEntryRole::TObjectPub);
        assert_eq!(recorder.final_lp_count(), 0);
        assert_eq!(recorder.roles, vec![TxLogEntryRole::TObjectPub]);
    }

    #[test]
    fn tx_durable_log_sink_preserves_non_zero_data_block_generation() {
        let mut log = TxDurableLog::default();

        {
            let mut sink = log.stream_sink(7);
            sink.append_log_entry(
                7,
                0x1000_0000_0000_002a,
                3,
                11 << 1,
                9,
                64,
                17,
                true,
                TxLogEntryRole::TMemoryUndo,
            )
            .unwrap();
        }

        let entries = log.log_entries_for_test(7);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].data_block_generation(), 17);
        assert_eq!(entries[0].role().unwrap(), TxLogEntryRole::TMemoryUndo);
        assert!(entries[0].validate_crc32());
    }

    #[test]
    fn file_backed_object_publication_without_lp_is_not_committed() {
        let mut publication_fixture = test_support::PublicationFixture::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
        let publication = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            12,
            &encode_object_record_for_test(
                41,
                7,
                12,
                &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
            )
            .unwrap(),
        );

        {
            let binding = publication_fixture.bind_stream(&log, 12, 12).unwrap();
            #[cfg(feature = "transaction-address-offset")]
            let chain_plan = test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 12);
            #[cfg(feature = "transaction-address-offset")]
            let publisher = publisher.with_direct_chain(chain_plan);
            let mut publisher = publisher;
            publisher
                .publish_object_publication_before_commit(&publication)
                .unwrap();
        }
        drop(log);

        let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
        assert!(recovered.object_winners.is_empty());
    }

    #[test]
    fn file_backed_publisher_stamps_data_block_generation_on_log_entry() {
        let mut publication_fixture = test_support::PublicationFixture::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("generation-log.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 64).unwrap();
        let binding = publication_fixture.bind_stream(&log, 7, 11).unwrap();
        #[cfg(feature = "transaction-address-offset")]
        let chain_plan = test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
        let mut sink = log.bound_stream_sink(&binding).unwrap();
        let publisher = StreamPublisher::new(&mut sink, binding.stream_id(), 11);
        #[cfg(feature = "transaction-address-offset")]
        let publisher = publisher.with_direct_chain(chain_plan);
        let mut publisher = publisher;

        let publication = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            1,
            12,
            &encode_object_record_for_test(
                41,
                1,
                12,
                &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
            )
            .unwrap(),
        );
        let marker = publisher
            .publish_object_publication_before_commit(&publication)
            .unwrap();
        publisher.publish_commit_lp(marker).unwrap();

        let entries = log.log_entries_for_test(publication_fixture.stream_id(7));

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].data_block_generation(), 0);
        assert_eq!(entries[0].tx_meta & 1, 1);
        assert_eq!(entries[0].role().unwrap(), TxLogEntryRole::TObjectPub);
    }

    #[test]
    fn file_backed_durable_log_persists_type_layout_metadata_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let layout = sample_struct_type_layout(101, 0x0101_0202_0303_0404);
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();

        assert!(!log.has_type_layout(layout.id()).unwrap());

        log.ensure_type_layout(&layout).unwrap();
        log.ensure_type_layout(&layout).unwrap();

        assert!(log.has_type_layout(layout.id()).unwrap());
        drop(log);

        let region =
            crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_for_test(&path)
                .unwrap();
        let registry = region.load_type_layout_metadata().unwrap();
        let layouts = registry.iter().cloned().collect::<Vec<_>>();

        assert_eq!(layouts, vec![layout]);
    }

    #[test]
    fn file_backed_durable_log_rejects_conflicting_type_layout_for_existing_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let original = sample_struct_type_layout(102, 0x1111_2222_3333_4444);
        let conflicting = sample_struct_type_layout(102, 0x5555_6666_7777_8888);
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();

        log.ensure_type_layout(&original).unwrap();
        let err = log
            .ensure_type_layout(&conflicting)
            .unwrap_err()
            .to_string();

        assert!(err.contains("conflicting persistent type layout for id 102"));
    }

    /// Every commit that publishes an object ensures its type layout. Once a
    /// handle has made a layout durable, ensuring it again must not take the
    /// exclusive allocator lock and refresh the image: after another handle
    /// of the same file wrote, that refresh is a full rebuild over every
    /// block, paid per commit by every Store sharing the file.
    #[test]
    fn durable_type_layout_is_not_refreshed_again_after_foreign_store() {
        use crate::runtime::vm::block_region::image_refresh_counter;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let allocator_lock = Arc::new(Mutex::new(()));
        let layout = sample_struct_type_layout(111, 0x0111_0111_0111_0111);
        let foreign = sample_struct_type_layout(112, 0x0112_0112_0112_0112);
        let conflicting = sample_struct_type_layout(111, 0x0999_0999_0999_0999);
        let mut first =
            TxDurableLog::create_file_backed_with_allocator_lock(&path, 64, allocator_lock.clone())
                .unwrap();
        let mut second =
            TxDurableLog::open_file_backed_with_allocator_lock(&path, allocator_lock).unwrap();

        first.ensure_type_layout(&layout).unwrap();
        // A store by another handle: `first`'s next refresh would rebuild.
        second.ensure_type_layout(&foreign).unwrap();
        let _ = image_refresh_counter::take();
        for _ in 0..4 {
            first.ensure_type_layout(&layout).unwrap();
        }
        let (skipped, rebuilt) = image_refresh_counter::take();
        assert_eq!(
            (skipped, rebuilt),
            (0, 0),
            "an already-durable layout refreshed the image ({skipped} skipped, {rebuilt} rebuilt)"
        );

        // A layout only another handle made durable takes the locked path,
        // which finds it present and writes nothing.
        first.ensure_type_layout(&foreign).unwrap();
        let (skipped, rebuilt) = image_refresh_counter::take();
        assert!(skipped + rebuilt > 0, "unknown layout skipped the locked path");
        // A known id never vouches for a different layout under that id.
        let err = first
            .ensure_type_layout(&conflicting)
            .unwrap_err()
            .to_string();
        assert!(err.contains("conflicting persistent type layout for id 111"));
        drop(first);
        drop(second);

        // A new handle knows nothing and takes the locked path again.
        let mut reopened = TxDurableLog::open_file_backed(&path).unwrap();
        let _ = image_refresh_counter::take();
        reopened.ensure_type_layout(&layout).unwrap();
        let (skipped, rebuilt) = image_refresh_counter::take();
        assert!(
            skipped + rebuilt > 0,
            "a reopened handle trusted a layout it never ensured"
        );
        drop(reopened);

        let region =
            crate::runtime::vm::block_region::FileBackedMemoryBlockRegion::open_for_test(&path)
                .unwrap();
        let layouts = region
            .load_type_layout_metadata()
            .unwrap()
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(layouts, vec![layout, foreign]);
    }

    #[test]
    fn transaction_durable_log_can_publish_multiple_undo_records_with_one_lp() {
        let mut log = TxDurableLog::default();
        let first = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![1, 2, 3, 4]);
        let second = PendingGranuleUndo::tmemory(0x1000_0000_1000_002a, 8, vec![5, 6, 7, 8]);

        let first_marker = {
            let mut sink = log.stream_sink(12);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 12, 12);
            publisher
                .publish_tmemory_undo_before_in_place_write(&first)
                .unwrap()
        };
        let second_marker = {
            let mut sink = log.stream_sink(12);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 12, 12);
            publisher
                .publish_tmemory_undo_before_in_place_write(&second)
                .unwrap()
        };
        {
            let mut sink = log.stream_sink(12);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 12, 12);
            publisher.publish_commit_lp(second_marker).unwrap();
        }

        let entries = log.log_entries_for_test(12);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].logical_id, first_marker.logical_id);
        assert_eq!(entries[1].logical_id, second_marker.logical_id);
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.tx_meta & 1 != 0)
                .count(),
            1
        );
        assert!(entries[1].tx_meta & 1 != 0);
        assert!(entries.iter().all(TxLogEntry::validate_crc32));
    }

    #[test]
    fn file_backed_transaction_log_recovers_committed_tmemory_undo_as_no_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
        let first = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![1, 2, 3, 4]);
        let second = PendingGranuleUndo::tmemory(0x1000_0000_1000_002a, 8, vec![5, 6, 7, 8]);

        let final_marker = {
            let mut sink = log.stream_sink(12);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 12, 12);
            publisher
                .publish_tmemory_undo_before_in_place_write(&first)
                .unwrap();
            publisher
                .publish_tmemory_undo_before_in_place_write(&second)
                .unwrap()
        };
        {
            let mut sink = log.stream_sink(12);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 12, 12);
            publisher.publish_commit_lp(final_marker).unwrap();
        }
        drop(log);

        let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
        assert!(recovered.tmemory_undo_rollbacks.is_empty());
    }

    #[test]
    fn file_backed_transaction_log_recovers_loose_tmemory_undo_as_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![1, 2, 3, 4]);

        {
            let mut sink = log.stream_sink(12);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 12, 12);
            publisher
                .publish_tmemory_undo_before_in_place_write(&undo)
                .unwrap();
        }
        drop(log);

        let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
        assert_eq!(recovered.tmemory_undo_rollbacks.len(), 1);
        assert_eq!(
            recovered.tmemory_undo_rollbacks[0].old_granule_bytes,
            vec![1, 2, 3, 4]
        );
    }

    #[test]
    fn file_backed_transaction_log_commits_object_pub_and_tmemory_undo_with_one_lp() {
        let mut publication_fixture = test_support::PublicationFixture::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
        log.ensure_type_layout(&test_struct_type_layout()).unwrap();
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![1, 2, 3, 4]);
        let publication = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &encode_object_record_for_test(
                41,
                7,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
            )
            .unwrap(),
        );

        let object_marker = {
            let binding = publication_fixture.bind_stream(&log, 12, 12).unwrap();
            #[cfg(feature = "transaction-address-offset")]
            let chain_plan = test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 12);
            #[cfg(feature = "transaction-address-offset")]
            let publisher = publisher.with_direct_chain(chain_plan);
            let mut publisher = publisher;
            publisher
                .publish_tmemory_undo_before_in_place_write(&undo)
                .unwrap();
            publisher
                .publish_object_publication_before_commit(&publication)
                .unwrap()
        };
        {
            let binding = publication_fixture.bind_stream(&log, 12, 12).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let mut publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 12);
            publisher.publish_commit_lp(object_marker).unwrap();
        }
        assert_eq!(
            {
                let entries = log.log_entries_for_test(publication_fixture.stream_id(12));
                assert_eq!(entries.len(), 2);
                entries
                    .iter()
                    .filter(|entry| entry.tx_meta & 1 != 0)
                    .count()
            },
            1
        );
        drop(log);

        let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
        assert_eq!(recovered.object_winners.len(), 1);
        assert_eq!(recovered.object_winners[0].object_id, 41);
        assert!(recovered.tmemory_undo_rollbacks.is_empty());
    }

    #[test]
    fn dax_pmem_durable_region_log_recovers_object_publication() {
        let mut publication_fixture = test_support::PublicationFixture::default();
        let mut log = TxDurableLog::create_dax_pmem_research_for_test(32).unwrap();
        log.ensure_type_layout(&test_struct_type_layout()).unwrap();
        let publication = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &encode_object_record_for_test(
                41,
                7,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
            )
            .unwrap(),
        );

        let marker = {
            let binding = publication_fixture.bind_stream(&log, 12, 12).unwrap();
            #[cfg(feature = "transaction-address-offset")]
            let chain_plan = test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 12);
            #[cfg(feature = "transaction-address-offset")]
            let publisher = publisher.with_direct_chain(chain_plan);
            let mut publisher = publisher;
            publisher
                .publish_object_publication_before_commit(&publication)
                .unwrap()
        };
        {
            let binding = publication_fixture.bind_stream(&log, 12, 12).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let mut publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 12);
            publisher.publish_commit_lp(marker).unwrap();
        }

        let recovered = log.recover_region_snapshot().unwrap().unwrap();
        let object_winners = recovered
            .materialize_selected_object_records(&[41])
            .unwrap();
        assert_eq!(object_winners.len(), 1);
        assert_eq!(object_winners[0].object_id, 41);
        assert!(
            recovered
                .type_layouts
                .contains(test_struct_type_layout().id())
        );
    }

    #[test]
    fn dax_pmem_log_rebuilds_stream_cursor_after_retiring_undo_chunk() {
        let mut log = TxDurableLog::create_dax_pmem_research_for_test(32).unwrap();
        let mut locations = BTreeSet::new();

        for iteration in 0..2u64 {
            let undo = PendingGranuleUndo::tmemory(
                0x1000_0000_0000_5000 + iteration,
                u32::try_from(iteration).unwrap(),
                vec![u8::try_from(iteration).unwrap(); 64],
            );
            let marker = {
                let mut sink = log.stream_sink(14);
                let mut publisher = StreamPublisher::new_for_test(&mut sink, 14, 14);
                publisher
                    .publish_tmemory_undo_before_in_place_write(&undo)
                    .unwrap()
            };
            {
                let mut sink = log.stream_sink(14);
                let mut publisher = StreamPublisher::new_for_test(&mut sink, 14, 14);
                publisher.publish_commit_lp(marker).unwrap();
            }
            assert!(
                locations.insert((marker.chunk_start_block, marker.data_block_generation)),
                "retired DAX undo chunk generation was reused: {marker:?}"
            );
        }

        let recovered = log.recover_region_snapshot().unwrap().unwrap();
        assert!(recovered.tmemory_undo_rollbacks.is_empty());
    }

    #[test]
    fn in_memory_durable_log_snapshot_callback_reports_absent_recovery() {
        let log = TxDurableLog::default();
        let mut called = false;

        let consumed = log
            .with_recovered_region_snapshot(&mut |_, _| {
                called = true;
                Ok(())
            })
            .unwrap();

        assert!(!consumed);
        assert!(!called);
    }

    #[test]
    fn dax_pmem_durable_region_log_snapshot_callback_exposes_mapped_source() {
        let mut publication_fixture = test_support::PublicationFixture::default();
        let mut log = TxDurableLog::create_dax_pmem_research_for_test(32).unwrap();
        log.ensure_type_layout(&test_struct_type_layout()).unwrap();
        let expected_record = encode_object_record_for_test(
            41,
            7,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        )
        .unwrap();
        let publication = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &expected_record,
        );

        let marker = {
            let binding = publication_fixture.bind_stream(&log, 12, 12).unwrap();
            #[cfg(feature = "transaction-address-offset")]
            let chain_plan = test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 12);
            #[cfg(feature = "transaction-address-offset")]
            let publisher = publisher.with_direct_chain(chain_plan);
            let mut publisher = publisher;
            publisher
                .publish_object_publication_before_commit(&publication)
                .unwrap()
        };
        {
            let binding = publication_fixture.bind_stream(&log, 12, 12).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let mut publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 12);
            publisher.publish_commit_lp(marker).unwrap();
        }

        let mut consumed = false;
        let mut recovered_record = None;
        log.with_recovered_region_snapshot(&mut |recovered, mapped_source| {
            let mapped_source = mapped_source.expect("mapped durable log backend");
            let winner = recovered
                .materialize_selected_object_records(&[41])?
                .into_iter()
                .find(|winner| winner.object_id == 41)
                .expect("recovered object winner");
            winner.with_source_record_bytes(mapped_source.as_ref(), &mut |bytes| {
                recovered_record = Some(bytes.to_vec());
                Ok(())
            })?;
            consumed = true;
            Ok(())
        })
        .unwrap();

        assert!(consumed);
        let expected = test_support::encode_persisted_publications_for_test(
            &[publication],
            &[DurableDataRecordPointer {
                chunk_start_block: marker.chunk_start_block,
                data_block: marker.data_block,
                data_offset: marker.data_offset,
                data_block_generation: marker.data_block_generation,
                durable_region_index: marker.durable_region_index,
            }],
            |_| bail!("scalar fixture has no outside graph edges"),
        )
        .unwrap()
        .remove(0)
        .payload;
        assert_eq!(recovered_record, Some(expected));
    }

    #[test]
    fn dax_pmem_durable_log_retires_dead_object_chunk_and_reuses_generation() {
        let mut publication_fixture = test_support::PublicationFixture::default();
        let mut log = TxDurableLog::create_dax_pmem_research_for_test(32).unwrap();
        log.ensure_type_layout(&test_struct_type_layout()).unwrap();
        let first_publication = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &encode_object_record_for_test(
                41,
                7,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
            )
            .unwrap(),
        );

        let first_marker = {
            let binding = publication_fixture.bind_stream(&log, 12, 12).unwrap();
            #[cfg(feature = "transaction-address-offset")]
            let chain_plan = test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 12);
            #[cfg(feature = "transaction-address-offset")]
            let publisher = publisher.with_direct_chain(chain_plan);
            let mut publisher = publisher;
            let marker = publisher
                .publish_object_publication_before_commit(&first_publication)
                .unwrap();
            publisher.publish_commit_lp(marker).unwrap();
            marker
        };

        let recovered = log.recover_region_snapshot().unwrap().unwrap();
        let first_winner = recovered
            .materialize_selected_object_records(&[41])
            .unwrap()
            .into_iter()
            .find(|winner| winner.object_id == 41)
            .unwrap();
        let retired = log
            .retire_whole_dead_object_chunks(
                &[],
                &[PersistentRecoveredRecordLocation {
                    object_id: crate::runtime::transaction::ObjectId { object_index: 41 },
                    version: first_winner.version,
                    data_block: first_winner.data_block,
                    data_offset: first_winner.data_offset,
                    record_len: first_winner.record_len,
                }],
            )
            .unwrap();

        assert_eq!(retired, vec![first_marker.chunk_start_block]);

        let second_publication = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            42,
            1,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &encode_object_record_for_test(
                42,
                1,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
            )
            .unwrap(),
        );
        let second_marker = {
            let binding = publication_fixture.bind_stream(&log, 13, 13).unwrap();
            #[cfg(feature = "transaction-address-offset")]
            let chain_plan = test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 13);
            #[cfg(feature = "transaction-address-offset")]
            let publisher = publisher.with_direct_chain(chain_plan);
            let mut publisher = publisher;
            publisher
                .publish_object_publication_before_commit(&second_publication)
                .unwrap()
        };

        assert_eq!(
            second_marker.chunk_start_block,
            first_marker.chunk_start_block
        );
        assert_eq!(
            second_marker.data_block_generation,
            first_marker.data_block_generation + 1
        );
    }

    #[cfg(target_os = "linux")]
    fn real_pmem_durable_log_test_path(file_name: &str) -> Option<std::path::PathBuf> {
        if std::env::var_os("WASMTIME_TEST_REAL_PMEM").is_none() {
            return None;
        }
        let root = std::env::var_os("WASMTIME_TEST_DAX_PMEM_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/pmem0/wasmtime-dcpmm"));
        Some(root.join(file_name))
    }

    #[cfg(target_os = "linux")]
    const STRESS_ARRAY_TYPE_LAYOUT_ID: u32 = 13;
    #[cfg(target_os = "linux")]
    const STRESS_OBJECT_ENCODED_BATCH_BYTES: u64 = 4 * 1024 * 1024;
    #[cfg(target_os = "linux")]
    const STRESS_OBJECT_BATCH_PUBLICATIONS: usize = 256;
    #[cfg(target_os = "linux")]
    const STRESS_LINEAR_CHUNK_BYTES: usize = 1024 * 1024;
    #[cfg(target_os = "linux")]
    const STRESS_LINEAR_SEGMENT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
    #[cfg(target_os = "linux")]
    const STRESS_LINEAR_SAMPLE_BYTES: usize = 256;
    #[cfg(target_os = "linux")]
    const STRESS_LINEAR_SAMPLE_STRIDE_BYTES: u64 = 64 * 1024 * 1024;
    #[cfg(target_os = "linux")]
    const STRESS_OBJECT_SAMPLE_STRIDE_BYTES: u64 = 64 * 1024 * 1024;
    #[cfg(target_os = "linux")]
    const STRESS_OBJECT_SAMPLE_FIRST_COUNT: usize = 4;
    #[cfg(target_os = "linux")]
    const STRESS_OBJECT_SAMPLE_LAST_COUNT: usize = 4;
    #[cfg(target_os = "linux")]
    const STRESS_OBJECT_SAMPLE_STRIDE_COUNT: usize = 16;
    #[cfg(target_os = "linux")]
    const STRESS_DEFAULT_SEED: u64 = 0x5eed_dacc_2026_0621;
    const STRESS_OBJECT_ID_ROOT_SHIFT: u32 = 48;
    #[cfg(target_os = "linux")]
    const STRESS_OBJECT_ID_LOCAL_MASK: u64 = (1u64 << STRESS_OBJECT_ID_ROOT_SHIFT) - 1;
    #[cfg(target_os = "linux")]
    const STRESS_MULTI_REGION_WINDOW_BASE_U64: u64 = 0x4000_0000_0000;
    #[cfg(target_os = "linux")]
    const STRESS_MULTI_REGION_WINDOW_STRIDE_U64: u64 = 1u64 << 40;

    #[cfg(target_os = "linux")]
    #[derive(Clone, Debug)]
    struct DaxPmemStressConfig {
        bytes_per_root: u64,
        roots: Vec<std::path::PathBuf>,
        seed: u64,
        keep_files: bool,
        object_only: bool,
    }

    #[cfg(target_os = "linux")]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct DaxPmemStressSplit {
        object_target_bytes: u64,
        linear_target_bytes: u64,
        headroom_bytes: u64,
    }

    #[cfg(target_os = "linux")]
    #[derive(Debug)]
    struct ObjectStressStats {
        path: std::path::PathBuf,
        payload_blocks: usize,
        object_count: usize,
        sampled_object_count: usize,
        bucket_counts: [u64; 5],
        requested_logical_bytes: u64,
        encoded_bytes: u64,
        populate_elapsed: std::time::Duration,
        recovery_elapsed: std::time::Duration,
        recovery_samples: Vec<ObjectRecoverySample>,
        recovery_workers: usize,
        recovered_object_count: usize,
    }

    #[cfg(target_os = "linux")]
    #[derive(Debug)]
    struct LinearStressStats {
        paths: Vec<std::path::PathBuf>,
        committed_bytes: u64,
        pages: u64,
        sample_count: usize,
        populate_elapsed: std::time::Duration,
        reopen_validate_elapsed: std::time::Duration,
    }

    #[cfg(target_os = "linux")]
    #[derive(Clone, Debug)]
    struct RegionRecoveryStatsForTest {
        root_index: usize,
        numa_node: Option<i32>,
        workers: usize,
        worker_nodes: Vec<Option<i32>>,
        recovered_bytes: u64,
        elapsed: std::time::Duration,
    }

    #[cfg(target_os = "linux")]
    #[derive(Clone, Copy, Debug)]
    struct StressRng {
        state: u64,
    }

    #[cfg(target_os = "linux")]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct ObjectRecoverySample {
        object_id: u64,
        requested_logical_bytes: u64,
    }

    #[cfg(target_os = "linux")]
    #[derive(Debug)]
    struct ObjectRecoverySampleSet {
        first: Vec<ObjectRecoverySample>,
        stride: Vec<ObjectRecoverySample>,
        last: Vec<ObjectRecoverySample>,
        next_stride_threshold: u64,
    }

    #[cfg(target_os = "linux")]
    #[derive(Debug)]
    struct MultiRegionDaxObjectLogForTest {
        root_index: usize,
        path: std::path::PathBuf,
        numa_node: Option<i32>,
        object_count: usize,
        encoded_bytes: u64,
        seed: u64,
        recovery_samples: Vec<ObjectRecoverySample>,
    }

    #[cfg(target_os = "linux")]
    impl StressRng {
        fn new(seed: u64) -> Self {
            Self {
                state: if seed == 0 {
                    0x9e37_79b9_7f4a_7c15
                } else {
                    seed
                },
            }
        }

        fn next_u64(&mut self) -> u64 {
            let mut x = self.state;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.state = x;
            x.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, upper_exclusive: u64) -> u64 {
            debug_assert!(upper_exclusive > 0);
            self.next_u64() % upper_exclusive
        }

        fn range_inclusive(&mut self, start: u64, end: u64) -> u64 {
            debug_assert!(start <= end);
            start + self.below(end - start + 1)
        }
    }

    #[cfg(target_os = "linux")]
    impl ObjectRecoverySampleSet {
        fn new() -> Self {
            Self {
                first: Vec::new(),
                stride: Vec::new(),
                last: Vec::new(),
                next_stride_threshold: STRESS_OBJECT_SAMPLE_STRIDE_BYTES,
            }
        }

        fn observe(&mut self, object_id: u64, requested_logical_bytes: u64, encoded_bytes: u64) {
            let sample = ObjectRecoverySample {
                object_id,
                requested_logical_bytes,
            };
            if self.first.len() < STRESS_OBJECT_SAMPLE_FIRST_COUNT {
                self.first.push(sample);
            }
            self.last.push(sample);
            if self.last.len() > STRESS_OBJECT_SAMPLE_LAST_COUNT {
                self.last.remove(0);
            }
            while self.next_stride_threshold <= encoded_bytes {
                if self.stride.len() < STRESS_OBJECT_SAMPLE_STRIDE_COUNT {
                    self.stride.push(sample);
                }
                self.next_stride_threshold = self
                    .next_stride_threshold
                    .saturating_add(STRESS_OBJECT_SAMPLE_STRIDE_BYTES);
                if self.next_stride_threshold == 0 {
                    break;
                }
            }
        }

        fn into_vec(self) -> Vec<ObjectRecoverySample> {
            let mut samples = Vec::new();
            let mut seen = BTreeSet::new();
            for sample in self.first.into_iter().chain(self.stride).chain(self.last) {
                if seen.insert(sample.object_id) {
                    samples.push(sample);
                }
            }
            samples
        }
    }

    #[cfg(target_os = "linux")]
    fn dax_stress_object_id(root_index: usize, local_ordinal: u64) -> Result<u64> {
        ensure!(
            local_ordinal > 0,
            "DAX stress object id local ordinal must be nonzero"
        );
        ensure!(
            local_ordinal <= STRESS_OBJECT_ID_LOCAL_MASK,
            "DAX stress object id local ordinal {local_ordinal} exceeds {}",
            STRESS_OBJECT_ID_LOCAL_MASK
        );
        let root_slot = u64::try_from(root_index).context("stress root index exceeds u64")?;
        let root_base = root_slot
            .checked_shl(STRESS_OBJECT_ID_ROOT_SHIFT)
            .context("stress object id root partition shift overflow")?;
        let object_id = root_base
            .checked_add(local_ordinal)
            .context("stress object id overflow")?;
        ensure!(
            object_id < (1u64 << 60),
            "DAX stress object id {object_id} exceeds packed object id limit"
        );
        Ok(object_id)
    }

    #[cfg(target_os = "linux")]
    fn recover_published_stress_objects(
        recovered: &crate::runtime::vm::RecoveredRegion,
        roots: impl IntoIterator<Item = (usize, usize)>,
    ) -> Result<Vec<RecoveredObjectWinner>> {
        // Each successful stress writer publishes ordinals 1..=object_count.
        // Use that expected inventory, not recovered keys or sampled IDs, so
        // missing publications still fail the count and payload oracles.
        let mut ids = Vec::new();
        for (root_index, object_count) in roots {
            ids.try_reserve(object_count)?;
            let count = u64::try_from(object_count).context("stress object count exceeds u64")?;
            for ordinal in 1..=count {
                ids.push(dax_stress_object_id(root_index, ordinal)?);
            }
        }
        recovered.materialize_selected_object_records(&ids)
    }

    #[cfg(target_os = "linux")]
    fn dax_stress_existing_file_len(path: &Path) -> Result<usize> {
        let len = std::fs::metadata(path)
            .with_context(|| format!("reading metadata for {}", path.display()))?
            .len();
        ensure!(len > 0, "DAX stress log {} is empty", path.display());
        usize::try_from(len).with_context(|| {
            format!(
                "DAX stress log {} length {len} exceeds addressable usize",
                path.display()
            )
        })
    }

    #[cfg(target_os = "linux")]
    fn build_multi_region_dax_object_log_configs_for_test(
        regions: &[MultiRegionDaxObjectLogForTest],
    ) -> Result<Vec<TMemoryRegionConfig>> {
        ensure!(
            !regions.is_empty(),
            "multi-region DAX object recovery requires at least one region"
        );

        let mut configs = Vec::with_capacity(regions.len());
        for (slot, region) in regions.iter().enumerate() {
            let reserved_len = dax_stress_existing_file_len(&region.path)?;
            ensure!(
                reserved_len % crate::runtime::vm::block_region::BLOCK_SIZE == 0,
                "multi-region DAX object log {} length {} is not block-aligned",
                region.path.display(),
                reserved_len
            );
            ensure!(
                u64::try_from(reserved_len).unwrap() <= STRESS_MULTI_REGION_WINDOW_STRIDE_U64,
                "multi-region DAX object log {} length {} exceeds fixed window stride {}",
                region.path.display(),
                reserved_len,
                STRESS_MULTI_REGION_WINDOW_STRIDE_U64
            );
            let slot_u64 =
                u64::try_from(slot).context("multi-region stress region slot overflow")?;
            let address_base_u64 = STRESS_MULTI_REGION_WINDOW_BASE_U64
                .checked_add(
                    slot_u64
                        .checked_mul(STRESS_MULTI_REGION_WINDOW_STRIDE_U64)
                        .context("multi-region stress fixed-window offset overflow")?,
                )
                .context("multi-region stress fixed-window base overflow")?;
            let address_base = usize::try_from(address_base_u64).with_context(|| {
                format!("multi-region stress fixed-window base {address_base_u64:#x} exceeds usize")
            })?;
            configs.push(TMemoryRegionConfig {
                path: region.path.clone(),
                address_base,
                reserved_len,
                numa_node: region.numa_node,
            });
        }

        Ok(configs)
    }

    #[cfg(target_os = "linux")]
    fn run_multi_region_dax_object_recovery_for_test(
        regions: &[MultiRegionDaxObjectLogForTest],
    ) -> Result<(
        Vec<RegionRecoveryStatsForTest>,
        std::time::Duration,
        std::time::Duration,
    )> {
        ensure!(
            regions.len() >= 2,
            "multi-region DAX object recovery requires at least two regions"
        );

        let configs = build_multi_region_dax_object_log_configs_for_test(regions)?;
        let log = TxDurableLog::open_dax_pmem_fsdax_regions_for_test(configs)?;
        let recovered = log
            .recover_region_snapshot()?
            .context("expected multi-region DAX PMEM durable log recovery snapshot")?;
        let timing = log
            .latest_multi_region_recovery_timing_for_test()
            .context("multi-region DAX object recovery did not report phase timing")?;
        let worker_counts = log.latest_planned_recovery_worker_counts_for_test();
        ensure!(
            worker_counts.len() == regions.len(),
            "multi-region DAX object recovery reported {} region worker counts for {} regions",
            worker_counts.len(),
            regions.len()
        );
        ensure!(
            timing.region_recovery_elapsed.len() == regions.len(),
            "multi-region DAX object recovery reported {} region timings for {} regions",
            timing.region_recovery_elapsed.len(),
            regions.len()
        );
        ensure!(
            timing.region_worker_nodes.len() == regions.len(),
            "multi-region DAX object recovery reported {} region worker-node samples for {} regions",
            timing.region_worker_nodes.len(),
            regions.len()
        );
        let recovered_winners = recover_published_stress_objects(
            &recovered,
            regions
                .iter()
                .map(|region| (region.root_index, region.object_count)),
        )?;
        let expected_object_count = regions
            .iter()
            .map(|region| region.object_count)
            .sum::<usize>();
        ensure!(
            recovered_winners.len() == expected_object_count,
            "multi-region recovered object count mismatch: published {expected_object_count}, recovered {}",
            recovered_winners.len()
        );
        let winners_by_id = recovered_winners
            .iter()
            .map(|winner| (winner.object_id, winner))
            .collect::<BTreeMap<u64, &RecoveredObjectWinner>>();
        let mapped_source = recovered.mapped_region_source().context(
            "multi-region recovered DAX PMEM snapshot does not expose a mapped region source",
        )?;
        for region in regions {
            validate_recovered_object_samples(
                region.seed,
                &region.recovery_samples,
                &winners_by_id,
                mapped_source,
            )
            .with_context(|| {
                format!(
                    "validating multi-region DAX object recovery samples for root {}",
                    region.root_index
                )
            })?;
        }

        let region_stats = regions
            .iter()
            .zip(worker_counts)
            .zip(timing.region_recovery_elapsed.iter().copied())
            .zip(timing.region_worker_nodes.iter().cloned())
            .map(
                |(((region, workers), elapsed), worker_nodes)| RegionRecoveryStatsForTest {
                    root_index: region.root_index,
                    numa_node: region.numa_node,
                    workers,
                    worker_nodes,
                    recovered_bytes: region.encoded_bytes,
                    elapsed,
                },
            )
            .collect::<Vec<_>>();
        Ok((region_stats, timing.merge_elapsed, timing.total_elapsed))
    }

    #[cfg(target_os = "linux")]
    fn dax_pmem_stress_split(bytes_per_root: u64, object_only: bool) -> Result<DaxPmemStressSplit> {
        if object_only {
            return Ok(DaxPmemStressSplit {
                object_target_bytes: bytes_per_root,
                linear_target_bytes: 0,
                headroom_bytes: 0,
            });
        }

        let object_target_bytes = bytes_per_root
            .checked_mul(45)
            .context("per-root stress byte budget overflow")?
            / 100;
        let linear_target_bytes = bytes_per_root
            .checked_mul(45)
            .context("per-root stress byte budget overflow")?
            / 100;
        let headroom_bytes = bytes_per_root
            .checked_sub(object_target_bytes + linear_target_bytes)
            .context("per-root stress split overflow")?;
        Ok(DaxPmemStressSplit {
            object_target_bytes,
            linear_target_bytes,
            headroom_bytes,
        })
    }

    #[cfg(all(test, target_os = "linux"))]
    fn dax_stress_split_for_test(
        bytes_per_root: u64,
        object_only: bool,
    ) -> Result<DaxPmemStressSplit> {
        dax_pmem_stress_split(bytes_per_root, object_only)
    }

    #[cfg(target_os = "linux")]
    fn dax_pmem_fsdax_stress_impl(config: &DaxPmemStressConfig) -> Result<()> {
        let split = dax_pmem_stress_split(config.bytes_per_root, config.object_only)?;
        let mut multi_region_object_logs = Vec::with_capacity(config.roots.len());
        let mut cleanup_paths = Vec::new();

        for (root_index, root) in config.roots.iter().enumerate() {
            std::fs::create_dir_all(root)
                .with_context(|| format!("creating DAX stress root {}", root.display()))?;

            let root_seed = config.seed.wrapping_add(u64::try_from(root_index).unwrap())
                ^ u64::from(std::process::id()).wrapping_mul(0x9e37_79b9);
            let object_seed = root_seed ^ 0x0b1e_c710_6a2d_5f51;
            let object =
                run_dax_object_stress(root, root_index, split.object_target_bytes, object_seed)?;
            let linear = if split.linear_target_bytes == 0 {
                LinearStressStats {
                    paths: Vec::new(),
                    committed_bytes: 0,
                    pages: 0,
                    sample_count: 0,
                    populate_elapsed: std::time::Duration::ZERO,
                    reopen_validate_elapsed: std::time::Duration::ZERO,
                }
            } else {
                run_dax_linear_stress(
                    root,
                    root_index,
                    split.linear_target_bytes,
                    root_seed ^ 0x1ea4_5eed_2048_abcd,
                )?
            };

            eprintln!(
                "{}",
                format_dax_stress_line(
                    root_index,
                    config.bytes_per_root,
                    split.object_target_bytes,
                    split.linear_target_bytes,
                    split.headroom_bytes,
                    &object,
                    &linear,
                )
            );
            let numa_node = infer_dax_stress_numa_node(root);
            multi_region_object_logs.push(MultiRegionDaxObjectLogForTest {
                root_index,
                path: object.path.clone(),
                numa_node,
                object_count: object.object_count,
                encoded_bytes: object.encoded_bytes,
                seed: object_seed,
                recovery_samples: object.recovery_samples.clone(),
            });
            cleanup_paths.push(object.path.clone());
            cleanup_paths.extend(linear.paths.iter().cloned());
        }

        if multi_region_object_logs.len() >= 2 {
            let (region_recovery, merge_elapsed, total_elapsed) =
                run_multi_region_dax_object_recovery_for_test(&multi_region_object_logs)?;
            eprintln!(
                "{}",
                format_multi_region_dax_recovery_line_for_test(
                    &region_recovery,
                    merge_elapsed,
                    total_elapsed,
                )
            );
        }

        if !config.keep_files {
            for path in cleanup_paths {
                remove_file_if_exists(&path)?;
            }
        }

        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn dax_pmem_stress_config_from_env() -> Result<DaxPmemStressConfig> {
        let bytes_per_root = parse_scaled_env_u64(
            "WASMTIME_DAX_STRESS_BYTES",
            &std::env::var("WASMTIME_DAX_STRESS_BYTES")
                .context("WASMTIME_DAX_STRESS_BYTES must be valid UTF-8")?,
        )?;
        let roots = if let Ok(value) = std::env::var("WASMTIME_DAX_STRESS_DIRS") {
            parse_root_dirs(&value)
        } else if let Some(root) = std::env::var_os("WASMTIME_TEST_DAX_PMEM_DIR") {
            vec![std::path::PathBuf::from(root)]
        } else {
            vec![std::path::PathBuf::from("/pmem0/wasmtime-dcpmm")]
        };
        let seed = match std::env::var("WASMTIME_DAX_STRESS_SEED") {
            Ok(value) => parse_seed_u64(&value)?,
            Err(std::env::VarError::NotPresent) => STRESS_DEFAULT_SEED,
            Err(std::env::VarError::NotUnicode(_)) => {
                bail!("WASMTIME_DAX_STRESS_SEED must be valid UTF-8")
            }
        };
        let keep_files = std::env::var_os("WASMTIME_DAX_STRESS_KEEP_FILES").as_deref()
            == Some(std::ffi::OsStr::new("1"));
        let object_only = std::env::var_os("WASMTIME_DAX_STRESS_OBJECT_ONLY").as_deref()
            == Some(std::ffi::OsStr::new("1"));
        ensure!(
            !roots.is_empty(),
            "DAX PMEM stress test requires at least one root directory"
        );

        Ok(DaxPmemStressConfig {
            bytes_per_root,
            roots,
            seed,
            keep_files,
            object_only,
        })
    }

    #[cfg(target_os = "linux")]
    fn parse_root_dirs(value: &str) -> Vec<std::path::PathBuf> {
        let roots = value
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(std::path::PathBuf::from)
            .collect::<Vec<_>>();
        if roots.is_empty() {
            if let Some(root) = std::env::var_os("WASMTIME_TEST_DAX_PMEM_DIR") {
                return vec![std::path::PathBuf::from(root)];
            }
            return vec![std::path::PathBuf::from("/pmem0/wasmtime-dcpmm")];
        }
        roots
    }

    #[cfg(target_os = "linux")]
    fn parse_seed_u64(value: &str) -> Result<u64> {
        let trimmed = value.trim();
        ensure!(
            !trimmed.is_empty(),
            "WASMTIME_DAX_STRESS_SEED cannot be empty"
        );
        if let Some(hex) = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
        {
            return u64::from_str_radix(hex, 16)
                .with_context(|| format!("invalid hex seed: {trimmed}"));
        }
        trimmed
            .parse::<u64>()
            .with_context(|| format!("invalid decimal seed: {trimmed}"))
    }

    #[cfg(target_os = "linux")]
    fn parse_scaled_env_u64(name: &str, value: &str) -> Result<u64> {
        let trimmed = value.trim();
        ensure!(!trimmed.is_empty(), "{name} cannot be empty");
        let suffix_start = trimmed
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(trimmed.len());
        ensure!(suffix_start > 0, "{name} must start with decimal digits");
        let number = trimmed[..suffix_start]
            .parse::<u64>()
            .with_context(|| format!("{name} has an invalid integer value"))?;
        let suffix = trimmed[suffix_start..].trim().to_ascii_uppercase();
        let scale = match suffix.as_str() {
            "" => 1,
            "K" | "KIB" => 1024,
            "M" | "MIB" => 1024_u64.pow(2),
            "G" | "GIB" => 1024_u64.pow(3),
            "T" | "TIB" => 1024_u64.pow(4),
            _ => bail!("{name} has an unsupported suffix: {suffix}"),
        };
        number
            .checked_mul(scale)
            .with_context(|| format!("{name} overflows u64"))
    }

    #[cfg(target_os = "linux")]
    fn run_dax_object_stress(
        root: &Path,
        root_index: usize,
        target_encoded_bytes: u64,
        seed: u64,
    ) -> Result<ObjectStressStats> {
        let path = root.join(format!(
            "dax-pmem-stress-object-{}-{}.log",
            std::process::id(),
            root_index
        ));
        remove_file_if_exists(&path)?;

        let payload_blocks = estimate_object_payload_blocks(target_encoded_bytes)?;
        let layout = stress_array_type_layout();
        let mut log = TxDurableLog::create_dax_pmem_fsdax_for_test(&path, payload_blocks)
            .with_context(|| format!("creating object stress log {}", path.display()))?;
        log.ensure_type_layout(&layout)?;

        let mut rng = StressRng::new(seed);
        let mut local_object_ordinal = 1u64;
        let mut txid = 1u32;
        let mut object_count = 0usize;
        let mut bucket_counts = [0u64; 5];
        let mut requested_logical_bytes = 0u64;
        let mut encoded_bytes = 0u64;
        let mut batch_encoded_bytes = 0u64;
        let mut recovery_samples = ObjectRecoverySampleSet::new();
        let mut batch = Vec::new();
        let populate_start = std::time::Instant::now();

        while encoded_bytes < target_encoded_bytes {
            let (requested_bytes, bucket_index) = sample_object_logical_size(&mut rng);
            let object_id = dax_stress_object_id(root_index, local_object_ordinal)?;
            let payload = deterministic_array_payload(seed, object_id, requested_bytes)?;
            let record =
                encode_object_record_for_test(object_id, 1, STRESS_ARRAY_TYPE_LAYOUT_ID, &payload)?;
            let record_len =
                u64::try_from(record.len()).context("object record length exceeds u64")?;
            batch.push(PendingPublication::persistent_object_for_test(
                PackedGranuleDomain::TArray,
                object_id,
                1,
                STRESS_ARRAY_TYPE_LAYOUT_ID,
                &record,
            ));
            bucket_counts[bucket_index] += 1;
            requested_logical_bytes = requested_logical_bytes
                .checked_add(requested_bytes)
                .context("object logical byte counter overflow")?;
            encoded_bytes = encoded_bytes
                .checked_add(record_len)
                .context("object encoded byte counter overflow")?;
            batch_encoded_bytes = batch_encoded_bytes
                .checked_add(record_len)
                .context("object batch byte counter overflow")?;
            recovery_samples.observe(object_id, requested_bytes, encoded_bytes);
            object_count += 1;
            local_object_ordinal = local_object_ordinal
                .checked_add(1)
                .context("stress object ordinal overflow during stress test")?;

            if batch_encoded_bytes >= STRESS_OBJECT_ENCODED_BATCH_BYTES
                || batch.len() >= STRESS_OBJECT_BATCH_PUBLICATIONS
            {
                publish_object_batch(&mut log, root_index, txid, &batch)?;
                batch.clear();
                batch_encoded_bytes = 0;
                txid = txid.checked_add(1).context("stress txid overflow")?;
            }
        }

        if !batch.is_empty() {
            publish_object_batch(&mut log, root_index, txid, &batch)?;
        }

        let populate_elapsed = populate_start.elapsed();
        let recovery_start = std::time::Instant::now();
        let recovered = log
            .recover_region_snapshot()?
            .context("expected DAX PMEM durable log recovery snapshot")?;
        let recovered_winners =
            recover_published_stress_objects(&recovered, [(root_index, object_count)])?;
        let recovered_object_count = recovered_winners.len();
        let recovery_workers = crate::runtime::vm::recovery_worker_count_for_test(
            crate::runtime::vm::RecoveryOptions::default(),
            recovered_winners.len(),
        );
        let recovery_elapsed = recovery_start.elapsed();
        ensure!(
            recovered_object_count == object_count,
            "recovered object count mismatch: published {object_count}, recovered {recovered_object_count}"
        );
        let recovery_samples = recovery_samples.into_vec();
        let winners_by_id = recovered_winners
            .iter()
            .map(|winner| (winner.object_id, winner))
            .collect::<BTreeMap<u64, &RecoveredObjectWinner>>();
        let mapped_source = recovered
            .mapped_region_source()
            .context("recovered DAX PMEM snapshot does not expose a mapped region source")?;
        validate_recovered_object_samples(seed, &recovery_samples, &winners_by_id, mapped_source)?;

        Ok(ObjectStressStats {
            path,
            payload_blocks,
            object_count,
            sampled_object_count: recovery_samples.len(),
            bucket_counts,
            requested_logical_bytes,
            encoded_bytes,
            populate_elapsed,
            recovery_elapsed,
            recovery_samples,
            recovery_workers,
            recovered_object_count,
        })
    }

    #[cfg(target_os = "linux")]
    fn format_dax_stress_line(
        root_index: usize,
        bytes_per_root: u64,
        object_target_bytes: u64,
        linear_target_bytes: u64,
        headroom_bytes: u64,
        object: &ObjectStressStats,
        linear: &LinearStressStats,
    ) -> String {
        format!(
            "dax-stress root[{root_index}] target={}MiB split(obj={}MiB lin={}MiB head={}MiB) \
obj={:.1}MiB/s rec={:.3}s rec_workers={} lin={:.1}MiB/s reopen={:.3}s objects={} recovered={} \
buckets={:?} logical={}MiB encoded={}MiB linear_samples={} object_samples={} obj_blocks={} \
pages={} linear_segments={} obj_path={} tmemory_path={}",
            bytes_to_mib(bytes_per_root),
            bytes_to_mib(object_target_bytes),
            bytes_to_mib(linear_target_bytes),
            bytes_to_mib(headroom_bytes),
            mib_per_sec(object.encoded_bytes, object.populate_elapsed),
            object.recovery_elapsed.as_secs_f64(),
            object.recovery_workers,
            mib_per_sec(linear.committed_bytes, linear.populate_elapsed),
            linear.reopen_validate_elapsed.as_secs_f64(),
            object.object_count,
            object.recovered_object_count,
            object.bucket_counts,
            bytes_to_mib(object.requested_logical_bytes),
            bytes_to_mib(object.encoded_bytes),
            linear.sample_count,
            object.sampled_object_count,
            object.payload_blocks,
            linear.pages,
            linear.paths.len(),
            object.path.display(),
            linear
                .paths
                .first()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "<none>".to_string()),
        )
    }

    #[cfg(target_os = "linux")]
    fn format_multi_region_dax_recovery_line_for_test(
        regions: &[RegionRecoveryStatsForTest],
        merge_elapsed: std::time::Duration,
        total_elapsed: std::time::Duration,
    ) -> String {
        let roots = regions
            .iter()
            .map(|region| region.root_index.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let region_workers = regions
            .iter()
            .map(|region| region.workers.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let numa = regions
            .iter()
            .map(|region| match region.numa_node {
                Some(node) => node.to_string(),
                None => "?".to_string(),
            })
            .collect::<Vec<_>>()
            .join(",");
        let region_worker_nodes = regions
            .iter()
            .map(|region| {
                let nodes = region
                    .worker_nodes
                    .iter()
                    .map(|node| match node {
                        Some(node) => node.to_string(),
                        None => "?".to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                format!("[{nodes}]")
            })
            .collect::<Vec<_>>()
            .join(",");
        let region_recovery_mibps = regions
            .iter()
            .map(|region| format!("{:.1}", mib_per_sec(region.recovered_bytes, region.elapsed)))
            .collect::<Vec<_>>()
            .join(",");
        let region_recovery_elapsed = regions
            .iter()
            .map(|region| format!("{:.3}", region.elapsed.as_secs_f64()))
            .collect::<Vec<_>>()
            .join(",");
        let region_recovery_max = regions
            .iter()
            .map(|region| region.elapsed)
            .max()
            .unwrap_or_default();
        let total_workers = regions.iter().map(|region| region.workers).sum::<usize>();
        let total_recovered_bytes = regions
            .iter()
            .map(|region| region.recovered_bytes)
            .sum::<u64>();

        format!(
            "dax-stress multi-root roots=[{roots}] region_workers=[{region_workers}] \
total_workers={total_workers} worker_budget=planned numa=[{numa}] region_worker_nodes=[{region_worker_nodes}] region_recovery_mibps=[{region_recovery_mibps}] \
region_recovery_elapsed=[{region_recovery_elapsed}]s region_recovery_max={:.3}s merge_elapsed={:.3}s \
total_recovery_mibps={:.1} total_recovered={}MiB total_recovery_elapsed={:.3}s",
            region_recovery_max.as_secs_f64(),
            merge_elapsed.as_secs_f64(),
            mib_per_sec(total_recovered_bytes, total_elapsed),
            bytes_to_mib(total_recovered_bytes),
            total_elapsed.as_secs_f64(),
        )
    }

    #[cfg(target_os = "linux")]
    fn infer_dax_stress_numa_node(root: &Path) -> Option<i32> {
        root.components().find_map(|component| {
            let std::path::Component::Normal(name) = component else {
                return None;
            };
            let name = name.to_str()?;
            parse_dax_stress_numa_component(name)
        })
    }

    #[cfg(target_os = "linux")]
    fn parse_dax_stress_numa_component(component: &str) -> Option<i32> {
        let suffix = component.strip_prefix("pmem")?;
        if suffix.is_empty() || !suffix.chars().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        suffix.parse::<i32>().ok()
    }

    #[cfg(target_os = "linux")]
    fn publish_object_batch(
        log: &mut TxDurableLog,
        root_index: usize,
        txid: u32,
        publications: &[PendingPublication],
    ) -> Result<()> {
        let _ = root_index; // Object IDs carry root identity; the runtime issues stream names.
        let mut fixture = test_support::PublicationFixture::default();
        test_support::publish_bound_publications_for_test(log, &mut fixture, txid, publications)?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn estimate_object_payload_blocks(target_encoded_bytes: u64) -> Result<usize> {
        let block_size = u64::try_from(crate::runtime::vm::block_region::BLOCK_SIZE).unwrap();
        // `target_encoded_bytes` only counts encoded object records. The stress
        // harness wraps each record in a publication data record and also needs
        // room for log blocks, data-chunk headers, and persisted type-layout
        // metadata. Reserve a bounded but conservative region size so large
        // runs do not exhaust the object log before the `encoded_bytes` loop
        // target is reached.
        let estimated_bytes = target_encoded_bytes
            .checked_mul(2)
            .and_then(|bytes| bytes.checked_add(4 * block_size))
            .context("object stress region size overflow")?;
        let blocks = estimated_bytes.div_ceil(block_size).max(8);
        usize::try_from(blocks).context("object stress payload block count exceeds usize")
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_pmem_stress_object_capacity_estimate_reserves_durable_overhead() {
        let block_size = u64::try_from(crate::runtime::vm::block_region::BLOCK_SIZE).unwrap();
        let target_encoded_bytes = 64 * 1024 * 1024;
        let blocks = estimate_object_payload_blocks(target_encoded_bytes).unwrap();
        let estimated_bytes = u64::try_from(blocks).unwrap() * block_size;

        assert!(
            estimated_bytes >= (2 * target_encoded_bytes) + (4 * block_size),
            "estimated_bytes={estimated_bytes} target_encoded_bytes={target_encoded_bytes} block_size={block_size}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_pmem_stress_linear_sample_len_rejects_offset_past_end() {
        let err = linear_sample_len(128, 129).unwrap_err().to_string();
        assert!(err.contains("linear sample offset 129 exceeds total bytes 128"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_pmem_stress_object_sample_validator_streams_expected_record() {
        let seed = 0x5150_aa55_0123_4567;
        let sample = ObjectRecoverySample {
            object_id: 17,
            requested_logical_bytes: 257,
        };
        let payload =
            deterministic_array_payload(seed, sample.object_id, sample.requested_logical_bytes)
                .unwrap();
        let mut record = encode_object_record_for_test(
            sample.object_id,
            1,
            STRESS_ARRAY_TYPE_LAYOUT_ID,
            &payload,
        )
        .unwrap();

        #[cfg(feature = "transaction-address-offset")]
        {
            let mut header = TxObjectHeader::read_from_prefix(&record).unwrap();
            header.flags |= crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG
                | crate::runtime::transaction::persist::direct_chain_format::CHAIN_RECORD_FLAG;
            record[..size_of::<TxObjectHeader>()].copy_from_slice(&header.as_bytes());
        }
        validate_recovered_stress_array_record(seed, &sample, &record).unwrap();

        let corrupt_offset = record.len() - 3;
        record[corrupt_offset] ^= 0x5a;
        let err = validate_recovered_stress_array_record(seed, &sample, &record)
            .unwrap_err()
            .to_string();
        assert!(err.contains("first_mismatch_offset="));
        assert!(err.contains(&format!("first_mismatch_offset={corrupt_offset}")));
    }

    #[cfg(target_os = "linux")]
    fn sample_object_logical_size(rng: &mut StressRng) -> (u64, usize) {
        let bucket = rng.below(100);
        match bucket {
            0..=54 => (rng.range_inclusive(32, 256), 0),
            55..=79 => (rng.range_inclusive(256, 2 * 1024), 1),
            80..=94 => (rng.range_inclusive(2 * 1024, 32 * 1024), 2),
            95..=98 => (rng.range_inclusive(32 * 1024, 512 * 1024), 3),
            _ => (rng.range_inclusive(512 * 1024, 4 * 1024 * 1024), 4),
        }
    }

    #[cfg(target_os = "linux")]
    fn deterministic_array_payload(
        seed: u64,
        object_id: u64,
        requested_logical_bytes: u64,
    ) -> Result<ObjectPayload> {
        let element_count = requested_logical_bytes.div_ceil(8).max(1);
        let element_count =
            usize::try_from(element_count).context("array element count exceeds usize")?;
        let mut values = Vec::with_capacity(element_count);
        let mut state = mix64(seed ^ object_id.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        for index in 0..element_count {
            state = mix64(
                state
                    ^ u64::try_from(index)
                        .unwrap()
                        .wrapping_mul(0xd1b5_4a32_d192_ed03),
            );
            values.push(ObjectValue::I64(state as i64));
        }
        Ok(ObjectPayload::Array(values))
    }

    #[cfg(target_os = "linux")]
    fn deterministic_array_element_count(requested_logical_bytes: u64) -> Result<usize> {
        let element_count = requested_logical_bytes.div_ceil(8).max(1);
        usize::try_from(element_count).context("array element count exceeds usize")
    }

    #[cfg(target_os = "linux")]
    fn deterministic_array_element_value(seed: u64, object_id: u64, element_index: usize) -> i64 {
        let mut state = mix64(seed ^ object_id.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        for index in 0..=element_index {
            state = mix64(
                state
                    ^ u64::try_from(index)
                        .unwrap()
                        .wrapping_mul(0xd1b5_4a32_d192_ed03),
            );
        }
        state as i64
    }

    #[cfg(target_os = "linux")]
    fn deterministic_array_element_bytes(
        seed: u64,
        object_id: u64,
        element_index: usize,
    ) -> Result<[u8; 20]> {
        object_value_i64_bytes(deterministic_array_element_value(
            seed,
            object_id,
            element_index,
        ))
    }

    #[cfg(target_os = "linux")]
    fn object_value_i64_bytes(value: i64) -> Result<[u8; 20]> {
        let abi = ObjectValueAbi::from_object_value(&ObjectValue::I64(value))?;
        let (tag, low, high) = abi.as_parts();
        let mut bytes = [0u8; 20];
        bytes[0..4].copy_from_slice(&tag.to_le_bytes());
        bytes[4..12].copy_from_slice(&low.to_le_bytes());
        bytes[12..20].copy_from_slice(&high.to_le_bytes());
        Ok(bytes)
    }

    #[cfg(target_os = "linux")]
    fn deterministic_array_record_len(element_count: usize) -> Result<usize> {
        element_count
            .checked_mul(20)
            .and_then(|payload_len| payload_len.checked_add(core::mem::size_of::<TxArrayHeader>()))
            .context("deterministic array record length overflow")
    }

    #[cfg(target_os = "linux")]
    fn validate_recovered_object_samples(
        seed: u64,
        samples: &[ObjectRecoverySample],
        winners_by_id: &BTreeMap<u64, &RecoveredObjectWinner>,
        source: &dyn crate::runtime::vm::block_region::MappedRegionSource,
    ) -> Result<()> {
        for sample in samples {
            let winner = winners_by_id.get(&sample.object_id).with_context(|| {
                format!(
                    "missing recovered winner for sampled object {}",
                    sample.object_id
                )
            })?;
            let mut matched = false;
            winner.with_source_record_bytes(source, &mut |bytes| {
                validate_recovered_stress_array_record(seed, sample, bytes)?;
                matched = true;
                Ok(())
            })?;
            ensure!(
                matched,
                "sampled object {} did not map recovered record bytes",
                sample.object_id,
            );
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn validate_recovered_stress_array_record(
        seed: u64,
        sample: &ObjectRecoverySample,
        actual: &[u8],
    ) -> Result<()> {
        let element_count = deterministic_array_element_count(sample.requested_logical_bytes)?;
        let expected_len = deterministic_array_record_len(element_count)?;
        if actual.len() != expected_len {
            bail!(
                "recovered record mismatch for sampled object {} requested_bytes={} recovered_len={} expected_len={}",
                sample.object_id,
                sample.requested_logical_bytes,
                actual.len(),
                expected_len
            );
        }

        let header = TxObjectHeader {
            record_len: u64::try_from(expected_len).context("record length exceeds u64")?,
            object_id: sample.object_id,
            version: 1,
            kind: ObjectKind::Array as u16,
            flags: {
                #[cfg(feature = "transaction-address-offset")]
                {
                    crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG
                        | crate::runtime::transaction::persist::direct_chain_format::CHAIN_RECORD_FLAG
                }
                #[cfg(not(feature = "transaction-address-offset"))]
                {
                    0
                }
            },
            type_layout_id: STRESS_ARRAY_TYPE_LAYOUT_ID,
        };
        if let Some(mismatch_offset) =
            first_mismatch_in_expected_slice(actual, 0, &header.as_bytes())?
        {
            bail_stress_array_record_mismatch(seed, sample, actual, expected_len, mismatch_offset)?;
        }

        let object_header_len = core::mem::size_of::<TxObjectHeader>();
        let array_len = u32::try_from(element_count).context("array length exceeds u32")?;
        if let Some(mismatch_offset) =
            first_mismatch_in_expected_slice(actual, object_header_len, &array_len.to_le_bytes())?
        {
            bail_stress_array_record_mismatch(seed, sample, actual, expected_len, mismatch_offset)?;
        }

        let payload_start = core::mem::size_of::<TxArrayHeader>();
        for offset in object_header_len + core::mem::size_of::<u32>()..payload_start {
            if actual[offset] != 0 {
                bail_stress_array_record_mismatch(seed, sample, actual, expected_len, offset)?;
            }
        }

        let mut state = mix64(seed ^ sample.object_id.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        for element_index in 0..element_count {
            state = mix64(
                state
                    ^ u64::try_from(element_index)
                        .unwrap()
                        .wrapping_mul(0xd1b5_4a32_d192_ed03),
            );
            let element_offset = payload_start
                .checked_add(
                    element_index
                        .checked_mul(20)
                        .context("deterministic array element offset overflow")?,
                )
                .context("deterministic array payload offset overflow")?;
            let expected = object_value_i64_bytes(state as i64)?;
            if let Some(mismatch_offset) =
                first_mismatch_in_expected_slice(actual, element_offset, &expected)?
            {
                bail_stress_array_record_mismatch(
                    seed,
                    sample,
                    actual,
                    expected_len,
                    mismatch_offset,
                )?;
            }
        }

        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn first_mismatch_in_expected_slice(
        actual: &[u8],
        start: usize,
        expected: &[u8],
    ) -> Result<Option<usize>> {
        let end = start
            .checked_add(expected.len())
            .context("expected comparison range overflow")?;
        let actual = actual
            .get(start..end)
            .context("expected comparison range exceeds actual record length")?;
        Ok(actual
            .iter()
            .zip(expected.iter())
            .position(|(actual, expected)| actual != expected)
            .map(|offset| start + offset))
    }

    #[cfg(target_os = "linux")]
    fn bail_stress_array_record_mismatch(
        seed: u64,
        sample: &ObjectRecoverySample,
        actual: &[u8],
        expected_len: usize,
        mismatch_offset: usize,
    ) -> Result<()> {
        bail!(
            "recovered record mismatch for sampled object {} requested_bytes={} {}",
            sample.object_id,
            sample.requested_logical_bytes,
            describe_stress_array_record_mismatch(
                seed,
                sample.object_id,
                actual,
                expected_len,
                mismatch_offset,
            )?
        )
    }

    #[cfg(target_os = "linux")]
    fn describe_stress_array_record_mismatch(
        seed: u64,
        object_id: u64,
        actual: &[u8],
        expected_len: usize,
        mismatch_offset: usize,
    ) -> Result<String> {
        let window_start = mismatch_offset.saturating_sub(4);
        let window_end = (mismatch_offset + 5).min(expected_len).min(actual.len());
        let mut expected_window = Vec::with_capacity(window_end.saturating_sub(window_start));
        for offset in window_start..window_end {
            expected_window.push(expected_stress_array_record_byte(
                seed,
                object_id,
                expected_len,
                offset,
            )?);
        }
        Ok(format!(
            "len={} first_mismatch_offset={} expected_window[{}..{}]={} actual_window[{}..{}]={}",
            expected_len,
            mismatch_offset,
            window_start,
            window_end,
            format_byte_window(&expected_window),
            window_start,
            window_end,
            format_byte_window(&actual[window_start..window_end]),
        ))
    }

    #[cfg(target_os = "linux")]
    fn expected_stress_array_record_byte(
        seed: u64,
        object_id: u64,
        expected_len: usize,
        offset: usize,
    ) -> Result<u8> {
        let element_count = (expected_len
            .checked_sub(core::mem::size_of::<TxArrayHeader>())
            .context("deterministic array record is shorter than array header")?)
            / 20;
        let header = TxObjectHeader {
            record_len: u64::try_from(expected_len).context("record length exceeds u64")?,
            object_id,
            version: 1,
            kind: ObjectKind::Array as u16,
            flags: {
                #[cfg(feature = "transaction-address-offset")]
                {
                    crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG
                        | crate::runtime::transaction::persist::direct_chain_format::CHAIN_RECORD_FLAG
                }
                #[cfg(not(feature = "transaction-address-offset"))]
                {
                    0
                }
            },
            type_layout_id: STRESS_ARRAY_TYPE_LAYOUT_ID,
        };
        let object_header_len = core::mem::size_of::<TxObjectHeader>();
        if offset < object_header_len {
            return Ok(header.as_bytes()[offset]);
        }
        let array_length_end = object_header_len + core::mem::size_of::<u32>();
        if offset < array_length_end {
            let array_len = u32::try_from(element_count).context("array length exceeds u32")?;
            return Ok(array_len.to_le_bytes()[offset - object_header_len]);
        }
        let payload_start = core::mem::size_of::<TxArrayHeader>();
        if offset < payload_start {
            return Ok(0);
        }
        let payload_offset = offset - payload_start;
        let element_index = payload_offset / 20;
        let element_byte = payload_offset % 20;
        Ok(deterministic_array_element_bytes(seed, object_id, element_index)?[element_byte])
    }

    fn describe_record_byte_mismatch(expected: &[u8], actual: &[u8]) -> String {
        if expected.len() != actual.len() {
            return format!(
                "recovered_len={} expected_len={}",
                actual.len(),
                expected.len()
            );
        }

        let mismatch_offset = expected
            .iter()
            .zip(actual.iter())
            .position(|(expected, actual)| expected != actual)
            .unwrap_or(expected.len());
        let window_start = mismatch_offset.saturating_sub(4);
        let window_end = (mismatch_offset + 5).min(expected.len());
        format!(
            "len={} first_mismatch_offset={} expected_window[{}..{}]={} actual_window[{}..{}]={}",
            expected.len(),
            mismatch_offset,
            window_start,
            window_end,
            format_byte_window(&expected[window_start..window_end]),
            window_start,
            window_end,
            format_byte_window(&actual[window_start..window_end]),
        )
    }

    fn format_byte_window(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[cfg(target_os = "linux")]
    fn stress_array_type_layout() -> PersistentTypeLayout {
        PersistentTypeLayout::Array {
            id: TypeLayoutId::new(STRESS_ARRAY_TYPE_LAYOUT_ID).unwrap(),
            fingerprint: 0xda7a_6600_0000_0020,
            element_size: 20,
            element_kind: TraceSlotKind::Scalar,
        }
    }

    #[cfg(target_os = "linux")]
    fn run_dax_linear_stress(
        root: &Path,
        root_index: usize,
        target_bytes: u64,
        seed: u64,
    ) -> Result<LinearStressStats> {
        let wasm_page_size = 64 * 1024;
        let populate_start = std::time::Instant::now();
        let mut chunk = vec![0u8; STRESS_LINEAR_CHUNK_BYTES];
        let mut paths = Vec::new();
        let mut committed_bytes = 0u64;
        let mut pages = 0u64;
        let mut segment_index = 0usize;
        while committed_bytes < target_bytes {
            let segment_bytes = (target_bytes - committed_bytes).min(STRESS_LINEAR_SEGMENT_BYTES);
            let path = root.join(format!(
                "dax-pmem-stress-linear-{}-{}-{}.tmemory",
                std::process::id(),
                root_index,
                segment_index
            ));
            remove_file_if_exists(&path)?;

            let config = crate::runtime::transaction::TransactionConfig::with_dax_pmem_fsdax_path(
                path.clone(),
            )?;
            let mut tmemory = TMemory::new(config, 0, None)?;
            let segment_pages = segment_bytes.div_ceil(wasm_page_size);
            if segment_pages > 0 {
                tmemory.grow_to_pages(segment_pages)?;
            }

            let mut segment_written = 0u64;
            while segment_written < segment_bytes {
                let remaining = segment_bytes - segment_written;
                let chunk_len = usize::try_from(remaining.min(STRESS_LINEAR_CHUNK_BYTES as u64))
                    .context("linear chunk length exceeds usize")?;
                let global_offset = committed_bytes
                    .checked_add(segment_written)
                    .context("linear global write offset overflow")?;
                fill_deterministic_linear_bytes(
                    &mut chunk[..chunk_len],
                    seed,
                    u64::try_from(root_index).unwrap(),
                    global_offset,
                );
                tmemory.commit_range(
                    usize::try_from(segment_written)
                        .context("linear write offset exceeds usize")?,
                    &chunk[..chunk_len],
                )?;
                segment_written += u64::try_from(chunk_len).unwrap();
            }
            drop(tmemory);

            pages = pages
                .checked_add(segment_pages)
                .context("linear page counter overflow")?;
            committed_bytes = committed_bytes
                .checked_add(segment_bytes)
                .context("linear committed byte counter overflow")?;
            paths.push(path);
            segment_index += 1;
        }
        let populate_elapsed = populate_start.elapsed();

        let reopen_start = std::time::Instant::now();
        let mut sample_count = 0usize;
        let mut segment_base = 0u64;
        for path in &paths {
            let segment_bytes = (target_bytes - segment_base).min(STRESS_LINEAR_SEGMENT_BYTES);
            let segment_pages = segment_bytes.div_ceil(wasm_page_size);
            let config =
                crate::runtime::transaction::TransactionConfig::with_dax_pmem_existing_fsdax_path(
                    path.clone(),
                )?;
            let reopened = if segment_pages == 0 {
                TMemory::new(config, 0, None)?
            } else {
                TMemory::new(config, segment_pages, Some(segment_pages))?
            };
            let sample_offsets = linear_sample_offsets(segment_bytes);
            sample_count = sample_count
                .checked_add(sample_offsets.len())
                .context("linear sample count overflow")?;
            for offset in &sample_offsets {
                let len = linear_sample_len(segment_bytes, *offset)?;
                if len == 0 {
                    continue;
                }
                let range_start =
                    usize::try_from(*offset).context("linear sample offset exceeds usize")?;
                let range_end = range_start
                    .checked_add(len)
                    .context("linear sample range end overflow")?;
                let bytes = reopened.read_committed(range_start..range_end)?;
                let mut expected = vec![0u8; len];
                let global_offset = segment_base
                    .checked_add(*offset)
                    .context("linear global sample offset overflow")?;
                fill_deterministic_linear_bytes(
                    &mut expected,
                    seed,
                    u64::try_from(root_index).unwrap(),
                    global_offset,
                );
                ensure!(
                    bytes == expected,
                    "linear DAX PMEM sample mismatch at offset {global_offset}"
                );
            }
            segment_base = segment_base
                .checked_add(segment_bytes)
                .context("linear segment base overflow")?;
        }
        let reopen_validate_elapsed = reopen_start.elapsed();

        Ok(LinearStressStats {
            paths,
            committed_bytes,
            pages,
            sample_count,
            populate_elapsed,
            reopen_validate_elapsed,
        })
    }

    #[cfg(target_os = "linux")]
    fn linear_sample_offsets(total_bytes: u64) -> Vec<u64> {
        if total_bytes == 0 {
            return Vec::new();
        }
        let mut offsets = Vec::new();
        offsets.push(0);
        offsets.push(total_bytes / 2);
        offsets.push(total_bytes.saturating_sub(STRESS_LINEAR_SAMPLE_BYTES as u64));
        if total_bytes > STRESS_LINEAR_SAMPLE_STRIDE_BYTES {
            let mut offset = 0u64;
            while offset < total_bytes {
                offsets.push(offset);
                offset = offset.saturating_add(STRESS_LINEAR_SAMPLE_STRIDE_BYTES);
            }
        }
        offsets.sort_unstable();
        offsets.dedup();
        offsets
            .into_iter()
            .map(|offset| offset.min(total_bytes.saturating_sub(1)))
            .collect()
    }

    #[cfg(target_os = "linux")]
    fn linear_sample_len(total_bytes: u64, offset: u64) -> Result<usize> {
        ensure!(
            offset <= total_bytes,
            "linear sample offset {offset} exceeds total bytes {total_bytes}"
        );
        usize::try_from((total_bytes - offset).min(STRESS_LINEAR_SAMPLE_BYTES as u64))
            .context("linear sample length exceeds usize")
    }

    #[cfg(target_os = "linux")]
    fn fill_deterministic_linear_bytes(bytes: &mut [u8], seed: u64, root_index: u64, offset: u64) {
        for (index, byte) in bytes.iter_mut().enumerate() {
            let absolute_offset = offset + u64::try_from(index).unwrap();
            *byte = linear_pattern_byte(seed, root_index, absolute_offset);
        }
    }

    #[cfg(target_os = "linux")]
    fn linear_pattern_byte(seed: u64, root_index: u64, absolute_offset: u64) -> u8 {
        let mixed = mix64(seed ^ root_index.wrapping_mul(0x517c_c1b7_2722_0a95) ^ absolute_offset);
        mixed as u8
    }

    #[cfg(target_os = "linux")]
    fn mix64(mut value: u64) -> u64 {
        value ^= value >> 30;
        value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value ^= value >> 27;
        value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    #[cfg(target_os = "linux")]
    fn remove_file_if_exists(path: &Path) -> Result<()> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).with_context(|| format!("removing {}", path.display())),
        }
    }

    #[cfg(target_os = "linux")]
    fn bytes_to_mib(bytes: u64) -> u64 {
        bytes / (1024 * 1024)
    }

    #[cfg(target_os = "linux")]
    fn mib_per_sec(bytes: u64, elapsed: std::time::Duration) -> f64 {
        if bytes == 0 {
            return 0.0;
        }
        (bytes as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64().max(1e-9)
    }

    #[test]
    fn file_backed_durable_log_selected_objects_validate_retired_chunk_reuse_after_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("selected-object-reuse.log");
        let first_marker;
        {
            let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
            log.ensure_type_layout(&test_struct_type_layout()).unwrap();
            first_marker = publish_record_for_gc_cleaner_test(
                &mut log,
                12,
                12,
                &test_struct_publication(41, 7, 9),
            );
            let recovered = log.recover_region_snapshot().unwrap().unwrap();
            let records = recovered
                .materialize_selected_object_records(&[41])
                .unwrap();
            assert_eq!(records.len(), 1);
            let winner = &records[0];
            assert_eq!(winner.object_id, 41);
            assert_eq!(winner.version, 7);
            let retired = log
                .retire_whole_dead_object_chunks(
                    &[],
                    &[PersistentRecoveredRecordLocation {
                        object_id: crate::runtime::transaction::ObjectId { object_index: 41 },
                        version: winner.version,
                        data_block: winner.data_block,
                        data_offset: winner.data_offset,
                        record_len: winner.record_len,
                    }],
                )
                .unwrap();
            assert_eq!(retired, vec![first_marker.chunk_start_block]);
        }
        let mut log = TxDurableLog::open_file_backed(&path).unwrap();
        let second_marker = publish_record_for_gc_cleaner_test(
            &mut log,
            13,
            13,
            &test_struct_publication(42, 1, 11),
        );
        assert_eq!(
            second_marker.chunk_start_block,
            first_marker.chunk_start_block
        );
        assert_eq!(
            second_marker.data_block_generation,
            first_marker.data_block_generation + 1
        );
        let expected = test_support::encode_persisted_publications_for_test(
            &[test_struct_publication(42, 1, 11)],
            &[DurableDataRecordPointer {
                chunk_start_block: second_marker.chunk_start_block,
                data_block: second_marker.data_block,
                data_offset: second_marker.data_offset,
                data_block_generation: second_marker.data_block_generation,
                durable_region_index: second_marker.durable_region_index,
            }],
            |_| bail!("scalar fixture has no outside edges"),
        )
        .unwrap()
        .remove(0)
        .payload;
        let consumed = log
            .with_recovered_region_snapshot(&mut |recovered, source| {
                let records = recovered.materialize_selected_object_records(&[42])?;
                assert_eq!(records.len(), 1);
                let winner = &records[0];
                assert_eq!(winner.object_id, 42);
                assert_eq!(winner.version, 1);
                assert_eq!(winner.data_block, second_marker.data_block);
                assert_eq!(winner.data_offset, second_marker.data_offset);
                winner.with_source_record_bytes(source.unwrap().as_ref(), &mut |bytes| {
                    assert_eq!(bytes, expected);
                    Ok(())
                })?;
                assert!(
                    recovered
                        .materialize_selected_object_records(&[41])
                        .is_err()
                );
                Ok(())
            })
            .unwrap();
        assert!(consumed);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires real fsdax PMEM and WASMTIME_TEST_REAL_PMEM=1"]
    fn dax_pmem_fsdax_durable_log_reuses_retired_object_chunk_after_reopen() {
        let mut publication_fixture = test_support::PublicationFixture::default();
        let file_name = format!("dax-pmem-object-gc-{}.log", std::process::id());
        let Some(path) = real_pmem_durable_log_test_path(&file_name) else {
            eprintln!("set WASMTIME_TEST_REAL_PMEM=1 to run this test");
            return;
        };
        let _ = std::fs::remove_file(&path);
        let first_marker;

        {
            let mut log = TxDurableLog::create_dax_pmem_fsdax_for_test(&path, 32).unwrap();
            log.ensure_type_layout(&test_struct_type_layout()).unwrap();
            first_marker = {
                let binding = publication_fixture.bind_stream(&log, 12, 12).unwrap();
                #[cfg(feature = "transaction-address-offset")]
                let chain_plan =
                    test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
                let mut sink = log.bound_stream_sink(&binding).unwrap();
                let publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 12);
                #[cfg(feature = "transaction-address-offset")]
                let publisher = publisher.with_direct_chain(chain_plan);
                let mut publisher = publisher;
                let marker = publisher
                    .publish_object_publication_before_commit(&test_struct_publication(41, 7, 9))
                    .unwrap();
                publisher.publish_commit_lp(marker).unwrap();
                marker
            };

            let recovered = log.recover_region_snapshot().unwrap().unwrap();
            let first_winner = recovered
                .materialize_selected_object_records(&[41])
                .unwrap()
                .into_iter()
                .find(|winner| winner.object_id == 41)
                .unwrap();
            let retired = log
                .retire_whole_dead_object_chunks(
                    &[],
                    &[PersistentRecoveredRecordLocation {
                        object_id: crate::runtime::transaction::ObjectId { object_index: 41 },
                        version: first_winner.version,
                        data_block: first_winner.data_block,
                        data_offset: first_winner.data_offset,
                        record_len: first_winner.record_len,
                    }],
                )
                .unwrap();
            assert_eq!(retired, vec![first_marker.chunk_start_block]);
        }

        {
            let mut log = TxDurableLog::open_dax_pmem_fsdax_for_test(&path, 32).unwrap();
            let second_marker = {
                let binding = publication_fixture.bind_stream(&log, 13, 13).unwrap();
                #[cfg(feature = "transaction-address-offset")]
                let chain_plan =
                    test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
                let mut sink = log.bound_stream_sink(&binding).unwrap();
                let publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 13);
                #[cfg(feature = "transaction-address-offset")]
                let publisher = publisher.with_direct_chain(chain_plan);
                let mut publisher = publisher;
                let marker = publisher
                    .publish_object_publication_before_commit(&test_struct_publication(42, 1, 11))
                    .unwrap();
                publisher.publish_commit_lp(marker).unwrap();
                marker
            };

            assert_eq!(
                second_marker.chunk_start_block,
                first_marker.chunk_start_block
            );
            assert_eq!(
                second_marker.data_block_generation,
                first_marker.data_block_generation + 1
            );

            let consumed = log
                .with_recovered_region_snapshot(&mut |recovered, source| {
                    let winners = recovered.materialize_selected_object_records(&[42])?;
                    assert_eq!(winners.len(), 1);
                    let winner = &winners[0];
                    assert_eq!(winner.object_id, 42);
                    assert_eq!(winner.version, 1);
                    assert_eq!(winner.data_block, second_marker.data_block);
                    assert_eq!(winner.data_offset, second_marker.data_offset);
                    let expected = encode_object_record_for_test(
                        42,
                        1,
                        TEST_STRUCT_TYPE_LAYOUT_ID,
                        &ObjectPayload::Struct(vec![ObjectValue::I32(11)]),
                    )?;
                    winner.with_source_record_bytes(source.unwrap().as_ref(), &mut |bytes| {
                        assert_eq!(bytes, expected);
                        Ok(())
                    })?;
                    // An explicit request for the retired ID must fail; querying
                    // only 42 cannot establish the absence of lazy, unrooted 41.
                    assert!(
                        recovered
                            .materialize_selected_object_records(&[41])
                            .is_err()
                    );
                    Ok(())
                })
                .unwrap();
            assert!(consumed);
        }

        let _ = std::fs::remove_file(path);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires real fsdax PMEM, WASMTIME_TEST_REAL_PMEM=1, and WASMTIME_DAX_STRESS_BYTES"]
    fn dax_pmem_fsdax_persistent_data_stress() {
        if std::env::var("WASMTIME_TEST_REAL_PMEM").ok().as_deref() != Some("1") {
            eprintln!("set WASMTIME_TEST_REAL_PMEM=1 to run this test");
            return;
        }
        if std::env::var_os("WASMTIME_DAX_STRESS_BYTES").is_none() {
            eprintln!("set WASMTIME_DAX_STRESS_BYTES to the per-root byte budget");
            return;
        }

        let config = match dax_pmem_stress_config_from_env() {
            Ok(config) => config,
            Err(err) => {
                eprintln!("{err}");
                return;
            }
        };

        dax_pmem_fsdax_stress_impl(&config).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_stress_report_includes_recovery_workers() {
        let object = ObjectStressStats {
            path: std::path::PathBuf::from("/tmp/object.log"),
            payload_blocks: 17,
            object_count: 23,
            sampled_object_count: 5,
            bucket_counts: [1, 2, 3, 4, 5],
            requested_logical_bytes: 256 * 1024 * 1024,
            encoded_bytes: 128 * 1024 * 1024,
            populate_elapsed: std::time::Duration::from_secs(2),
            recovery_elapsed: std::time::Duration::from_millis(250),
            recovery_samples: Vec::new(),
            recovery_workers: 7,
            recovered_object_count: 23,
        };
        let linear = LinearStressStats {
            paths: vec![std::path::PathBuf::from("/tmp/linear.log")],
            committed_bytes: 64 * 1024 * 1024,
            pages: 42,
            sample_count: 9,
            populate_elapsed: std::time::Duration::from_secs(4),
            reopen_validate_elapsed: std::time::Duration::from_millis(500),
        };

        let line = format_dax_stress_line(
            3,
            1024 * 1024 * 1024,
            400 * 1024 * 1024,
            500 * 1024 * 1024,
            124 * 1024 * 1024,
            &object,
            &linear,
        );

        assert!(line.contains("rec=0.250s rec_workers=7 lin=16.0MiB/s"));
        assert!(line.contains("objects=23 recovered=23"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_stress_split_supports_object_only_mode() {
        let split = dax_stress_split_for_test(1024, true).unwrap();

        assert_eq!(split.object_target_bytes, 1024);
        assert_eq!(split.linear_target_bytes, 0);
        assert_eq!(split.headroom_bytes, 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_stress_line_reports_multi_region_recovery_workers() {
        let regions = vec![
            RegionRecoveryStatsForTest {
                root_index: 0,
                numa_node: Some(0),
                workers: 8,
                worker_nodes: vec![Some(0), Some(0)],
                recovered_bytes: 512 * 1024 * 1024,
                elapsed: std::time::Duration::from_secs(1),
            },
            RegionRecoveryStatsForTest {
                root_index: 1,
                numa_node: Some(1),
                workers: 8,
                worker_nodes: vec![Some(1), Some(1)],
                recovered_bytes: 512 * 1024 * 1024,
                elapsed: std::time::Duration::from_secs(1),
            },
        ];

        let line = format_multi_region_dax_recovery_line_for_test(
            &regions,
            std::time::Duration::from_millis(250),
            std::time::Duration::from_millis(1250),
        );

        assert!(line.contains("region_workers=[8,8]"));
        assert!(line.contains("total_workers=16"));
        assert!(line.contains("worker_budget=planned"));
        assert!(line.contains("numa=[0,1]"));
        assert!(line.contains("region_recovery_elapsed=["));
        assert!(line.contains("region_worker_nodes=[[0,0],[1,1]]"));
        assert!(line.contains("region_recovery_max=1.000s"));
        assert!(line.contains("merge_elapsed=0.250s"));
        assert!(line.contains("total_recovery_elapsed=1.250s"));
        assert!(line.contains("total_recovery_mibps=819.2"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_stress_multi_region_object_log_configs_use_existing_file_lengths() {
        let temp = tempfile::tempdir().unwrap();
        let pmem0 = temp.path().join("pmem0");
        let pmem1 = temp.path().join("pmem1");
        std::fs::create_dir_all(&pmem0).unwrap();
        std::fs::create_dir_all(&pmem1).unwrap();

        let path0 = pmem0.join("object-0.log");
        let path1 = pmem1.join("object-1.log");
        std::fs::File::create(&path0)
            .unwrap()
            .set_len(16 * 1024 * 1024)
            .unwrap();
        std::fs::File::create(&path1)
            .unwrap()
            .set_len(32 * 1024 * 1024)
            .unwrap();

        let regions = vec![
            MultiRegionDaxObjectLogForTest {
                root_index: 0,
                path: path0.clone(),
                numa_node: infer_dax_stress_numa_node(&pmem0),
                object_count: 0,
                encoded_bytes: 0,
                seed: 0,
                recovery_samples: Vec::new(),
            },
            MultiRegionDaxObjectLogForTest {
                root_index: 1,
                path: path1.clone(),
                numa_node: infer_dax_stress_numa_node(&pmem1),
                object_count: 0,
                encoded_bytes: 0,
                seed: 0,
                recovery_samples: Vec::new(),
            },
        ];

        let configs = build_multi_region_dax_object_log_configs_for_test(&regions).unwrap();

        assert_eq!(configs.len(), 2);
        assert_eq!(configs[0].path, path0);
        assert_eq!(configs[0].reserved_len, 16 * 1024 * 1024);
        assert_eq!(configs[0].numa_node, Some(0));
        assert_eq!(configs[1].path, path1);
        assert_eq!(configs[1].reserved_len, 32 * 1024 * 1024);
        assert_eq!(configs[1].numa_node, Some(1));
        assert!(configs[0].address_base < configs[1].address_base);
        assert!(configs[0].address_base + configs[0].reserved_len <= configs[1].address_base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_stress_recovery_selects_all_published_ids_and_validates_samples() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut log = TxDurableLog::create_file_backed(&temp.path().join("objects.log"), 32)?;
        log.ensure_type_layout(&stress_array_type_layout())?;
        let roots = [(0usize, 3usize), (2, 2)];
        let seed = STRESS_DEFAULT_SEED;
        let mut samples = Vec::new();
        for (root_index, count) in roots {
            let mut publications = Vec::new();
            for ordinal in 1..=count {
                let object_id = dax_stress_object_id(root_index, ordinal as u64)?;
                let requested_logical_bytes = 32 + ordinal as u64 * 8;
                let payload =
                    deterministic_array_payload(seed, object_id, requested_logical_bytes)?;
                let record = encode_object_record_for_test(
                    object_id,
                    1,
                    STRESS_ARRAY_TYPE_LAYOUT_ID,
                    &payload,
                )?;
                publications.push(PendingPublication::persistent_object_for_test(
                    PackedGranuleDomain::TArray,
                    object_id,
                    1,
                    STRESS_ARRAY_TYPE_LAYOUT_ID,
                    &record,
                ));
                samples.push(ObjectRecoverySample {
                    object_id,
                    requested_logical_bytes,
                });
            }
            publish_object_batch(&mut log, root_index, 1, &publications)?;
        }
        let recovered = log
            .recover_region_snapshot()?
            .context("stress regression snapshot missing")?;
        let single = recover_published_stress_objects(&recovered, [(0, 3)])?;
        assert_eq!(
            single.iter().map(|w| w.object_id).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        let winners = recover_published_stress_objects(&recovered, roots)?;
        assert_eq!(winners.len(), 5);
        let by_id = winners
            .iter()
            .map(|w| (w.object_id, w))
            .collect::<BTreeMap<_, _>>();
        assert!(!by_id.contains_key(&41));
        let source = recovered
            .mapped_region_source()
            .context("stress regression source missing")?;
        validate_recovered_object_samples(seed, &samples, &by_id, source)?;
        // A missing expected publication must stay an error, rather than being
        // hidden by selecting whatever happened to survive recovery.
        assert!(recover_published_stress_objects(&recovered, [(0, 4)]).is_err());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_stress_object_ids_are_root_unique() {
        assert_eq!(dax_stress_object_id(0, 1).unwrap(), 1);
        let second_root_first = dax_stress_object_id(1, 1).unwrap();
        let second_root_second = dax_stress_object_id(1, 2).unwrap();
        assert!(second_root_first > dax_stress_object_id(0, 2).unwrap());
        assert_eq!(second_root_second, second_root_first + 1);
    }

    #[test]
    fn file_backed_recovery_handles_many_large_object_records_without_materializing_bytes()
    -> Result<()> {
        let temp = tempfile::Builder::new()
            .prefix("wasmtime-zero-copy-recovery")
            .tempdir()?;
        let path = temp.path().join("region.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 256)?;
        let layout = scalar_struct_type_layout_for_test(9001, 8192);
        log.ensure_type_layout(&layout)?;
        let mut expected_record_lens = Vec::new();
        let mut sampled_expected_records = BTreeMap::new();
        let sampled_object_ids = [0u64, 17, 255, 511];

        let mut fixture = test_support::PublicationFixture::default();
        let mut batch = Vec::new();
        for object_id in 0..512u64 {
            let object_record = large_recovery_record_for_test(object_id, layout.id().get())?;
            expected_record_lens.push(u64::try_from(object_record.len())?);
            if sampled_object_ids.contains(&object_id) {
                sampled_expected_records.insert(object_id, object_record.clone());
            }
            let publication = PendingPublication::persistent_object(
                PackedGranuleDomain::TStruct,
                object_id,
                1,
                layout.id().get(),
                object_record,
            )?;
            batch.push(publication);
            if batch.len() == 32 {
                // Reserve small records together; one new chunk per object
                // would change this fixed-capacity fixture's storage geometry.
                test_support::publish_bound_publications_for_test(
                    &mut log,
                    &mut fixture,
                    u32::try_from(object_id / 32)? + 1,
                    &batch,
                )?;
                batch.clear();
            }
        }

        assert!(batch.is_empty());
        let recovered = log.recover_region_snapshot()?.unwrap();
        // Explicit publication-record inspection; this workload has no durable
        // roots and does not ask normal recovery to retain all 512 bodies.
        let winners =
            recovered.materialize_selected_object_records(&(0..512).collect::<Vec<_>>())?;
        assert_eq!(winners.len(), 512);
        let recovered_object_ids = winners
            .iter()
            .map(|winner| winner.object_id)
            .collect::<Vec<_>>();
        assert_eq!(recovered_object_ids, (0..512).collect::<Vec<_>>());
        assert_eq!(
            winners
                .iter()
                .map(|winner| winner.record_len)
                .collect::<Vec<_>>(),
            expected_record_lens
        );
        let mapped_source = recovered
            .mapped_region_source()
            .context("file-backed recovery should expose a mapped region source")?;
        let winners_by_id = winners
            .iter()
            .map(|winner| (winner.object_id, winner))
            .collect::<BTreeMap<_, _>>();
        for (object_id, expected_record) in &sampled_expected_records {
            let expected_record = {
                let winner = winners_by_id[object_id];
                let pointer = log.gc_page_reader()?.with_region_view(0, |view| {
                    let meta = view.block_meta(winner.data_block)?;
                    Ok(DurableDataRecordPointer {
                        chunk_start_block: meta.chunk_start,
                        data_block: winner.data_block,
                        data_offset: winner.data_offset,
                        data_block_generation: meta.generation,
                        durable_region_index: 0,
                    })
                })?;
                let draft = PendingPublication::persistent_object(
                    PackedGranuleDomain::TStruct,
                    *object_id,
                    1,
                    layout.id().get(),
                    expected_record.clone(),
                )?;
                test_support::encode_persisted_publications_for_test(&[draft], &[pointer], |_| {
                    bail!("scalar sample has no outside edges")
                })?
                .remove(0)
                .payload
            };
            let winner = winners_by_id.get(object_id).with_context(|| {
                format!("missing recovered winner for sampled object {object_id}")
            })?;
            assert_recovered_winner_matches_expected_record(
                winner,
                mapped_source,
                &expected_record,
            )?;
        }
        Ok(())
    }

    fn large_recovery_record_for_test(object_id: u64, type_layout_id: u32) -> Result<Vec<u8>> {
        let word_count = 512usize
            + usize::try_from((object_id % 11) * 37).context("word count conversion overflow")?;
        let payload = ObjectPayload::Struct(
            (0..word_count)
                .map(|index| {
                    let pattern = object_id
                        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                        .rotate_left(17)
                        ^ u64::try_from(index)
                            .unwrap()
                            .wrapping_mul(0xd1b5_4a32_d192_ed03)
                            .rotate_right(9);
                    ObjectValue::I32(pattern as i32)
                })
                .collect(),
        );
        encode_object_record_for_test(object_id, 1, type_layout_id, &payload)
    }

    fn assert_recovered_winner_matches_expected_record(
        winner: &RecoveredObjectWinner,
        source: &dyn crate::runtime::vm::block_region::MappedRegionSource,
        expected_record: &[u8],
    ) -> Result<()> {
        #[cfg(feature = "transaction-address-offset")]
        let expected_record = {
            // Compare the selected application frame; the adjacent native
            // auxiliary frame is certified separately by recovery.
            let mut bytes = expected_record.to_vec();
            let mut header = TxObjectHeader::read_from_prefix(&bytes)?;
            header.flags |= crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG
                | crate::runtime::transaction::persist::direct_chain_format::CHAIN_RECORD_FLAG;
            bytes[..core::mem::size_of_val(&header)].copy_from_slice(&header.as_bytes());
            bytes
        };
        #[cfg(feature = "transaction-address-offset")]
        let expected_record = expected_record.as_slice();
        let mut matched = false;
        winner.with_source_record_bytes(source, &mut |bytes| {
            if bytes != expected_record {
                bail!(
                    "recovered record mismatch for sampled object {} {}",
                    winner.object_id,
                    describe_record_byte_mismatch(expected_record, bytes),
                );
            }
            matched = true;
            Ok(())
        })?;
        ensure!(
            matched,
            "sampled object {} did not map recovered record bytes",
            winner.object_id,
        );
        Ok(())
    }

    #[test]
    fn file_backed_transaction_log_separates_object_and_tmemory_data_streams() {
        let mut publication_fixture = test_support::PublicationFixture::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
        log.ensure_type_layout(&test_struct_type_layout()).unwrap();
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![1, 2, 3, 4]);
        let publication = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            TEST_STRUCT_TYPE_LAYOUT_ID,
            &encode_object_record_for_test(
                41,
                7,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
            )
            .unwrap(),
        );

        {
            let binding = publication_fixture.bind_stream(&log, 12, 12).unwrap();
            #[cfg(feature = "transaction-address-offset")]
            let chain_plan = test_support::prepare_direct_publication_plan_for_test(&log).unwrap();
            let mut sink = log.bound_stream_sink(&binding).unwrap();
            let publisher = StreamPublisher::new_for_test(&mut sink, binding.stream_id(), 12);
            #[cfg(feature = "transaction-address-offset")]
            let publisher = publisher.with_direct_chain(chain_plan);
            let mut publisher = publisher;
            publisher
                .publish_tmemory_undo_before_in_place_write(&undo)
                .unwrap();
            publisher
                .publish_object_publication_before_commit(&publication)
                .unwrap();
        }

        let entries = log.log_entries_for_test(publication_fixture.stream_id(12));
        assert_eq!(entries[0].role().unwrap(), TxLogEntryRole::TMemoryUndo);
        assert_eq!(entries[1].role().unwrap(), TxLogEntryRole::TObjectPub);
        let tmemory_data_stream = log
            .data_chunk_stream_id_for_data_block_for_test(entries[0].data_block)
            .unwrap();
        let object_data_stream = log
            .data_chunk_stream_id_for_data_block_for_test(entries[1].data_block)
            .unwrap();

        assert_ne!(tmemory_data_stream, object_data_stream);
    }

    #[test]
    fn file_backed_transaction_log_reopens_and_appends_to_existing_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let first = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![1, 2, 3, 4]);
        {
            let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
            let mut sink = log.stream_sink(12);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 12, 12);
            publisher
                .publish_tmemory_undo_before_in_place_write(&first)
                .unwrap();
        }

        let second = PendingGranuleUndo::tmemory(0x1000_0000_1000_002a, 8, vec![5, 6, 7, 8]);
        {
            let mut log = TxDurableLog::open_file_backed(&path).unwrap();
            let final_marker = {
                let mut sink = log.stream_sink(13);
                let mut publisher = StreamPublisher::new_for_test(&mut sink, 13, 13);
                publisher
                    .publish_tmemory_undo_before_in_place_write(&second)
                    .unwrap()
            };
            let mut sink = log.stream_sink(13);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 13, 13);
            publisher.publish_commit_lp(final_marker).unwrap();
        }

        let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
        assert_eq!(recovered.tmemory_undo_rollbacks.len(), 1);
        assert_eq!(
            recovered.tmemory_undo_rollbacks[0].old_granule_bytes,
            vec![1, 2, 3, 4]
        );
    }

    #[test]
    fn file_backed_logs_sharing_allocator_lock_allocate_distinct_undo_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let allocator_lock = Arc::new(Mutex::new(()));

        let first = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![1, 2, 3, 4]);
        {
            let mut log = TxDurableLog::create_file_backed_with_allocator_lock(
                &path,
                64,
                allocator_lock.clone(),
            )
            .unwrap();
            let mut sink = log.stream_sink(12);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 12, 12);
            publisher
                .publish_tmemory_undo_before_in_place_write(&first)
                .unwrap();
        }

        let second = PendingGranuleUndo::tmemory(0x1000_0000_1000_002a, 8, vec![5, 6, 7, 8]);
        {
            let mut log =
                TxDurableLog::open_file_backed_with_allocator_lock(&path, allocator_lock).unwrap();
            let mut sink = log.stream_sink(13);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 13, 13);
            publisher
                .publish_tmemory_undo_before_in_place_write(&second)
                .unwrap();
        }

        let reopened = TxDurableLog::open_file_backed(&path).unwrap();
        let first_entries = reopened.log_entries_for_test(12);
        let second_entries = reopened.log_entries_for_test(13);

        assert_eq!(first_entries.len(), 1);
        assert_eq!(second_entries.len(), 1);
        assert_ne!(first_entries[0].data_block, second_entries[0].data_block);

        let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
        assert_eq!(recovered.tmemory_undo_rollbacks.len(), 2);
    }

    #[test]
    fn file_backed_cleanup_identity_follows_storage_across_path_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let alias = dir.path().join("tx-log-alias.bin");
        let original = TxDurableLog::create_file_backed(&path, 32).unwrap();
        let identity = original.cleanup_identity().clone();
        drop(original);

        std::fs::hard_link(&path, &alias).unwrap();
        let aliased = TxDurableLog::open_file_backed(&alias).unwrap();
        assert_eq!(aliased.cleanup_identity(), &identity);
    }

    #[test]
    fn file_backed_cleanup_identity_changes_when_path_is_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let original = TxDurableLog::create_file_backed(&path, 32).unwrap();
        let original_identity = original.cleanup_identity().clone();
        drop(original);

        let replacement = TxDurableLog::create_file_backed(&path, 32).unwrap();
        assert_ne!(replacement.cleanup_identity(), &original_identity);
    }

    #[test]
    fn file_backed_recreation_waits_for_the_existing_image_operation_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let _original = TxDurableLog::create_file_backed(&path, 32).unwrap();
        let storage_key =
            crate::runtime::vm::block_region::file_backed_region_storage_coordination_key(&path)
                .unwrap();
        let operation_lock = shared_allocator_lock_for_storage(storage_key, None).unwrap();
        let guard = operation_lock.lock().unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();
        let replacement_path = path.clone();
        let worker = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let replacement = TxDurableLog::create_file_backed(&replacement_path, 32).unwrap();
            finished_tx
                .send(replacement.cleanup_identity().clone())
                .unwrap();
        });
        started_rx.recv().unwrap();
        assert!(
            finished_rx
                .recv_timeout(std::time::Duration::from_millis(50))
                .is_err()
        );

        drop(guard);
        // Creating the replacement syncs a new image to disk, which a loaded
        // machine can delay by seconds: the bound only turns a hang into a
        // failure.
        let replacement_identity = finished_rx
            .recv_timeout(crate::runtime::transaction::region_runtime::TRANSACTION_TEST_GATE_TIMEOUT)
            .unwrap();
        worker.join().unwrap();
        assert_ne!(&replacement_identity, _original.cleanup_identity());
    }

    // A runtime, Store or fixture may keep an operation lock after its file
    // was closed and unlinked. ext4 and xfs hand the freed inode number to the
    // next new file at once; that file must not inherit the dead file's
    // operation lock, nor fail to bind its own.
    #[test]
    fn file_backed_creation_ignores_the_lock_of_an_unlinked_inode_with_its_number() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let mut reused = 0;
        for attempt in 0..16 {
            let old_path = dir.path().join(format!("old-{attempt}.bin"));
            let old = TxDurableLog::create_file_backed(&old_path, 32).unwrap();
            let old_inode = std::fs::metadata(&old_path).unwrap().ino();
            let old_key =
                crate::runtime::vm::block_region::file_backed_region_storage_coordination_key(
                    &old_path,
                )
                .unwrap();
            let retained = shared_allocator_lock_for_storage(old_key.clone(), None).unwrap();
            drop(old);
            std::fs::remove_file(&old_path).unwrap();

            let new_path = dir.path().join(format!("new-{attempt}.bin"));
            let new = TxDurableLog::create_file_backed(&new_path, 32).unwrap();
            let new_key =
                crate::runtime::vm::block_region::file_backed_region_storage_coordination_key(
                    &new_path,
                )
                .unwrap();
            assert_ne!(new_key, old_key);
            let new_lock = shared_allocator_lock_for_storage(new_key, None).unwrap();
            assert!(!Arc::ptr_eq(&new_lock, &retained));
            if std::fs::metadata(&new_path).unwrap().ino() == old_inode {
                reused += 1;
            }
            drop(new);
            drop(retained);
        }
        // Not asserted: whether the filesystem reused a number is its choice.
        eprintln!("inode numbers reused in {reused} of 16 creations");
    }

    #[test]
    fn separately_opened_file_backed_logs_coordinate_parallel_publication_and_commit() {
        const WORKERS: usize = 8;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        drop(TxDurableLog::create_file_backed(&path, 128).unwrap());
        let barrier = Arc::new(std::sync::Barrier::new(WORKERS));
        let commit_barrier = Arc::new(std::sync::Barrier::new(WORKERS));
        let mut workers = Vec::new();

        for worker in 0..WORKERS {
            let path = path.clone();
            let barrier = barrier.clone();
            let commit_barrier = commit_barrier.clone();
            workers.push(std::thread::spawn(move || {
                let mut log = TxDurableLog::open_file_backed(&path).unwrap();
                barrier.wait();
                let stream_id = u32::try_from(worker + 1).unwrap();
                let undo = PendingGranuleUndo::tmemory(
                    0x1000_0000_0000_1000 + u64::try_from(worker).unwrap(),
                    stream_id,
                    vec![u8::try_from(worker).unwrap(); 64],
                );
                let mut sink = log.stream_sink(stream_id);
                let mut publisher = StreamPublisher::new_for_test(&mut sink, stream_id, stream_id);
                let marker = publisher
                    .publish_tmemory_undo_before_in_place_write(&undo)
                    .unwrap();
                commit_barrier.wait();
                publisher.publish_commit_lp(marker).unwrap();
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }

        let reopened = TxDurableLog::open_file_backed(&path).unwrap();
        let data_blocks = (1..=WORKERS)
            .map(|stream_id| {
                reopened.log_entries_for_test(u32::try_from(stream_id).unwrap())[0].data_block
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(data_blocks.len(), WORKERS);
        let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
        assert!(recovered.tmemory_undo_rollbacks.is_empty());
    }

    #[test]
    fn generation_mismatch_does_not_acknowledge_linear_undo_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let mut log = TxDurableLog::create_file_backed(&path, 32).unwrap();
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_2000, 1, vec![1; 64]);
        let marker = {
            let mut sink = log.stream_sink(1);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 1, 1);
            publisher
                .publish_tmemory_undo_before_in_place_write(&undo)
                .unwrap()
        };
        let mut chunk = LinearUndoChunkId::from_marker(marker);
        chunk.generation = chunk.generation.wrapping_add(1);
        assert!(
            log.retire_committed_linear_undo_chunk(chunk).is_err(),
            "generation mismatch must keep deferred cleanup pending"
        );
    }

    #[test]
    fn stale_file_backed_handle_refuses_cleanup_after_path_recreation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let mut stale = TxDurableLog::create_file_backed(&path, 32).unwrap();
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_3000, 1, vec![1; 64]);
        let marker = {
            let mut sink = stale.stream_sink(1);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 1, 1);
            publisher
                .publish_tmemory_undo_before_in_place_write(&undo)
                .unwrap()
        };

        let replacement = TxDurableLog::create_file_backed(&path, 32).unwrap();
        assert_ne!(replacement.cleanup_identity(), stale.cleanup_identity());
        let lp_err = {
            let mut sink = stale.stream_sink(1);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 1, 1);
            publisher.publish_commit_lp(marker).unwrap_err()
        };
        assert!(lp_err.to_string().contains("storage incarnation changed"));
        let err = stale
            .retire_committed_linear_undo_chunk(LinearUndoChunkId::from_marker(marker))
            .unwrap_err();
        assert!(err.to_string().contains("storage incarnation changed"));
    }

    #[test]
    fn shared_file_backed_logs_do_not_reuse_retired_undo_chunk_generations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let allocator_lock = Arc::new(Mutex::new(()));
        let mut first =
            TxDurableLog::create_file_backed_with_allocator_lock(&path, 64, allocator_lock.clone())
                .unwrap();
        let mut second =
            TxDurableLog::open_file_backed_with_allocator_lock(&path, allocator_lock).unwrap();
        let mut locations = BTreeSet::new();

        for iteration in 0..8u64 {
            let log = if iteration % 2 == 0 {
                &mut first
            } else {
                &mut second
            };
            let undo = PendingGranuleUndo::tmemory(
                0x1000_0000_0000_0100 + iteration,
                u32::try_from(iteration).unwrap(),
                vec![u8::try_from(iteration).unwrap(); 64],
            );
            let marker = {
                let mut sink = log.stream_sink(12);
                let mut publisher = StreamPublisher::new_for_test(&mut sink, 12, 12);
                publisher
                    .publish_tmemory_undo_before_in_place_write(&undo)
                    .unwrap()
            };
            {
                let mut sink = log.stream_sink(12);
                let mut publisher = StreamPublisher::new_for_test(&mut sink, 12, 12);
                publisher.publish_commit_lp(marker).unwrap();
            }
            assert!(
                locations.insert((marker.chunk_start_block, marker.data_block_generation)),
                "retired undo chunk generation was reused: {marker:?}"
            );
        }

        let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
        assert!(recovered.tmemory_undo_rollbacks.is_empty());
    }

    #[test]
    fn stale_file_backed_data_cursor_refreshes_after_shared_chunk_reuse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let mut first = TxDurableLog::create_file_backed(&path, 64).unwrap();

        let first_marker = {
            let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0300, 1, vec![1; 64]);
            let mut sink = first.stream_sink(1);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 1, 1);
            let marker = publisher
                .publish_tmemory_undo_before_in_place_write(&undo)
                .unwrap();
            publisher
                .publish_commit_lp_deferred_retirement(marker)
                .unwrap();
            marker
        };

        let mut second = TxDurableLog::open_file_backed(&path).unwrap();
        second
            .retire_committed_linear_undo_chunk(LinearUndoChunkId::from_marker(first_marker))
            .unwrap();
        let reused_marker = {
            let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0301, 2, vec![2; 64]);
            let mut sink = second.stream_sink(2);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 2, 2);
            publisher
                .publish_tmemory_undo_before_in_place_write(&undo)
                .unwrap()
        };
        assert_eq!(
            reused_marker.chunk_start_block,
            first_marker.chunk_start_block
        );

        let stale_handle_marker = {
            let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_0302, 3, vec![3; 64]);
            let mut sink = first.stream_sink(1);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 1, 3);
            publisher
                .publish_tmemory_undo_before_in_place_write(&undo)
                .unwrap()
        };
        let expected_stream = DurableDataStream::TMemoryUndo
            .file_backed_stream_id(1)
            .unwrap();
        assert_eq!(
            first
                .data_chunk_stream_id_for_data_block_for_test(stale_handle_marker.data_block)
                .unwrap(),
            expected_stream,
            "the stale handle appended into another stream's reused data chunk"
        );
    }

    #[test]
    fn file_backed_log_invalidates_its_cursor_after_retiring_an_undo_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        let allocator_lock = Arc::new(Mutex::new(()));
        let mut log =
            TxDurableLog::create_file_backed_with_allocator_lock(&path, 64, allocator_lock)
                .unwrap();
        let mut locations = BTreeSet::new();

        for iteration in 0..2u64 {
            let undo = PendingGranuleUndo::tmemory(
                0x1000_0000_0000_0200 + iteration,
                u32::try_from(iteration).unwrap(),
                vec![u8::try_from(iteration).unwrap(); 64],
            );
            let marker = {
                let mut sink = log.stream_sink(13);
                let mut publisher = StreamPublisher::new_for_test(&mut sink, 13, 13);
                publisher
                    .publish_tmemory_undo_before_in_place_write(&undo)
                    .unwrap()
            };
            {
                let mut sink = log.stream_sink(13);
                let mut publisher = StreamPublisher::new_for_test(&mut sink, 13, 13);
                publisher.publish_commit_lp(marker).unwrap();
            }
            assert!(
                locations.insert((marker.chunk_start_block, marker.data_block_generation)),
                "retired undo chunk generation was reused: {marker:?}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn file_backed_multi_region_durable_log_test_constructors_expose_region_count() {
        let dir = tempfile::tempdir().unwrap();
        let reserved_len = 32 * crate::runtime::vm::block_region::BLOCK_SIZE;
        let regions = vec![
            TMemoryRegionConfig::new_for_test(
                dir.path().join("tx-log-a.bin"),
                0x6000_0000_0000,
                reserved_len,
            ),
            TMemoryRegionConfig::new_for_test(
                dir.path().join("tx-log-b.bin"),
                0x6000_0200_0000,
                reserved_len,
            ),
        ];

        let log = TxDurableLog::create_file_backed_regions_for_test(regions.clone()).unwrap();
        assert_eq!(log.region_count_for_test(), 2);
        let cleanup_identity = log.cleanup_identity().clone();
        drop(log);

        let reopened = TxDurableLog::open_file_backed_regions_for_test(regions).unwrap();
        assert_eq!(reopened.region_count_for_test(), 2);
        assert_eq!(reopened.cleanup_identity(), &cleanup_identity);
    }

    #[test]
    fn file_backed_open_keeps_undo_until_explicit_committed_cleanup_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tx-log.bin");
        crate::runtime::vm::block_region::create_file_backed_region_image(&path, 64).unwrap();
        crate::runtime::vm::block_region::publish_committed_tmemory_undo_for_test(
            &path,
            12,
            0x1000_0000_0000_002a,
            13,
            &[1, 2, 3, 4],
        )
        .unwrap();

        let (old_chunk_start, old_generation) = {
            let recovered = TxDurableLog::recover_file_backed_for_test(&path).unwrap();
            assert!(recovered.tmemory_undo_rollbacks.is_empty());
            first_active_linear_undo_chunk_for_test(&path)
        };

        let mut log = TxDurableLog::open_file_backed(&path).unwrap();
        // Opening one region is not whole-cohort undo/rollback authority.
        // Recovery established this exact singleton transaction committed;
        // explicit cleanup can now release its original generation.
        assert_eq!(
            first_active_linear_undo_chunk_for_test(&path),
            (old_chunk_start, old_generation)
        );
        log.retire_committed_linear_undo_chunk(LinearUndoChunkId {
            durable_region_index: 0,
            chunk_start_block: old_chunk_start,
            generation: old_generation,
        })
        .unwrap();
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002b, 14, vec![5, 6, 7, 8]);
        let marker = {
            let mut sink = log.stream_sink(13);
            let mut publisher = StreamPublisher::new_for_test(&mut sink, 13, 13);
            publisher
                .publish_tmemory_undo_before_in_place_write(&undo)
                .unwrap()
        };

        assert_eq!(marker.chunk_start_block, old_chunk_start);
        assert_eq!(marker.data_block_generation, old_generation + 1);
    }

    #[test]
    fn encodes_tmemory_granule_record() {
        let publication =
            PendingPublication::tmemory_for_test(0x1000_0000_0000_0001, 5, &[1, 2, 3, 4]);
        let bytes = encode_data_record(&publication).unwrap();
        assert_eq!(u16::from_le_bytes(bytes[12..14].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 5);
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 4);
    }

    #[test]
    fn tmemory_undo_record_encodes_old_granule_bytes() {
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![9, 8, 7, 6]);
        let bytes = encode_undo_data_record(&undo).unwrap();

        assert_eq!(
            u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            0x1000_0000_0000_002a
        );
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 13);
        assert_eq!(
            u16::from_le_bytes(bytes[12..14].try_into().unwrap()),
            PackedGranuleDomain::TMemory as u16
        );
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 4);
        assert_eq!(&bytes[24..], &[9, 8, 7, 6]);
    }

    #[test]
    fn tmemory_undo_record_is_not_a_publication() {
        let undo = PendingGranuleUndo::tmemory(0x1000_0000_0000_002a, 13, vec![1, 2, 3, 4]);
        let publication = PendingPublication::tmemory_for_test(
            undo.logical_id,
            undo.version,
            &undo.old_granule_bytes,
        );

        assert_ne!(
            encode_undo_data_record(&undo).unwrap(),
            encode_data_record(&publication).unwrap()
        );
    }

    #[test]
    fn encodes_object_record_with_tx_object_header() {
        let bytes = encode_object_record_for_test(
            41,
            7,
            12,
            &ObjectPayload::Struct(vec![ObjectValue::I32(9)]),
        )
        .unwrap();
        let header = TxObjectHeader::read_from_prefix(&bytes).unwrap();
        assert_eq!(header.object_id, 41);
        assert_eq!(header.version, 7);
        assert_eq!(header.type_layout_id, 12);
    }

    #[test]
    fn object_publication_builds_object_logical_id() {
        let pub_ = PendingPublication::persistent_object_for_test(
            PackedGranuleDomain::TStruct,
            41,
            7,
            12,
            &[1, 2, 3],
        );
        let (domain, object_id) = unpack_object_granule_id(pub_.logical_id).unwrap();
        assert_eq!(domain, PackedGranuleDomain::TStruct);
        assert_eq!(object_id, 41);
        assert_eq!(pub_.version, 7);
        assert_eq!(pub_.type_layout_id, 12);
    }

    #[test]
    fn persistent_root_publication_encodes_global_object_id() {
        let publication = PendingPublication::persistent_global_root(0, 7, [Some(41_u64)]).unwrap();
        assert_eq!(
            publication.logical_id,
            (PackedGranuleDomain::TGlobal as u64) << 60
        );
        assert_eq!(publication.version, 7);
        assert_eq!(publication.kind, PackedGranuleDomain::TGlobal as u16);
        assert_eq!(publication.type_layout_id, 0);
        assert_eq!(publication.payload, (42_u64).to_le_bytes());
    }

    #[test]
    fn persistent_root_publication_encodes_table_object_ids() {
        let publication =
            PendingPublication::persistent_table_root(3, 9, [Some(41_u64), None, Some(99_u64)])
                .unwrap();
        let logical_id = ((PackedGranuleDomain::TTable as u64) << 60) | 3;
        assert_eq!(publication.logical_id, logical_id);
        assert_eq!(publication.version, 9);
        assert_eq!(publication.kind, PackedGranuleDomain::TTable as u16);
        assert_eq!(publication.type_layout_id, 0);
        let mut expected = Vec::new();
        expected.extend_from_slice(&42_u64.to_le_bytes());
        expected.extend_from_slice(&0_u64.to_le_bytes());
        expected.extend_from_slice(&100_u64.to_le_bytes());
        assert_eq!(publication.payload, expected);
    }

    #[test]
    fn persistent_root_publication_rejects_oversized_root_index() {
        let err =
            PendingPublication::persistent_global_root(1u64 << 60, 7, [Some(41_u64)]).unwrap_err();

        assert!(
            err.to_string()
                .contains("persistent root index does not fit in packed granule id payload"),
            "{err:?}"
        );
    }

    mod model_recovery {
        use super::*;
        use proptest::prelude::*;
        use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

        #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
        enum ModelRole {
            TObjectPub,
            TMemoryUndo,
        }

        #[derive(Clone, Debug, Eq, PartialEq)]
        struct ModelRecord {
            tx: u32,
            logical_id: u64,
            version: u32,
            role: ModelRole,
            payload_byte: u8,
            has_lp: bool,
        }

        #[derive(Clone, Debug, Default, Eq, PartialEq)]
        struct ExpectedRecovery {
            object_winners: BTreeSet<(u64, u32)>,
            tmemory_undo_rollbacks: BTreeSet<(u64, u32, Vec<u8>)>,
            tmemory_undo_rollback_count: usize,
        }

        fn expected_recovery(records: &[ModelRecord]) -> ExpectedRecovery {
            let mut records_by_tx = BTreeMap::<u32, Vec<&ModelRecord>>::new();
            for record in records {
                records_by_tx.entry(record.tx).or_default().push(record);
            }

            let mut object_versions = BTreeMap::<u64, u32>::new();
            let mut tmemory_undo_rollbacks = BTreeSet::new();
            let mut tmemory_undo_rollback_count = 0usize;

            for tx_records in records_by_tx.values() {
                let committed = tx_records.iter().any(|record| record.has_lp);
                if committed {
                    for record in tx_records {
                        if record.role != ModelRole::TObjectPub {
                            continue;
                        }
                        object_versions
                            .entry(record.logical_id)
                            .and_modify(|current| *current = (*current).max(record.version))
                            .or_insert(record.version);
                    }
                    continue;
                }

                for record in tx_records {
                    if record.role != ModelRole::TMemoryUndo {
                        continue;
                    }
                    // Semantic oracle: a successful update to this granule
                    // at the same or a newer version covers this failed write.
                    // Express coverage directly over committed transactions;
                    // do not reuse the runtime's recovery reducer or scanner.
                    let covered_by_commit = records_by_tx.values().any(|candidate| {
                        candidate.iter().any(|r| r.has_lp)
                            && candidate.iter().any(|r| {
                                r.role == ModelRole::TMemoryUndo
                                    && r.logical_id == record.logical_id
                                    && r.version >= record.version
                            })
                    });
                    if covered_by_commit {
                        continue;
                    }
                    tmemory_undo_rollbacks.insert((
                        record.logical_id,
                        record.version,
                        repeated_payload(record.payload_byte),
                    ));
                    tmemory_undo_rollback_count += 1;
                }
            }

            ExpectedRecovery {
                object_winners: object_versions.into_iter().collect(),
                tmemory_undo_rollbacks,
                tmemory_undo_rollback_count,
            }
        }

        #[test]
        fn oracle_failed_writes_are_covered_only_by_same_granule_committed_versions() {
            let a = 0x1000_0000_0000_000a;
            let b = 0x1000_0000_0000_000b;
            let records = [
                ModelRecord {
                    tx: 1,
                    logical_id: a,
                    version: 1,
                    role: ModelRole::TMemoryUndo,
                    payload_byte: 10,
                    has_lp: false,
                },
                ModelRecord {
                    tx: 2,
                    logical_id: a,
                    version: 2,
                    role: ModelRole::TMemoryUndo,
                    payload_byte: 20,
                    has_lp: true,
                },
                ModelRecord {
                    tx: 3,
                    logical_id: a,
                    version: 3,
                    role: ModelRole::TMemoryUndo,
                    payload_byte: 30,
                    has_lp: false,
                },
                ModelRecord {
                    tx: 4,
                    logical_id: b,
                    version: 1,
                    role: ModelRole::TMemoryUndo,
                    payload_byte: 40,
                    has_lp: false,
                },
            ];
            assert_eq!(
                expected_recovery(&records),
                ExpectedRecovery {
                    object_winners: BTreeSet::new(),
                    tmemory_undo_rollbacks: BTreeSet::from([
                        (a, 3, vec![30; 4]),
                        (b, 1, vec![40; 4])
                    ]),
                    tmemory_undo_rollback_count: 2,
                }
            );
        }

        fn object_logical_id(object_id: u64) -> u64 {
            pack_object_granule_id(PackedGranuleDomain::TStruct, object_id).unwrap()
        }

        fn tmemory_logical_id(granule_id: u64) -> u64 {
            0x1000_0000_0000_0000 | (granule_id << 12) | 0x2a
        }

        fn repeated_payload(byte: u8) -> Vec<u8> {
            vec![byte; 4]
        }

        fn build_model_records(
            tx_count: u32,
            object_id_count: u64,
            tmemory_id_count: u64,
            raw_records: Vec<(u32, bool, u64, u64, u32, u8)>,
            committed_flags: Vec<bool>,
        ) -> Vec<ModelRecord> {
            let mut records = raw_records
                .into_iter()
                .map(
                    |(
                        tx_zero_based,
                        is_object,
                        object_slot,
                        tmemory_slot,
                        version,
                        payload_byte,
                    )| {
                        let tx = tx_zero_based
                            .min(tx_count.saturating_sub(1))
                            .checked_add(1)
                            .unwrap();
                        let (logical_id, role) = if is_object {
                            let object_id = (object_slot % object_id_count).checked_add(1).unwrap();
                            (object_logical_id(object_id), ModelRole::TObjectPub)
                        } else {
                            let granule_id =
                                (tmemory_slot % tmemory_id_count).checked_add(1).unwrap();
                            (tmemory_logical_id(granule_id), ModelRole::TMemoryUndo)
                        };
                        ModelRecord {
                            tx,
                            logical_id,
                            version,
                            role,
                            payload_byte,
                            has_lp: false,
                        }
                    },
                )
                .collect::<Vec<_>>();

            records.sort_by_key(|record| record.tx);

            for tx in 1..=tx_count {
                if !committed_flags
                    .get(tx.checked_sub(1).unwrap() as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    continue;
                }
                if let Some(last_record) = records.iter_mut().rev().find(|record| record.tx == tx) {
                    last_record.has_lp = true;
                }
            }

            records
        }

        fn model_history_is_supported(records: &[ModelRecord]) -> bool {
            let mut committed_object_versions = BTreeSet::new();
            let mut records_by_tx = BTreeMap::<u32, Vec<&ModelRecord>>::new();
            for record in records {
                records_by_tx.entry(record.tx).or_default().push(record);
            }

            for tx_records in records_by_tx.values() {
                if !tx_records.iter().any(|record| record.has_lp) {
                    continue;
                }
                for record in tx_records {
                    if record.role != ModelRole::TObjectPub {
                        continue;
                    }
                    if !committed_object_versions.insert((record.logical_id, record.version)) {
                        return false;
                    }
                }
            }

            true
        }

        fn model_history_strategy() -> impl Strategy<Value = Vec<ModelRecord>> {
            (1u32..=4, 1usize..=8, 1u64..=3, 1u64..=3)
                .prop_flat_map(
                    |(tx_count, total_records, object_id_count, tmemory_id_count)| {
                        (
                            Just(tx_count),
                            Just(object_id_count),
                            Just(tmemory_id_count),
                            prop::collection::vec(
                                (
                                    0u32..tx_count,
                                    any::<bool>(),
                                    0u64..object_id_count,
                                    0u64..tmemory_id_count,
                                    1u32..=4,
                                    any::<u8>(),
                                ),
                                total_records,
                            ),
                            prop::collection::vec(any::<bool>(), tx_count as usize),
                        )
                            .prop_map(
                                |(
                                    tx_count,
                                    object_id_count,
                                    tmemory_id_count,
                                    raw_records,
                                    committed_flags,
                                )| {
                                    build_model_records(
                                        tx_count,
                                        object_id_count,
                                        tmemory_id_count,
                                        raw_records,
                                        committed_flags,
                                    )
                                },
                            )
                    },
                )
                .prop_filter(
                    "committed object publications must not reuse the same logical/version pair",
                    |records| model_history_is_supported(records),
                )
        }

        fn pending_publication_for_model(record: &ModelRecord) -> PendingPublication {
            let (_, object_id) = unpack_object_granule_id(record.logical_id).unwrap();
            let payload = encode_object_record_for_test(
                object_id,
                record.version,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &ObjectPayload::Struct(vec![ObjectValue::I32(i32::from(record.payload_byte))]),
            )
            .unwrap();
            PendingPublication::persistent_object_for_test(
                PackedGranuleDomain::TStruct,
                object_id,
                record.version,
                TEST_STRUCT_TYPE_LAYOUT_ID,
                &payload,
            )
        }

        fn pending_undo_for_model(record: &ModelRecord) -> PendingGranuleUndo {
            PendingGranuleUndo::tmemory(
                record.logical_id,
                record.version,
                repeated_payload(record.payload_byte),
            )
        }

        fn recover_model_history(
            records: &[ModelRecord],
        ) -> Result<crate::runtime::vm::block_region::TransactionPersistenceRecoveredRegion>
        {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("tx-log.bin");
            let mut log = TxDurableLog::create_file_backed(&path, 64)?;
            log.ensure_type_layout(&test_struct_type_layout())?;
            let mut records_by_tx = BTreeMap::<u32, Vec<&ModelRecord>>::new();
            for record in records {
                records_by_tx.entry(record.tx).or_default().push(record);
            }

            let mut publication_fixture = test_support::PublicationFixture::default();
            for (tx, tx_records) in records_by_tx {
                let stream_id = 100 + tx;
                let mut final_marker = None;
                {
                    let binding = publication_fixture.bind_stream(&log, stream_id, tx)?;
                    #[cfg(feature = "transaction-address-offset")]
                    let chain_plan = test_support::prepare_direct_publication_plan_for_test(&log)?;
                    let mut sink = log.bound_stream_sink(&binding)?;
                    let publisher =
                        StreamPublisher::new_for_test(&mut sink, binding.stream_id(), tx);
                    #[cfg(feature = "transaction-address-offset")]
                    let publisher = publisher.with_direct_chain(chain_plan);
                    let mut publisher = publisher;
                    for record in tx_records {
                        let marker = match record.role {
                            ModelRole::TObjectPub => publisher
                                .publish_object_publication_before_commit(
                                    &pending_publication_for_model(record),
                                )?,
                            ModelRole::TMemoryUndo => publisher
                                .publish_tmemory_undo_before_in_place_write(
                                    &pending_undo_for_model(record),
                                )?,
                        };
                        if record.has_lp {
                            final_marker = Some(marker);
                        }
                    }
                }
                if let Some(marker) = final_marker {
                    let binding = publication_fixture.bind_stream(&log, stream_id, tx)?;
                    let mut sink = log.bound_stream_sink(&binding)?;
                    let mut publisher =
                        StreamPublisher::new_for_test(&mut sink, binding.stream_id(), tx);
                    publisher.publish_commit_lp(marker)?;
                }
            }

            drop(log);
            TxDurableLog::recover_file_backed_for_test(&path)
        }

        fn summarize_actual_recovery(
            recovered: &crate::runtime::vm::block_region::TransactionPersistenceRecoveredRegion,
        ) -> ExpectedRecovery {
            ExpectedRecovery {
                object_winners: recovered
                    .object_winners
                    .iter()
                    .map(|winner| (object_logical_id(winner.object_id), winner.version))
                    .collect(),
                tmemory_undo_rollbacks: recovered
                    .tmemory_undo_rollbacks
                    .iter()
                    .map(|rollback| {
                        (
                            rollback.logical_id,
                            rollback.version,
                            rollback.old_granule_bytes.clone(),
                        )
                    })
                    .collect(),
                tmemory_undo_rollback_count: recovered.tmemory_undo_rollbacks.len(),
            }
        }

        #[test]
        fn summarize_actual_recovery_distinguishes_rollback_payload_bytes() {
            let rollback_a =
                crate::runtime::vm::block_region::TransactionPersistenceRecoveredTMemoryUndoRollback {
                    logical_id: tmemory_logical_id(1),
                    version: 7,
                    old_granule_bytes: repeated_payload(0x11),
                };
            let rollback_b =
                crate::runtime::vm::block_region::TransactionPersistenceRecoveredTMemoryUndoRollback {
                    logical_id: rollback_a.logical_id,
                    version: rollback_a.version,
                    old_granule_bytes: repeated_payload(0x22),
                };
            let recovered_a =
                crate::runtime::vm::block_region::TransactionPersistenceRecoveredRegion {
                    winners: Vec::new(),
                    object_winners: Vec::new(),
                    root_object_ids: Vec::new(),
                    tmemory_undo_rollbacks: vec![rollback_a],
                    committed_tmemory_pages: None,
                };
            let recovered_b =
                crate::runtime::vm::block_region::TransactionPersistenceRecoveredRegion {
                    winners: Vec::new(),
                    object_winners: Vec::new(),
                    root_object_ids: Vec::new(),
                    tmemory_undo_rollbacks: vec![rollback_b],
                    committed_tmemory_pages: None,
                };

            assert_ne!(
                recovered_a.tmemory_undo_rollbacks,
                recovered_b.tmemory_undo_rollbacks
            );
            assert_ne!(
                summarize_actual_recovery(&recovered_a),
                summarize_actual_recovery(&recovered_b)
            );
        }

        #[test]
        fn model_recovery_committed_object_pub_wins_and_committed_undo_is_ignored() {
            let records = [
                ModelRecord {
                    tx: 1,
                    logical_id: tmemory_logical_id(1),
                    version: 1,
                    role: ModelRole::TMemoryUndo,
                    payload_byte: 0x0a,
                    has_lp: false,
                },
                ModelRecord {
                    tx: 1,
                    logical_id: object_logical_id(41),
                    version: 2,
                    role: ModelRole::TObjectPub,
                    payload_byte: 0x0b,
                    has_lp: true,
                },
            ];
            let expected = expected_recovery(&records);
            let recovered = recover_model_history(&records).unwrap();
            let actual = summarize_actual_recovery(&recovered);

            assert_eq!(actual.object_winners.len(), 1);
            assert_eq!(actual.tmemory_undo_rollback_count, 0);
            assert_eq!(actual, expected);
        }

        #[test]
        fn model_recovery_selects_highest_committed_object_version() {
            let records = [
                ModelRecord {
                    tx: 1,
                    logical_id: object_logical_id(41),
                    version: 2,
                    role: ModelRole::TObjectPub,
                    payload_byte: 0x21,
                    has_lp: true,
                },
                ModelRecord {
                    tx: 2,
                    logical_id: object_logical_id(41),
                    version: 9,
                    role: ModelRole::TObjectPub,
                    payload_byte: 0x22,
                    has_lp: true,
                },
                ModelRecord {
                    tx: 3,
                    logical_id: object_logical_id(41),
                    version: 7,
                    role: ModelRole::TObjectPub,
                    payload_byte: 0x23,
                    has_lp: true,
                },
            ];

            let recovered = recover_model_history(&records).unwrap();
            let actual = summarize_actual_recovery(&recovered);

            assert_eq!(
                actual.object_winners,
                BTreeSet::from([(object_logical_id(41), 9)])
            );
            assert_eq!(actual.tmemory_undo_rollback_count, 0);
        }

        #[test]
        fn model_recovery_rejects_distinct_duplicate_committed_object_version() {
            let records = [
                ModelRecord {
                    tx: 1,
                    logical_id: object_logical_id(41),
                    version: 9,
                    role: ModelRole::TObjectPub,
                    payload_byte: 0x11,
                    has_lp: true,
                },
                ModelRecord {
                    tx: 2,
                    logical_id: object_logical_id(41),
                    version: 9,
                    role: ModelRole::TObjectPub,
                    payload_byte: 0x22,
                    has_lp: true,
                },
            ];

            let err = recover_model_history(&records).unwrap_err();
            assert!(
                err.to_string()
                    .contains("duplicate committed object version")
            );
        }

        #[test]
        fn model_recovery_matches_file_backed_recovery_for_small_histories() {
            let mut runner = TestRunner::new(Config {
                cases: 48,
                failure_persistence: None,
                max_shrink_iters: 256,
                rng_seed: RngSeed::Fixed(0x5eed_0001),
                ..Config::default()
            });

            runner
                .run(&model_history_strategy(), |records| {
                    let expected = expected_recovery(&records);
                    let recovered = recover_model_history(&records)
                        .map_err(|error| TestCaseError::fail(error.to_string()))?;
                    let actual = summarize_actual_recovery(&recovered);
                    prop_assert_eq!(actual, expected);
                    Ok(())
                })
                .unwrap();
        }

        mod model_crash {
            use super::*;

            #[derive(Clone, Copy, Debug, Eq, PartialEq)]
            enum CrashCutpoint {
                BeforeAnyRecord,
                AfterUndoRecordBeforeLp,
                AfterObjectRecordBeforeLp,
                AfterAllRecordsBeforeLp,
                AfterLp,
            }

            impl CrashCutpoint {
                fn all() -> [Self; 5] {
                    [
                        Self::BeforeAnyRecord,
                        Self::AfterUndoRecordBeforeLp,
                        Self::AfterObjectRecordBeforeLp,
                        Self::AfterAllRecordsBeforeLp,
                        Self::AfterLp,
                    ]
                }
            }

            fn cutpoint_records(cutpoint: CrashCutpoint) -> Vec<ModelRecord> {
                let undo = ModelRecord {
                    tx: 1,
                    logical_id: tmemory_logical_id(7),
                    version: 1,
                    role: ModelRole::TMemoryUndo,
                    payload_byte: 0x3c,
                    has_lp: false,
                };
                let object_a = ModelRecord {
                    tx: 1,
                    logical_id: object_logical_id(41),
                    version: 2,
                    role: ModelRole::TObjectPub,
                    payload_byte: 0x4d,
                    has_lp: false,
                };
                let object_b = ModelRecord {
                    tx: 1,
                    logical_id: object_logical_id(42),
                    version: 5,
                    role: ModelRole::TObjectPub,
                    payload_byte: 0x5e,
                    has_lp: false,
                };

                match cutpoint {
                    CrashCutpoint::BeforeAnyRecord => Vec::new(),
                    CrashCutpoint::AfterUndoRecordBeforeLp => vec![undo],
                    CrashCutpoint::AfterObjectRecordBeforeLp => vec![undo, object_a],
                    CrashCutpoint::AfterAllRecordsBeforeLp => vec![undo, object_a, object_b],
                    CrashCutpoint::AfterLp => {
                        let mut object_b = object_b;
                        object_b.has_lp = true;
                        vec![undo, object_a, object_b]
                    }
                }
            }

            fn actual_recovery_at_cutpoint(cutpoint: CrashCutpoint) -> ExpectedRecovery {
                let recovered = recover_model_history(&cutpoint_records(cutpoint)).unwrap();
                summarize_actual_recovery(&recovered)
            }

            #[test]
            fn model_crash_before_lp_rolls_back_tmemory_and_drops_objects() {
                let actual = actual_recovery_at_cutpoint(CrashCutpoint::AfterAllRecordsBeforeLp);

                assert!(actual.object_winners.is_empty());
                assert_eq!(actual.tmemory_undo_rollback_count, 1);
                assert_eq!(
                    actual.tmemory_undo_rollbacks,
                    BTreeSet::from([(tmemory_logical_id(7), 1, repeated_payload(0x3c),)])
                );
            }

            #[test]
            fn model_crash_after_lp_commits_objects_and_ignores_undo() {
                let actual = actual_recovery_at_cutpoint(CrashCutpoint::AfterLp);

                assert_eq!(
                    actual.object_winners,
                    BTreeSet::from([(object_logical_id(41), 2), (object_logical_id(42), 5),])
                );
                assert!(actual.tmemory_undo_rollbacks.is_empty());
                assert_eq!(actual.tmemory_undo_rollback_count, 0);
            }

            #[test]
            fn model_crash_generated_cutpoints_match_lp_visibility_expectations() {
                for cutpoint in CrashCutpoint::all() {
                    let expected = expected_recovery(&cutpoint_records(cutpoint));
                    let actual = actual_recovery_at_cutpoint(cutpoint);

                    assert_eq!(actual, expected, "cutpoint: {cutpoint:?}");
                }
            }
        }
    }

    mod model_backend_conformance {
        use super::*;
        use std::path::PathBuf;
        use tempfile::TempDir;

        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        enum BackendScenarioRecord {
            TObjectPub {
                object_id: u64,
                version: u32,
                payload_byte: u8,
            },
            TRootPub {
                logical_id: u64,
                version: u32,
                object_ids: &'static [Option<u64>],
            },
            TMemoryUndo {
                logical_id: u64,
                version: u32,
                payload_byte: u8,
            },
        }

        #[derive(Clone, Debug, Eq, PartialEq)]
        struct BackendScenarioTx {
            stream_id: u32,
            txid: u32,
            records: Vec<BackendScenarioRecord>,
            commit: bool,
        }

        #[derive(Clone, Debug, Eq, PartialEq)]
        struct BackendScenario {
            name: &'static str,
            transactions: Vec<BackendScenarioTx>,
        }

        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        enum DurableLogTestFactory {
            InMemory,
            FileBacked,
        }

        impl DurableLogTestFactory {
            fn all() -> [Self; 2] {
                [Self::InMemory, Self::FileBacked]
            }

            fn name(self) -> &'static str {
                match self {
                    Self::InMemory => "in_memory",
                    Self::FileBacked => "file_backed",
                }
            }

            fn supports_recovery(self) -> bool {
                matches!(self, Self::FileBacked)
            }

            fn create(self) -> Result<DurableLogTestHandle> {
                match self {
                    Self::InMemory => Ok(DurableLogTestHandle {
                        factory: self,
                        _tempdir: None,
                        path: None,
                        log: TxDurableLog::default(),
                    }),
                    Self::FileBacked => {
                        let tempdir = tempfile::tempdir()?;
                        let path = tempdir.path().join("tx-log.bin");
                        Ok(DurableLogTestHandle {
                            factory: self,
                            _tempdir: Some(tempdir),
                            path: Some(path.clone()),
                            log: TxDurableLog::create_file_backed(&path, 64)?,
                        })
                    }
                }
            }
        }

        #[derive(Debug)]
        struct DurableLogTestHandle {
            factory: DurableLogTestFactory,
            _tempdir: Option<TempDir>,
            path: Option<PathBuf>,
            log: TxDurableLog,
        }

        #[derive(Clone, Debug, Default, Eq, PartialEq)]
        struct BackendRecoverySummary {
            object_winners: BTreeSet<(u64, u32)>,
            root_object_ids: BTreeSet<u64>,
            tmemory_undo_rollbacks: BTreeSet<(u64, u32, Vec<u8>)>,
            tmemory_undo_rollback_count: usize,
        }

        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        struct ExpectedLogEntry {
            logical_id: u64,
            version: u32,
            txid: u32,
            role: TxLogEntryRole,
            is_final: bool,
        }

        #[derive(Debug)]
        struct BackendObservation {
            actual_streams: BTreeMap<u32, u32>,
            streams: BTreeMap<u32, Vec<TxLogEntry>>,
            file_backed_data_stream_ids: Option<BTreeMap<(u32, usize), u32>>,
            recovery: Option<BackendRecoverySummary>,
        }

        impl BackendScenarioRecord {
            fn logical_id(self) -> u64 {
                match self {
                    Self::TObjectPub { object_id, .. } => object_logical_id(object_id),
                    Self::TRootPub { logical_id, .. } => logical_id,
                    Self::TMemoryUndo { logical_id, .. } => logical_id,
                }
            }

            fn version(self) -> u32 {
                match self {
                    Self::TObjectPub { version, .. }
                    | Self::TRootPub { version, .. }
                    | Self::TMemoryUndo { version, .. } => version,
                }
            }

            fn role(self) -> TxLogEntryRole {
                match self {
                    Self::TObjectPub { .. } | Self::TRootPub { .. } => TxLogEntryRole::TObjectPub,
                    Self::TMemoryUndo { .. } => TxLogEntryRole::TMemoryUndo,
                }
            }

            fn payload_byte(self) -> u8 {
                match self {
                    Self::TObjectPub { payload_byte, .. }
                    | Self::TMemoryUndo { payload_byte, .. } => payload_byte,
                    Self::TRootPub { .. } => {
                        panic!("root publications do not use repeated payload bytes")
                    }
                }
            }

            fn is_object_publication(self) -> bool {
                matches!(self, Self::TObjectPub { .. })
            }

            fn root_object_ids(self) -> &'static [Option<u64>] {
                match self {
                    Self::TRootPub { object_ids, .. } => object_ids,
                    _ => &[],
                }
            }
        }

        impl DurableLogTestHandle {
            fn observe(
                self,
                scenario: &BackendScenario,
                actual_streams: BTreeMap<u32, u32>,
            ) -> Result<BackendObservation> {
                let DurableLogTestHandle {
                    factory,
                    _tempdir,
                    path,
                    log,
                } = self;
                let mut streams = BTreeMap::new();
                let mut file_backed_data_stream_ids = factory
                    .supports_recovery()
                    .then(BTreeMap::<(u32, usize), u32>::new);

                for tx in &scenario.transactions {
                    let entries = log.log_entries_for_test(actual_streams[&tx.stream_id]);
                    if let Some(data_stream_ids) = file_backed_data_stream_ids.as_mut() {
                        for (entry_index, entry) in entries.iter().enumerate() {
                            data_stream_ids.insert(
                                (tx.stream_id, entry_index),
                                log.data_chunk_stream_id_for_data_block_for_test(entry.data_block)?,
                            );
                        }
                    }
                    streams.insert(tx.stream_id, entries);
                }
                drop(log);

                let recovery = match path {
                    Some(path) => Some(summarize_recovery(
                        &TxDurableLog::recover_file_backed_for_test(&path)?,
                    )),
                    None => None,
                };

                let _ = _tempdir;

                Ok(BackendObservation {
                    actual_streams,
                    streams,
                    file_backed_data_stream_ids,
                    recovery,
                })
            }
        }

        fn object_only_commit_scenario() -> BackendScenario {
            BackendScenario {
                name: "object_only_commit",
                transactions: vec![BackendScenarioTx {
                    stream_id: 110,
                    txid: 7,
                    records: vec![BackendScenarioRecord::TObjectPub {
                        object_id: 41,
                        version: 2,
                        payload_byte: 0x11,
                    }],
                    commit: true,
                }],
            }
        }

        fn tmemory_undo_only_commit_scenario() -> BackendScenario {
            BackendScenario {
                name: "tmemory_undo_only_commit",
                transactions: vec![BackendScenarioTx {
                    stream_id: 111,
                    txid: 8,
                    records: vec![BackendScenarioRecord::TMemoryUndo {
                        logical_id: tmemory_logical_id(1),
                        version: 5,
                        payload_byte: 0x22,
                    }],
                    commit: true,
                }],
            }
        }

        fn mixed_commit_scenario() -> BackendScenario {
            BackendScenario {
                name: "mixed_commit",
                transactions: vec![BackendScenarioTx {
                    stream_id: 112,
                    txid: 9,
                    records: vec![
                        BackendScenarioRecord::TMemoryUndo {
                            logical_id: tmemory_logical_id(2),
                            version: 3,
                            payload_byte: 0x33,
                        },
                        BackendScenarioRecord::TObjectPub {
                            object_id: 42,
                            version: 7,
                            payload_byte: 0x44,
                        },
                    ],
                    commit: true,
                }],
            }
        }

        fn mixed_loose_end_scenario() -> BackendScenario {
            BackendScenario {
                name: "mixed_loose_end",
                transactions: vec![BackendScenarioTx {
                    stream_id: 113,
                    txid: 10,
                    records: vec![
                        BackendScenarioRecord::TMemoryUndo {
                            logical_id: tmemory_logical_id(3),
                            version: 4,
                            payload_byte: 0x55,
                        },
                        BackendScenarioRecord::TObjectPub {
                            object_id: 43,
                            version: 8,
                            payload_byte: 0x66,
                        },
                    ],
                    commit: false,
                }],
            }
        }

        fn multi_stream_transaction_ids_scenario() -> BackendScenario {
            BackendScenario {
                name: "multi_stream_transaction_ids",
                transactions: vec![
                    BackendScenarioTx {
                        stream_id: 120,
                        txid: 41,
                        records: vec![BackendScenarioRecord::TObjectPub {
                            object_id: 60,
                            version: 1,
                            payload_byte: 0xa1,
                        }],
                        commit: true,
                    },
                    BackendScenarioTx {
                        stream_id: 121,
                        txid: 77,
                        records: vec![BackendScenarioRecord::TMemoryUndo {
                            logical_id: tmemory_logical_id(7),
                            version: 2,
                            payload_byte: 0xa2,
                        }],
                        commit: true,
                    },
                    BackendScenarioTx {
                        stream_id: 122,
                        txid: 88,
                        records: vec![
                            BackendScenarioRecord::TMemoryUndo {
                                logical_id: tmemory_logical_id(8),
                                version: 5,
                                payload_byte: 0xa3,
                            },
                            BackendScenarioRecord::TObjectPub {
                                object_id: 61,
                                version: 9,
                                payload_byte: 0xa4,
                            },
                        ],
                        commit: false,
                    },
                ],
            }
        }

        fn mixed_commit_with_root_publication_scenario() -> BackendScenario {
            BackendScenario {
                name: "mixed_commit_with_root_publication",
                transactions: vec![BackendScenarioTx {
                    stream_id: 123,
                    txid: 89,
                    records: vec![
                        BackendScenarioRecord::TMemoryUndo {
                            logical_id: tmemory_logical_id(9),
                            version: 1,
                            payload_byte: 0xb1,
                        },
                        BackendScenarioRecord::TObjectPub {
                            object_id: 62,
                            version: 2,
                            payload_byte: 0xb2,
                        },
                        BackendScenarioRecord::TRootPub {
                            logical_id: root_global_logical_id(0),
                            version: 3,
                            object_ids: &[Some(62)],
                        },
                    ],
                    commit: true,
                }],
            }
        }

        fn mixed_loose_end_with_root_publication_scenario() -> BackendScenario {
            BackendScenario {
                name: "mixed_loose_end_with_root_publication",
                transactions: vec![BackendScenarioTx {
                    stream_id: 124,
                    txid: 90,
                    records: vec![
                        BackendScenarioRecord::TMemoryUndo {
                            logical_id: tmemory_logical_id(10),
                            version: 1,
                            payload_byte: 0xc1,
                        },
                        BackendScenarioRecord::TObjectPub {
                            object_id: 63,
                            version: 2,
                            payload_byte: 0xc2,
                        },
                        BackendScenarioRecord::TRootPub {
                            logical_id: root_global_logical_id(0),
                            version: 3,
                            object_ids: &[Some(63)],
                        },
                    ],
                    commit: false,
                }],
            }
        }

        fn object_logical_id(object_id: u64) -> u64 {
            pack_object_granule_id(PackedGranuleDomain::TStruct, object_id).unwrap()
        }

        fn root_global_logical_id(global_index: u64) -> u64 {
            ((PackedGranuleDomain::TGlobal as u64) << 60) | global_index
        }

        fn tmemory_logical_id(granule_id: u64) -> u64 {
            0x1000_0000_0000_0000 | (granule_id << 12) | 0x2a
        }

        fn root_publication_kind(logical_id: u64) -> u16 {
            match logical_id >> 60 {
                value if value == PackedGranuleDomain::TGlobal as u64 => {
                    PackedGranuleDomain::TGlobal as u16
                }
                value if value == PackedGranuleDomain::TTable as u64 => {
                    PackedGranuleDomain::TTable as u16
                }
                other => panic!("unsupported root publication domain {other:#x}"),
            }
        }

        fn encode_root_object_ids(object_ids: &[Option<u64>]) -> Vec<u8> {
            let mut payload = Vec::with_capacity(object_ids.len() * size_of::<u64>());
            for object_id in object_ids {
                let raw = PersistentObjectRefRaw::from_optional_object_index(*object_id)
                    .unwrap()
                    .as_raw();
                payload.extend_from_slice(&raw.to_le_bytes());
            }
            payload
        }

        fn repeated_payload(byte: u8) -> Vec<u8> {
            vec![byte; 4]
        }

        fn pending_publication(record: BackendScenarioRecord) -> PendingPublication {
            match record {
                BackendScenarioRecord::TObjectPub {
                    object_id,
                    version,
                    payload_byte,
                } => {
                    let payload = encode_object_record_for_test(
                        object_id,
                        version,
                        TEST_STRUCT_TYPE_LAYOUT_ID,
                        &ObjectPayload::Struct(vec![ObjectValue::I32(i32::from(payload_byte))]),
                    )
                    .unwrap();
                    PendingPublication::persistent_object_for_test(
                        PackedGranuleDomain::TStruct,
                        object_id,
                        version,
                        TEST_STRUCT_TYPE_LAYOUT_ID,
                        &payload,
                    )
                }
                BackendScenarioRecord::TRootPub {
                    logical_id,
                    version,
                    object_ids,
                } => {
                    let payload = encode_root_object_ids(object_ids);
                    let mut publication =
                        PendingPublication::tmemory_for_test(logical_id, version, &payload);
                    publication.kind = root_publication_kind(logical_id);
                    publication
                }
                BackendScenarioRecord::TMemoryUndo { .. } => unreachable!(),
            }
        }

        fn pending_undo(record: BackendScenarioRecord) -> PendingGranuleUndo {
            let BackendScenarioRecord::TMemoryUndo {
                logical_id,
                version,
                payload_byte,
            } = record
            else {
                unreachable!();
            };
            PendingGranuleUndo::tmemory(logical_id, version, repeated_payload(payload_byte))
        }

        fn expected_stream_entries(
            scenario: &BackendScenario,
        ) -> BTreeMap<u32, Vec<ExpectedLogEntry>> {
            let mut streams = BTreeMap::new();

            for tx in &scenario.transactions {
                let mut entries = Vec::new();
                for record in &tx.records {
                    entries.push(ExpectedLogEntry {
                        logical_id: record.logical_id(),
                        version: record.version(),
                        txid: tx.txid,
                        role: record.role(),
                        is_final: false,
                    });
                }
                if tx.commit {
                    entries
                        .last_mut()
                        .expect("scenario tx must have records")
                        .is_final = true;
                }
                streams.insert(tx.stream_id, entries);
            }

            streams
        }

        fn expected_recovery(scenario: &BackendScenario) -> BackendRecoverySummary {
            let mut object_versions = BTreeMap::<u64, u32>::new();
            let mut root_versions = BTreeMap::<u64, (u32, &'static [Option<u64>])>::new();
            let mut tmemory_undo_rollbacks = BTreeSet::new();
            let mut tmemory_undo_rollback_count = 0usize;

            for tx in &scenario.transactions {
                if tx.commit {
                    for record in &tx.records {
                        if record.is_object_publication() {
                            object_versions
                                .entry(record.logical_id())
                                .and_modify(|current| *current = (*current).max(record.version()))
                                .or_insert(record.version());
                        } else if matches!(record, BackendScenarioRecord::TRootPub { .. }) {
                            root_versions
                                .entry(record.logical_id())
                                .and_modify(|current| {
                                    if current.0 < record.version() {
                                        *current = (record.version(), record.root_object_ids());
                                    }
                                })
                                .or_insert((record.version(), record.root_object_ids()));
                        }
                    }
                    continue;
                }

                for record in &tx.records {
                    if record.role() != TxLogEntryRole::TMemoryUndo {
                        continue;
                    }
                    tmemory_undo_rollbacks.insert((
                        record.logical_id(),
                        record.version(),
                        repeated_payload(record.payload_byte()),
                    ));
                    tmemory_undo_rollback_count += 1;
                }
            }

            BackendRecoverySummary {
                object_winners: object_versions.into_iter().collect(),
                root_object_ids: root_versions
                    .into_values()
                    .flat_map(|(_, object_ids)| object_ids.iter().filter_map(|id| *id))
                    .collect(),
                tmemory_undo_rollbacks,
                tmemory_undo_rollback_count,
            }
        }

        fn summarize_recovery(
            recovered: &crate::runtime::vm::block_region::TransactionPersistenceRecoveredRegion,
        ) -> BackendRecoverySummary {
            BackendRecoverySummary {
                object_winners: recovered
                    .object_winners
                    .iter()
                    .map(|winner| (object_logical_id(winner.object_id), winner.version))
                    .collect(),
                root_object_ids: recovered.root_object_ids.iter().copied().collect(),
                tmemory_undo_rollbacks: recovered
                    .tmemory_undo_rollbacks
                    .iter()
                    .map(|rollback| {
                        (
                            rollback.logical_id,
                            rollback.version,
                            rollback.old_granule_bytes.clone(),
                        )
                    })
                    .collect(),
                tmemory_undo_rollback_count: recovered.tmemory_undo_rollbacks.len(),
            }
        }

        fn execute_scenario(
            factory: DurableLogTestFactory,
            scenario: &BackendScenario,
        ) -> Result<BackendObservation> {
            let mut handle = factory.create()?;
            if scenario
                .transactions
                .iter()
                .any(|tx| tx.records.iter().any(|r| r.is_object_publication()))
            {
                handle.log.ensure_type_layout(&test_struct_type_layout())?;
            }
            let mut fixture = test_support::PublicationFixture::default();
            let mut actual_streams = BTreeMap::new();
            for tx in &scenario.transactions {
                ensure!(!tx.records.is_empty(), "scenario transaction is empty");
                let binding = fixture.bind_stream(&handle.log, tx.stream_id, tx.txid)?;
                actual_streams.insert(tx.stream_id, binding.stream_id());
                #[cfg(feature = "transaction-address-offset")]
                let chain_plan =
                    test_support::prepare_direct_publication_plan_for_test(&handle.log)?;
                let mut sink = handle.log.bound_stream_sink(&binding)?;
                let publisher =
                    StreamPublisher::new_for_test(&mut sink, binding.stream_id(), tx.txid);
                #[cfg(feature = "transaction-address-offset")]
                let publisher = publisher.with_direct_chain(chain_plan);
                let mut publisher = publisher;
                let mut final_marker = None;
                let mut publications = Vec::new();
                for record in &tx.records {
                    match record {
                        BackendScenarioRecord::TMemoryUndo { .. } => {
                            ensure!(
                                publications.is_empty(),
                                "scenario must publish undo before its graph batch"
                            );
                            final_marker =
                                Some(publisher.publish_tmemory_undo_before_in_place_write(
                                    &pending_undo(*record),
                                )?);
                        }
                        _ => publications.push(pending_publication(*record)),
                    }
                }
                if let Some(marker) =
                    publisher.publish_object_publications_before_commit(&publications)?
                {
                    final_marker = Some(marker);
                }
                if tx.commit {
                    publisher
                        .publish_commit_lp(final_marker.context("scenario has no final marker")?)?;
                }
            }
            handle.observe(scenario, actual_streams)
        }

        fn assert_log_properties(
            factory: DurableLogTestFactory,
            scenario: &BackendScenario,
            observation: &BackendObservation,
        ) {
            let expected_streams = expected_stream_entries(scenario);
            assert_eq!(
                observation.streams.len(),
                expected_streams.len(),
                "backend {} scenario {} stream count",
                factory.name(),
                scenario.name,
            );

            for (stream_id, expected_entries) in expected_streams {
                let actual_entries = observation
                    .streams
                    .get(&stream_id)
                    .unwrap_or_else(|| panic!("missing stream {stream_id}"));
                assert_eq!(
                    actual_entries.len(),
                    expected_entries.len(),
                    "backend {} scenario {} stream {} entry count",
                    factory.name(),
                    scenario.name,
                    stream_id,
                );
                assert!(
                    actual_entries.iter().all(TxLogEntry::validate_crc32),
                    "backend {} scenario {} stream {} must seal crc32",
                    factory.name(),
                    scenario.name,
                    stream_id,
                );

                for (entry_index, (actual, expected)) in actual_entries
                    .iter()
                    .zip(expected_entries.iter())
                    .enumerate()
                {
                    assert_eq!(
                        actual.logical_id,
                        expected.logical_id,
                        "backend {} scenario {} stream {} entry {} logical id",
                        factory.name(),
                        scenario.name,
                        stream_id,
                        entry_index,
                    );
                    assert_eq!(
                        actual.version,
                        expected.version,
                        "backend {} scenario {} stream {} entry {} version",
                        factory.name(),
                        scenario.name,
                        stream_id,
                        entry_index,
                    );
                    assert_eq!(
                        actual.role().unwrap(),
                        expected.role,
                        "backend {} scenario {} stream {} entry {} role",
                        factory.name(),
                        scenario.name,
                        stream_id,
                        entry_index,
                    );
                    assert_eq!(
                        actual.tx_meta >> 1,
                        expected.txid,
                        "backend {} scenario {} stream {} entry {} txid",
                        factory.name(),
                        scenario.name,
                        stream_id,
                        entry_index,
                    );
                    assert_eq!(
                        (actual.tx_meta & 1) != 0,
                        expected.is_final,
                        "backend {} scenario {} stream {} entry {} lp bit",
                        factory.name(),
                        scenario.name,
                        stream_id,
                        entry_index,
                    );
                }

                for window in actual_entries.windows(2) {
                    let current = &window[0];
                    let next = &window[1];
                    assert_ne!(
                        (next.data_block, next.data_offset),
                        (current.data_block, current.data_offset),
                        "backend {} scenario {} stream {} adjacent records must advance to a new data pointer",
                        factory.name(),
                        scenario.name,
                        stream_id,
                    );
                }
            }

            if factory.supports_recovery() {
                assert_file_backed_role_data_stream_ids(scenario, observation);
            }
        }

        fn assert_file_backed_role_data_stream_ids(
            scenario: &BackendScenario,
            observation: &BackendObservation,
        ) {
            let Some(data_stream_ids) = observation.file_backed_data_stream_ids.as_ref() else {
                panic!("file-backed observation must capture data stream ids");
            };

            for tx in &scenario.transactions {
                let actual_entries = observation
                    .streams
                    .get(&tx.stream_id)
                    .unwrap_or_else(|| panic!("missing stream {}", tx.stream_id));
                let expected_object_stream_id = DurableDataStream::ObjectPublication
                    .file_backed_stream_id(observation.actual_streams[&tx.stream_id])
                    .unwrap();
                let expected_tmemory_stream_id = DurableDataStream::TMemoryUndo
                    .file_backed_stream_id(observation.actual_streams[&tx.stream_id])
                    .unwrap();

                for (entry_index, entry) in actual_entries.iter().enumerate() {
                    if (entry.tx_meta & 1) != 0
                        && entry.role().unwrap() == TxLogEntryRole::TMemoryUndo
                    {
                        continue;
                    }

                    let data_stream_id = *data_stream_ids
                        .get(&(tx.stream_id, entry_index))
                        .unwrap_or_else(|| {
                            panic!(
                                "missing file-backed data stream id for stream {} entry {}",
                                tx.stream_id, entry_index
                            )
                        });
                    match entry.role().unwrap() {
                        TxLogEntryRole::Gc => {
                            panic!("unexpected GC record in application scenario")
                        }
                        TxLogEntryRole::RedoImage => {
                            panic!("unexpected redo record in application scenario")
                        }
                        TxLogEntryRole::TObjectPub => {
                            assert_eq!(
                                data_stream_id, expected_object_stream_id,
                                "backend file_backed scenario {} stream {} entry {} object records should use the object publication data stream",
                                scenario.name, tx.stream_id, entry_index,
                            );
                        }
                        TxLogEntryRole::TMemoryUndo => {
                            assert_eq!(
                                data_stream_id, expected_tmemory_stream_id,
                                "backend file_backed scenario {} stream {} entry {} tmemory undo records should use the tmemory undo data stream",
                                scenario.name, tx.stream_id, entry_index,
                            );
                        }
                    }
                }
            }
        }

        fn assert_scenario_across_backends(scenario: BackendScenario) {
            let expected_recovery = expected_recovery(&scenario);

            for factory in DurableLogTestFactory::all() {
                let observation = execute_scenario(factory, &scenario).unwrap();
                assert_log_properties(factory, &scenario, &observation);

                match observation.recovery {
                    Some(actual) => assert_eq!(
                        actual,
                        expected_recovery,
                        "backend {} scenario {} recovery",
                        factory.name(),
                        scenario.name,
                    ),
                    None => assert!(
                        !factory.supports_recovery(),
                        "backend {} unexpectedly lacked recovery support",
                        factory.name(),
                    ),
                }
            }
        }

        #[test]
        fn model_backend_conformance_object_only_commit() {
            assert_scenario_across_backends(object_only_commit_scenario());
        }

        #[test]
        fn model_backend_conformance_tmemory_undo_only_commit() {
            assert_scenario_across_backends(tmemory_undo_only_commit_scenario());
        }

        #[test]
        fn model_backend_conformance_mixed_commit() {
            assert_scenario_across_backends(mixed_commit_scenario());
        }

        #[test]
        fn model_backend_conformance_mixed_loose_end() {
            assert_scenario_across_backends(mixed_loose_end_scenario());
        }

        #[test]
        fn model_backend_conformance_mixed_commit_with_root_publication() {
            assert_scenario_across_backends(mixed_commit_with_root_publication_scenario());
        }

        #[test]
        fn model_backend_conformance_mixed_loose_end_with_root_publication() {
            assert_scenario_across_backends(mixed_loose_end_with_root_publication_scenario());
        }

        #[test]
        fn model_backend_conformance_multi_stream_transaction_ids() {
            assert_scenario_across_backends(multi_stream_transaction_ids_scenario());
        }
    }
}

#[cfg(test)]
impl TxDurableLog {
    pub(crate) fn force_gc_stream_rollover_for_test(
        &mut self,
        stream: u32,
        logs: bool,
        data: bool,
    ) -> Result<()> {
        self.storage
            .force_gc_stream_rollover_for_test(stream, logs, data)
    }
}
