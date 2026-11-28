//! Wizard-style block/chunk region layout for transactional storage.

#![allow(dead_code)]

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod persistence_sim;

pub(crate) use super::recovery::committed_scan::CommittedStreamCursor;
pub(crate) use super::recovery::control::PhysicalStream as ControlPhysicalStream;
pub(crate) use super::recovery::control::capture_nonobjects::CapturedNonobjects;
pub(crate) use super::recovery::control::semantic::{
    SelectedControlCursor, SelectedReplayPreparation,
};
pub(crate) use super::recovery::copy_origins::{
    CopyContextStreamCursor, CopyContextStreamEvent, CopyContextStreamMode,
};
#[cfg(test)]
mod capture_test_support;
#[cfg(all(test, unix))]
mod dax_growth_tests;
#[cfg(all(test, unix))]
mod file_key_tests;
#[cfg(all(test, feature = "transaction-address-offset"))]
mod forward_cell;
#[cfg(all(test, unix, feature = "transaction-address-offset"))]
mod mapping_lock_tests;
pub(crate) use super::recovery::control::ObservedCaptureEndpoint;
pub(crate) use super::recovery::control::semantic::StreamForgettingWitness;
pub(crate) use super::recovery::control::semantic::is_prefix_eligible_stream;
pub(crate) use super::recovery::control_activation::{
    ControlRegionRecoveryInput, ProtectedUncoveredLps, SelectedCopyMetadata, recover_selected,
};
pub(crate) use super::recovery::final_capture::{
    CompleteFinalCaptureFacts, FinalCaptureObservationCursor,
};
#[cfg(test)]
pub(crate) use capture_test_support::rewrite_same_bytes_for_capture_for_test;

#[cfg(test)]
mod mapping_io_fault;
#[cfg(test)]
pub(crate) use mapping_io_fault::{
    MappingIoFaultGuard, MappingIoFaultKind, MappingIoFaultTiming, inject_mapping_io_fault,
};

mod dirty_lines;
pub(crate) mod arenas;

/// The per-file linear-memory record-version counters of `key`'s backing,
/// shared by every TMemory instance over it.
pub(crate) fn shared_granule_versions(
    key: &StorageCoordinationKey,
) -> Result<Arc<arenas::SharedCounters>> {
    Ok(append_policy::NativeExclusion::shared(key.clone())?.granule_versions())
}
mod execution_owner;
pub(crate) use execution_owner::{StorageExecutionOwner, check_storage_execution_owner, owner_epoch};
mod immutable_read;
pub(crate) use immutable_read::ImmutableMappedRange;
mod append_policy;
pub(crate) use append_policy::NativeMutationGuard;
pub(crate) use append_policy::{
    AppendPolicyRevision, AppendPolicySlot, CaptureBarrier, CaptureReadObservation,
    ControlInitializationExclusion, InitializationReadObservation, OwnedAppendLease,
    PreparationExclusion, PreparedControlInstall, join_control_cohort,
    lookup_pending_control_cohort, restore_control_cohort,
};
mod append_receipt;
pub(crate) use append_receipt::NativeLogAppendReceipt;
#[cfg(test)]
mod append_receipt_tests;
mod control_reservation;
mod control_retirement;
pub(crate) use control_reservation::{
    ControlRegionWriter, ControlReservation, ControlReservationRegion, ControlRetryOutcome,
    ControlSpaceDeficit, ControlSuccessorRequest, PendingNativeRegion, VerifiedControlPublication,
};
pub(crate) mod direct_append;
mod gc_copy;
pub(crate) use gc_copy::RawCopyReservation;
mod allocation_repair;
#[cfg(test)]
mod allocation_repair_image_tests;
#[cfg(test)]
mod dirty_bound_tests;
#[cfg(test)]
mod gc_retirement_recovery_tests;
mod retirement_repair;
#[cfg(test)]
mod terminal_tail_tests;
#[cfg(test)]
pub(crate) use super::durable_log::BlockMeta as GcBlockMeta;
#[cfg(test)]
pub(crate) use super::recovery::control::semantic::birth_tests::{
    selected_known_fixture, selected_two_region_fixture,
};
pub(crate) use super::recovery::{
    certificates::capture_copy_certificates,
    closed_cuts::is_application_log_stream,
    control::semantic::{
        ControlSelection, SelectedStreamReplay, StreamReplayKind, ValidatedControlBundle,
    },
    control::{
        GC_CARRIER_STREAM, GC_CONTROL_STREAM, PhysicalInventory as ControlPhysicalInventory,
        attempts::ControlAllocationFrontiers,
    },
    copy_origins::{OrdinaryCopyOrigin, capture_copy_origins},
    discover_streams, recover_region_part, recover_region_with_region_index,
};
#[cfg(test)]
pub(crate) mod io_measurement;

use super::{
    DATA_CHUNK_MAGIC, DataChunkClass, DataChunkHeader, DataRecordLocation, LOG_BLOCK_MAGIC,
    LogBlockHeader, NO_NEXT_BLOCK, PackedGranuleDomain, REGION_MAGIC, RegionHeader,
    SMALL_DATA_LIMIT, StorageIncarnation, TMemory, TxLogEntry, TxLogEntryRole,
    durable_log::{
        BlockKind, BlockMeta, BlockState, TxDataRecordHeader, TxDataRecordRole, TxEntryMeta,
    },
    metadata::{
        BLOCK_TABLE_START_BLOCK, METADATA_DESC_BLOCK_COUNT, REGION_HEADER_BLOCK,
        TYPE_LAYOUT_META_KIND, TYPE_LAYOUT_METADATA_BLOCK_COUNT, append_type_layout_to_block,
        block_table_block_count, empty_type_layout_metadata_block,
        load_type_layout_registry_from_block, metadata_desc_start_block, reserved_metadata_blocks,
        type_layout_metadata_start_block,
    },
    pack_object_granule_id,
};
use crate::prelude::*;
use crate::runtime::transaction::type_layout::{
    PersistentTypeLayout, StructTraceField, TraceSlotKind, TypeLayoutId, TypeLayoutRegistry,
};
use crate::runtime::transaction::{
    ObjectKind, ObjectPayload, ObjectValue, PersistentRecoveredRecordLocation,
    encode_object_record_for_recovery,
};
use crate::runtime::vm::SendSyncPtr;
use crate::sync::RwLock;
use core::{
    mem::size_of,
    ops::Range,
    ptr::NonNull,
    sync::atomic::{AtomicBool, Ordering, compiler_fence},
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
#[cfg(test)]
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

pub(crate) const BLOCK_SIZE: usize = 512 * 1024;
/// Log entries one log block holds.
pub(crate) const LOG_BLOCK_ENTRY_CAPACITY: usize =
    (BLOCK_SIZE - size_of::<LogBlockHeader>()) / size_of::<TxLogEntry>();
pub(crate) const IMMIX_LINE_SIZE: usize = 256;
pub(crate) const PMEM_CACHE_LINE_SIZE: usize = 64;
pub(crate) const FIXED_WINDOW_TMEMORY_UNSUPPORTED_MESSAGE: &str =
    "multi-region fixed-window tmemory mappings are unsupported on this target";
static FILE_BACKED_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static STORAGE_INCARNATION_COUNTER: AtomicU64 = AtomicU64::new(1);

fn fresh_storage_incarnation() -> StorageIncarnation {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = STORAGE_INCARNATION_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
    let process = u64::from(std::process::id());
    let mut incarnation = StorageIncarnation {
        high: (timestamp >> 64) as u64 ^ process.rotate_left(17),
        low: timestamp as u64 ^ sequence.rotate_left(31) ^ process,
    };
    if !incarnation.is_valid() {
        incarnation.low = 1;
    }
    incarnation
}
#[cfg(test)]
std::thread_local! {
    static INJECT_NEXT_FILE_BACKED_MMAP_FAILURE: core::cell::Cell<bool> =
        const { core::cell::Cell::new(false) };
}

#[cfg(test)]
struct FileBackedMmapFailureGuard;

#[cfg(test)]
impl Drop for FileBackedMmapFailureGuard {
    fn drop(&mut self) {
        clear_file_backed_mmap_failure_for_test();
    }
}

#[cfg(test)]
pub(crate) const PW_REGION_HEADER_SIZE: usize = size_of::<PWRegionHeader>();
#[cfg(test)]
pub(crate) const META_DATA_DESC_SIZE: usize = size_of::<MetaDataDesc>();
#[cfg(test)]
pub(crate) const BLOCK_ENTRY_SIZE: usize = size_of::<BlockEntry>();
#[cfg(test)]
pub(crate) const CHUNK_HEADER_SIZE: usize = size_of::<ChunkHeader>();
#[cfg(test)]
pub(crate) const LINE_MARK_SIZE: usize = size_of::<LineMark>();

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PersistenceMode {
    ResearchPretendDaxPmem,
    RequireDaxPmem,
    /// CXL PMEM with a protected memory-controller persistence domain.
    RequireCxlPmem,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FileBackedRegionMode {
    Temp,
    Path(PathBuf),
    OpenExistingPath(PathBuf),
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum StorageCoordinationKey {
    /// An inode number names a file only while the inode is allocated: ext4
    /// and xfs hand a freed number to the next new file at once. Process-wide
    /// registries keyed by this value (operation locks, native exclusion,
    /// execution owners) may hold an entry after every descriptor of its file
    /// closed, for example while a runtime keeps the operation lock of an
    /// unlinked file. `generation` is the inode generation the filesystem
    /// assigns afresh to each new inode (`FS_IOC_GETVERSION`: ext4, xfs,
    /// btrfs), so such an entry never names the reused number's new file.
    /// It is `None` on filesystems without inode generations; there the
    /// number alone remains the identity.
    File {
        device: u64,
        inode: u64,
        generation: Option<u64>,
    },
    Locator(PathBuf),
    #[cfg(test)]
    Incarnation(StorageIncarnation),
}

fn normalized_storage_locator(path: &Path) -> Result<PathBuf> {
    if let Ok(path) = path.canonicalize() {
        return Ok(path);
    }
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()
        .context("failed to resolve transactional storage working directory")?
        .join(path))
}

fn file_storage_coordination_key(file: &File, path: &Path) -> Result<StorageCoordinationKey> {
    #[cfg(unix)]
    {
        let metadata = file.metadata().with_context(|| {
            format!(
                "failed to inspect transactional storage file {}",
                path.display()
            )
        })?;
        return Ok(StorageCoordinationKey::File {
            device: metadata.dev(),
            inode: metadata.ino(),
            generation: file_inode_generation(file, path)?,
        });
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(StorageCoordinationKey::Locator(normalized_storage_locator(
            path,
        )?))
    }
}

/// The inode generation of an open file, where the filesystem keeps one.
///
/// The result is a property of the filesystem, never of the call: an
/// unsupported request reports `None` every time, and any other failure is an
/// error rather than a different key for the same inode.
#[cfg(unix)]
fn file_inode_generation(file: &File, path: &Path) -> Result<Option<u64>> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let mut generation: libc::c_long = 0;
        // SAFETY: `FS_IOC_GETVERSION` stores at most a `c_long` through the
        // pointer, which refers to a live local for the whole call.
        let result = unsafe {
            libc::ioctl(
                file.as_raw_fd(),
                libc::FS_IOC_GETVERSION,
                &mut generation as *mut libc::c_long,
            )
        };
        if result == 0 {
            return Ok(Some(generation as u64));
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS) => Ok(None),
            _ => Err(error).with_context(|| {
                format!(
                    "failed to read the inode generation of transactional storage file {}",
                    path.display()
                )
            }),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, path);
        Ok(None)
    }
}

pub(crate) fn file_backed_region_storage_coordination_key(
    path: &Path,
) -> Result<StorageCoordinationKey> {
    match File::open(path) {
        Ok(file) => file_storage_coordination_key(&file, path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(
            StorageCoordinationKey::Locator(normalized_storage_locator(path)?),
        ),
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to open transactional storage file {}",
                path.display()
            )
        }),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MappedAddressWindow {
    pub(crate) base: usize,
    pub(crate) reserved_len: usize,
}

/// Pins the actual open backing without retaining a mapping/address window.
/// The descriptor is private: this is lifetime evidence, not mutation authority.
#[derive(Debug)]
pub(crate) struct StorageBackingPin {
    file: File,
    path: PathBuf,
    key: StorageCoordinationKey,
}
impl StorageBackingPin {
    fn from_file(file: &File, path: &Path) -> Result<Arc<Self>> {
        let key = file_storage_coordination_key(file, path)?;
        let pin = Arc::new(Self {
            file: file
                .try_clone()
                .context("failed to duplicate storage backing descriptor")?,
            path: path.to_path_buf(),
            key,
        });
        pin.validate_key()?;
        Ok(pin)
    }
    pub(crate) fn open_existing(path: &Path) -> Result<Arc<Self>> {
        #[cfg(unix)]
        {
            let file = open_file_read_write_no_follow(path)?;
            let key = file_storage_coordination_key(&file, path)?;
            let pin = Arc::new(Self {
                file,
                path: path.to_path_buf(),
                key,
            });
            pin.validate_key()?;
            Ok(pin)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            bail!("owned backing pins require supported file identity");
        }
    }
    pub(crate) fn key(&self) -> &StorageCoordinationKey {
        &self.key
    }
    pub(crate) fn validate_key(&self) -> Result<()> {
        ensure!(
            file_storage_coordination_key(&self.file, &self.path)? == self.key,
            "pinned storage backing identity changed"
        );
        Ok(())
    }
}

/// One handle on a `MAP_SHARED` mapping of a regular file: the file-backed
/// storage medium. Implements `DurableMappedBytes` (with `msync`/`fdatasync`
/// persistence) and `MappedRegionSource` (borrowed reads, backing identity,
/// forwarding cells), and is the byte layer under `DaxPmemMapping`.
///
/// **Selected by:** the run-time storage choice, never a cargo feature.
/// `TransactionStorageConfig::FileBacked` (`PersistentStorageBackend::FileBacked`)
/// maps the log through it (inside `FileBackedMemoryBlockRegion`) and the
/// linear memory (`TMemoryBackend::FileBackedMemory`, inside
/// `FileBackedLinearRegion`); every DAX mapping (`OptanePmem`, `CxlPmem`,
/// internal DAX tmemory) wraps one mapped with the `SyncDax` policy
/// (`MAP_SHARED_VALIDATE | MAP_SYNC`). The native regions hand out a
/// `metadata_clone` of it as their `mapped_region_source`.
///
/// **Compared with siblings:** `DaxPmemMapping` reuses these bytes and locks
/// and replaces only the persistence: there `flush` is CLWB of the dirty lines
/// and `fence` SFENCE; here `flush` is `msync(MS_SYNC)` and `fence` is
/// `fdatasync`. On Linux a synchronous `msync` makes the flushed range durable
/// on return, which is why `FileBackedMemoryBlockRegion` reports
/// `flush_is_synchronous` there (only there: elsewhere POSIX `MS_SYNC` need not
/// pass a volatile device cache); the price is a system call per flush and per
/// fence.
/// Among the `MappedRegionSource` implementations it is the only production
/// one with a native backing identity (`storage_coordination_key`,
/// `backing_lifetime_pin`) and forwarding-cell atomics;
/// `CompositeMappedRegionSource` routes to it and `RecordBytesSource` holds
/// bytes in memory.
///
/// **State:** the shared `FileBackedMappingInner` (file, path, the mapped
/// pointer behind a remap `RwLock`, the backing's `NativeExclusion`, the
/// mapping policy and an optional fixed address window) and per-handle
/// context: a store counter, the requested execution owner and a capture
/// preparation grant. Clones share the inner and the bytes; a clone keeps the
/// owner but starts with a zero store count and no preparation grant. Every
/// mutating member runs under a native mutation guard (owner checked, capture
/// exclusion honoured) and records the store as dirty lines on the backing.
///
/// **Hot path:** a `write` takes the mutation guard (a striped counter and two
/// per-handle mutexes when no capture is installed), the backing's remap
/// `RwLock` in write mode (so writers of one backing serialize and block
/// mapped reads for the copy), and, under `transaction-address-offset`, the
/// `mapping_bytes` stripes of its byte range for a write; it then marks
/// dirty lines (a sharded lock) and bumps two counters. `with_mapped_slice`
/// holds the remap lock in read mode and, under
/// `transaction-address-offset`, the stripes of its range for a read (shared
/// with other reads) for the whole callback. Only accesses that overlap share
/// a stripe (`ByteAccessStripes`). A persist costs
/// one `msync(MS_SYNC)` of the page-aligned range per `flush` (the whole range,
/// not only its dirty lines) and one `fdatasync` per `fence`. Used directly
/// on the FileBacked path; on the Optane path (the benchmark default) only its
/// write and read side runs.
///
/// Manual: M04 4.1 (Storage backend component).
#[derive(Debug)]
pub(crate) struct FileBackedMapping {
    /// The mapping shared by every clone of this handle: file, mapped
    /// pointer and remap lock, native exclusion, mapping policy, fixed window.
    inner: Arc<FileBackedMappingInner>,
    /// Stores made through this handle (a clone counts its own). Compared with
    /// the backing's store count, it tells a region whether anyone else wrote
    /// since its last allocator rebuild (see `ImageStoreStamp`).
    own_stores: AtomicU64,
    /// The execution owner this handle mutates for, checked by every native
    /// mutation guard; set by `bind_execution_owner`. Context belongs to this
    /// handle/clone, never to the shared mapping inner; a metadata clone has
    /// none.
    requested_owner: std::sync::Mutex<Option<Arc<StorageExecutionOwner>>>,
    /// The control-capture preparation this handle writes for, set by
    /// `PreparationExclusion::bind_primary_file`/`bind_primary_dax`. While it
    /// upgrades, mutation guards are admitted as preparation mutations of
    /// that capture instead of ordinary ones. Weak: a finished capture
    /// releases it.
    preparation_writer:
        std::sync::Mutex<Option<std::sync::Weak<append_policy::capture::CaptureIdentity>>>,
}

impl Clone for FileBackedMapping {
    fn clone(&self) -> Self {
        let requested = self
            .requested_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Self {
            inner: self.inner.clone(),
            requested_owner: std::sync::Mutex::new(requested),
            own_stores: AtomicU64::new(0),
            preparation_writer: std::sync::Mutex::new(None),
        }
    }
}

/// Mapping requirement, retained across aliases and every subsequent remap.
/// SyncDax has no fallback: the kernel must accept the DAX fault-metadata
/// persistence contract on the actual writable mapping, not just an inode bit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileMappingPolicy {
    Shared,
    SyncDax,
}
impl FileMappingPolicy {
    #[cfg(unix)]
    fn flags(self) -> Result<rustix::mm::MapFlags> {
        match self {
            Self::Shared => Ok(rustix::mm::MapFlags::SHARED),
            Self::SyncDax => {
                #[cfg(target_os = "linux")]
                {
                    Ok(rustix::mm::MapFlags::SHARED_VALIDATE | rustix::mm::MapFlags::SYNC)
                }
                #[cfg(not(target_os = "linux"))]
                {
                    bail!("strict MAP_SYNC PMEM mappings require Linux")
                }
            }
        }
    }
}

/// Store counts at a region's last full allocator rebuild. A region whose
/// mapping handle made every store to the backing since then, all inside
/// operations that keep its allocator state current, may skip the next
/// rebuild: the image it would read is the one it already holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ImageStoreStamp {
    backing: usize,
    num_blocks: usize,
    backing_stores: u64,
    own_stores: u64,
}

impl ImageStoreStamp {
    /// `trusted` counts the stores this handle made since the stamp inside
    /// allocator-consistent operations.
    fn unchanged_except(self, now: Self, trusted: u64) -> bool {
        self.backing == now.backing
            && self.num_blocks == now.num_blocks
            && now.own_stores.checked_sub(self.own_stores) == Some(trusted)
            && now.backing_stores.checked_sub(self.backing_stores) == Some(trusted)
    }
}

/// Streams with allocator state. `stream_cursor` inserts empty entries that a
/// rebuild does not recreate; they carry no state.
#[cfg(test)]
fn live_streams(streams: &BTreeMap<u32, StreamState>) -> Vec<(u32, StreamState)> {
    streams
        .iter()
        .filter(|(_, state)| **state != StreamState::default())
        .map(|(id, state)| (*id, *state))
        .collect()
}

/// Test-build diagnostics: time spent waiting on shared locks and in
/// persistence calls on this thread, enabled by the multi-worker profile with
/// `WASMTIME_TX_PROFILE_WAITS=1` (off otherwise: no clock reads). Other builds
/// compile the timers to nothing.
/// A read-mostly flag on its own cache lines, so no written static shares them.
#[repr(align(128))]
pub(crate) struct PaddedFlag(pub(crate) core::sync::atomic::AtomicBool);

pub(crate) mod wait_timer {
    static ENABLED: super::PaddedFlag =
        super::PaddedFlag(core::sync::atomic::AtomicBool::new(false));
    #[cfg(test)]
    std::thread_local! {
        static TOTALS: core::cell::RefCell<std::collections::BTreeMap<&'static str, (u64, u64)>> =
            Default::default();
    }
    #[cfg(test)]
    pub(crate) fn enable() {
        ENABLED.0.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    #[inline]
    pub(crate) fn start() -> Option<std::time::Instant> {
        (cfg!(test) && ENABLED.0.load(core::sync::atomic::Ordering::Relaxed))
            .then(std::time::Instant::now)
    }
    #[inline]
    pub(crate) fn stop(_what: &'static str, _started: Option<std::time::Instant>) {
        #[cfg(test)]
        if let Some(started) = _started {
            let nanos = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            TOTALS.with(|totals| {
                let mut totals = totals.borrow_mut();
                let entry = totals.entry(_what).or_default();
                entry.0 += 1;
                entry.1 += nanos;
            });
        }
    }
    /// `what@file:line` when timing is enabled, so one lock's waits split by
    /// call site; plain `what` otherwise.
    #[inline]
    pub(crate) fn site(
        what: &'static str,
        _at: &'static core::panic::Location<'static>,
    ) -> &'static str {
        #[cfg(test)]
        if ENABLED.0.load(core::sync::atomic::Ordering::Relaxed) {
            std::thread_local! {
                static SITES: core::cell::RefCell<
                    std::collections::BTreeMap<(usize, usize, u32), &'static str>,
                > = Default::default();
            }
            let key = (what.as_ptr() as usize, _at.file().as_ptr() as usize, _at.line());
            return SITES.with(|sites| {
                *sites.borrow_mut().entry(key).or_insert_with(|| {
                    let file = _at.file().rsplit('/').next().unwrap_or(_at.file());
                    alloc::boxed::Box::leak(
                        alloc::format!("{what}@{file}:{}", _at.line()).into_boxed_str(),
                    )
                })
            });
        }
        what
    }
    /// `what#index` when timing is enabled; plain `what` otherwise.
    #[inline]
    pub(crate) fn indexed(what: &'static str, _index: usize) -> &'static str {
        #[cfg(test)]
        if ENABLED.0.load(core::sync::atomic::Ordering::Relaxed) {
            std::thread_local! {
                static INDEXED: core::cell::RefCell<
                    std::collections::BTreeMap<(usize, usize), &'static str>,
                > = Default::default();
            }
            return INDEXED.with(|labels| {
                *labels
                    .borrow_mut()
                    .entry((what.as_ptr() as usize, _index))
                    .or_insert_with(|| {
                        alloc::boxed::Box::leak(
                            alloc::format!("{what}#{_index}").into_boxed_str(),
                        )
                    })
            });
        }
        what
    }
    /// Times its scope.
    pub(crate) struct Timed(&'static str, Option<std::time::Instant>);
    impl Timed {
        #[inline]
        pub(crate) fn new(what: &'static str) -> Self {
            Self(what, start())
        }
    }
    impl Drop for Timed {
        #[inline]
        fn drop(&mut self) {
            stop(self.0, self.1.take());
        }
    }
    /// With timing on, add `value` to the total of `what` and count one call:
    /// a count rather than a duration (the profile prints its mean per call
    /// in the "ns" column). Used for the in-flight scan of `dirty_lines`.
    #[cfg(test)]
    pub(crate) fn count(what: &'static str, value: u64) {
        if ENABLED.0.load(core::sync::atomic::Ordering::Relaxed) {
            TOTALS.with(|totals| {
                let mut totals = totals.borrow_mut();
                let entry = totals.entry(what).or_default();
                entry.0 += 1;
                entry.1 += value;
            });
        }
    }
    /// Whether `count` records anything.
    #[cfg(test)]
    pub(crate) fn counting() -> bool {
        ENABLED.0.load(core::sync::atomic::Ordering::Relaxed)
    }
    /// (what, calls, total nanoseconds), then reset.
    #[cfg(test)]
    pub(crate) fn take() -> alloc::vec::Vec<(&'static str, u64, u64)> {
        TOTALS.with(|totals| {
            core::mem::take(&mut *totals.borrow_mut())
                .into_iter()
                .map(|(what, (calls, nanos))| (what, calls, nanos))
                .collect()
        })
    }
}

/// Test-only per-thread record of DAX writes, flushed ranges and fences, to
/// replay the exact persistence pattern outside the runtime.
pub(crate) mod io_trace {
    #[cfg(test)]
    static ENABLED: super::PaddedFlag =
        super::PaddedFlag(core::sync::atomic::AtomicBool::new(false));
    #[cfg(test)]
    std::thread_local! {
        static TRACE: core::cell::RefCell<alloc::vec::Vec<(u8, usize, usize, usize)>> =
            Default::default();
    }
    #[cfg(test)]
    pub(crate) fn enable() {
        ENABLED.0.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    /// `op`: b'W' write, b'A' atomic word, b'F' flushed range, b'S' fence.
    #[inline]
    pub(crate) fn record(_op: u8, _mapping: usize, _offset: usize, _len: usize) {
        #[cfg(test)]
        if ENABLED.0.load(core::sync::atomic::Ordering::Relaxed) {
            TRACE.with(|trace| trace.borrow_mut().push((_op, _mapping, _offset, _len)));
        }
        #[cfg(test)]
        if COUNTING.0.load(core::sync::atomic::Ordering::Relaxed) {
            COUNTS.with(|counts| {
                let mut c = counts.get();
                match _op {
                    b'W' => {
                        c.writes += 1;
                        c.write_bytes += _len as u64;
                    }
                    b'A' => c.atomic_words += 1,
                    b'F' => {
                        c.flush_ranges += 1;
                        c.flush_lines += (_len as u64).div_ceil(64);
                    }
                    b'S' => c.fences += 1,
                    _ => {}
                }
                counts.set(c);
            });
        }
    }

    /// Measurement-only (logging cost model, 2026-11-27): this thread's
    /// cumulative DAX persistence operations, counted while
    /// [`enable_counts`] is on. Cheaper than the trace: no allocation.
    #[cfg(test)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct IoCounts {
        pub(crate) writes: u64,
        pub(crate) write_bytes: u64,
        pub(crate) atomic_words: u64,
        pub(crate) flush_ranges: u64,
        pub(crate) flush_lines: u64,
        pub(crate) fences: u64,
    }
    #[cfg(test)]
    impl IoCounts {
        pub(crate) fn since(self, earlier: Self) -> Self {
            Self {
                writes: self.writes - earlier.writes,
                write_bytes: self.write_bytes - earlier.write_bytes,
                atomic_words: self.atomic_words - earlier.atomic_words,
                flush_ranges: self.flush_ranges - earlier.flush_ranges,
                flush_lines: self.flush_lines - earlier.flush_lines,
                fences: self.fences - earlier.fences,
            }
        }
        pub(crate) fn add(&mut self, other: Self) {
            self.writes += other.writes;
            self.write_bytes += other.write_bytes;
            self.atomic_words += other.atomic_words;
            self.flush_ranges += other.flush_ranges;
            self.flush_lines += other.flush_lines;
            self.fences += other.fences;
        }
    }
    #[cfg(test)]
    static COUNTING: super::PaddedFlag =
        super::PaddedFlag(core::sync::atomic::AtomicBool::new(false));
    #[cfg(test)]
    std::thread_local! {
        static COUNTS: core::cell::Cell<IoCounts> = const {
            core::cell::Cell::new(IoCounts {
                writes: 0,
                write_bytes: 0,
                atomic_words: 0,
                flush_ranges: 0,
                flush_lines: 0,
                fences: 0,
            })
        };
    }
    #[cfg(test)]
    pub(crate) fn enable_counts() {
        COUNTING.0.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(test)]
    pub(crate) fn counts() -> IoCounts {
        COUNTS.with(core::cell::Cell::get)
    }
    /// (op, mapping, offset, len) since the last call, then reset.
    #[cfg(test)]
    pub(crate) fn take() -> alloc::vec::Vec<(u8, usize, usize, usize)> {
        TRACE.with(|trace| core::mem::take(&mut *trace.borrow_mut()))
    }
}

pub(crate) mod image_refresh_counter {
    use core::cell::Cell;
    std::thread_local! {
        static SKIPPED: Cell<u64> = const { Cell::new(0) };
        static REBUILT: Cell<u64> = const { Cell::new(0) };
        static CHECK: Cell<bool> = const { Cell::new(true) };
        static STREAM_REFRESH: Cell<bool> = const { Cell::new(true) };
        static REBUILD_NANOS: Cell<u64> = const { Cell::new(0) };
        static UNSEALED_SCANS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    }
    #[cfg(test)]
    pub(super) fn rebuild_took(nanos: u64) {
        REBUILD_NANOS.with(|c| c.set(c.get() + nanos));
    }
    #[cfg(test)]
    pub(crate) fn unsealed_scan_took(nanos: u64) {
        UNSEALED_SCANS.with(|c| {
            let (n, t) = c.get();
            c.set((n + 1, t + nanos));
        });
    }
    /// (total rebuild ns, unsealed full scans, their total ns) since last call.
    #[cfg(test)]
    pub(crate) fn take_costs() -> (u64, u64, u64) {
        let rebuild = REBUILD_NANOS.with(|c| c.replace(0));
        let (scans, nanos) = UNSEALED_SCANS.with(|c| c.replace((0, 0)));
        (rebuild, scans, nanos)
    }
    #[cfg(test)]
    static MEASURING: super::PaddedFlag =
        super::PaddedFlag(core::sync::atomic::AtomicBool::new(false));
    /// Turn the cross-checks off for the whole process: the benchmark driver
    /// and timing tests run in test builds but measure the real skip, and
    /// their workers run on threads of their own.
    #[cfg(test)]
    pub(crate) fn measure_without_checks() {
        MEASURING.0.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    /// Turn the cross-checks off for the calling thread only: worker threads
    /// of concurrent multi-Store tests, where a check (which needs the
    /// backing quiescent) would fail against another worker's commit.
    #[cfg(test)]
    pub(crate) fn without_checks_on_this_thread() {
        CHECK.with(|c| c.set(false));
    }
    /// Whether appends refresh a stream another handle changed (default).
    /// Tests of the terminal-tail guard behind it turn it off.
    #[cfg(test)]
    pub(crate) fn set_stream_refresh(refresh: bool) {
        STREAM_REFRESH.with(|c| c.set(refresh));
    }
    #[cfg(test)]
    pub(crate) fn stream_refresh() -> bool {
        STREAM_REFRESH.with(|c| c.get())
    }
    #[cfg(test)]
    pub(crate) fn check_skips() -> bool {
        !MEASURING.0.load(core::sync::atomic::Ordering::Relaxed) && CHECK.with(|c| c.get())
    }
    #[cfg(test)]
    pub(super) fn skipped() {
        SKIPPED.with(|c| c.set(c.get() + 1));
    }
    #[cfg(test)]
    pub(super) fn rebuilt() {
        REBUILT.with(|c| c.set(c.get() + 1));
    }
    /// (skipped, rebuilt) refreshes on this thread since the last call.
    #[cfg(test)]
    pub(crate) fn take() -> (u64, u64) {
        (SKIPPED.with(|c| c.replace(0)), REBUILT.with(|c| c.replace(0)))
    }
}

/// Allocation journal of one backing, shared by every handle of it.
///
/// Each handle keeps its own allocator state in RAM. When another handle of
/// the same backing allocates or retires, a handle used to rebuild that state
/// from the whole region (about 8 ms for 16 GiB, plus a 10 ms rescan of its
/// control-block check), which made concurrent workers collapse. Every
/// trusted operation (`trusted_image_op`) now appends the final values of the
/// blocks and streams it changed. A handle whose foreign stores since its last
/// rebuild are all covered by entries it has not applied replays them instead
/// of rebuilding. Test builds still rebuild and compare after every replay.
#[derive(Debug, Default)]
pub(crate) struct AllocJournal {
    first: u64,
    entries: std::collections::VecDeque<AllocJournalEntry>,
}

#[derive(Clone, Debug)]
struct AllocJournalEntry {
    writer: u64,
    /// Stores this entry's operation made to the backing.
    stores: u64,
    blocks: Vec<(usize, BlockEntry, BlockMeta)>,
    streams: Vec<(u32, Option<StreamState>)>,
}

/// Entries kept per backing; a handle further behind rebuilds.
const ALLOC_JOURNAL_CAPACITY: usize = 4096;

impl AllocJournal {
    fn next(&self) -> u64 {
        self.first + self.entries.len() as u64
    }
    /// An entry to fill and `push`: once the journal is full, the oldest,
    /// evicted, keeping its vectors. Entries are written by every handle, so
    /// dropping the evicted one would free another thread's allocations on
    /// each commit.
    fn recycled(&mut self) -> AllocJournalEntry {
        if self.entries.len() < ALLOC_JOURNAL_CAPACITY {
            return AllocJournalEntry {
                writer: 0,
                stores: 0,
                blocks: Vec::new(),
                streams: Vec::new(),
            };
        }
        self.first += 1;
        let mut entry = self.entries.pop_front().expect("journal is full");
        entry.blocks.clear();
        entry.streams.clear();
        entry
    }
    fn push(&mut self, entry: AllocJournalEntry) {
        self.entries.push_back(entry);
        while self.entries.len() > ALLOC_JOURNAL_CAPACITY {
            self.entries.pop_front();
            self.first += 1;
        }
    }
    /// Entries from `next` on, or None if some were already dropped.
    fn since(&self, next: u64) -> Option<impl Iterator<Item = &AllocJournalEntry>> {
        let skip = usize::try_from(next.checked_sub(self.first)?).ok()?;
        (skip <= self.entries.len()).then(|| self.entries.iter().skip(skip))
    }
}

fn next_journal_writer() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, AtomicOrdering::Relaxed)
}

/// Allocator refresh shared by the file-backed and DAX regions.
///
/// A refresh rebuilds the allocator's RAM state (free lists, block metadata,
/// stream tails) from the mapped image, repairing interrupted allocations and
/// retirements, so that a handle sees what other handles of the same backing
/// did. When no store reached the backing since this handle's last rebuild
/// other than its own allocator-consistent operations (`trusted_image_op`),
/// and no GC copy claim or append policy is active, the rebuild would read the
/// image this handle already holds, and it is skipped. Test builds rebuild
/// anyway and fail if the rebuilt state differs or the rebuild had to write.
macro_rules! image_refresh_methods {
    ($ty:ty) => {
        impl $ty {
            fn refresh_from_image_unless_current(&mut self) -> Result<()> {
                if self.image_is_current()? {
                    #[cfg(test)]
                    if image_refresh_counter::check_skips() {
                        return self.check_skipped_refresh();
                    }
                    #[cfg(test)]
                    image_refresh_counter::skipped();
                    return Ok(());
                }
                self.full_refresh_from_image()
            }

            fn full_refresh_from_image(&mut self) -> Result<()> {
                let now = self.image_store_stamp();
                let own_only = self.image_stamp.is_some_and(|stamp| {
                    stamp.backing == now.backing
                        && stamp.num_blocks == now.num_blocks
                        && now.own_stores.checked_sub(stamp.own_stores)
                            == now.backing_stores.checked_sub(stamp.backing_stores)
                });
                self.image_stamp = None;
                self.rebuild_after_own_stores_only = own_only;
                #[cfg(test)]
                let started = std::time::Instant::now();
                let rebuilt = self.rebuild_from_image();
                #[cfg(test)]
                image_refresh_counter::rebuild_took(started.elapsed().as_nanos() as u64);
                self.rebuild_after_own_stores_only = false;
                rebuilt?;
                self.image_stamp = Some(self.image_store_stamp());
                self.trusted_stores = 0;
                self.journal_next = self.native_exclusion.journal()?.next();
                #[cfg(test)]
                image_refresh_counter::rebuilt();
                Ok(())
            }

            fn image_is_current(&mut self) -> Result<bool> {
                let Some(stamp) = self.image_stamp else {
                    return Ok(false);
                };
                if !self.raw_copy_slot.is_idle()? {
                    return Ok(false);
                }
                let (revision, policy) = self.raw_append_policy_slot()?.writer_state()?;
                if policy.is_some() || revision != self.append_policy_revision {
                    return Ok(false);
                }
                let now = self.image_store_stamp();
                if stamp.unchanged_except(now, self.trusted_stores) {
                    return Ok(true);
                }
                self.replay_foreign_journal(stamp, now)
            }

            /// Apply other handles' journal entries if they account for
            /// every foreign store since `stamp`; see `AllocJournal`.
            fn replay_foreign_journal(
                &mut self,
                stamp: ImageStoreStamp,
                now: ImageStoreStamp,
            ) -> Result<bool> {
                if stamp.backing != now.backing
                    || stamp.num_blocks != now.num_blocks
                    || now.own_stores.checked_sub(stamp.own_stores) != Some(self.trusted_stores)
                {
                    return Ok(false);
                }
                let Some(foreign) = now
                    .backing_stores
                    .checked_sub(stamp.backing_stores)
                    .and_then(|delta| delta.checked_sub(self.trusted_stores))
                else {
                    return Ok(false);
                };
                let native = self.native_exclusion.clone();
                let journal = native.journal()?;
                let Some(entries) = journal.since(self.journal_next) else {
                    return Ok(false);
                };
                let entries = entries.collect::<Vec<_>>();
                let writer = self.journal_writer;
                let covered: u64 = entries
                    .iter()
                    .filter(|entry| entry.writer != writer)
                    .map(|entry| entry.stores)
                    .sum();
                if covered != foreign {
                    return Ok(false);
                }
                // Own entries are already in RAM. A foreign entry touching
                // what a later own entry changed cannot be ordered safely.
                let mut own_blocks = BTreeSet::new();
                let mut own_streams = BTreeSet::new();
                for entry in entries.iter().rev() {
                    if entry.writer == writer {
                        own_blocks.extend(entry.blocks.iter().map(|(block, ..)| *block));
                        own_streams.extend(entry.streams.iter().map(|(stream, _)| *stream));
                    } else if entry.blocks.iter().any(|(block, ..)| own_blocks.contains(block))
                        || entry.streams.iter().any(|(stream, _)| own_streams.contains(stream))
                    {
                        return Ok(false);
                    }
                }
                for entry in entries.iter().filter(|entry| entry.writer != writer) {
                    for &(block, entry_value, meta) in &entry.blocks {
                        let Some(slot) = self.block_entries.get_mut(block) else {
                            return Ok(false);
                        };
                        *slot = entry_value;
                        self.block_metas[block] = meta;
                    }
                    for &(stream, state) in &entry.streams {
                        match state {
                            Some(state) => {
                                self.streams.insert(stream, state);
                            }
                            None => {
                                self.streams.remove(&stream);
                            }
                        }
                    }
                }
                self.journal_next = journal.next();
                drop(journal);
                self.image_stamp = Some(now);
                self.trusted_stores = 0;
                Ok(true)
            }

            /// Record a block a trusted operation changed (see `AllocJournal`).
            fn note_block_touched(&mut self, block: usize) {
                if self.journal_recording {
                    self.touched_blocks.push(block);
                }
            }

            /// Record a stream whose allocator state a trusted operation changed.
            fn note_stream_touched(&mut self, stream: u32) {
                if self.journal_recording {
                    self.touched_streams.push(stream);
                }
            }

            #[cfg(test)]
            fn check_skipped_refresh(&mut self) -> Result<()> {
                let held = self.image_snapshot_for_check();
                let before = self.image_store_stamp();
                self.full_refresh_from_image()?;
                let after = self.image_store_stamp();
                ensure!(
                    before == after,
                    "skipped allocator refresh: the rebuild had to write ({before:?} -> {after:?})"
                );
                let rebuilt = self.image_snapshot_for_check();
                ensure!(
                    held == rebuilt,
                    "skipped allocator refresh: held state differs from a rebuild\n\
                     held: {held:?}\nrebuilt: {rebuilt:?}"
                );
                image_refresh_counter::skipped();
                Ok(())
            }

            /// Lock the arenas holding `start..start + count` and re-read any
            /// another handle changed. Held for one metadata operation.
            pub(crate) fn lock_blocks(
                &mut self,
                start: usize,
                count: usize,
            ) -> Result<arenas::ArenaGuard> {
                let table = self.arena_handle.clone();
                let first = table.arena_of(start);
                let last = table.arena_of(start + count.max(1) - 1);
                let guard = arenas::ArenaGuard::lock(&table, self.journal_writer, first..last + 1)?;
                self.resync_arenas(first..last + 1)?;
                Ok(guard)
            }

            /// Lock one block's arena without re-reading it (for writes that
            /// change no allocator state, such as headers and records).
            fn lock_block_arena_ref(&self, block: usize) -> Result<arenas::ArenaGuard> {
                let table = self.arena_handle.clone();
                let arena = table.arena_of(block);
                arenas::ArenaGuard::lock(&table, self.journal_writer, arena..arena + 1)
            }

            /// Every arena, for exclusive maintenance; changed ones re-read.
            pub(crate) fn exclusive_arenas(&mut self) -> Result<arenas::ArenaGuard> {
                let table = self.arena_handle.clone();
                let count = table.arena_count(self.num_blocks()).max(1);
                #[cfg(test)]
                {
                    let held = (0..count)
                        .filter(|&arena| table.holds(arena, self.journal_writer).unwrap_or(false))
                        .count();
                    ensure!(
                        held == 0 || held == count,
                        "exclusive arenas taken while holding {held} of {count}: lock order\n{}",
                        std::backtrace::Backtrace::force_capture()
                    );
                }
                let guard = arenas::ArenaGuard::lock(&table, self.journal_writer, 0..count)?;
                self.resync_arenas_checking(0..table.arena_count(self.num_blocks()), false)?;
                Ok(guard)
            }

            /// Whether this handle holds any arena lock now.
            pub(crate) fn holds_any_arena(&self) -> Result<bool> {
                let table = self.arena_handle.clone();
                for arena in 0..table.arena_count(self.num_blocks()).max(1) {
                    if table.holds(arena, self.journal_writer)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }

            /// Admit one commit operation (see `arenas::CommitGate`).
            pub(crate) fn admit_commit(&self) -> arenas::CommitAdmission {
                arenas::CommitGate::admit(&self.gate_handle)
            }

            /// Hold this backing's commit operations off for maintenance.
            pub(crate) fn drain_commits(&self) -> arenas::CommitDrain {
                arenas::CommitGate::drain(&self.gate_handle)
            }

            /// Every arena, for exclusive read-only maintenance. Taken in
            /// ascending order and never while this handle holds a single arena
            /// (two such handles would deadlock); test builds check.
            pub(crate) fn exclusive_arenas_ref(&self) -> Result<arenas::ArenaGuard> {
                let table = self.arena_handle.clone();
                let count = table.arena_count(self.num_blocks()).max(1);
                #[cfg(test)]
                {
                    let held = (0..count)
                        .filter(|&arena| table.holds(arena, self.journal_writer).unwrap_or(false))
                        .count();
                    ensure!(
                        held == 0 || held == count,
                        "exclusive arenas taken while holding {held} of {count}: lock order\n{}",
                        std::backtrace::Backtrace::force_capture()
                    );
                }
                arenas::ArenaGuard::lock(&table, self.journal_writer, 0..count)
            }

            /// Whether a control capture installed a new append policy since
            /// this handle's last rebuild.
            pub(crate) fn policy_refresh_needed(&self) -> Result<bool> {
                let (revision, policy) = self.raw_append_policy_slot()?.writer_state()?;
                Ok(policy.is_some() && revision != self.append_policy_revision)
            }

            /// Arena runs to try for a chunk of `block_count` blocks. Stage 0:
            /// this handle's arenas. Stage 1: claim one arena nobody prefers
            /// yet. Stage 2: every other run, so a free extent is always found.
            /// A handle claims a new arena only when its own are full, so it
            /// keeps reusing blocks whose pages are already mapped.
            fn allocation_arena_runs(
                &mut self,
                block_count: usize,
                stage: u8,
            ) -> Result<Vec<core::ops::Range<usize>>> {
                let table = self.arena_handle.clone();
                let me = self.journal_writer;
                let count = table.arena_count(self.num_blocks());
                let need = block_count.div_ceil(table.blocks_per_arena()).max(1);
                let mut runs = Vec::new();
                match stage {
                    0 => {
                        if need == 1 {
                            for &arena in &self.affine_arenas {
                                let full = match self.full_arenas.get(&arena) {
                                    Some(&version) => table.version(arena)? == version,
                                    None => false,
                                };
                                if !full && arena < count {
                                    runs.push(arena..arena + 1);
                                }
                            }
                        }
                    }
                    1 => {
                        for start in 0..count.saturating_sub(need - 1) {
                            let run = start..start + need;
                            if !run.clone().all(|arena| table.affinity(arena).is_ok_and(|o| o == 0)) {
                                continue;
                            }
                            let mut taken = Vec::new();
                            for arena in run.clone() {
                                if table.claim_affinity(arena, me)? {
                                    taken.push(arena);
                                } else {
                                    break;
                                }
                            }
                            if taken.len() == need {
                                self.affine_arenas.extend(taken);
                                runs.push(run);
                                break;
                            }
                            for arena in taken {
                                table.release_affinity(arena, me);
                            }
                        }
                    }
                    _ => {
                        for start in 0..count.saturating_sub(need - 1) {
                            runs.push(start..start + need);
                        }
                    }
                }
                Ok(runs)
            }

            /// After a failed attempt: skip this arena until its version moves.
            fn note_arena_run_full(&mut self, run: core::ops::Range<usize>) {
                if run.len() == 1 {
                    if let Ok(version) = self.arena_handle.clone().version(run.start) {
                        self.full_arenas.insert(run.start, version);
                    }
                }
            }

            fn arena_seen(&self, arena: usize) -> u64 {
                self.arena_seen.get(arena).copied().unwrap_or(0)
            }

            fn set_arena_seen(&mut self, arena: usize, version: u64) {
                if self.arena_seen.len() <= arena {
                    self.arena_seen.resize(arena + 1, 0);
                }
                self.arena_seen[arena] = version;
            }

            /// A block-table entry changed through this handle: bump its arena's
            /// version, and keep this handle's RAM (already current) in step.
            fn note_arena_changed(&mut self, block: usize) -> Result<()> {
                let table = self.arena_handle.clone();
                let arena = table.arena_of(block);
                let version = table.bump(arena)?;
                self.set_arena_seen(arena, version);
                self.full_arenas.remove(&arena);
                Ok(())
            }

            /// This handle changed `stream`'s durable metadata or headers.
            /// Bump its version; stay current only if no other handle
            /// changed it since this one last looked.
            fn note_stream_changed(&mut self, stream: u32) {
                let slot = arenas::StreamVersions::slot(stream);
                let (before, after) = self.native_exclusion.stream_versions().bump(stream);
                if let Some(seen) = self.stream_seen.get_mut(slot) {
                    if *seen == before {
                        *seen = after;
                    }
                }
            }

            /// Before this handle uses `stream`'s cached state: if another
            /// handle changed the stream (appended to it, retired or reused one
            /// of its chunks), refresh first. One atomic load when unchanged.
            /// Must be called holding no arena.
            fn refresh_if_stream_changed(&mut self, stream: u32) -> Result<()> {
                #[cfg(test)]
                if !image_refresh_counter::stream_refresh() {
                    return Ok(());
                }
                let slot = arenas::StreamVersions::slot(stream);
                let now = self.native_exclusion.stream_versions().load(slot);
                let Some(&seen) = self.stream_seen.get(slot) else {
                    return self.refresh_streams_exclusively();
                };
                if now == seen {
                    return Ok(());
                }
                // The slot moved: another handle changed this stream, or
                // another stream collided with it. This handle's state for a
                // stream is its tail chunk and log block with their sequence
                // numbers; tail headers are read live, so appends by another
                // handle into the tail need nothing, and a relinked, retired
                // or reused tail fails `stream_tails_current`. Only then, or
                // for a stream this handle has no state for that another
                // handle did change (not a collision), refresh.
                let collided = arenas::StreamVersions::tag(now) != stream;
                // Sequence numbers without a tail (every chunk retired) are not
                // checkable this way: another handle may have started the
                // next chunk, so such a stream refreshes unless it collided.
                let holds_state = self.streams.get(&stream).is_some_and(|state| {
                    state.current_data_chunk_start.is_some()
                        || state.current_log_block_start.is_some()
                });
                let has_sequences = self.streams.get(&stream).is_some_and(|state| {
                    state.next_data_chunk_seq != 0 || state.next_log_block_seq != 0
                });
                if holds_state {
                    if self.stream_tails_current(stream)? {
                        return Ok(());
                    }
                } else if collided && !has_sequences {
                    return Ok(());
                }
                self.refresh_streams_exclusively()
            }

            /// Whether this handle's cached tail chunk and log block of
            /// `stream` are still that stream's durable tails.
            fn stream_tails_current(&self, stream: u32) -> Result<bool> {
                let Some(state) = self.streams.get(&stream).copied() else {
                    return Ok(true);
                };
                if let Some(start) = state.current_data_chunk_start {
                    let cached = self.block_meta(start)?;
                    let Ok(kind) = cached.kind() else {
                        return Ok(false);
                    };
                    if !data_chunk_is_current_stream_tail(
                        &state,
                        stream,
                        start,
                        kind,
                        cached,
                        self.current_block_meta(start)?,
                        self.data_chunk_header(start)?,
                    )? {
                        return Ok(false);
                    }
                }
                if let Some(start) = state.current_log_block_start {
                    if !log_block_is_current_stream_tail(
                        &state,
                        stream,
                        start,
                        self.block_meta(start)?,
                        self.current_block_meta(start)?,
                        self.log_block_header(start)?,
                    )? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }

            /// Refresh holding every arena (stream versions move only under an
            /// arena lock), then snapshot every slot.
            fn refresh_streams_exclusively(&mut self) -> Result<()> {
                let _all = self.exclusive_arenas_ref()?;
                self.refresh_from_image_unless_current()?;
                self.sync_stream_versions();
                Ok(())
            }

            /// `refresh_if_stream_changed`, keeping the stream allocated.
            pub(crate) fn refresh_stream_before_use(&mut self, stream: u32) -> Result<()> {
                self.refresh_if_stream_changed(stream)?;
                self.streams.entry(stream).or_default();
                Ok(())
            }

            /// Record every stream version as seen (after a whole refresh).
            fn sync_stream_versions(&mut self) {
                let versions = self.native_exclusion.stream_versions();
                self.stream_seen = (0..arenas::StreamVersions::SLOTS)
                    .map(|slot| versions.load(slot))
                    .collect();
            }

            /// A block-table write changes the streams owning the old and the
            /// new entry.
            fn note_meta_streams_changed(&mut self, old: BlockMeta, new: BlockMeta) -> Result<()> {
                if old.state()? != BlockState::Free {
                    self.note_stream_changed(old.owner_thread);
                }
                if new.state()? != BlockState::Free && new.owner_thread != old.owner_thread {
                    self.note_stream_changed(new.owner_thread);
                }
                Ok(())
            }

            /// A metadata write or allocation failed part way: RAM may differ
            /// from durable state. Move the arenas' versions so other handles
            /// re-read them, and mark them unseen so this one does too.
            fn invalidate_arenas_after_failure(&mut self, blocks: core::ops::Range<usize>) {
                let table = self.arena_handle.clone();
                let first = table.arena_of(blocks.start);
                let last = table.arena_of(blocks.end.max(blocks.start + 1) - 1);
                for arena in first..=last {
                    let _ = table.bump(arena);
                    self.set_arena_seen(arena, u64::MAX);
                    self.full_arenas.remove(&arena);
                }
            }

            /// After a whole-image rebuild this handle's RAM is current for
            /// every arena.
            fn sync_arena_versions(&mut self) -> Result<()> {
                // Rebuilds see the current size: cut dirty-line tracking of
                // the block table per arena (see `ShardedDirtyLines`).
                self.native_exclusion.set_dirty_fine_limit(
                    reserved_metadata_blocks(self.num_blocks())? * BLOCK_SIZE,
                )?;
                // The header and block table hold no forward cell: their
                // reads and writes (every commit's) need no byte-access
                // exclusion, as in object-table builds.
                #[cfg(feature = "transaction-address-offset")]
                self.native_exclusion
                    .mapping_bytes()
                    .exempt_cell_free_prefix(
                        reserved_metadata_blocks(self.num_blocks())? * BLOCK_SIZE,
                    );
                let table = self.arena_handle.clone();
                for arena in 0..table.arena_count(self.num_blocks()) {
                    let version = table.version(arena)?;
                    self.set_arena_seen(arena, version);
                }
                Ok(())
            }

            /// With `run` held locked: re-read the durable entries of every arena
            /// another handle changed since this one last saw it.
            fn resync_arenas(&mut self, run: core::ops::Range<usize>) -> Result<()> {
                self.resync_arenas_checking(run, true)
            }

            /// `resync_arenas`; `deep` lets test builds cross-check unchanged
            /// arenas too (allocation does; whole-table maintenance does not,
            /// or every GC step would re-read the whole table).
            fn resync_arenas_checking(
                &mut self,
                run: core::ops::Range<usize>,
                deep: bool,
            ) -> Result<()> {
                let table = self.arena_handle.clone();
                let reserved = reserved_metadata_blocks(self.num_blocks())?;
                for arena in run {
                    let version = table.version(arena)?;
                    let current = self.arena_seen(arena) == version;
                    // Test builds re-read a current arena to check it, except
                    // in measurement runs.
                    #[cfg(test)]
                    let check = deep && image_refresh_counter::check_skips();
                    #[cfg(not(test))]
                    let check = false && deep;
                    if current && !check {
                        continue;
                    }
                    for block in table.arena_blocks(arena, self.num_blocks()) {
                        let durable =
                            self.current_block_meta(u32::try_from(block)?)?;
                        let used = block < reserved || durable.is_active_or_sealed()?;
                        if current {
                            // Test builds: an unchanged version must mean an
                            // exact RAM copy of the durable entries. A handle
                            // may still hold a block it reserved, or retired
                            // without an acknowledged fence, but must never
                            // believe a live block free.
                            ensure!(
                                self.block_metas[block] == durable
                                    && (self.block_entries[block].used != 0 || !used),
                                "arena {arena} RAM differs from durable block {block} at an \
                                 unchanged version: RAM {:?} used {}, durable {durable:?}",
                                self.block_metas[block],
                                self.block_entries[block].used
                            );
                            continue;
                        }
                        self.block_metas[block] = durable;
                        self.block_entries[block] = if used {
                            BlockEntry {
                                used: 1,
                                list_num: ListKind::Used as i16,
                                ..BlockEntry::default()
                            }
                        } else {
                            BlockEntry::default()
                        };
                    }
                    self.set_arena_seen(arena, version);
                }
                Ok(())
            }

            /// Retire an undo or redo image chunk and leave the allocator state
            /// a rebuild would derive: no stream state for a stream with no
            /// live block left, and default entries for the freed blocks.
            /// Otherwise the next refresh rebuilds.
            pub(crate) fn retire_image_chunk_generation_consistently(
                &mut self,
                chunk_start_block: u32,
                expected_generation: u32,
            ) -> Result<bool> {
                let cached = *self
                    .block_metas
                    .get(chunk_start_block as usize)
                    .context("retired image chunk outside region")?;
                let _arenas = self.lock_blocks(
                    chunk_start_block as usize,
                    (cached.chunk_blocks as usize).max(1),
                )?;
                let meta = self.block_metas[chunk_start_block as usize];
                let was_live = meta.is_active_or_sealed()?;
                let retired = <Self as PersistentGcRegion>::retire_linear_undo_chunk_generation(
                    self,
                    chunk_start_block,
                    expected_generation,
                )?;
                if !(retired && was_live) {
                    return Ok(retired);
                }
                let start = meta.chunk_start as usize;
                let end = start + meta.chunk_blocks as usize;
                for entry in &mut self.block_entries[start..end] {
                    *entry = BlockEntry::default();
                }
                // The common case is a stream whose only chunk was this one:
                // its first chunk (sequence 0), still its tail. A rebuild then
                // derives no state for it. Anything else rebuilds next refresh.
                let only_chunk = self.streams.get(&meta.owner_thread).is_some_and(|state| {
                    state.current_data_chunk_start == Some(chunk_start_block)
                        && state.next_data_chunk_seq == 1
                        && state.current_log_block_start.is_none()
                });
                self.note_stream_touched(meta.owner_thread);
                if only_chunk {
                    self.streams.remove(&meta.owner_thread);
                } else {
                    // Rebuild before this handle next uses the stream.
                    self.image_stamp = None;
                    if let Some(seen) = self
                        .stream_seen
                        .get_mut(arenas::StreamVersions::slot(meta.owner_thread))
                    {
                        *seen = u64::MAX;
                    }
                }
                Ok(true)
            }

            /// Whether any undo or redo image chunk is live. Right after
            /// reopen every one is a leftover of an interrupted or failed
            /// retirement.
            pub(crate) fn has_live_image_chunks(&self) -> bool {
                self.block_metas.iter().any(|meta| {
                    meta.is_active_or_sealed().unwrap_or(true)
                        && matches!(meta.kind(), Ok(BlockKind::LinearUndo | BlockKind::RedoLog))
                })
            }

            /// Retire the log block of a committed
            /// transaction whose log holds only images whose chunks are
            /// already retired. Returns false, changing nothing, unless the
            /// block is exactly that: the stream's only log block, every
            /// entry an undo or redo image, the last carrying the commit bit,
            /// and no entry's data chunk still live at its logged generation.
            /// The caller guarantees no uncommitted undo image remains in the
            /// region (whose rollback these committed versions would
            /// otherwise suppress) and keeps a later stream's block durable,
            /// so reopen never issues this stream name again.
            pub(crate) fn retire_committed_image_log_block(
                &mut self,
                block: u32,
                stream: u32,
            ) -> Result<bool> {
                if block as usize >= self.block_metas.len() {
                    return Ok(false);
                }
                self.refresh_if_stream_changed(stream)?;
                let _arenas = self.lock_blocks(block as usize, 1)?;
                let meta = self.block_metas[block as usize];
                if !meta.is_active_or_sealed()?
                    || meta.kind()? != BlockKind::Log
                    || meta.owner_thread != stream
                    || meta.chunk_start != block
                    || meta.chunk_blocks != 1
                {
                    return Ok(false);
                }
                let header = self.log_block_header(block)?;
                if header.magic != LOG_BLOCK_MAGIC
                    || header.stream_id != stream
                    || header.block_seq != 0
                    || header.next_block != NO_NEXT_BLOCK
                {
                    return Ok(false);
                }
                let entries = self.view().log_block_entries(block)?;
                let Some(last) = entries.last() else {
                    return Ok(false);
                };
                if last.tx_meta & 1 == 0 {
                    return Ok(false);
                }
                for entry in &entries {
                    if !entry.validate_crc32()
                        || !matches!(
                            entry.role()?,
                            TxLogEntryRole::TMemoryUndo | TxLogEntryRole::RedoImage
                        )
                    {
                        return Ok(false);
                    }
                    let Some(data) = self.block_metas.get(entry.data_block as usize) else {
                        return Ok(false);
                    };
                    if data.is_active_or_sealed()?
                        && data.generation == entry.data_block_generation()
                    {
                        return Ok(false);
                    }
                }
                #[cfg(test)]
                crate::runtime::transaction::cost_probe::event("retire.image_log_block");
                self.retire_chunk_for_gc(block, BlockKind::Log)?;
                self.gc_fence()?;
                self.block_entries[block as usize] = BlockEntry::default();
                // A rebuild derives no state for a stream with no live block.
                self.note_stream_touched(stream);
                if self.streams.get(&stream).is_some_and(|state| {
                    state.current_log_block_start == Some(block)
                        && state.next_log_block_seq == 1
                        && state.current_data_chunk_start.is_none()
                }) {
                    self.streams.remove(&stream);
                } else {
                    self.image_stamp = None;
                }
                Ok(true)
            }

            /// Run an operation that keeps this handle's allocator state equal
            /// to what a rebuild of the image it leaves would produce. Its
            /// stores do not force the next refresh to rebuild.
            /// `streams`: streams whose allocator state `op` may change.
            pub(crate) fn trusted_image_op<T>(
                &mut self,
                streams: &[u32],
                op: impl FnOnce(&mut Self) -> Result<T>,
            ) -> Result<T> {
                let before = self.own_store_count();
                let stamped = self.image_stamp;
                self.touched_blocks.clear();
                self.touched_streams.clear();
                self.touched_streams.extend_from_slice(streams);
                self.journal_recording = true;
                let result = op(self);
                self.journal_recording = false;
                let stores = self.own_store_count() - before;
                match (&result, stamped == self.image_stamp) {
                    (Ok(_), true) => {
                        self.trusted_stores += stores;
                    }
                    // A rebuild inside `op` restamped; stores before it are
                    // already in the new stamp, later ones are not trusted.
                    (Ok(_), false) => {}
                    (Err(_), _) => self.image_stamp = None,
                }
                if result.is_ok() && stores > 0 {
                    // Other handles replay this instead of rebuilding.
                    self.touched_blocks.sort_unstable();
                    self.touched_blocks.dedup();
                    self.touched_streams.sort_unstable();
                    self.touched_streams.dedup();
                    match self.native_exclusion.journal() {
                        Ok(mut journal) => {
                            let mut entry = journal.recycled();
                            entry.writer = self.journal_writer;
                            entry.stores = stores;
                            entry.blocks.extend(self.touched_blocks.iter().map(|&block| {
                                (block, self.block_entries[block], self.block_metas[block])
                            }));
                            entry.streams.extend(
                                self.touched_streams
                                    .iter()
                                    .map(|&stream| (stream, self.streams.get(&stream).copied())),
                            );
                            journal.push(entry);
                            // Own entries need no replay here.
                            if self.journal_next + 1 == journal.next() {
                                self.journal_next = journal.next();
                            }
                        }
                        Err(_) => self.image_stamp = None,
                    }
                }
                result
            }
        }
    };
}
image_refresh_methods!(DaxPmemBlockRegion);
image_refresh_methods!(FileBackedMemoryBlockRegion);

macro_rules! release_arena_affinity_on_drop {
    ($ty:ty) => {
        impl Drop for $ty {
            fn drop(&mut self) {
                let table = self.arena_handle.clone();
                for &arena in &self.affine_arenas {
                    table.release_affinity(arena, self.journal_writer);
                }
            }
        }
    };
}
release_arena_affinity_on_drop!(DaxPmemBlockRegion);
release_arena_affinity_on_drop!(FileBackedMemoryBlockRegion);

// The methods `DaxPmemBlockRegion` and `FileBackedMemoryBlockRegion` share: the same text in
// both impls, moved here unchanged apart from rustfmt re-wrapping.
macro_rules! native_region_shared_methods {
    ($ty:ty) => {
        impl $ty {
            pub(crate) fn last_log_entry(
                &self,
                stream: StreamCursor,
            ) -> Result<Option<TxLogEntry>> {
                let block = self
                    .streams
                    .get(&stream.stream_id)
                    .and_then(|state| state.current_log_block_start);
                self.view().last_stream_log_entry(stream.stream_id, block)
            }

            pub(crate) fn view(&self) -> BlockRegionBackendView<'_> {
                BlockRegionBackendView::new(self)
            }

            pub(crate) fn block_size(&self) -> usize {
                BLOCK_SIZE
            }

            pub(crate) fn num_blocks(&self) -> usize {
                self.block_entries.len()
            }

            pub(crate) fn line_count(&self) -> usize {
                self.line_marks.len()
            }

            fn alloc_chunk_for_kind(
                &mut self,
                block_count: usize,
                kind: BlockKind,
                owner_thread: u32,
            ) -> Result<RegionChunk> {
                self.alloc_chunk_for_kind_with_initializer(
                    block_count,
                    kind,
                    owner_thread,
                    |_, _| Ok(()),
                )
            }

            pub(crate) fn refresh_from_image(&mut self) -> Result<()> {
                let _mutation = self.native_mutation_guard()?;
                self.refresh_from_image_unless_current()
            }

            pub(crate) fn stream_cursor(&mut self, stream_id: u32) -> StreamCursor {
                self.streams.entry(stream_id).or_default();
                StreamCursor { stream_id }
            }

            #[cfg(test)]
            pub(crate) fn append_data_record_requires_allocation(
                &self,
                stream: StreamCursor,
                bytes: &[u8],
            ) -> Result<bool> {
                self.policy_check_data_kind(stream.stream_id, block_kind_for_data_record(bytes)?)?;
                if self.policy_requires_refresh(stream.stream_id)? {
                    return Ok(true);
                }
                let kind = block_kind_for_data_record(bytes)?;
                let state = self.streams.get(&stream.stream_id).with_context(|| {
                    format!("transactional stream {} is not allocated", stream.stream_id)
                })?;
                let Some(start_block) = state.current_data_chunk_start else {
                    return Ok(true);
                };
                let header = self.data_chunk_header(start_block)?;
                if !data_chunk_is_current_stream_tail(
                    state,
                    stream.stream_id,
                    start_block,
                    kind,
                    self.block_meta(start_block)?,
                    self.current_block_meta(start_block)?,
                    header,
                )? {
                    return Ok(true);
                }
                Ok(self.chunk_remaining_capacity(header)? < bytes.len())
            }

            pub(crate) fn append_log_entry_requires_allocation(
                &self,
                stream: StreamCursor,
            ) -> Result<bool> {
                self.policy_check_log_role(stream.stream_id)?;
                if self.policy_requires_refresh(stream.stream_id)? {
                    return Ok(true);
                }
                let state = self.streams.get(&stream.stream_id).with_context(|| {
                    format!("transactional stream {} is not allocated", stream.stream_id)
                })?;
                let Some(start_block) = state.current_log_block_start else {
                    return Ok(true);
                };
                let header = self.log_block_header(start_block)?;
                if !log_block_is_current_stream_tail(
                    state,
                    stream.stream_id,
                    start_block,
                    self.block_meta(start_block)?,
                    self.current_block_meta(start_block)?,
                    header,
                )? {
                    return Ok(true);
                }
                Ok(usize::try_from(header.entry_count)
                    .context("transactional log entry count overflow")?
                    >= self.log_entry_capacity())
            }

            /// Capture the actual LP allocation before releasing the append guard.
            pub(crate) fn append_log_entry_with_receipt(
                &mut self,
                stream: StreamCursor,
                entry: TxLogEntry,
            ) -> Result<NativeLogAppendReceipt> {
                let block = self.append_log_entry(stream, entry)?;
                NativeLogAppendReceipt::capture(&self.view(), stream.stream_id, block, entry)
            }

            pub(crate) fn alloc_log_block(
                &mut self,
                stream_id: u32,
                block_seq: u32,
            ) -> Result<u32> {
                #[cfg(test)]
                crate::runtime::transaction::cost_probe::event("alloc.log_block");
                let _mutation = self.native_mutation_guard()?;
                self.policy_before_allocation(stream_id, block_seq, true)?;
                let header = LogBlockHeader {
                    magic: LOG_BLOCK_MAGIC,
                    stream_id,
                    block_seq,
                    next_block: NO_NEXT_BLOCK,
                    entry_count: 0,
                };
                let chunk = self.alloc_chunk_for_kind_with_initializer(
                    1,
                    BlockKind::Log,
                    stream_id,
                    |region, start_block| {
                        region.write_log_block_header(start_block, header)?;
                        region.flush(
                            region.block_offset(start_block)?,
                            size_of::<LogBlockHeader>(),
                        )?;
                        region.fence()
                    },
                )?;
                u32::try_from(chunk.start_block())
                    .context("transactional log block start block overflow")
            }

            fn alloc_data_chunk_for_kind(
                &mut self,
                stream_id: u32,
                chunk_seq: u32,
                kind: BlockKind,
                total_bytes: usize,
            ) -> Result<u32> {
                #[cfg(test)]
                crate::runtime::transaction::cost_probe::event("alloc.data_chunk");
                let class = if total_bytes <= SMALL_DATA_LIMIT {
                    DataChunkClass::Small
                } else if total_bytes <= self.block_payload_capacity() {
                    DataChunkClass::Medium
                } else {
                    DataChunkClass::Large
                };
                self.alloc_data_chunk_for_class(stream_id, chunk_seq, class, kind, total_bytes)
            }

            fn alloc_data_chunk_for_class(
                &mut self,
                stream_id: u32,
                chunk_seq: u32,
                class: DataChunkClass,
                kind: BlockKind,
                total_bytes: usize,
            ) -> Result<u32> {
                let _mutation = self.native_mutation_guard()?;
                self.policy_check_data_kind(stream_id, kind)?;
                self.policy_before_allocation(stream_id, chunk_seq, false)?;
                let chunk_blocks = match class {
                    DataChunkClass::Small | DataChunkClass::Medium => 1,
                    DataChunkClass::Large => self.required_data_chunk_blocks(total_bytes)?,
                };
                let header = DataChunkHeader {
                    magic: DATA_CHUNK_MAGIC,
                    stream_id,
                    chunk_seq,
                    next_chunk: NO_NEXT_BLOCK,
                    chunk_blocks: u32::try_from(chunk_blocks)
                        .context("transactional data chunk block count overflow")?,
                    tail_block_delta: 0,
                    tail_in_block: u32::try_from(size_of::<DataChunkHeader>())
                        .context("transactional data chunk header size overflow")?,
                };
                let chunk = self.alloc_chunk_for_kind_with_initializer(
                    chunk_blocks,
                    kind,
                    stream_id,
                    |region, start_block| {
                        region.write_data_chunk_header(start_block, header)?;
                        region.flush(
                            region.block_offset(start_block)?,
                            size_of::<DataChunkHeader>(),
                        )?;
                        region.fence()
                    },
                )?;
                u32::try_from(chunk.start_block())
                    .context("transactional data chunk start block overflow")
            }

            fn block_payload_capacity(&self) -> usize {
                BLOCK_SIZE - size_of::<DataChunkHeader>()
            }

            fn required_data_chunk_blocks(&self, total_bytes: usize) -> Result<usize> {
                let first_block_capacity = self.block_payload_capacity();
                if total_bytes <= first_block_capacity {
                    return Ok(1);
                }
                let extra_bytes = total_bytes - first_block_capacity;
                1usize
                    .checked_add(extra_bytes.div_ceil(BLOCK_SIZE))
                    .context("transactional data chunk block count overflow")
            }

            fn chunk_tail_offset(&self, header: DataChunkHeader) -> Result<usize> {
                let block_delta = usize::try_from(header.tail_block_delta)
                    .context("transactional data chunk tail block delta conversion overflow")?;
                let in_block = usize::try_from(header.tail_in_block)
                    .context("transactional data chunk tail offset conversion overflow")?;
                block_delta
                    .checked_mul(BLOCK_SIZE)
                    .and_then(|offset| offset.checked_add(in_block))
                    .context("transactional data chunk tail overflow")
            }

            fn chunk_capacity_bytes(&self, header: DataChunkHeader) -> Result<usize> {
                usize::try_from(header.chunk_blocks)
                    .context("transactional data chunk block count conversion overflow")?
                    .checked_mul(BLOCK_SIZE)
                    .context("transactional data chunk capacity overflow")
            }

            fn chunk_remaining_capacity(&self, header: DataChunkHeader) -> Result<usize> {
                let capacity = self.chunk_capacity_bytes(header)?;
                let tail = self.chunk_tail_offset(header)?;
                ensure!(
                    tail <= capacity,
                    "transactional data chunk tail exceeds chunk capacity"
                );
                Ok(capacity - tail)
            }

            fn log_entry_capacity(&self) -> usize {
                (BLOCK_SIZE - size_of::<LogBlockHeader>()) / size_of::<TxLogEntry>()
            }

            pub(crate) fn flush_data_chunk(&self, chunk_start_block: u32) -> Result<()> {
                let header = self.data_chunk_header(chunk_start_block)?;
                let chunk_blocks = usize::try_from(header.chunk_blocks)
                    .context("transactional data chunk block count overflow")?;
                let flush_len = chunk_blocks
                    .checked_mul(BLOCK_SIZE)
                    .context("transactional data chunk flush length overflow")?;
                self.flush(self.block_offset(chunk_start_block)?, flush_len)
            }

            pub(crate) fn flush_log_block(&self, log_block: u32) -> Result<()> {
                self.flush(self.block_offset(log_block)?, BLOCK_SIZE)
            }

            pub(crate) fn log_block_header(&self, start_block: u32) -> Result<LogBlockHeader> {
                LogBlockHeader::from_bytes(
                    self.read_header_bytes(start_block, size_of::<LogBlockHeader>())?,
                )
            }

            pub(crate) fn data_chunk_header(&self, start_block: u32) -> Result<DataChunkHeader> {
                DataChunkHeader::from_bytes(
                    self.read_header_bytes(start_block, size_of::<DataChunkHeader>())?,
                )
            }

            pub(crate) fn retire_whole_dead_object_chunks(
                &mut self,
                reachable: &[PersistentRecoveredRecordLocation],
                unreachable: &[PersistentRecoveredRecordLocation],
            ) -> Result<Vec<u32>> {
                <Self as PersistentGcRegion>::retire_whole_dead_object_chunks(
                    self,
                    reachable,
                    unreachable,
                )
            }

            fn read_header_bytes(&self, start_block: u32, len: usize) -> Result<Vec<u8>> {
                self.read(self.block_offset(start_block)?, len)
            }

            fn block_magic(&self, start_block: u32) -> Result<u32> {
                Ok(u32::from_le_bytes(
                    self.read_array(self.block_offset(start_block)?)?,
                ))
            }

            pub(crate) fn block_generation(&self, block: u32) -> Result<u32> {
                Ok(self.block_meta(block)?.generation)
            }

            pub(crate) fn object_data_chunk_start_for_block(
                &self,
                block: u32,
            ) -> Result<Option<u32>> {
                let meta = self.block_meta(block)?;
                if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::ObjectData {
                    return Ok(None);
                }
                Ok(Some(meta.chunk_start))
            }

            fn current_block_meta(&self, block: u32) -> Result<BlockMeta> {
                let block = usize::try_from(block).context("transactional block index overflow")?;
                BlockMeta::from_bytes(
                    self.read_array::<{ BlockMeta::BYTE_LEN }>(self.block_meta_offset(block)?)?,
                )
            }

            fn reset_recovered_state(&mut self) {
                for entry in &mut self.block_entries {
                    *entry = BlockEntry::default();
                }
                self.streams.clear();
            }

            fn block_table_offset(&self) -> usize {
                BLOCK_TABLE_START_BLOCK as usize * BLOCK_SIZE
            }

            fn write_type_layout_metadata_block(&mut self, bytes: &[u8]) -> Result<()> {
                let offset =
                    self.block_offset(type_layout_metadata_start_block(self.num_blocks())?)?;
                self.write(offset, bytes)
            }
        }
    };
}
native_region_shared_methods!(DaxPmemBlockRegion);
native_region_shared_methods!(FileBackedMemoryBlockRegion);

// The `BlockRegionBackend` members both native regions share: the same text in both impls,
// moved here unchanged apart from rustfmt re-wrapping.
macro_rules! native_backend_shared_members {
    () => {
        fn block_size(&self) -> usize {
            self.block_size()
        }

        fn num_blocks(&self) -> usize {
            self.num_blocks()
        }

        fn bytes_len(&self) -> usize {
            self.bytes_len()
        }

        fn line_mark_count(&self) -> usize {
            self.line_count()
        }

        fn block_meta(&self, block: u32) -> Result<BlockMeta> {
            self.block_meta(block)
        }

        fn with_mapped_slice(
            &self,
            offset: usize,
            len: usize,
            f: &mut dyn FnMut(&[u8]) -> Result<()>,
        ) -> Result<()> {
            self.mapping.with_mapped_slice(offset, len, f)
        }

        fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
            self.read(offset, len)
        }

        fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
            self.write(offset, bytes)
        }
    };
}

// The whole `PersistentGcRegion` impl, identical for both native regions.
macro_rules! native_persistent_gc_region {
    ($ty:ty) => {
        impl PersistentGcRegion for $ty {
            fn gc_current_log_block(&self, stream: u32) -> Option<u32> {
                self.streams
                    .get(&stream)
                    .and_then(|state| state.current_log_block_start)
            }
            fn gc_current_data_chunk(&self, stream: u32) -> Option<u32> {
                self.streams
                    .get(&stream)
                    .and_then(|state| state.current_data_chunk_start)
            }
            fn gc_view(&self) -> BlockRegionBackendView<'_> {
                self.view()
            }

            fn gc_num_blocks(&self) -> usize {
                self.num_blocks()
            }

            /// Decodes the mapped block-table entry (`current_block_meta`), not the
            /// RAM copy.
            fn gc_block_meta(&self, block: u32) -> Result<BlockMeta> {
                self.current_block_meta(block)
            }

            /// Always `Some`: the mapping's native mutation guard.
            fn gc_mutation_guard(&self) -> Result<Option<append_policy::NativeMutationGuard>> {
                Ok(Some(self.native_mutation_guard()?))
            }
            fn gc_mark_block_large_free(&mut self, block: usize) -> Result<()> {
                let _mutation = self.native_mutation_guard()?;
                self.block_entries[block] = BlockEntry::default();
                self.block_entries[block].list_num = ListKind::LargeFree as i16;
                Ok(())
            }

            fn gc_write_block_meta(&mut self, block: usize, meta: BlockMeta) -> Result<()> {
                self.write_block_meta(block, meta)
            }

            fn gc_flush_block_meta_range(&self, start: usize, count: usize) -> Result<()> {
                self.flush_block_meta_range(start, count)
            }

            fn gc_fence(&self) -> Result<()> {
                self.fence()
            }
        }
    };
}
native_persistent_gc_region!(DaxPmemBlockRegion);
native_persistent_gc_region!(FileBackedMemoryBlockRegion);

impl FileBackedMappingInner {
    #[track_caller]
    fn memory_read(&self) -> impl core::ops::Deref<Target = SendSyncPtr<[u8]>> + '_ {
        let _timed = wait_timer::Timed::new(wait_timer::site(
            "w_map_read",
            core::panic::Location::caller(),
        ));
        self.memory.read()
    }
    fn memory_write(&self) -> impl core::ops::DerefMut<Target = SendSyncPtr<[u8]>> + '_ {
        let _timed = wait_timer::Timed::new("w_map_write");
        self.memory.write()
    }
}

#[derive(Debug)]
struct FileBackedMappingInner {
    native_exclusion: Arc<append_policy::NativeExclusion>,
    /// This mapping's own reference to `native_exclusion` for fast mutation
    /// guards (see `NativeHandleRef`).
    native_handle: Arc<append_policy::NativeHandleRef>,
    #[cfg(test)]
    measurement: io_measurement::Mapping,
    file: File,
    path: PathBuf,
    unlink_on_drop: AtomicBool,
    fixed_window: Option<MappedAddressWindow>,
    mapping_policy: FileMappingPolicy,
    memory: RwLock<SendSyncPtr<[u8]>>,
    // Cold acquisitions share an independent mapping generation. Warm payload
    // decoding borrows its pin without taking either of these mapping locks.
    immutable_read: std::sync::Mutex<Option<Arc<immutable_read::ReadOnlyMapping>>>,
}

impl FileBackedMapping {
    fn native_mutation_guard(&self) -> Result<append_policy::NativeMutationGuard> {
        // Borrowed under this mapping's own mutex: cloning the runtime-wide
        // owner Arc per guard bounced its count between every worker.
        let requested = self
            .requested_owner
            .lock()
            .map_err(|_| crate::format_err!("mapping owner context poisoned"))?;
        let grant = self
            .preparation_writer
            .lock()
            .map_err(|_| crate::format_err!("preparation writer context poisoned"))?
            .as_ref()
            .and_then(std::sync::Weak::upgrade);
        if let Some(grant) = grant {
            self.inner
                .native_exclusion
                .begin_preparation_mutation(&requested, &grant)
        } else {
            self.inner
                .native_exclusion
                .begin_mutation_with_handle(&self.inner.native_handle, &requested)
        }
    }
    fn preparation_live_guard(
        &self,
    ) -> Result<Option<append_policy::capture::PreparationLiveGuard>> {
        let grant = self
            .preparation_writer
            .lock()
            .map_err(|_| crate::format_err!("preparation writer context poisoned"))?
            .as_ref()
            .and_then(std::sync::Weak::upgrade);
        match grant {
            Some(grant) => {
                let _mutation = self.native_mutation_guard()?;
                grant.retain_live()?;
                Ok(Some(append_policy::capture::PreparationLiveGuard(grant)))
            }
            None => Ok(None),
        }
    }
    pub(crate) fn backing_lifetime_pin(&self) -> Result<Arc<StorageBackingPin>> {
        let key = self.storage_coordination_key()?;
        let pin = Arc::new(StorageBackingPin {
            file: self
                .inner
                .file
                .try_clone()
                .context("failed to duplicate storage backing descriptor")?,
            path: self.inner.path.clone(),
            key,
        });
        pin.validate_key()?;
        Ok(pin)
    }
    /// Whether this mapping is bound to exactly `owner`.
    pub(crate) fn is_bound_to(&self, owner: &Arc<StorageExecutionOwner>) -> Result<bool> {
        Ok(self
            .requested_owner
            .lock()
            .map_err(|_| crate::format_err!("mapping owner context poisoned"))?
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, owner)))
    }
    #[cfg(test)]
    pub(crate) fn requested_execution_owner(&self) -> Result<Option<Arc<StorageExecutionOwner>>> {
        Ok(self
            .requested_owner
            .lock()
            .map_err(|_| crate::format_err!("mapping owner context poisoned"))?
            .clone())
    }
    pub(crate) fn bind_execution_owner(
        &self,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<()> {
        // Rebinding the bound owner changes nothing: its check passed when it
        // was bound, and a live owner keeps its backings.
        {
            let context = self
                .requested_owner
                .lock()
                .map_err(|_| crate::format_err!("mapping owner context poisoned"))?;
            if let (Some(current), Some(requested)) = (context.as_ref(), requested.as_ref()) {
                if Arc::ptr_eq(current, requested) {
                    return Ok(());
                }
            }
        }
        check_storage_execution_owner(&self.storage_coordination_key()?, requested.as_ref())?;
        let previous = {
            let mut context = self
                .requested_owner
                .lock()
                .map_err(|_| crate::format_err!("mapping owner context poisoned"))?;
            std::mem::replace(&mut *context, requested)
        };
        // Releasing the last owner can close its backing FDs.
        drop(previous);
        Ok(())
    }
    pub(crate) fn with_execution_owner(
        &self,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let clone = Self {
            inner: self.inner.clone(),
            requested_owner: std::sync::Mutex::new(None),
            own_stores: AtomicU64::new(0),
            preparation_writer: std::sync::Mutex::new(None),
        };
        clone.bind_execution_owner(requested)?;
        Ok(clone)
    }
    fn metadata_clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            requested_owner: std::sync::Mutex::new(None),
            own_stores: AtomicU64::new(0),
            preparation_writer: std::sync::Mutex::new(None),
        }
    }

    pub(crate) fn new(mode: FileBackedRegionMode, len: usize) -> Result<Self> {
        match mode {
            FileBackedRegionMode::Temp => Self::new_temp(len),
            FileBackedRegionMode::Path(path) => Self::new_path(path, len),
            FileBackedRegionMode::OpenExistingPath(path) => {
                Self::open_existing_path_with_len(path, len)
            }
        }
    }
    pub(crate) fn new_with_execution_owner(
        mode: FileBackedRegionMode,
        len: usize,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        match mode {
            FileBackedRegionMode::Temp => {
                #[cfg(unix)]
                {
                    new_temp_file_backed_mapping_with_execution_owner(len, requested)
                }
                #[cfg(not(unix))]
                {
                    let _ = (len, requested);
                    bail!("owned file mappings are unsupported on this target")
                }
            }
            FileBackedRegionMode::Path(path) => {
                Self::new_path_with_execution_owner(path, len, requested)
            }
            FileBackedRegionMode::OpenExistingPath(path) => {
                let mapping = Self::open_existing_path_with_execution_owner(path, requested)?;
                ensure!(
                    mapping.len() >= len,
                    "existing owned file mapping is smaller than requested capacity"
                );
                Ok(mapping)
            }
        }
    }
    pub(crate) fn open_existing_path_with_execution_owner(
        path: PathBuf,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let pin = if let Some(owner) = &requested {
            let pin = StorageBackingPin::open_existing(&path)?;
            owner.claim(vec![pin.clone()])?;
            Some(pin)
        } else {
            None
        };
        let mapping = Self::open_existing_path(path)?;
        if let Some(pin) = pin {
            ensure!(
                &mapping.storage_coordination_key()? == pin.key(),
                "owned backing changed while opening mapping"
            );
        }
        if requested.is_some() {
            mapping.with_execution_owner(requested)
        } else {
            Ok(mapping)
        }
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn open_existing_path_in_window_with_execution_owner(
        path: PathBuf,
        window: MappedAddressWindow,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let pin = if let Some(owner) = &requested {
            let pin = StorageBackingPin::open_existing(&path)?;
            owner.claim(vec![pin.clone()])?;
            Some(pin)
        } else {
            None
        };
        let mapping = Self::open_existing_path_in_window(path, window)?;
        if let Some(pin) = pin {
            ensure!(
                &mapping.storage_coordination_key()? == pin.key(),
                "owned backing changed while opening mapping"
            );
        }
        if requested.is_some() {
            mapping.with_execution_owner(requested)
        } else {
            Ok(mapping)
        }
    }

    pub(crate) fn new_temp(len: usize) -> Result<Self> {
        new_temp_file_backed_mapping(len)
    }

    pub(crate) fn new_path_with_execution_owner(
        path: PathBuf,
        len: usize,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        #[cfg(unix)]
        {
            new_file_backed_mapping_with_execution_owner(path, len, false, requested)
        }
        #[cfg(not(unix))]
        {
            let _ = (path, len, requested);
            bail!("owned file mappings are unsupported on this target")
        }
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn new_path_in_window_with_execution_owner(
        path: PathBuf,
        len: usize,
        window: MappedAddressWindow,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        new_file_backed_mapping_in_window_with_execution_owner(path, len, false, window, requested)
    }
    pub(crate) fn new_path(path: PathBuf, len: usize) -> Result<Self> {
        Self::new_path_with_unlink(path, len, false)
    }

    #[cfg(test)]
    #[cfg(target_os = "linux")]
    pub(crate) fn new_path_in_window(
        path: PathBuf,
        len: usize,
        window: MappedAddressWindow,
    ) -> Result<Self> {
        Self::new_path_with_unlink_in_window(path, len, false, window)
    }

    pub(crate) fn open_existing_path(path: PathBuf) -> Result<Self> {
        open_existing_file_backed_mapping(path)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn open_existing_path_in_window(
        path: PathBuf,
        window: MappedAddressWindow,
    ) -> Result<Self> {
        open_existing_file_backed_mapping_in_window(path, window)
    }

    fn open_existing_path_with_len(path: PathBuf, len: usize) -> Result<Self> {
        let mapping = Self::open_existing_path(path)?;
        ensure!(
            mapping.len() >= len,
            "existing file-backed tmemory is smaller than requested capacity: expected at least {len} bytes, found {}",
            mapping.len()
        );
        Ok(mapping)
    }

    fn new_path_with_unlink(path: PathBuf, len: usize, unlink_on_drop: bool) -> Result<Self> {
        new_file_backed_mapping(path, len, unlink_on_drop)
    }

    #[cfg(test)]
    #[cfg(target_os = "linux")]
    fn new_path_with_unlink_in_window(
        path: PathBuf,
        len: usize,
        unlink_on_drop: bool,
        window: MappedAddressWindow,
    ) -> Result<Self> {
        new_file_backed_mapping_in_window(path, len, unlink_on_drop, window)
    }

    #[track_caller]
    pub(crate) fn len(&self) -> usize {
        self.inner.memory_read().len()
    }

    pub(crate) fn path(&self) -> &Path {
        &self.inner.path
    }

    pub(crate) fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        #[cfg(unix)]
        {
            // This live inner owns the same private File authenticated when
            // its native coordinator was constructed. The key is identity
            // only: geometry, incarnation, range and pin checks remain live.
            // Repeated Unix lookups no longer perform fstat or report its I/O
            // errors; initial authentication and pin validation stay fallible.
            Ok(self.inner.native_exclusion.file_coordination_key().clone())
        }
        #[cfg(not(unix))]
        {
            file_storage_coordination_key(&self.inner.file, &self.inner.path)
        }
    }

    fn set_unlink_on_drop(&self, unlink_on_drop: bool) {
        self.inner
            .unlink_on_drop
            .store(unlink_on_drop, AtomicOrdering::Relaxed);
    }

    /// Borrows mapped bytes under backing-byte read exclusion in offset mode
    /// (shared with other reads, never with a byte write or a cell access).
    /// Callbacks must finish before reentering mapped access to this backing;
    /// in particular, they cannot wait for a writer that needs this borrow.
    pub(crate) fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        #[cfg(test)]
        let measurement = io_measurement::attempt(
            &self.inner.measurement,
            io_measurement::Kind::Read,
            offset,
            len,
        );
        // Broad non-atomic scans must exclude atomic cell writers and byte
        // writers, including writers through independently opened aliases;
        // other reads may share. The local lock still pins this mapping
        // against remaps for the whole callback.
        #[cfg(feature = "transaction-address-offset")]
        let _bytes_timed = wait_timer::Timed::new("w_map_bytes_slice");
        #[cfg(feature = "transaction-address-offset")]
        let _bytes = self
            .inner
            .native_exclusion
            .mapping_bytes()
            .read(offset, len)?;
        #[cfg(feature = "transaction-address-offset")]
        drop(_bytes_timed);
        let memory = self.inner.memory_read();
        let end = offset
            .checked_add(len)
            .context("file-backed mapping read range overflow")?;
        ensure!(
            end <= memory.len(),
            "file-backed mapping read range out of bounds"
        );
        // SAFETY: bounds and the local remap lock protect the exact range;
        // backing-wide exclusion prevents atomic writes to any included cells.
        // Never construct a reference to the entire mapping prefix.
        let slice = unsafe {
            core::slice::from_raw_parts(memory.as_non_null().cast::<u8>().as_ptr().add(offset), len)
        };
        #[cfg(test)]
        measurement.success(0);
        f(slice)
    }

    /// `read` into a fixed-size array, without allocating.
    pub(crate) fn read_array<const N: usize>(&self, offset: usize) -> Result<[u8; N]> {
        let mut bytes = [0u8; N];
        self.with_mapped_slice(offset, N, &mut |slice| {
            bytes.copy_from_slice(slice);
            Ok(())
        })?;
        Ok(bytes)
    }

    pub(crate) fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(len);
        self.with_mapped_slice(offset, len, &mut |slice| {
            bytes.extend_from_slice(slice);
            Ok(())
        })?;
        Ok(bytes)
    }

    pub(crate) fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.write_bytes(offset, bytes)
    }
    fn write_bytes(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        #[cfg(test)]
        let measurement = io_measurement::attempt(
            &self.inner.measurement,
            io_measurement::Kind::Write,
            offset,
            bytes.len(),
        );
        #[cfg(feature = "transaction-address-offset")]
        let _bytes_timed = wait_timer::Timed::new("w_map_bytes_write");
        #[cfg(feature = "transaction-address-offset")]
        let _bytes = self
            .inner
            .native_exclusion
            .mapping_bytes()
            .exclusive(offset, bytes.len())?;
        #[cfg(feature = "transaction-address-offset")]
        drop(_bytes_timed);
        let memory = self.inner.memory_write();
        let end = offset
            .checked_add(bytes.len())
            .context("file-backed mapping write range overflow")?;
        ensure!(
            end <= memory.len(),
            "file-backed mapping write range out of bounds"
        );
        #[cfg(test)]
        mapping_io_fault::before(self, MappingIoFaultKind::Write)?;
        // SAFETY: bounds, exclusive backing access and the remap lock protect
        // only the destination bytes. Do not form a broad mutable prefix that
        // could overlap independently borrowed immutable payloads elsewhere.
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                memory.as_non_null().cast::<u8>().as_ptr().add(offset),
                bytes.len(),
            );
        }
        self.record_store(offset, bytes.len())?;
        #[cfg(test)]
        measurement.success(0);
        #[cfg(test)]
        mapping_io_fault::after(self, MappingIoFaultKind::Write)?;
        Ok(())
    }

    pub(crate) fn flush(&self, offset: usize, len: usize) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.flush_bytes(offset, len)
    }
    /// Count a completed store through this handle and on the backing.
    fn record_store(&self, offset: usize, len: usize) -> Result<()> {
        self.own_stores.fetch_add(1, AtomicOrdering::AcqRel);
        self.inner.native_exclusion.record_store(offset, len)
    }
    /// Count a completed rebuildable forward-cell store without marking its
    /// line dirty. No cell needs a write-back: every open of persistent
    /// storage rebuilds the cells from the durable chains
    /// (`DirectRecoveryStaging`), and a cell lies in an older record whose
    /// chunk no later flush covers, so a mark would stay in the set for good.
    fn record_rebuildable_store(&self) {
        self.own_stores.fetch_add(1, AtomicOrdering::AcqRel);
        self.inner.native_exclusion.count_store();
    }
    fn own_store_count(&self) -> u64 {
        self.own_stores.load(AtomicOrdering::Acquire)
    }
    fn image_store_stamp(&self, num_blocks: usize) -> ImageStoreStamp {
        ImageStoreStamp {
            backing: Arc::as_ptr(&self.inner) as usize,
            num_blocks,
            backing_stores: self.inner.native_exclusion.store_count(),
            own_stores: self.own_stores.load(AtomicOrdering::Acquire),
        }
    }
    /// Publish one naturally aligned persistence authority word. This is not a
    /// forward cell: zero and every other bit pattern are valid metadata gates.
    fn store_atomic_word(&mut self, offset: usize, bytes: [u8; 8]) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        #[cfg(feature = "transaction-address-offset")]
        let _bytes_timed = wait_timer::Timed::new("w_map_bytes_atomic");
        #[cfg(feature = "transaction-address-offset")]
        let _bytes = self
            .inner
            .native_exclusion
            .mapping_bytes()
            .exclusive(offset, 8)?;
        #[cfg(feature = "transaction-address-offset")]
        drop(_bytes_timed);
        let memory = self.inner.memory_write();
        ensure!(
            offset.checked_add(8).is_some_and(|end| end <= memory.len()),
            "atomic metadata word out of bounds"
        );
        let pointer =
            unsafe { memory.as_non_null().cast::<u8>().as_ptr().add(offset) }.cast::<u64>();
        ensure!(
            pointer as usize % core::mem::align_of::<AtomicU64>() == 0,
            "atomic metadata word is unaligned"
        );
        #[cfg(test)]
        let measurement = io_measurement::attempt(
            &self.inner.measurement,
            io_measurement::Kind::Write,
            offset,
            8,
        );
        #[cfg(test)]
        mapping_io_fault::before(self, MappingIoFaultKind::Write)?;
        // SAFETY: the mapping lock pins/excludes local byte access, backing
        // exclusion excludes broad alias access under the native storage
        // contract, and the word is aligned and in bounds. No byte slice aliases
        // this temporary AtomicU64 view. Native endian preserves encoded bytes.
        unsafe { AtomicU64::from_ptr(pointer) }
            .store(u64::from_ne_bytes(bytes), AtomicOrdering::Release);
        self.record_store(offset, 8)?;
        #[cfg(test)]
        measurement.success(0);
        #[cfg(test)]
        mapping_io_fault::after(self, MappingIoFaultKind::Write)?;
        Ok(())
    }
    fn flush_bytes(&self, offset: usize, len: usize) -> Result<()> {
        #[cfg(test)]
        let mut measurement = io_measurement::attempt(
            &self.inner.measurement,
            io_measurement::Kind::Flush,
            offset,
            len,
        );
        let memory = self.inner.memory_read();
        let end = offset
            .checked_add(len)
            .context("file-backed mapping flush range overflow")?;
        ensure!(
            end <= memory.len(),
            "file-backed mapping flush range out of bounds"
        );
        // msync already writes back only dirty pages, so the file-backed
        // flush keeps its whole range; the dirty lines are consumed so the set
        // stays bounded, and the persistence simulator persists only them (see
        // `dirty_lines`).
        let _dirty = self.inner.native_exclusion.take_dirty(offset, len)?;
        #[cfg(all(test, target_os = "linux"))]
        if let Some(result) = persistence_sim::flush(self, *memory, offset, len, &_dirty) {
            return result;
        }
        if len == 0 {
            #[cfg(test)]
            measurement.success(0);
            return Ok(());
        }
        #[cfg(test)]
        mapping_io_fault::before(self, MappingIoFaultKind::Flush)?;
        #[cfg(test)]
        let (_, argument_bytes) =
            file_backed_flush_range(memory.len(), offset, len, rustix::param::page_size())?;
        #[cfg(test)]
        let expanded =
            argument_bytes.div_ceil(rustix::param::page_size()) * rustix::param::page_size();
        #[cfg(test)]
        measurement.msync_attempt(argument_bytes, expanded);
        let result = flush_file_backed_mapping(*memory, offset, len);
        if result.is_err() {
            // Keep the lines dirty so a retried flush still writes them back.
            for range in &_dirty {
                self.inner
                    .native_exclusion
                    .mark_dirty(range.start, range.end - range.start)?;
            }
        }
        #[cfg(test)]
        if result.is_ok() {
            measurement.success(expanded);
            mapping_io_fault::after(self, MappingIoFaultKind::Flush)?;
        }
        result
    }

    pub(crate) fn fence_data(&self) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.fence_data_bytes()
    }
    fn fence_data_bytes(&self) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        if let Some(result) = persistence_sim::fence(self, persistence_sim::Event::FenceData) {
            return result;
        }
        #[cfg(test)]
        let measurement = io_measurement::attempt(
            &self.inner.measurement,
            io_measurement::Kind::FenceData,
            0,
            0,
        );
        #[cfg(test)]
        mapping_io_fault::before(self, MappingIoFaultKind::FenceData)?;
        let result = self
            .inner
            .file
            .sync_data()
            .context("failed to sync_data file-backed tmemory");
        #[cfg(test)]
        if result.is_ok() {
            measurement.success(0);
            mapping_io_fault::after(self, MappingIoFaultKind::FenceData)?;
        }
        result
    }

    pub(crate) fn fence_all(&self) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.fence_all_bytes()
    }
    fn fence_all_bytes(&self) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        if let Some(result) = persistence_sim::fence(self, persistence_sim::Event::FenceAll) {
            return result;
        }
        #[cfg(test)]
        let measurement = io_measurement::attempt(
            &self.inner.measurement,
            io_measurement::Kind::FenceAll,
            0,
            0,
        );
        #[cfg(test)]
        mapping_io_fault::before(self, MappingIoFaultKind::FenceAll)?;
        let result = self
            .inner
            .file
            .sync_all()
            .context("failed to sync_all file-backed tmemory");
        #[cfg(test)]
        if result.is_ok() {
            measurement.success(0);
            mapping_io_fault::after(self, MappingIoFaultKind::FenceAll)?;
        }
        result
    }

    pub(crate) fn remap_len(&mut self, new_len: usize) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        persistence_sim::resize(self, new_len)?;
        let _mutation = self.native_mutation_guard()?;
        // A length change invalidates every handle's allocator image.
        self.inner.native_exclusion.count_layout_change();
        #[cfg(unix)]
        {
            #[cfg(target_os = "linux")]
            if let Some(window) = self.inner.fixed_window {
                validate_mapped_address_window(window, new_len)?;
                let new_len_u64 =
                    u64::try_from(new_len).context("file-backed tmemory length overflow")?;
                let mut memory = self.inner.memory_write();
                let old_len = memory.len();
                ensure!(
                    new_len >= old_len,
                    "file-backed fixed mapping does not support shrinking: current length {old_len}, requested {new_len}",
                );
                self.inner.file.set_len(new_len_u64).with_context(|| {
                    format!(
                        "failed to resize file-backed tmemory file {}",
                        self.inner.path.display()
                    )
                })?;
                prezero_sync_dax_range(
                    &self.inner.file,
                    old_len,
                    new_len,
                    self.inner.mapping_policy,
                )?;
                let new_memory = match unsafe {
                    map_shared_file_in_window(
                        &self.inner.file,
                        new_len,
                        window,
                        self.inner.mapping_policy,
                    )
                } {
                    Ok(new_memory) => new_memory,
                    Err(error) => {
                        return restore_file_backed_len_after_mmap_error(
                            error,
                            old_len,
                            |old_len_u64| {
                                self.inner.file.set_len(old_len_u64).with_context(|| {
                                    format!(
                                        "failed to restore file-backed tmemory length for {}",
                                        self.inner.path.display()
                                    )
                                })
                            },
                        );
                    }
                };
                *memory = new_memory;
                drop(memory);
                return self.fence_all();
            }
            let old_len = self.inner.memory_read().len();
            self.inner
                .file
                .set_len(u64::try_from(new_len).context("file-backed tmemory length overflow")?)
                .with_context(|| {
                    format!(
                        "failed to resize file-backed tmemory file {}",
                        self.inner.path.display()
                    )
                })?;
            prezero_sync_dax_range(
                &self.inner.file,
                old_len,
                new_len,
                self.inner.mapping_policy,
            )?;
            let new_memory = match unsafe {
                map_shared_file(&self.inner.file, new_len, self.inner.mapping_policy)
            } {
                Ok(new_memory) => new_memory,
                Err(error) => {
                    return restore_file_backed_len_after_mmap_error(
                        error,
                        old_len,
                        |old_len_u64| {
                            self.inner.file.set_len(old_len_u64).with_context(|| {
                                format!(
                                    "failed to restore file-backed tmemory length for {}",
                                    self.inner.path.display()
                                )
                            })
                        },
                    );
                }
            };
            let old_memory = {
                let mut memory = self.inner.memory_write();
                core::mem::replace(&mut *memory, new_memory)
            };
            unsafe { unmap_shared_file(old_memory)? };
            self.fence_all()
        }
        #[cfg(not(unix))]
        {
            let _ = new_len;
            bail!("FileBackedMemory remap is unsupported on this target")
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    fn base_addr_for_test(&self) -> Option<usize> {
        let memory = self.inner.memory_read();
        if memory.len() == 0 {
            None
        } else {
            Some(memory.as_non_null().cast::<u8>().as_ptr().addr())
        }
    }
}

/// The persistence primitives of one durable byte mapping: the storage
/// medium under a durable block region.
///
/// Everything above it (the TRG5 block metadata protocol, log streams, the
/// commit point, GC retirement, recovery) is written against these
/// primitives: a write makes bytes visible, `flush` starts their write-back,
/// and `fence` makes every flushed byte durable and orders it before
/// anything written afterwards. The metadata protocol relies on that order
/// (for example `write_persistent_block_meta`: a body is staged and fenced
/// before its gate word is stored). Offsets are byte offsets into the mapping;
/// every method bounds-checks and fails on a range outside `len()`.
///
/// Implemented by `FileBackedMapping` (`msync`/`fdatasync`) and
/// `DaxPmemMapping` (a `FileBackedMapping` under a `MAP_SYNC` policy, with a
/// CLWB/SFENCE `PersistEngine`). There is no `Selected*` alias: the mapping
/// follows the run-time storage configuration (M04 4.4). The TRG5 metadata
/// helpers (`stage_block_meta_body`, `prepare_retired_reuse`,
/// `write_persistent_block_meta`) are generic over this trait; the native
/// regions (`FileBackedMemoryBlockRegion`, `DaxPmemBlockRegion`) otherwise
/// call their mapping's same-named methods directly. Contract table: M04 4.1.
///
/// # Implementing
///
/// Implement it for the mapping type (`FileBackedMapping`, `DaxPmemMapping`)
/// and build a region over it (component manual M04 4.7, case B; 4.11 for a
/// new medium on the DAX format). Route every mutating method through the
/// backing's native mutation guard, so storage execution ownership is
/// enforced, and record stores so `flush` can write back exactly the dirty
/// lines. A failed `flush` must leave its range dirty, so a retry still
/// writes it back. Media qualification (DAX attribute, topology, recovery
/// identity) is not part of this trait: it is the storage policy's
/// (`transaction/storage/`).
pub(crate) trait DurableMappedBytes: core::fmt::Debug {
    /// The mapped length in bytes: the bound every other member checks
    /// against. Changes only through `remap_len`; readers holding a
    /// `with_mapped_slice` borrow see it fixed.
    fn len(&self) -> usize;
    /// Copy `[offset, offset + len)` out of the mapping: the bytes as last
    /// written, durable or not. A pure read needs no execution ownership.
    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>>;
    /// Copy `bytes` into the mapping at `offset`. Visible to readers at once;
    /// not durable until a `flush` of the range and a later `fence`. Marks the
    /// touched lines dirty.
    fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()>;
    /// Store one naturally aligned 8-byte word at `offset` as a single atomic
    /// (`Release`) store, so a crash leaves the old or the new word, never a
    /// mix: the TRG5 block-metadata gate. An unaligned `offset` is an error.
    /// Not durable until flushed and fenced.
    fn store_atomic_word(&mut self, offset: usize, bytes: [u8; 8]) -> Result<()>;
    /// Start write-back of `[offset, offset + len)`: file-backed `msync` of
    /// the whole range, DAX CLWB of only the lines stored to since their last
    /// flush. Durable only after a later `fence` on the same thread. An
    /// implementation that skips clean lines must not rely on a write-back
    /// another thread has started and not fenced: `DaxPmemMapping` also
    /// writes back the lines another thread's flush took and has not fenced
    /// (`dirty_lines`), since its fence orders only the calling thread's
    /// write-backs. Both consume the range's dirty-line marks and put back
    /// the ones not written back when they fail, so a retry still writes
    /// them back: `FileBackedMapping` re-marks
    /// the dirty lines it took when `msync` fails; `DaxPmemMapping` re-marks the
    /// range whose write-back failed and every later one (on x86_64 CLWB
    /// itself cannot fail; elsewhere every PMEM flush fails).
    fn flush(&self, offset: usize, len: usize) -> Result<()>;
    /// Complete and order every earlier `flush` of the calling thread: after
    /// it returns, the bytes that thread flushed are durable under the
    /// medium's persistence model (file-backed `fdatasync`, DAX `SFENCE`).
    /// Call it on the thread that flushed. In the research pretend mode
    /// (`PersistenceMode::ResearchPretendDaxPmem`) both DAX `flush` and
    /// `fence` are no-ops.
    fn fence(&self) -> Result<()>;
    /// Grow the backing to `new_len` bytes and remap it, keeping the
    /// contents; the new range reads as zero. Shrinking a fixed window is
    /// refused. Invalidates every handle's cached allocator image; a DAX
    /// mapping that requires fsdax re-checks the file's DAX attribute.
    fn remap_len(&mut self, new_len: usize) -> Result<()>;
}

impl DurableMappedBytes for FileBackedMapping {
    fn len(&self) -> usize {
        FileBackedMapping::len(self)
    }

    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        FileBackedMapping::read(self, offset, len)
    }

    fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        FileBackedMapping::write(self, offset, bytes)
    }

    fn store_atomic_word(&mut self, offset: usize, bytes: [u8; 8]) -> Result<()> {
        FileBackedMapping::store_atomic_word(self, offset, bytes)
    }

    /// `msync(MS_SYNC)` of the page-aligned range under the mutation guard:
    /// durable on return. Consumes the range's dirty lines (to bound the set)
    /// but writes back the whole range; on failure re-marks them dirty.
    fn flush(&self, offset: usize, len: usize) -> Result<()> {
        FileBackedMapping::flush(self, offset, len)
    }

    /// `fdatasync` (`File::sync_data`) of the backing file under the mutation
    /// guard, not `sync_all`: file-size changes are synced by `remap_len`.
    fn fence(&self) -> Result<()> {
        FileBackedMapping::fence_data(self)
    }

    /// `set_len`, pre-zero of a `SyncDax` tail, a fresh mapping (in place for
    /// a fixed window, which refuses to shrink), then `sync_all`. Counts a
    /// layout change, so every handle's allocator image goes stale. An `mmap`
    /// failure restores the old file length.
    fn remap_len(&mut self, new_len: usize) -> Result<()> {
        FileBackedMapping::remap_len(self, new_len)
    }
}

impl FileBackedMapping {
    /// RW cell access, distinct from the read-only immutable payload alias.
    /// The caller has authenticated an exact live cell (or quiescent storage).
    /// Cell-class backing exclusion permits atomic accessors to overlap, while
    /// non-atomic byte reads and writes of the same stripe exclude them.
    fn with_atomic_forward_cell<R>(
        &self,
        offset: usize,
        access: impl FnOnce(&AtomicU64) -> R,
    ) -> Result<R> {
        let _bytes_timed = wait_timer::Timed::new("w_map_bytes_cell");
        let _bytes = self
            .inner
            .native_exclusion
            .mapping_bytes()
            .shared_cell(offset)?;
        drop(_bytes_timed);
        let memory = self.inner.memory_read();
        let end = offset
            .checked_add(size_of::<u64>())
            .context("rebuildable forward cell range overflow")?;
        ensure!(
            end <= memory.len(),
            "rebuildable forward cell range out of bounds"
        );
        // SAFETY: only compute a raw address inside the locked RW allocation;
        // no overlapping byte slice or whole-prefix reference is constructed.
        let pointer =
            unsafe { memory.as_non_null().cast::<u8>().as_ptr().add(offset) }.cast::<u64>();
        ensure!(
            pointer as usize % core::mem::align_of::<AtomicU64>() == 0,
            "rebuildable forward cell is not atomically aligned"
        );
        // SAFETY: this pointer is aligned, initialized and read/write-valid in
        // the actual writer allocation, which the remap guard keeps alive.
        // All overlapping accesses are atomic under shared backing exclusion,
        // or non-atomic under exclusive exclusion. The callback cannot return
        // a reference tied to this temporary AtomicU64 view.
        let cell = unsafe { AtomicU64::from_ptr(pointer) };
        Ok(access(cell))
    }

    fn compare_exchange_forward_cell_bytes(
        &self,
        offset: usize,
        expected: u64,
        replacement: u64,
    ) -> Result<bool> {
        let changed = self.with_atomic_forward_cell(offset, |cell| {
            cell.compare_exchange(
                expected.to_le(),
                replacement.to_le(),
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            )
            .is_ok()
        })?;
        if changed {
            self.record_rebuildable_store();
        }
        #[cfg(test)]
        if changed {
            io_measurement::attempt(
                &self.inner.measurement,
                io_measurement::Kind::Write,
                offset,
                8,
            )
            .success(0);
        }
        Ok(changed)
    }

    fn store_rebuildable_forward_cell_bytes(&self, offset: usize, value: u64) -> Result<()> {
        #[cfg(test)]
        let measurement = io_measurement::attempt(
            &self.inner.measurement,
            io_measurement::Kind::Write,
            offset,
            8,
        );
        // Every cell store is atomic and strictly aligned. Canonical live
        // append must use CAS rather than this initialization/repair primitive.
        self.with_atomic_forward_cell(offset, |cell| {
            cell.store(value.to_le(), AtomicOrdering::Release);
        })?;
        self.record_rebuildable_store();
        #[cfg(test)]
        measurement.success(0);
        Ok(())
    }
}

impl MappedRegionSource for FileBackedMapping {
    /// Pins a range of a separate read-only mapping of the same file (one
    /// generation per mapped length, cached in the inner and replaced when the
    /// length changes), so warm payload decodes take no mapping lock.
    /// `None` off Unix.
    fn pin_immutable_range(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<Option<ImmutableMappedRange>> {
        FileBackedMapping::pin_immutable_range(self, offset, len)
    }

    /// An `Acquire` atomic load of the aligned cell under the backing's
    /// `mapping_bytes` lock in read mode, instead of the default byte copy.
    fn load_rebuildable_forward_cell(&self, offset: usize) -> Result<u64> {
        let value = self.with_atomic_forward_cell(offset, |cell| {
            u64::from_le(cell.load(AtomicOrdering::Acquire))
        })?;
        #[cfg(test)]
        io_measurement::attempt(
            &self.inner.measurement,
            io_measurement::Kind::Read,
            offset,
            8,
        )
        .success(0);
        Ok(value)
    }

    /// Validates `owner` against this backing and takes a mutation guard for
    /// it (not this handle's requested owner), refuses a null or unchanged
    /// replacement, then CASes under `mapping_bytes` in read mode. A
    /// successful swap is recorded as a store (dirty line, store count).
    fn compare_exchange_rebuildable_forward_cell_with_owner(
        &self,
        offset: usize,
        expected: u64,
        replacement: u64,
        owner: &Arc<StorageExecutionOwner>,
    ) -> Result<bool> {
        owner.validate(&self.storage_coordination_key()?)?;
        let _mutation = self
            .inner
            .native_exclusion
            .begin_mutation(&Some(owner.clone()))?;
        ensure!(replacement != 0, "atomic forward cell replacement is null");
        ensure!(
            expected != replacement,
            "atomic forward cell replacement is unchanged"
        );
        self.compare_exchange_forward_cell_bytes(offset, expected, replacement)
    }

    /// As the CAS above, but admitted through `try_with_mutation` (the
    /// exclusion's state mutex): while a capture is installed it returns
    /// `false` instead of waiting. A zero, null or unchanged pair only
    /// bounds-checks the cell.
    fn try_replace_rebuildable_forward_cell_with_owner(
        &self,
        offset: usize,
        expected: u64,
        replacement: u64,
        owner: &Arc<StorageExecutionOwner>,
    ) -> Result<bool> {
        owner.validate(&self.storage_coordination_key()?)?;
        Ok(self
            .inner
            .native_exclusion
            .try_with_mutation(&Some(owner.clone()), || {
                if expected == 0 || replacement == 0 || expected == replacement {
                    // Validate bounds/alignment even for a no-op hint.
                    self.with_atomic_forward_cell(offset, |_| ())?;
                    return Ok(false);
                }
                self.compare_exchange_forward_cell_bytes(offset, expected, replacement)
            })?
            .unwrap_or(false))
    }

    /// A `Release` atomic store under this handle's own mutation guard; the
    /// store is recorded (dirty line, store count). Test-only caller.
    #[cfg(test)]
    fn store_rebuildable_forward_cell(&self, offset: usize, value: u64) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.store_rebuildable_forward_cell_bytes(offset, value)
    }

    /// As `store_rebuildable_forward_cell`, with the guard taken for the
    /// validated `owner` rather than this handle's (metadata clones have
    /// none).
    fn store_rebuildable_forward_cell_with_owner(
        &self,
        offset: usize,
        value: u64,
        owner: &Arc<StorageExecutionOwner>,
    ) -> Result<()> {
        owner.validate(&self.storage_coordination_key()?)?;
        // Metadata-only sources carry no requested owner. Retain the caller's
        // checked runtime capability under native exclusion; never infer an
        // owner from the registry or acquire append/preparation admission.
        let _mutation = self
            .inner
            .native_exclusion
            .begin_mutation(&Some(owner.clone()))?;
        self.store_rebuildable_forward_cell_bytes(offset, value)
    }

    /// The whole file's key and the unchanged offset: one backing, no
    /// translation. Bounds-checked against the mapped length.
    fn storage_coordination_key_for_range(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<Option<(StorageCoordinationKey, usize)>> {
        ensure!(
            offset.checked_add(len).is_some_and(|end| end <= self.len()),
            "mapped backing identity range out of bounds"
        );
        Ok(Some((
            FileBackedMapping::storage_coordination_key(self)?,
            offset,
        )))
    }
    fn backing_lifetime_pin(&self) -> Result<Arc<StorageBackingPin>> {
        FileBackedMapping::backing_lifetime_pin(self)
    }
    /// On Unix the key cached in the backing's `NativeExclusion` when it was
    /// authenticated, with no `fstat` per call; elsewhere a fresh lookup.
    fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        FileBackedMapping::storage_coordination_key(self)
    }
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        FileBackedMapping::with_mapped_slice(self, offset, len, f)
    }
}

/// A DAX persistent-memory mapping: a `FileBackedMapping` of an fsdax file
/// mapped `MAP_SHARED_VALIDATE | MAP_SYNC`, persisted by cache-line write-back
/// and a store fence instead of system calls. Implements `DurableMappedBytes`;
/// it is the mapping of every `DaxPmemBlockRegion`.
///
/// **Selected by:** the run-time storage choice. `TransactionStorageConfig::OptanePmem`
/// and `CxlPmem` open it through `new_qualified_pmem_path`/`open_qualified_pmem_path`,
/// which also run the medium's `PmemPolicy::validate_mapping` and take the
/// `PersistenceMode` from `PersistentStorageBackend::persistence_mode`
/// (`RequireDaxPmem`, `RequireCxlPmem`); those media exist only with the
/// `transaction-storage-optane`/`transaction-storage-cxl` features on Linux.
/// Internal DAX linear memory (`TMemoryBackend::DaxPmem`) opens it with
/// `RequireDaxPmem` for an fsdax path or region set, and with
/// `ResearchPretendDaxPmem` over an ordinary temp file for `ResearchTemp`.
///
/// **Compared with siblings:** the other `DurableMappedBytes` implementation
/// is `FileBackedMapping`, which it wraps: reads, writes, the atomic gate word,
/// locks and dirty-line recording are the same code. Only `flush`, `fence`
/// and media qualification differ. A flush writes back just the 64-byte lines
/// stored to since their last flush (CLWB), where the file-backed flush syncs
/// whole pages through the kernel; durability needs a following `fence`
/// (SFENCE) on the flushing thread, so its region does not report
/// `flush_is_synchronous`, and a flush also writes back the lines another
/// thread's flush took and has not fenced (`dirty_lines`). The cost:
/// it needs fsdax, `MAP_SYNC`, Linux and an x86_64 CPU with CLWB
/// (`PersistEngine::for_mode` refuses otherwise). Optane and CXL differ here
/// only in the mode tag and the policy checks; both flush with CLWB.
///
/// **State:** the wrapped mapping, the `PersistEngine` fixed at open time
/// (mode and flush kind) and whether the file must keep its DAX attribute.
/// A created fsdax file is fully synced (`sync_all`, parent directory) before
/// use and is kept on drop.
///
/// **Hot path:** a `write` is `FileBackedMapping::write` (see there). A persist
/// costs, per `flush`, the mutation guard, one `take_dirty_for_write_back` on
/// the backing's sharded dirty set (the dirty lines, kept in flight until this
/// thread fences, and the lines other threads hold in flight), then per range
/// a mapped borrow (the remap lock; under `transaction-address-offset` also
/// `mapping_bytes` in write mode) and one CLWB per 64-byte line, with no
/// system call; per `fence`, the mutation guard, one SFENCE and one store to
/// the thread's fence count. In `ResearchPretendDaxPmem` mode both are no-ops
/// apart from the guard, the dirty-set take and the fence count. This is the
/// persistence of the Zero path on the Optane benchmark storage (the
/// benchmark default).
///
/// Manual: M04 4.1 (Storage backend component; media qualification).
#[derive(Debug)]
pub(crate) struct DaxPmemMapping {
    /// The underlying file mapping: bytes, remap lock, native exclusion,
    /// execution owner. `SyncDax` policy except in research mode (`Shared`).
    /// Its `metadata_clone` is the DAX region's `mapped_region_source`.
    mapping: FileBackedMapping,
    /// CLWB/SFENCE (`RequireDaxPmem`, `RequireCxlPmem`) or no-op
    /// (`ResearchPretendDaxPmem`); fixed at open time.
    persist: PersistEngine,
    /// The file must carry the DAX inode attribute: true for every fsdax
    /// open, false in research mode. `remap_len` re-checks it after growth.
    require_fsdax: bool,
}

impl DaxPmemMapping {
    fn new_research_temp_with_execution_owner(
        len: usize,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let mapping = FileBackedMapping::new_with_execution_owner(
            FileBackedRegionMode::Temp,
            len,
            requested,
        )?;
        #[cfg(test)]
        mapping.inner.measurement.exclude_dax();
        Ok(Self {
            mapping,
            persist: PersistEngine::for_mode(PersistenceMode::ResearchPretendDaxPmem)?,
            require_fsdax: false,
        })
    }
    fn new_fsdax_path_with_execution_owner(
        path: PathBuf,
        len: usize,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        #[cfg(unix)]
        {
            let file = create_file_read_write_no_follow(&path)?;
            if let Err(error) = ensure_fsdax_file(&file, &path) {
                cleanup_created_file_path(&file, &path);
                return Err(error);
            }
            if let Some(owner) = &requested {
                owner.claim(vec![StorageBackingPin::from_file(&file, &path)?])?;
            }
            let mapping = finish_file_backed_mapping_with_execution_owner(
                file,
                path.clone(),
                len,
                true,
                requested,
                FileMappingPolicy::SyncDax,
            )?;
            #[cfg(test)]
            mapping.inner.measurement.exclude_dax();
            mapping.fence_all()?;
            sync_parent_dir(&path)?;
            let persist = PersistEngine::for_mode(PersistenceMode::RequireDaxPmem)?;
            mapping.set_unlink_on_drop(false);
            Ok(Self {
                mapping,
                persist,
                require_fsdax: true,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (path, len, requested);
            bail!("DAX PMEM fsdax mappings are unsupported on this target")
        }
    }
    #[cfg(target_os = "linux")]
    fn new_qualified_pmem_path(
        path: PathBuf,
        len: usize,
        owner: Arc<StorageExecutionOwner>,
        backend: crate::runtime::transaction::storage::PersistentStorageBackend,
    ) -> Result<Self> {
        let persist = PersistEngine::for_mode(backend.persistence_mode()?)?;
        let file = create_file_read_write_no_follow(&path)?;
        if let Err(error) =
            ensure_fsdax_file(&file, &path).and_then(|()| backend.validate_mapping(&file, &path))
        {
            cleanup_created_file_path(&file, &path);
            return Err(error);
        }
        owner.claim(vec![StorageBackingPin::from_file(&file, &path)?])?;
        let mapping = finish_file_backed_mapping_with_execution_owner(
            file,
            path.clone(),
            len,
            true,
            Some(owner),
            FileMappingPolicy::SyncDax,
        )?;
        #[cfg(test)]
        mapping.inner.measurement.exclude_dax();
        // File/namespace setup is separate from the mapped-data persistence
        // path. Subsequent data flush/fence uses this policy's native engine.
        mapping.fence_all()?;
        sync_parent_dir(&path)?;
        mapping.set_unlink_on_drop(false);
        Ok(Self {
            mapping,
            persist,
            require_fsdax: true,
        })
    }

    #[cfg(target_os = "linux")]
    fn open_qualified_pmem_path(
        path: PathBuf,
        owner: Arc<StorageExecutionOwner>,
        backend: crate::runtime::transaction::storage::PersistentStorageBackend,
    ) -> Result<Self> {
        let persist = PersistEngine::for_mode(backend.persistence_mode()?)?;
        let mut mapping = open_existing_fsdax_file_backed_mapping(path.clone())?;
        backend.validate_mapping(&mapping.inner.file, &path)?;
        owner.claim(vec![mapping.backing_lifetime_pin()?])?;
        mapping = mapping.with_execution_owner(Some(owner))?;
        #[cfg(test)]
        mapping.inner.measurement.exclude_dax();
        Ok(Self {
            mapping,
            persist,
            require_fsdax: true,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn new_qualified_pmem_path(
        path: PathBuf,
        len: usize,
        owner: Arc<StorageExecutionOwner>,
        backend: crate::runtime::transaction::storage::PersistentStorageBackend,
    ) -> Result<Self> {
        let _ = (path, len, owner, backend);
        bail!("native PMEM requires Linux fsdax")
    }

    #[cfg(not(target_os = "linux"))]
    fn open_qualified_pmem_path(
        path: PathBuf,
        owner: Arc<StorageExecutionOwner>,
        backend: crate::runtime::transaction::storage::PersistentStorageBackend,
    ) -> Result<Self> {
        let _ = (path, owner, backend);
        bail!("native PMEM requires Linux fsdax")
    }

    #[cfg(target_os = "linux")]
    fn new_fsdax_path_in_window_with_execution_owner(
        path: PathBuf,
        len: usize,
        window: MappedAddressWindow,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let file = create_file_read_write_no_follow(&path)?;
        if let Err(error) = ensure_fsdax_file(&file, &path) {
            cleanup_created_file_path(&file, &path);
            return Err(error);
        }
        if let Some(owner) = &requested {
            owner.claim(vec![StorageBackingPin::from_file(&file, &path)?])?;
        }
        let mapping = finish_file_backed_mapping_in_window_with_execution_owner(
            file,
            path.clone(),
            len,
            true,
            window,
            requested,
            FileMappingPolicy::SyncDax,
        )?;
        #[cfg(test)]
        mapping.inner.measurement.exclude_dax();
        mapping.fence_all()?;
        sync_parent_dir(&path)?;
        let persist = PersistEngine::for_mode(PersistenceMode::RequireDaxPmem)?;
        mapping.set_unlink_on_drop(false);
        Ok(Self {
            mapping,
            persist,
            require_fsdax: true,
        })
    }
    #[cfg(all(test, unix))]
    pub(crate) fn research_path_for_test(path: PathBuf, create_len: Option<usize>) -> Result<Self> {
        let mapping = match create_len {
            Some(len) => new_file_backed_mapping(path, len, false)?,
            None => open_existing_file_backed_mapping(path)?,
        };
        mapping.inner.measurement.exclude_dax();
        Ok(Self {
            mapping,
            persist: PersistEngine::for_mode(PersistenceMode::ResearchPretendDaxPmem)?,
            require_fsdax: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_research_temp(len: usize) -> Result<Self> {
        let mapping = FileBackedMapping::new_temp(len)?;
        #[cfg(test)]
        mapping.inner.measurement.exclude_dax();
        Ok(Self {
            mapping,
            persist: PersistEngine::for_mode(PersistenceMode::ResearchPretendDaxPmem)?,
            require_fsdax: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_fsdax_path(path: PathBuf, len: usize) -> Result<Self> {
        let mapping = create_fsdax_file_backed_mapping(path.clone(), len)?;
        #[cfg(test)]
        mapping.inner.measurement.exclude_dax();
        mapping.fence_all()?;
        sync_parent_dir(&path)?;
        let persist = PersistEngine::for_mode(PersistenceMode::RequireDaxPmem)?;
        mapping.set_unlink_on_drop(false);
        Ok(Self {
            mapping,
            persist,
            require_fsdax: true,
        })
    }

    pub(crate) fn open_existing_fsdax_path(path: PathBuf) -> Result<Self> {
        let mapping = open_existing_fsdax_file_backed_mapping(path.clone())?;
        #[cfg(test)]
        mapping.inner.measurement.exclude_dax();
        Ok(Self {
            mapping,
            persist: PersistEngine::for_mode(PersistenceMode::RequireDaxPmem)?,
            require_fsdax: true,
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn open_existing_fsdax_path_in_window(
        path: PathBuf,
        window: MappedAddressWindow,
    ) -> Result<Self> {
        let mapping = open_existing_fsdax_file_backed_mapping_in_window(path.clone(), window)?;
        #[cfg(test)]
        mapping.inner.measurement.exclude_dax();
        Ok(Self {
            mapping,
            persist: PersistEngine::for_mode(PersistenceMode::RequireDaxPmem)?,
            require_fsdax: true,
        })
    }

    pub(crate) fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        self.mapping.with_mapped_slice(offset, len, f)
    }
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    File::open(parent)
        .with_context(|| {
            format!(
                "failed to open parent directory for DAX PMEM fsdax path {}",
                path.display()
            )
        })?
        .sync_all()
        .with_context(|| {
            format!(
                "failed to sync parent directory for DAX PMEM fsdax path {}",
                path.display()
            )
        })
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) -> Result<()> {
    Ok(())
}

impl DaxPmemMapping {
    /// Identity of the mapped file for `io_trace`.
    fn trace_id(&self) -> usize {
        &*self.mapping.inner as *const FileBackedMappingInner as usize
    }
}

impl DurableMappedBytes for DaxPmemMapping {
    fn len(&self) -> usize {
        self.mapping.len()
    }

    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        self.mapping.read(offset, len)
    }

    fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        let _timed = wait_timer::Timed::new("io_write");
        io_trace::record(b'W', self.trace_id(), offset, bytes.len());
        self.mapping.write(offset, bytes)
    }

    fn store_atomic_word(&mut self, offset: usize, bytes: [u8; 8]) -> Result<()> {
        io_trace::record(b'A', self.trace_id(), offset, 8);
        self.mapping.store_atomic_word(offset, bytes)
    }

    /// CLWB of the lines in the range recorded dirty since their last flush
    /// and of the lines another thread took and has not fenced
    /// (`take_dirty_for_write_back`), one mapped borrow per range, under the
    /// mutation guard. The taken lines stay in flight until this thread
    /// fences. A failed range and every later one are re-marked dirty
    /// (`remark_unflushed_dirty`); earlier ones stay clean.
    fn flush(&self, offset: usize, len: usize) -> Result<()> {
        let _timed = wait_timer::Timed::new("io_flush");
        let _mutation = self.mapping.native_mutation_guard()?;
        let end = offset
            .checked_add(len)
            .context("DAX PMEM mapping flush range overflow")?;
        ensure!(
            end <= self.mapping.len(),
            "DAX PMEM mapping flush range out of bounds"
        );
        // Write back only lines stored to since they were last flushed, and
        // lines another thread took for its own flush and has not fenced yet:
        // this thread's fence orders only its own CLWBs, so it must not count
        // on that thread's (see `dirty_lines`). Any other clean line needs no
        // write-back, and CLWB costs ~29 ns per line even when clean. A failed
        // write-back re-marks its range and every later one dirty, so a retry
        // still writes them back; the ranges before it were written back.
        let native = &self.mapping.inner.native_exclusion;
        let dirty = native.take_dirty_for_write_back(offset, len)?;
        #[cfg(test)]
        dax_flush_pause_for_test::after_take();
        for (index, range) in dirty.iter().enumerate() {
            let range_len = range.end.min(self.mapping.len()) - range.start;
            io_trace::record(b'F', self.trace_id(), range.start, range_len);
            let written = self.with_mapped_slice(range.start, range_len, &mut |bytes| {
                let ptr =
                    NonNull::new(bytes.as_ptr() as *mut u8).unwrap_or_else(NonNull::dangling);
                self.persist.flush(ptr, range_len)
            });
            if let Err(error) = written {
                return Err(remark_unflushed_dirty(native, &dirty[index..], error));
            }
        }
        Ok(())
    }

    /// One SFENCE under the mutation guard (no-op in research mode). Orders
    /// every earlier CLWB of this thread, not only this mapping's, and no
    /// other thread's; the lines this thread took are in flight no longer
    /// (`PersistEngine::fence`).
    fn fence(&self) -> Result<()> {
        let _timed = wait_timer::Timed::new("io_fence");
        io_trace::record(b'S', self.trace_id(), 0, 0);
        let _mutation = self.mapping.native_mutation_guard()?;
        self.persist.fence()
    }

    /// `FileBackedMapping::remap_len` (`set_len`, pre-zero of the tail,
    /// `MAP_SYNC` remap, `sync_all`), then, for an fsdax file, a fresh check
    /// of the DAX inode attribute on the path.
    fn remap_len(&mut self, new_len: usize) -> Result<()> {
        self.mapping.remap_len(new_len)?;
        if self.require_fsdax {
            ensure_fsdax_path(self.mapping.path())?;
        }
        Ok(())
    }
}

/// After a write-back of the ranges a `take_dirty` returned fails
/// (`DaxPmemMapping::flush`, `DaxPmemBlockRegion::flush_for_capture`): re-mark
/// `unflushed` (the failing range and every later one) dirty, so a retried
/// flush still writes them back, and return `error`. Cold and out of line, so
/// a flush that succeeds pays nothing for it. A range that cannot be
/// re-marked (poisoned shard) does not stop the others; the first such
/// failure is added to `error`.
#[cold]
#[inline(never)]
fn remark_unflushed_dirty(
    native: &append_policy::NativeExclusion,
    unflushed: &[core::ops::Range<usize>],
    error: crate::Error,
) -> crate::Error {
    let mut remark_error = None;
    for range in unflushed {
        if let Err(e) = native.mark_dirty(range.start, range.end - range.start) {
            remark_error.get_or_insert(e);
        }
    }
    match remark_error {
        None => error,
        Some(e) => error.context(format!(
            "re-marking the unflushed dirty lines also failed: {e}"
        )),
    }
}

impl Drop for FileBackedMappingInner {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            #[cfg(target_os = "linux")]
            if let Some(window) = self.fixed_window {
                let _ = unmap_mapped_window(window);
            } else {
                let _ = unmap_shared_file(*self.memory.read());
            }
            #[cfg(not(target_os = "linux"))]
            let _ = unmap_shared_file(*self.memory.read());
        }
        if self.unlink_on_drop.load(AtomicOrdering::Relaxed) {
            #[cfg(unix)]
            cleanup_created_file_path(&self.file, &self.path);
            #[cfg(not(unix))]
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn unique_temp_file_path() -> PathBuf {
    let counter = FILE_BACKED_TEMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
    std::env::temp_dir().join(format!(
        "wasmtime-transaction-tmemory-{}-{counter}.bin",
        std::process::id()
    ))
}

fn empty_mapping_memory() -> SendSyncPtr<[u8]> {
    SendSyncPtr::new(NonNull::slice_from_raw_parts(NonNull::<u8>::dangling(), 0))
}

#[cfg(test)]
fn inject_next_file_backed_mmap_failure_for_test() -> FileBackedMmapFailureGuard {
    INJECT_NEXT_FILE_BACKED_MMAP_FAILURE.with(|inject| inject.set(true));
    FileBackedMmapFailureGuard
}

#[cfg(test)]
fn clear_file_backed_mmap_failure_for_test() {
    INJECT_NEXT_FILE_BACKED_MMAP_FAILURE.with(|inject| inject.set(false));
}

#[cfg(test)]
fn take_file_backed_mmap_failure_for_test() -> bool {
    INJECT_NEXT_FILE_BACKED_MMAP_FAILURE.with(|inject| {
        let should_fail = inject.get();
        inject.set(false);
        should_fail
    })
}

#[cfg(test)]
#[cfg(unix)]
fn create_fsdax_file_backed_mapping(path: PathBuf, len: usize) -> Result<FileBackedMapping> {
    let file = create_file_read_write_no_follow(&path)?;
    if let Err(error) = ensure_fsdax_file(&file, &path) {
        cleanup_created_file_path(&file, &path);
        return Err(error);
    }
    finish_file_backed_mapping(file, path, len, true, FileMappingPolicy::SyncDax)
}

#[cfg(test)]
#[cfg(not(unix))]
fn create_fsdax_file_backed_mapping(_path: PathBuf, _len: usize) -> Result<FileBackedMapping> {
    bail!("DAX PMEM fsdax mappings are unsupported on this target")
}

#[cfg(unix)]
fn open_existing_fsdax_file_backed_mapping(path: PathBuf) -> Result<FileBackedMapping> {
    let file = open_file_read_write_no_follow(&path)?;
    ensure_fsdax_file(&file, &path)?;
    finish_existing_file_backed_mapping(file, path, FileMappingPolicy::SyncDax)
}

#[cfg(target_os = "linux")]
fn open_existing_fsdax_file_backed_mapping_in_window(
    path: PathBuf,
    window: MappedAddressWindow,
) -> Result<FileBackedMapping> {
    let file = open_file_read_write_no_follow(&path)?;
    ensure_fsdax_file(&file, &path)?;
    finish_existing_file_backed_mapping_in_window(file, path, window, FileMappingPolicy::SyncDax)
}

#[cfg(not(unix))]
fn open_existing_fsdax_file_backed_mapping(_path: PathBuf) -> Result<FileBackedMapping> {
    bail!("DAX PMEM fsdax mappings are unsupported on this target")
}

#[cfg(unix)]
fn open_file_read_write_no_follow(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(target_os = "linux")]
    options.custom_flags(libc::O_NOFOLLOW);
    options
        .open(path)
        .with_context(|| format!("failed to open DAX PMEM fsdax file {}", path.display()))
}

#[cfg(unix)]
fn create_file_read_write_no_follow(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true).mode(0o600);
    #[cfg(target_os = "linux")]
    options.custom_flags(libc::O_NOFOLLOW);
    options
        .open(path)
        .with_context(|| format!("failed to create DAX PMEM fsdax file {}", path.display()))
}

#[cfg(unix)]
fn new_file_backed_mapping(
    path: PathBuf,
    len: usize,
    unlink_on_drop: bool,
) -> Result<FileBackedMapping> {
    new_file_backed_mapping_with_execution_owner(path, len, unlink_on_drop, None)
}

#[cfg(unix)]
fn new_file_backed_mapping_with_execution_owner(
    path: PathBuf,
    len: usize,
    unlink_on_drop: bool,
    requested_owner: Option<Arc<StorageExecutionOwner>>,
) -> Result<FileBackedMapping> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("failed to open file-backed tmemory file {}", path.display()))?;
    if let Some(owner) = &requested_owner {
        // Claim the actual opened file before truncation, initialization or
        // mapping effects. The pin retains its FD without retaining a mapping.
        owner.claim(vec![StorageBackingPin::from_file(&file, &path)?])?;
    }
    let exclusion =
        append_policy::NativeExclusion::shared(file_storage_coordination_key(&file, &path)?)?;
    let _mutation = exclusion.begin_mutation(&requested_owner)?;
    file.set_len(0)
        .context("failed to truncate file-backed image for reformat")?;
    finish_file_backed_mapping_with_execution_owner(
        file,
        path,
        len,
        unlink_on_drop,
        requested_owner,
        FileMappingPolicy::Shared,
    )
}

#[cfg(test)]
#[cfg(target_os = "linux")]
fn new_file_backed_mapping_in_window(
    path: PathBuf,
    len: usize,
    unlink_on_drop: bool,
    window: MappedAddressWindow,
) -> Result<FileBackedMapping> {
    new_file_backed_mapping_in_window_with_execution_owner(path, len, unlink_on_drop, window, None)
}

#[cfg(target_os = "linux")]
fn new_file_backed_mapping_in_window_with_execution_owner(
    path: PathBuf,
    len: usize,
    unlink_on_drop: bool,
    window: MappedAddressWindow,
    requested_owner: Option<Arc<StorageExecutionOwner>>,
) -> Result<FileBackedMapping> {
    validate_mapped_address_window(window, len)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("failed to open file-backed tmemory file {}", path.display()))?;
    if let Some(owner) = &requested_owner {
        // Claim the actual opened file before truncation, initialization or
        // mapping effects. The pin retains its FD without retaining a mapping.
        owner.claim(vec![StorageBackingPin::from_file(&file, &path)?])?;
    }
    let exclusion =
        append_policy::NativeExclusion::shared(file_storage_coordination_key(&file, &path)?)?;
    let _mutation = exclusion.begin_mutation(&requested_owner)?;
    file.set_len(0)
        .context("failed to truncate file-backed image for reformat")?;
    finish_file_backed_mapping_in_window_with_execution_owner(
        file,
        path,
        len,
        unlink_on_drop,
        window,
        requested_owner,
        FileMappingPolicy::Shared,
    )
}

#[cfg(unix)]
fn new_temp_file_backed_mapping(len: usize) -> Result<FileBackedMapping> {
    new_temp_file_backed_mapping_with_execution_owner(len, None)
}

#[cfg(unix)]
fn new_temp_file_backed_mapping_with_execution_owner(
    len: usize,
    requested_owner: Option<Arc<StorageExecutionOwner>>,
) -> Result<FileBackedMapping> {
    const MAX_ATTEMPTS: usize = 16;

    for _ in 0..MAX_ATTEMPTS {
        let path = unique_temp_file_path();
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => {
                if let Some(owner) = &requested_owner {
                    if let Err(error) =
                        owner.claim(vec![StorageBackingPin::from_file(&file, &path)?])
                    {
                        cleanup_created_file_path(&file, &path);
                        return Err(error);
                    }
                }
                let mapping = finish_file_backed_mapping_with_execution_owner(
                    file,
                    path,
                    len,
                    true,
                    requested_owner,
                    FileMappingPolicy::Shared,
                )?;
                std::fs::remove_file(mapping.path()).with_context(|| {
                    format!(
                        "failed to unlink temp file-backed tmemory file {}",
                        mapping.path().display()
                    )
                })?;
                mapping.set_unlink_on_drop(false);
                return Ok(mapping);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "failed to create temp file-backed tmemory file {}",
                        path.display()
                    )
                });
            }
        }
    }

    bail!("failed to create unique temp file-backed tmemory file after {MAX_ATTEMPTS} attempts")
}

#[cfg(unix)]
fn open_existing_file_backed_mapping(path: PathBuf) -> Result<FileBackedMapping> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| {
            format!(
                "failed to open existing file-backed tmemory file {}",
                path.display()
            )
        })?;
    finish_existing_file_backed_mapping(file, path, FileMappingPolicy::Shared)
}

#[cfg(target_os = "linux")]
fn open_existing_file_backed_mapping_in_window(
    path: PathBuf,
    window: MappedAddressWindow,
) -> Result<FileBackedMapping> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| {
            format!(
                "failed to open existing file-backed tmemory file {}",
                path.display()
            )
        })?;
    finish_existing_file_backed_mapping_in_window(file, path, window, FileMappingPolicy::Shared)
}

#[cfg(unix)]
fn finish_existing_file_backed_mapping(
    file: File,
    path: PathBuf,
    mapping_policy: FileMappingPolicy,
) -> Result<FileBackedMapping> {
    let native_exclusion =
        append_policy::NativeExclusion::shared(file_storage_coordination_key(&file, &path)?)?;
    let len = usize::try_from(
        file.metadata()
            .with_context(|| format!("failed to stat file-backed tmemory file {}", path.display()))?
            .len(),
    )
    .context("file-backed tmemory file length overflow")?;
    let memory = unsafe { map_shared_file(&file, len, mapping_policy)? };
    Ok(FileBackedMapping {
        requested_owner: std::sync::Mutex::new(None),
        own_stores: AtomicU64::new(0),
        preparation_writer: std::sync::Mutex::new(None),
        inner: Arc::new(FileBackedMappingInner {
            native_handle: Arc::new(append_policy::NativeHandleRef::new(&native_exclusion)),
            native_exclusion,
            #[cfg(test)]
            measurement: io_measurement::Mapping::new(),
            file,
            path,
            unlink_on_drop: AtomicBool::new(false),
            fixed_window: None,
            mapping_policy,
            memory: RwLock::new(memory),
            immutable_read: std::sync::Mutex::new(None),
        }),
    })
}

#[cfg(target_os = "linux")]
fn finish_existing_file_backed_mapping_in_window(
    file: File,
    path: PathBuf,
    window: MappedAddressWindow,
    mapping_policy: FileMappingPolicy,
) -> Result<FileBackedMapping> {
    let native_exclusion =
        append_policy::NativeExclusion::shared(file_storage_coordination_key(&file, &path)?)?;
    let len = usize::try_from(
        file.metadata()
            .with_context(|| format!("failed to stat file-backed tmemory file {}", path.display()))?
            .len(),
    )
    .context("file-backed tmemory file length overflow")?;
    validate_mapped_address_window(window, len)?;
    let memory = unsafe { map_new_shared_file_in_window(&file, len, window, mapping_policy)? };
    Ok(FileBackedMapping {
        requested_owner: std::sync::Mutex::new(None),
        own_stores: AtomicU64::new(0),
        preparation_writer: std::sync::Mutex::new(None),
        inner: Arc::new(FileBackedMappingInner {
            native_handle: Arc::new(append_policy::NativeHandleRef::new(&native_exclusion)),
            native_exclusion,
            #[cfg(test)]
            measurement: io_measurement::Mapping::new(),
            file,
            path,
            unlink_on_drop: AtomicBool::new(false),
            fixed_window: Some(window),
            mapping_policy,
            memory: RwLock::new(memory),
            immutable_read: std::sync::Mutex::new(None),
        }),
    })
}

#[cfg(test)]
#[cfg(unix)]
fn finish_file_backed_mapping(
    file: File,
    path: PathBuf,
    len: usize,
    unlink_on_drop: bool,
    mapping_policy: FileMappingPolicy,
) -> Result<FileBackedMapping> {
    finish_file_backed_mapping_with_execution_owner(
        file,
        path,
        len,
        unlink_on_drop,
        None,
        mapping_policy,
    )
}

/// Write zeros over a new range of a strict DAX (MAP_SYNC) file before
/// mapping it. The first store to a block the filesystem has not written yet
/// faults, and under MAP_SYNC that fault allocates the block and commits the
/// filesystem metadata synchronously: about 150 µs on Optane fsdax, for each
/// fresh log block, sparse or preallocated alike. Written zeros make every
/// later first touch an ordinary mapping fault. The bytes are zero either way.
#[cfg(unix)]
fn prezero_sync_dax_range(
    file: &File,
    start: usize,
    end: usize,
    mapping_policy: FileMappingPolicy,
) -> Result<()> {
    use std::os::unix::fs::FileExt;
    if mapping_policy != FileMappingPolicy::SyncDax || end <= start {
        return Ok(());
    }
    let zeros = vec![0u8; 1 << 20];
    let mut offset = start;
    while offset < end {
        let len = zeros.len().min(end - offset);
        file.write_all_at(&zeros[..len], u64::try_from(offset)?)
            .context("failed to pre-zero strict DAX file range")?;
        offset += len;
    }
    file.sync_data()
        .context("failed to sync pre-zeroed strict DAX file range")
}

#[cfg(unix)]
fn finish_file_backed_mapping_with_execution_owner(
    file: File,
    path: PathBuf,
    len: usize,
    unlink_on_drop: bool,
    requested_owner: Option<Arc<StorageExecutionOwner>>,
    mapping_policy: FileMappingPolicy,
) -> Result<FileBackedMapping> {
    let native_exclusion =
        append_policy::NativeExclusion::shared(file_storage_coordination_key(&file, &path)?)?;
    let _mutation = native_exclusion.begin_mutation(&requested_owner)?;
    if let Err(error) = file
        .set_len(u64::try_from(len).context("file-backed tmemory length overflow")?)
        .with_context(|| {
            format!(
                "failed to resize file-backed tmemory file {}",
                path.display()
            )
        })
    {
        if unlink_on_drop {
            cleanup_created_file_path(&file, &path);
        }
        return Err(error);
    }
    if let Err(error) = prezero_sync_dax_range(&file, 0, len, mapping_policy) {
        if unlink_on_drop {
            cleanup_created_file_path(&file, &path);
        }
        return Err(error);
    }
    let memory = match unsafe { map_shared_file(&file, len, mapping_policy) } {
        Ok(memory) => memory,
        Err(error) => {
            if unlink_on_drop {
                cleanup_created_file_path(&file, &path);
            }
            return Err(error);
        }
    };
    Ok(FileBackedMapping {
        requested_owner: std::sync::Mutex::new(requested_owner),
        own_stores: AtomicU64::new(0),
        preparation_writer: std::sync::Mutex::new(None),
        inner: Arc::new(FileBackedMappingInner {
            native_handle: Arc::new(append_policy::NativeHandleRef::new(&native_exclusion)),
            native_exclusion,
            #[cfg(test)]
            measurement: io_measurement::Mapping::new(),
            file,
            path,
            unlink_on_drop: AtomicBool::new(unlink_on_drop),
            fixed_window: None,
            mapping_policy,
            memory: RwLock::new(memory),
            immutable_read: std::sync::Mutex::new(None),
        }),
    })
}

#[cfg(test)]
#[cfg(target_os = "linux")]
fn finish_file_backed_mapping_in_window(
    file: File,
    path: PathBuf,
    len: usize,
    unlink_on_drop: bool,
    window: MappedAddressWindow,
    mapping_policy: FileMappingPolicy,
) -> Result<FileBackedMapping> {
    finish_file_backed_mapping_in_window_with_execution_owner(
        file,
        path,
        len,
        unlink_on_drop,
        window,
        None,
        mapping_policy,
    )
}

#[cfg(target_os = "linux")]
fn finish_file_backed_mapping_in_window_with_execution_owner(
    file: File,
    path: PathBuf,
    len: usize,
    unlink_on_drop: bool,
    window: MappedAddressWindow,
    requested_owner: Option<Arc<StorageExecutionOwner>>,
    mapping_policy: FileMappingPolicy,
) -> Result<FileBackedMapping> {
    let native_exclusion =
        append_policy::NativeExclusion::shared(file_storage_coordination_key(&file, &path)?)?;
    let _mutation = native_exclusion.begin_mutation(&requested_owner)?;
    if let Err(error) = validate_mapped_address_window(window, len) {
        if unlink_on_drop {
            cleanup_created_file_path(&file, &path);
        }
        return Err(error);
    }
    if let Err(error) = file
        .set_len(u64::try_from(len).context("file-backed tmemory length overflow")?)
        .with_context(|| {
            format!(
                "failed to resize file-backed tmemory file {}",
                path.display()
            )
        })
    {
        if unlink_on_drop {
            cleanup_created_file_path(&file, &path);
        }
        return Err(error);
    }
    if let Err(error) = prezero_sync_dax_range(&file, 0, len, mapping_policy) {
        if unlink_on_drop {
            cleanup_created_file_path(&file, &path);
        }
        return Err(error);
    }
    let memory = match unsafe { map_new_shared_file_in_window(&file, len, window, mapping_policy) }
    {
        Ok(memory) => memory,
        Err(error) => {
            if unlink_on_drop {
                cleanup_created_file_path(&file, &path);
            }
            return Err(error);
        }
    };
    Ok(FileBackedMapping {
        requested_owner: std::sync::Mutex::new(requested_owner),
        own_stores: AtomicU64::new(0),
        preparation_writer: std::sync::Mutex::new(None),
        inner: Arc::new(FileBackedMappingInner {
            native_handle: Arc::new(append_policy::NativeHandleRef::new(&native_exclusion)),
            native_exclusion,
            #[cfg(test)]
            measurement: io_measurement::Mapping::new(),
            file,
            path,
            unlink_on_drop: AtomicBool::new(unlink_on_drop),
            fixed_window: Some(window),
            mapping_policy,
            memory: RwLock::new(memory),
            immutable_read: std::sync::Mutex::new(None),
        }),
    })
}

#[cfg(unix)]
fn cleanup_created_file_path(file: &File, path: &Path) {
    let _ = cleanup_created_file_path_impl(file, path);
}

#[cfg(unix)]
fn cleanup_created_file_path_impl(file: &File, path: &Path) -> Result<()> {
    let opened = file.metadata().with_context(|| {
        format!(
            "failed to stat created file-backed tmemory file {}",
            path.display()
        )
    })?;
    let path_metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to stat file-backed tmemory cleanup candidate {}",
                    path.display()
                )
            });
        }
    };
    if opened.dev() == path_metadata.dev() && opened.ino() == path_metadata.ino() {
        std::fs::remove_file(path).with_context(|| {
            format!(
                "failed to remove created file-backed tmemory file {}",
                path.display()
            )
        })?;
    }
    Ok(())
}

#[cfg(unix)]
unsafe fn map_shared_file(
    file: &File,
    len: usize,
    mapping_policy: FileMappingPolicy,
) -> Result<SendSyncPtr<[u8]>> {
    #[cfg(test)]
    if take_file_backed_mmap_failure_for_test() {
        bail!("injected file-backed mmap failure");
    }
    let flags = mapping_policy.flags()?;
    if len == 0 {
        return Ok(empty_mapping_memory());
    }
    let ptr = unsafe {
        rustix::mm::mmap(
            core::ptr::null_mut(),
            len,
            rustix::mm::ProtFlags::READ | rustix::mm::ProtFlags::WRITE,
            flags,
            file,
            0,
        )
        .with_context(|| {
            format!("failed to mmap shared file-backed tmemory region ({mapping_policy:?})")
        })?
    };
    let slice = core::ptr::slice_from_raw_parts_mut(ptr.cast::<u8>(), len);
    Ok(SendSyncPtr::new(NonNull::new(slice).unwrap()))
}

#[cfg(unix)]
fn restore_file_backed_len_after_mmap_error(
    mmap_error: Error,
    old_len: usize,
    restore_len: impl FnOnce(u64) -> Result<()>,
) -> Result<()> {
    let rollback = u64::try_from(old_len)
        .context("failed to restore file-backed tmemory length")
        .and_then(restore_len);
    if let Err(rollback_error) = rollback {
        bail!(
            "file-backed tmemory mmap failed after file growth: {mmap_error}; failed to restore file-backed tmemory length: {rollback_error}"
        );
    }
    Err(mmap_error)
}

#[cfg(target_os = "linux")]
fn validate_mapped_address_window(window: MappedAddressWindow, len: usize) -> Result<()> {
    let page_size = rustix::param::page_size();
    ensure!(
        window.base % page_size == 0,
        "file-backed fixed mapping base must be page aligned"
    );
    ensure!(
        window.reserved_len > 0,
        "file-backed fixed mapping reserved window length must be nonzero"
    );
    ensure!(
        window.reserved_len % page_size == 0,
        "file-backed fixed mapping reserved window length must be page aligned"
    );
    ensure!(
        len == 0 || len % page_size == 0,
        "file-backed fixed mapping length must be page aligned"
    );
    window
        .base
        .checked_add(window.reserved_len)
        .context("file-backed fixed mapping window range overflow")?;
    ensure!(
        len <= window.reserved_len,
        "file-backed fixed mapping length {len} exceeds reserved window length {}",
        window.reserved_len
    );
    Ok(())
}

#[cfg(target_os = "linux")]
unsafe fn map_new_shared_file_in_window(
    file: &File,
    len: usize,
    window: MappedAddressWindow,
    mapping_policy: FileMappingPolicy,
) -> Result<SendSyncPtr<[u8]>> {
    validate_mapped_address_window(window, len)?;
    if let Err(error) = unsafe { reserve_mapped_window(window) } {
        return Err(error);
    }
    match unsafe { map_shared_file_in_window(file, len, window, mapping_policy) } {
        Ok(memory) => Ok(memory),
        Err(error) => {
            let _ = unsafe { unmap_mapped_window(window) };
            Err(error)
        }
    }
}

#[cfg(target_os = "linux")]
unsafe fn reserve_mapped_window(window: MappedAddressWindow) -> Result<()> {
    let ptr = unsafe {
        libc::mmap(
            window.base as *mut libc::c_void,
            window.reserved_len,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
            -1,
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error())
            .context("failed to reserve fixed file-backed tmemory address window");
    }
    ensure_fixed_mmap_address(
        ptr,
        window.base,
        window.reserved_len,
        "fixed file-backed tmemory address window reservation",
        |ptr, len| unsafe { unmap_unexpected_fixed_mmap(ptr, len) },
    )?;
    Ok(())
}

#[cfg(target_os = "linux")]
unsafe fn map_shared_file_in_window(
    file: &File,
    len: usize,
    window: MappedAddressWindow,
    mapping_policy: FileMappingPolicy,
) -> Result<SendSyncPtr<[u8]>> {
    use std::os::fd::AsRawFd;

    validate_mapped_address_window(window, len)?;
    #[cfg(test)]
    if take_file_backed_mmap_failure_for_test() {
        bail!("injected file-backed mmap failure");
    }
    let flags = mapping_policy.flags()?.bits() as libc::c_int | libc::MAP_FIXED;
    if len == 0 {
        return Ok(empty_mapping_memory());
    }
    let ptr = unsafe {
        libc::mmap(
            window.base as *mut libc::c_void,
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            flags,
            file.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error())
            .context("failed to mmap fixed shared file-backed tmemory region");
    }
    ensure_fixed_mmap_address(
        ptr,
        window.base,
        len,
        "fixed shared file-backed tmemory mmap",
        |ptr, len| unsafe { unmap_unexpected_fixed_mmap(ptr, len) },
    )?;
    let slice = core::ptr::slice_from_raw_parts_mut(ptr.cast::<u8>(), len);
    Ok(SendSyncPtr::new(NonNull::new(slice).unwrap()))
}

#[cfg(target_os = "linux")]
fn ensure_fixed_mmap_address(
    ptr: *mut libc::c_void,
    expected_base: usize,
    len: usize,
    mmap_context: &str,
    unmap: impl FnOnce(*mut libc::c_void, usize) -> Result<()>,
) -> Result<()> {
    if ptr as usize == expected_base {
        return Ok(());
    }
    let returned = ptr as usize;
    let unmap_result = unmap(ptr, len);
    if let Err(error) = unmap_result {
        bail!(
            "{mmap_context} returned different address {returned:#x}, expected {expected_base:#x}; failed to unmap unexpected mapping: {error}"
        );
    }
    bail!("{mmap_context} returned different address {returned:#x}, expected {expected_base:#x}");
}

#[cfg(target_os = "linux")]
unsafe fn unmap_unexpected_fixed_mmap(ptr: *mut libc::c_void, len: usize) -> Result<()> {
    let rc = unsafe { libc::munmap(ptr, len) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error())
            .context("failed to unmap unexpected fixed file-backed tmemory mapping");
    }
    Ok(())
}

#[cfg(unix)]
unsafe fn unmap_shared_file(memory: SendSyncPtr<[u8]>) -> Result<()> {
    let len = memory.len();
    if len == 0 {
        return Ok(());
    }
    unsafe {
        rustix::mm::munmap(memory.as_non_null().cast::<u8>().as_ptr().cast(), len)
            .context("failed to munmap file-backed tmemory region")?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
unsafe fn unmap_mapped_window(window: MappedAddressWindow) -> Result<()> {
    unsafe {
        rustix::mm::munmap(window.base as *mut _, window.reserved_len)
            .context("failed to munmap fixed file-backed tmemory window")?;
    }
    Ok(())
}

#[cfg(unix)]
fn flush_file_backed_mapping(memory: SendSyncPtr<[u8]>, offset: usize, len: usize) -> Result<()> {
    let page_size = rustix::param::page_size();
    let (aligned_start, aligned_len) =
        file_backed_flush_range(memory.len(), offset, len, page_size)?;
    unsafe {
        rustix::mm::msync(
            memory
                .as_non_null()
                .cast::<u8>()
                .as_ptr()
                .add(aligned_start)
                .cast(),
            aligned_len,
            rustix::mm::MsyncFlags::SYNC,
        )
        .context("failed to msync file-backed tmemory range")?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn ensure_fsdax_path(path: &Path) -> Result<()> {
    ensure!(
        statx_has_dax_attr(path)?,
        "DAX PMEM fsdax path {} does not have the DAX inode attribute",
        path.display()
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn ensure_fsdax_file(file: &File, path: &Path) -> Result<()> {
    ensure!(
        statx_fd_has_dax_attr(file, path)?,
        "DAX PMEM fsdax path {} does not have the DAX inode attribute",
        path.display()
    );
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn ensure_fsdax_path(path: &Path) -> Result<()> {
    bail!(
        "DAX PMEM fsdax path {} is unsupported on this target",
        path.display()
    )
}

#[cfg(not(target_os = "linux"))]
fn ensure_fsdax_file(_file: &File, path: &Path) -> Result<()> {
    bail!(
        "DAX PMEM fsdax path {} is unsupported on this target",
        path.display()
    )
}

#[cfg(target_os = "linux")]
fn statx_has_dax_attr(path: &Path) -> Result<bool> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    const STATX_ATTR_DAX_FALLBACK: u64 = 0x0020_0000;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .context("DAX PMEM fsdax path contains interior NUL")?;
    let mut statx = core::mem::MaybeUninit::<libc::statx>::zeroed();
    let rc = unsafe {
        libc::statx(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
            libc::STATX_BASIC_STATS,
            statx.as_mut_ptr(),
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("failed to statx DAX PMEM fsdax path {}", path.display()));
    }
    let statx = unsafe { statx.assume_init() };
    let dax = STATX_ATTR_DAX_FALLBACK;
    Ok((statx.stx_attributes_mask & dax) != 0 && (statx.stx_attributes & dax) != 0)
}

#[cfg(target_os = "linux")]
fn statx_fd_has_dax_attr(file: &File, path: &Path) -> Result<bool> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;

    const STATX_ATTR_DAX_FALLBACK: u64 = 0x0020_0000;

    let empty = CString::new("").unwrap();
    let mut statx = core::mem::MaybeUninit::<libc::statx>::zeroed();
    let rc = unsafe {
        libc::statx(
            file.as_raw_fd(),
            empty.as_ptr(),
            libc::AT_EMPTY_PATH,
            libc::STATX_BASIC_STATS,
            statx.as_mut_ptr(),
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| {
            format!(
                "failed to statx opened DAX PMEM fsdax path {}",
                path.display()
            )
        });
    }
    let statx = unsafe { statx.assume_init() };
    let dax = STATX_ATTR_DAX_FALLBACK;
    Ok((statx.stx_attributes_mask & dax) != 0 && (statx.stx_attributes & dax) != 0)
}

fn file_backed_flush_range(
    mapping_len: usize,
    offset: usize,
    len: usize,
    page_size: usize,
) -> Result<(usize, usize)> {
    ensure!(
        page_size > 0,
        "file-backed mapping page size must be nonzero"
    );
    let end = offset
        .checked_add(len)
        .context("file-backed mapping flush range overflow")?;
    ensure!(
        end <= mapping_len,
        "file-backed mapping flush range out of bounds"
    );
    if len == 0 {
        return Ok((offset, 0));
    }
    let aligned_start = (offset / page_size) * page_size;
    Ok((aligned_start, end - aligned_start))
}

#[cfg(not(unix))]
fn new_file_backed_mapping(
    _path: PathBuf,
    _len: usize,
    _unlink_on_drop: bool,
) -> Result<FileBackedMapping> {
    bail!(
        "FileBackedMemory is unsupported on this target until shared writable mmap support exists"
    )
}

#[cfg(not(unix))]
fn new_temp_file_backed_mapping(_len: usize) -> Result<FileBackedMapping> {
    bail!(
        "FileBackedMemory is unsupported on this target until shared writable mmap support exists"
    )
}

#[cfg(not(unix))]
fn open_existing_file_backed_mapping(_path: PathBuf) -> Result<FileBackedMapping> {
    bail!(
        "FileBackedMemory is unsupported on this target until shared writable mmap support exists"
    )
}

#[cfg(not(unix))]
fn flush_file_backed_mapping(
    _memory: SendSyncPtr<[u8]>,
    _offset: usize,
    _len: usize,
) -> Result<()> {
    bail!(
        "FileBackedMemory is unsupported on this target until shared writable mmap support exists"
    )
}

/// Unit-test counters for PMEM flush calls and flushed bytes, process-wide.
#[cfg(test)]
pub(crate) mod pmem_flush_counters_for_test {
    use core::cell::Cell;
    // Per thread: a process-wide counter would be written by every worker's
    // every flush.
    std::thread_local! {
        static COUNTS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    }
    pub(super) fn record(len: usize) {
        COUNTS.with(|counts| {
            let (calls, bytes) = counts.get();
            counts.set((calls + 1, bytes + len as u64));
        });
    }
    /// Returns this thread's (calls, bytes) since it started.
    pub(crate) fn snapshot() -> (u64, u64) {
        COUNTS.with(Cell::get)
    }
}

/// Unit-test interleaving of two DAX flushes: the armed thread's next
/// `DaxPmemMapping::flush` stops after it took its lines and before it writes
/// any of them back.
#[cfg(test)]
pub(crate) mod dax_flush_pause_for_test {
    use core::cell::RefCell;
    use std::sync::mpsc::{Receiver, Sender};
    std::thread_local! {
        static PAUSE: RefCell<Option<(Sender<()>, Receiver<()>)>> = const { RefCell::new(None) };
    }
    /// Arm this thread: its next DAX flush sends on `taken` once it holds its
    /// lines, then waits for `resume` before the first CLWB.
    pub(crate) fn pause_next_flush(taken: Sender<()>, resume: Receiver<()>) {
        PAUSE.with(|pause| *pause.borrow_mut() = Some((taken, resume)));
    }
    pub(super) fn after_take() {
        if let Some((taken, resume)) = PAUSE.with(|pause| pause.borrow_mut().take()) {
            taken.send(()).unwrap();
            resume.recv().unwrap();
        }
    }
}

/// Unit-test PMEM flush failures, per thread: the pretend mode's flush never
/// fails, and on x86_64 neither does CLWB, so the failure paths of its
/// callers are reached only through this.
#[cfg(test)]
pub(crate) mod pmem_flush_fault_for_test {
    use crate::prelude::*;
    use core::cell::Cell;
    std::thread_local! {
        /// The non-empty flushes left until the one that fails; 0 is none.
        static COUNTDOWN: Cell<usize> = const { Cell::new(0) };
    }
    /// Clears a pending fault when dropped.
    #[must_use]
    pub(crate) struct FaultGuard(());
    impl Drop for FaultGuard {
        fn drop(&mut self) {
            COUNTDOWN.with(|countdown| countdown.set(0));
        }
    }
    /// Make the `nth` non-empty `PersistEngine::flush` from now on this
    /// thread fail, once, before it writes anything back.
    pub(crate) fn fail_nth(nth: usize) -> FaultGuard {
        assert!(nth > 0);
        COUNTDOWN.with(|countdown| countdown.set(nth));
        FaultGuard(())
    }
    pub(super) fn check() -> Result<()> {
        let fail = COUNTDOWN.with(|countdown| match countdown.get() {
            0 => false,
            n => {
                countdown.set(n - 1);
                n == 1
            }
        });
        ensure!(!fail, "injected PMEM flush fault");
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PersistFlushKind {
    NoopResearch,
    X86Clwb,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PersistEngine {
    mode: PersistenceMode,
    flush_kind: PersistFlushKind,
}

impl PersistEngine {
    pub(crate) fn for_mode(mode: PersistenceMode) -> Result<Self> {
        let flush_kind = match mode {
            PersistenceMode::ResearchPretendDaxPmem => PersistFlushKind::NoopResearch,
            PersistenceMode::RequireDaxPmem => hardware_flush_kind()?,
            PersistenceMode::RequireCxlPmem => {
                ensure!(
                    cfg!(feature = "transaction-storage-cxl"),
                    "CXL PMEM persistence requires transaction-storage-cxl"
                );
                hardware_flush_kind()?
            }
        };
        Ok(Self { mode, flush_kind })
    }

    pub(crate) fn mode(&self) -> PersistenceMode {
        self.mode
    }

    pub(crate) fn flush(&self, ptr: core::ptr::NonNull<u8>, len: usize) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        #[cfg(test)]
        pmem_flush_fault_for_test::check()?;
        #[cfg(test)]
        pmem_flush_counters_for_test::record(len);
        match self.flush_kind {
            PersistFlushKind::NoopResearch => Ok(()),
            PersistFlushKind::X86Clwb => unsafe { flush_clwb_range(ptr, len) },
        }
    }

    /// SFENCE (nothing in research mode), then advance the calling thread's
    /// fence clock: the lines its flushes took are durable and no longer in
    /// flight for other threads' flushes (`dirty_lines`).
    pub(crate) fn fence(&self) -> Result<()> {
        match self.flush_kind {
            PersistFlushKind::NoopResearch => {}
            PersistFlushKind::X86Clwb => unsafe { sfence()? },
        }
        dirty_lines::thread_fenced();
        Ok(())
    }

    #[cfg(target_arch = "x86_64")]
    pub(crate) fn hardware_flush_available() -> bool {
        let leaf = core::arch::x86_64::__cpuid_count(7, 0);
        leaf.ebx & (1 << 24) != 0
    }

    #[cfg(not(target_arch = "x86_64"))]
    pub(crate) fn hardware_flush_available() -> bool {
        false
    }
}

fn hardware_flush_kind() -> Result<PersistFlushKind> {
    #[cfg(target_arch = "x86_64")]
    {
        if PersistEngine::hardware_flush_available() {
            return Ok(PersistFlushKind::X86Clwb);
        }
        bail!("DAX PMEM requires CLWB support for real DAX PMEM mode");
    }

    #[cfg(not(target_arch = "x86_64"))]
    bail!("DAX PMEM is unsupported on this target until a PMEM flush implementation exists")
}

#[cfg(target_arch = "x86_64")]
unsafe fn flush_clwb_range(ptr: core::ptr::NonNull<u8>, len: usize) -> Result<()> {
    let start = ptr.as_ptr() as usize;
    let end = start
        .checked_add(len)
        .context("pmem flush range overflow")?;
    let mut cursor = start & !(PMEM_CACHE_LINE_SIZE - 1);

    // Keep ordinary stores ordered before the persistence flush loop. Rust
    // `asm!` is side-effecting unless marked `pure`/`nomem`/`readonly`; the
    // compiler fences make the intended PMEM publication boundary explicit.
    compiler_fence(Ordering::SeqCst);
    while cursor < end {
        unsafe {
            core::arch::asm!(
                "clwb [{}]",
                in(reg) cursor as *const u8,
                options(nostack, preserves_flags)
            );
        }
        cursor = cursor
            .checked_add(PMEM_CACHE_LINE_SIZE)
            .context("pmem flush cursor overflow")?;
    }
    compiler_fence(Ordering::SeqCst);
    Ok(())
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn flush_clwb_range(_ptr: core::ptr::NonNull<u8>, _len: usize) -> Result<()> {
    bail!("DAX PMEM CLWB flush is unsupported on this target")
}

#[cfg(target_arch = "x86_64")]
unsafe fn sfence() -> Result<()> {
    compiler_fence(Ordering::SeqCst);
    unsafe {
        core::arch::asm!("sfence", options(nostack, preserves_flags));
    }
    compiler_fence(Ordering::SeqCst);
    Ok(())
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn sfence() -> Result<()> {
    bail!("DAX PMEM SFENCE is unsupported on this target")
}

#[cfg(test)]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PWRegionHeader {
    pub block_table: u64,
    pub sentinels: u64,
    pub num_blocks: u64,
    pub num_bytes: u64,
    pub num_descs: u64,
    pub metadata: u64,
    pub metadata_descs: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MetaDataDesc {
    pub kind: u64,
    pub fixed_bytes: u32,
    pub unit_size: u32,
    pub bytes_per_unit: u32,
    padding: u32,
    pub offset: u64,
}

impl MetaDataDesc {
    const BYTE_LEN: usize = 32;

    pub(crate) fn as_bytes(&self) -> [u8; Self::BYTE_LEN] {
        let mut bytes = [0u8; Self::BYTE_LEN];
        bytes[0..8].copy_from_slice(&self.kind.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.fixed_bytes.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.unit_size.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.bytes_per_unit.to_le_bytes());
        bytes[20..24].copy_from_slice(&self.padding.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.offset.to_le_bytes());
        bytes
    }

    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == Self::BYTE_LEN,
            "transactional metadata descriptor length mismatch"
        );
        let desc = Self {
            kind: u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            fixed_bytes: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            unit_size: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            bytes_per_unit: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
            padding: u32::from_le_bytes(bytes[20..24].try_into().unwrap()),
            offset: u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
        };
        ensure!(
            desc.padding == 0,
            "transactional metadata descriptor padding must be zero"
        );
        Ok(desc)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct BlockEntry {
    pub list_num: i16,
    pub used: u8,
    padding: [u8; 5],
    pub prev: i64,
    pub next: i64,
    pub list_prev: i64,
    pub list_next: i64,
}

#[cfg(test)]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ChunkHeader {
    pub offset: u64,
    pub limit: u64,
    pub chunk_limit: u64,
    pub linemarks: u64,
}

#[repr(i16)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ListKind {
    Metadata = -1,
    Used = -3,
    #[cfg(test)]
    SmallFree = 0,
    LargeFree = 1,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct LineMark {
    pub mark: u8,
}

pub(crate) const IMMIX_LINE_MARK_RESET_VALUE: u8 = 0;
#[cfg(test)]
pub(crate) const LINE_FREE: u8 = 0;
#[cfg(test)]
pub(crate) const LINE_MARKED: u8 = 1;

/// The byte seam shared by recovery, the persistent collector and the object
/// heap: read access to a mapped region (and the forwarding-cell primitives
/// of the offset moving epoch) without the log's lock. Held as
/// `Arc<dyn MappedRegionSource>` (manual M00 0.1.2): `FileBackedMapping` (file
/// and DAX), `CompositeMappedRegionSource` (region sets), `RecordBytesSource`
/// (retained views) and test sources. No `Selected*` alias: the source is
/// chosen per record at run time. A native region hands out its source
/// through [`BlockRegionBackend::mapped_region_source`] (a metadata clone of
/// its `FileBackedMapping`; DAX regions reuse the wrapped file mapping).
/// Callers: recovery's record and frame readers, the persistent collector's
/// mapped GC reader (`MappedGcReadBackend`), the object heap's borrowed reads,
/// and, under `transaction-address-offset`, the direct-address forwarding
/// chain (`persist/direct_address.rs`, `state/direct_chain_install.rs`).
///
/// # Implementing
///
/// Provide `with_mapped_slice`. Every other member is provided: the
/// identity, pin and cell-write defaults refuse (or return `None`/`false`)
/// for a source without a native backing, which keeps the callers on their
/// locked read fallback; `load_rebuildable_forward_cell` reads through
/// `with_mapped_slice` by default. A source over a native
/// mapping overrides the identity members (`storage_coordination_key`,
/// `storage_coordination_key_for_range`, `backing_lifetime_pin`) and, for the
/// moving epoch, the forwarding-cell members. Object-safe; do not reorder
/// members. Checklist: component manual M04 4.7, case B.
pub(crate) trait MappedRegionSource: core::fmt::Debug + Send + Sync {
    // ---- Borrowed reads and forwarding cells ----
    /// Optionally pin a bounded range in an independently owned native mapping.
    /// This cold acquisition preserves an address, not payload immutability or
    /// source liveness. Only a reader retaining actual User admission and a
    /// committed immutable payload certificate may invoke the unsafe decoder.
    /// Composite sources must translate a range into one physical backing;
    /// unsupported sources return None and retain the locked read fallback.
    fn pin_immutable_range(
        &self,
        _offset: usize,
        _len: usize,
    ) -> Result<Option<ImmutableMappedRange>> {
        Ok(None)
    }

    /// Acquire-load an authenticated, aligned live forwarding cell from a
    /// writable native allocation. Unsupported native sources retain their
    /// existing protected byte-callback read as the strict cold fallback.
    /// Callers must first reject old frame formats, validate the exact cell
    /// extent/alignment and retain actual User/source lifetime protection.
    /// A loaded word is a rebuildable hint, never commit/membership authority.
    fn load_rebuildable_forward_cell(&self, offset: usize) -> Result<u64> {
        ensure!(
            offset % core::mem::align_of::<AtomicU64>() == 0,
            "rebuildable forward cell is not atomically aligned"
        );
        let mut value = None;
        self.with_mapped_slice(offset, 8, &mut |bytes| {
            let bytes: [u8; 8] = bytes
                .try_into()
                .map_err(|_| crate::format_err!("forward cell callback extent mismatch"))?;
            value = Some(u64::from_le_bytes(bytes));
            Ok(())
        })?;
        value.context("forward cell source did not invoke read callback")
    }

    /// AcqRel-success / Acquire-failure CAS on an authenticated aligned cell.
    /// Expected zero is canonical append; a nonzero expected value may shorten
    /// only to an authenticated descendant. Replacement must be nonzero and
    /// changed. The caller retains exact-cell, actual source-lifetime, frame
    /// format and publication-admission proofs, and initializes the target
    /// body/membership before attempting release publication. A losing append
    /// must reprepare its immutable predecessor instead of editing a live node.
    /// This emits no flush/fence and does not grant arbitrary write authority.
    fn compare_exchange_rebuildable_forward_cell_with_owner(
        &self,
        _offset: usize,
        _expected: u64,
        _replacement: u64,
        _owner: &Arc<StorageExecutionOwner>,
    ) -> Result<bool> {
        bail!("mapped source does not support atomic forward cell compare-exchange")
    }

    /// Optionally replace a nonzero rebuildable successor if it still equals
    /// `expected`. Unsupported sources, active capture, a mismatch, or an
    /// unchanged/null word return false without writing. Actual admission and
    /// storage errors propagate. This has the same source-lease, exact-cell and
    /// publication-admission obligations as the unconditional cell store.
    /// Cells use aligned atomic CAS under shared backing-byte exclusion. Callers must
    /// release mapped-slice callbacks first. No flush or fence is issued.
    fn try_replace_rebuildable_forward_cell_with_owner(
        &self,
        _offset: usize,
        _expected: u64,
        _replacement: u64,
        _owner: &Arc<StorageExecutionOwner>,
    ) -> Result<bool> {
        Ok(false)
    }

    /// Replace an eight-byte little-endian rebuildable forwarding cache cell.
    ///
    /// Internal storage primitive only: the caller must authenticate the actual
    /// file backing, retain its source lease and direct publication admission,
    /// and validate that this range is exactly a cell outside immutable checksums
    /// and the captured application graph. This does not grant write authority
    /// for arbitrary offsets or make the cell durable authority. There is no
    /// flush/fence, append LP or version increment. `FileBackedMapping`
    /// counts the store but does not mark its line dirty: a cell never needs
    /// a write-back, since every open rebuilds the cells (`dirty_lines`).
    ///
    /// Aligned addresses use a Release atomic store under shared backing-byte
    /// exclusion. Canonical live append uses CAS instead; this unconditional
    /// primitive is for initialization/repair. Unaligned cells are rejected.
    /// Call only after releasing mapped-slice callbacks: their byte
    /// borrows hold exclusive exclusion and cannot overlap any cell write.
    /// Called only by tests (production stores go through
    /// `store_rebuildable_forward_cell_with_owner`).
    #[cfg(test)]
    fn store_rebuildable_forward_cell(&self, _offset: usize, _value: u64) -> Result<()> {
        bail!("mapped source does not support rebuildable forward cell stores")
    }

    /// Store through a metadata-only source with the explicitly supplied,
    /// already claimed execution owner from the checked runtime. Source lease,
    /// cell-boundary validation and publication admission remain caller duties.
    /// Native mutation exclusion precedes the mapping byte lock; this neither
    /// discovers an owner nor grants append/preparation rights.
    fn store_rebuildable_forward_cell_with_owner(
        &self,
        _offset: usize,
        _value: u64,
        _owner: &Arc<StorageExecutionOwner>,
    ) -> Result<()> {
        bail!("mapped source does not support owned rebuildable forward cell stores")
    }

    // ---- Backing identity ----
    /// Authenticate the actual backing and its local offset for a source range.
    /// Composite virtual offsets must resolve to a single physical segment.
    /// Called on the per-read identity checks (object heap reads, direct move
    /// install, control retirement, direct-chain recovery). `Ok(None)` (the
    /// default) means "no native backing": the caller refuses the borrowed
    /// path and keeps its locked fallback.
    fn storage_coordination_key_for_range(
        &self,
        _offset: usize,
        _len: usize,
    ) -> Result<Option<(StorageCoordinationKey, usize)>> {
        Ok(None)
    }
    /// A pin (a duplicated file descriptor) that keeps the authenticated
    /// backing alive while held; it grants no mutation rights. Read by
    /// [`BlockRegionBackend::storage_backing_pins`]'s default, by
    /// `StorageExecutionOwner::claim` callers (publication binding, the
    /// direct-address chain) and by the log's backing checks. Among the
    /// production sources only `FileBackedMapping` overrides it; the default
    /// refuses.
    fn backing_lifetime_pin(&self) -> Result<Arc<StorageBackingPin>> {
        bail!("mapped source has no authenticated backing lifetime pin")
    }
    /// The `(device, inode)` key of the whole backing. Callers compare it with
    /// an expected key before trusting the source's bytes: recovery's
    /// certificate and control readers, control linear and GC-copy
    /// publication, the direct-address chain, and `Store` reopen (linear
    /// rollback must not overlap the log's backing); a mismatch is refused.
    /// Among the production sources only `FileBackedMapping` overrides it;
    /// the default refuses, so a source without a backing is never matched.
    fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        bail!("mapped source has no authenticated backing identity")
    }

    // ---- Reads ----
    /// Run `f` on the mapped bytes `[offset, offset + len)`, borrowed in place
    /// where the source allows it. `f` must not call back into the source.
    /// The one required member, and the read every other default falls back
    /// on. `FileBackedMapping` holds its remap lock for the whole callback
    /// and, under `transaction-address-offset`, the backing's exclusive
    /// byte-access lock too (so no forwarding-cell write overlaps);
    /// `CompositeMappedRegionSource` routes a range to exactly one segment
    /// and refuses one that spans two; `RecordBytesSource` serves one record
    /// held in memory. An out-of-range request is an error, never a short slice.
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()>;
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct SyntheticRecoveredWinnerSource {
    bytes: std::sync::Mutex<Vec<u8>>,
}

#[cfg(test)]
pub(crate) type SyntheticRecoveredWinnerSourceHandle = Arc<SyntheticRecoveredWinnerSource>;

#[cfg(test)]
impl MappedRegionSource for SyntheticRecoveredWinnerSource {
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let bytes = self
            .bytes
            .lock()
            .expect("synthetic recovered winner source lock poisoned");
        let end = offset
            .checked_add(len)
            .context("synthetic recovered winner slice range overflow")?;
        ensure!(
            end <= bytes.len(),
            "synthetic recovered winner slice range out of bounds"
        );
        f(&bytes[offset..end])
    }
}

#[cfg(test)]
pub(crate) fn new_synthetic_recovered_winner_source_for_test()
-> SyntheticRecoveredWinnerSourceHandle {
    Arc::new(SyntheticRecoveredWinnerSource::default())
}

#[cfg(test)]
pub(crate) fn register_synthetic_recovered_winner_data_record_for_test(
    source: &SyntheticRecoveredWinnerSourceHandle,
    bytes: &[u8],
) -> usize {
    let mut stored = source
        .bytes
        .lock()
        .expect("synthetic recovered winner source lock poisoned");
    let offset = stored.len();
    stored.extend_from_slice(bytes);
    offset
}

#[cfg(test)]
pub(crate) fn synthetic_recovered_winner_source_for_test(
    source: &SyntheticRecoveredWinnerSourceHandle,
) -> Arc<dyn MappedRegionSource> {
    source.clone() as Arc<dyn MappedRegionSource>
}

/// Chunk allocation and block metadata over one region image: what the
/// transactional linear memory and the log's region types build on
/// (`VMemoryBlockRegion`, `FileBackedMemoryBlockRegion`, `DaxPmemBlockRegion`,
/// linear-region sets, read-only projections). Used through generics and
/// `&dyn` views.
///
/// Implemented by the three native region types above, the linear-memory
/// backends `FileBackedLinearRegion` and `CompositeLinearRegion`
/// (`linear_region.rs`, no block table), the read-only
/// `ProjectedBlockRegion` and `MappedGcReadBackend`, and test wrappers. No
/// `Selected*` alias: the region type follows the run-time storage
/// configuration (M04 4.4). Callers: `BlockRegionBackendView` (a
/// `&dyn BlockRegionBackend`, read by recovery, GC discovery and retirement,
/// control reservation and append receipts) and `MappedLinearRegion` (a
/// `Box<dyn LinearRegionBackend>`, for transactional linear memory). The
/// image layout and the TRG5 rules these members keep: M04 4.2.
///
/// # Implementing
///
/// Provide the geometry (`block_size`, `num_blocks`, `bytes_len`,
/// `line_mark_count`), `alloc_chunk` (a contiguous run; on a region with a
/// block table its metadata is durably `Active` before it returns) and the
/// byte primitives (`read`, `write`, `flush`, `fence`, with
/// `DurableMappedBytes`' contracts). A persistent backend leaves
/// `volatile_replay_incarnation` `None`, exposes `block_meta` and
/// `mapped_region_source`, and, if it can grow, `grow_to_blocks`. Checklist:
/// component manual M04 4.7, case B.
pub(crate) trait BlockRegionBackend: Sync {
    // ---- Identity and geometry ----
    /// Explicit process-local identity for a backend without durable storage.
    /// Persistent backends must leave this absent; corrupt headers cannot opt
    /// into volatile replay or bypass strict storage-format validation.
    /// Read by `BlockRegionBackendView::replay_incarnation` (replay) and the
    /// append receipt's region identity: `Some` is used as is, `None` makes
    /// them read the `RegionHeader`'s incarnation. Only `VMemoryBlockRegion`
    /// (and a recovery test wrapper) returns `Some`.
    fn volatile_replay_incarnation(&self) -> Option<StorageIncarnation> {
        None
    }
    /// Bytes per block: `BLOCK_SIZE` for every production backend. Readers
    /// use it to turn block indices into byte offsets (`block_offset`) and
    /// to check a mapped header's `block_size` field.
    fn block_size(&self) -> usize;
    /// Blocks in the region, metadata blocks included; the bound for every
    /// block index passed to `block_meta` and `alloc_chunk`. A read-only
    /// projection reports the projected table's length.
    fn num_blocks(&self) -> usize;
    /// Bytes of the whole image: the bound for `read`, `write` and `flush`.
    /// For a linear-memory backend it is the backing's mapped length, which
    /// may exceed the payload exposed to the guest.
    fn bytes_len(&self) -> usize;
    /// Immix line marks in the whole region (not per block): the native
    /// regions' line-mark table length, `num_blocks * BLOCK_SIZE /
    /// IMMIX_LINE_SIZE` for the linear file region, and 0 for the read-only
    /// views. Read by `CompositeLinearRegion` (the sum of its children) and
    /// a linear-region test accessor.
    fn line_mark_count(&self) -> usize;

    // ---- Allocation and block metadata ----
    /// Allocate a contiguous chunk of `block_count` blocks. On the native
    /// persistent regions it is an `ObjectData` chunk (owner 0) whose
    /// metadata is durably `Active` (body staged and fenced, then the gate
    /// word) before it returns; `VMemoryBlockRegion` does the same in RAM;
    /// `FileBackedLinearRegion` bumps a cursor (no block table); the
    /// composite and read-only views refuse. Called when a linear-memory
    /// region is created, to take its payload chunk (`linear_region.rs`). An
    /// error means no contiguous free run fits.
    fn alloc_chunk(&mut self, block_count: usize) -> Result<RegionChunk>;
    /// The metadata of `block`, through `BlockRegionBackendView::block_meta`
    /// (recovery, GC discovery, retirement checks). The native regions return
    /// their allocator's RAM copy of the block table, not a fresh read of the
    /// mapping (`PersistentGcRegion::gc_block_meta` reads the mapping);
    /// `MappedGcReadBackend` reads the mapped table after rechecking the
    /// header. The default refuses: a backend without a block table.
    fn block_meta(&self, _block: u32) -> Result<BlockMeta> {
        bail!("transactional block region backend does not expose block metadata")
    }
    /// Metadata of every block, in block order. Backends that can read the
    /// block table in one pass override this; whole-region scans use it
    /// (recovery's control inventory, through `BlockRegionBackendView`). The
    /// default calls `block_meta` per block; `MappedGcReadBackend` overrides
    /// it with one header check and one table read.
    fn block_metas(&self) -> Result<Vec<BlockMeta>> {
        (0..self.num_blocks())
            .map(|block| self.block_meta(u32::try_from(block)?))
            .collect()
    }

    // ---- Bytes ----
    /// Run `f` on `[offset, offset + len)`: the borrowed read
    /// `BlockRegionBackendView::with_mapped_slice` exposes for record payload
    /// scans (recovery); headers go through `read`. The default copies through `read`;
    /// `VMemoryBlockRegion` and the native regions borrow in place (the
    /// native ones through their mapping's `with_mapped_slice`, so the same
    /// locks apply). `f` must not call back into the backend.
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let bytes = self.read(offset, len)?;
        f(&bytes)
    }
    /// Copy `[offset, offset + len)` out of the image: the bytes as last
    /// written, durable or not. Bounds-checked against `bytes_len`. The
    /// linear-memory read path (`MappedLinearRegion::read`) and the view's
    /// header reads come here.
    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>>;
    /// Copy `bytes` into the image at `offset`; visible at once, durable only
    /// after `flush` of the range and a later `fence` (the
    /// `DurableMappedBytes` contract). Called by `MappedLinearRegion::write`
    /// for guest linear memory. The read-only views refuse.
    fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()>;
    /// Start write-back of `[offset, offset + len)`; durable after a later
    /// `fence`. `VMemoryBlockRegion` only bounds-checks; the native and
    /// linear file regions forward to their mapping; `CompositeLinearRegion`
    /// splits the range across children and remembers which it touched.
    fn flush(&self, offset: usize, len: usize) -> Result<()>;
    /// Complete and order every earlier flush: after it returns, flushed
    /// bytes are durable. A no-op on `VMemoryBlockRegion`;
    /// `CompositeLinearRegion` fences only the children flushed since the
    /// last fence and keeps the rest marked when one fails.
    fn fence(&self) -> Result<()>;

    // ---- Growth and backing ----
    /// Make the backing at least `new_len` bytes long, before the payload is
    /// grown. Called by `MappedLinearRegion::reserve_capacity` ahead of
    /// `grow_linear_payload_to_blocks`. `FileBackedLinearRegion` remaps its
    /// file (shrinking refused); `CompositeLinearRegion` only checks the
    /// configured capacity; `DaxPmemBlockRegion` accepts it as a no-op (it
    /// grows in `grow_linear_payload_to_blocks`). The default refuses.
    fn resize_bytes(&mut self, _new_len: usize) -> Result<()> {
        bail!("transactional block region backend cannot resize bytes")
    }
    /// The region's mapped source, for reads outside the region's lock
    /// (`BlockRegionBackendView::mapped_region_source`, the durable log's
    /// `cloned_mapped_region_source`, GC copy, direct moves, publication
    /// binding). The native regions return a metadata clone of their
    /// `FileBackedMapping` (same backing, no owner or store history);
    /// `MappedGcReadBackend` returns the source it wraps. `None` (the
    /// default: volatile, linear and projected regions) sends callers to
    /// their locked fallback.
    fn mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>> {
        None
    }
    /// Pins that keep the region's backing files alive, for execution-owner
    /// claims and backing-identity checks (`TMemory` linear storage against
    /// the log's backing, shared granule counters). The default derives one
    /// pin from `mapped_region_source`, none without one;
    /// `FileBackedLinearRegion` pins its mapping and `CompositeLinearRegion`
    /// collects its children's pins.
    fn storage_backing_pins(&self) -> Result<Vec<Arc<StorageBackingPin>>> {
        match self.mapped_region_source() {
            Some(source) => Ok(vec![source.backing_lifetime_pin()?]),
            None => Ok(Vec::new()),
        }
    }

    /// Grow the region to `new_block_count` blocks in total, returning the
    /// added run as a chunk, or `None` when the count is unchanged; shrinking
    /// is an error. Overridden by `VMemoryBlockRegion`, the two native regions
    /// (remap and extend the block table) and `FileBackedLinearRegion` (no
    /// unallocated gap allowed before the new run). Reached in production
    /// through `grow_linear_payload_to_blocks`'s default; the default refuses.
    fn grow_to_blocks(&mut self, _new_block_count: usize) -> Result<Option<RegionChunk>> {
        bail!("transactional block region backend cannot grow")
    }
    /// Grow a linear-memory region's payload to `new_payload_block_count`
    /// blocks, returning the newly exposed chunk (`None` if unchanged).
    /// Called by `MappedLinearRegion::reserve_capacity` (durable `TMemory`
    /// capacity growth, `reserve_capacity_to_pages`), which appends the chunk
    /// to its chunk list. The default is `grow_to_blocks`;
    /// `DaxPmemBlockRegion` overrides it to count payload blocks after its
    /// reserved metadata blocks and to grow its one payload chunk
    /// crash-safely; `CompositeLinearRegion` exposes more of its fixed
    /// configured capacity.
    fn grow_linear_payload_to_blocks(
        &mut self,
        new_payload_block_count: usize,
    ) -> Result<Option<RegionChunk>> {
        self.grow_to_blocks(new_payload_block_count)
    }
}

/// Read-only preflight of the fully planned allocation/retirement image: a
/// `BlockRegionBackend` whose block table is a planned copy while every byte
/// (header, chunk headers, records) is read from the physical region.
///
/// **Selected by:** nothing configurable. The native regions' allocator
/// rebuild (`rebuild_state_from_image` of `DaxPmemBlockRegion` and
/// `FileBackedMemoryBlockRegion`) builds one over its own view and the
/// projected metadata, and validates the append policy against it
/// (`prepare_policy_refresh_from`) before the first repair write.
///
/// **Compared with siblings:** like `MappedGcReadBackend` it is a read-only
/// view, but it substitutes metadata instead of reading it, and it
/// deliberately exposes no mapped source, so validation cannot silently
/// rebuild a physical reader and bypass the projection. It grants no replay
/// authority.
///
/// **State:** two borrows, fixed for its lifetime; no locks of its own.
///
/// **Hot path:** cold (allocator rebuilds only). Reads go through the
/// physical view's locks; `block_meta` is a slice index.
///
/// Manual: M04 4.1 (`BlockRegionBackend`), 4.2 (TRG5 persistence rules).
struct ProjectedBlockRegion<'a, 'view> {
    /// The region being rebuilt; header and payload bytes come from it.
    physical: &'a BlockRegionBackendView<'view>,
    /// The planned block table, one entry per block: allocation and
    /// retirement repairs applied. Its length is `num_blocks`.
    metas: &'a [BlockMeta],
}
impl BlockRegionBackend for ProjectedBlockRegion<'_, '_> {
    fn block_size(&self) -> usize {
        self.physical.block_size()
    }
    fn num_blocks(&self) -> usize {
        self.metas.len()
    }
    fn bytes_len(&self) -> usize {
        self.physical.bytes_len()
    }
    fn line_mark_count(&self) -> usize {
        0
    }
    fn block_meta(&self, block: u32) -> Result<BlockMeta> {
        self.metas
            .get(block as usize)
            .copied()
            .context("projected block metadata out of bounds")
    }
    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        self.physical.read(offset, len)
    }
    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        self.physical.with_mapped_slice(offset, len, f)
    }
    fn alloc_chunk(&mut self, _: usize) -> Result<RegionChunk> {
        bail!("read-only projected allocation")
    }
    fn write(&mut self, _: usize, _: &[u8]) -> Result<()> {
        bail!("read-only projected allocation")
    }
    fn flush(&self, _: usize, _: usize) -> Result<()> {
        bail!("read-only projected allocation")
    }
    fn fence(&self) -> Result<()> {
        bail!("read-only projected allocation")
    }
}

fn apply_allocation_repair(
    region: &mut impl PersistentGcRegion,
    plan: &allocation_repair::Plan,
) -> Result<()> {
    for (block, meta) in plan.actions() {
        region.gc_write_block_meta(block, meta)?;
    }
    for extent in plan.extents() {
        region
            .gc_flush_block_meta_range(extent.chunk_start as usize, extent.chunk_blocks as usize)?;
    }
    if !plan.extents().is_empty() {
        region.gc_fence()?;
    }
    Ok(())
}

pub(crate) use super::durable_log::RecoveredGcRecord;
pub(crate) use super::durable_log::{
    BlockKind as GcBlockKind, TxDataRecordHeader as GcDataRecordHeader,
    TxDataRecordRole as GcDataRecordRole,
};
pub(crate) use super::durable_log::{
    BlockMeta as DirectBlockMeta, DATA_CHUNK_MAGIC as DIRECT_DATA_CHUNK_MAGIC,
    DataChunkHeader as DirectDataChunkHeader,
};
pub(crate) use super::durable_log::RegionHeader as DirectRegionHeader;

/// The User adapter reads fresh published geometry without reconstructing a
/// GC backend. Apply the native image's canonical fixed metadata layout too;
/// capacity alone cannot authorize a caller-selected block table.
pub(crate) fn validate_direct_region_geometry(header: DirectRegionHeader) -> Result<()> {
    let blocks = usize::try_from(header.num_blocks)?;
    ensure!(
        header.magic == REGION_MAGIC
            && header.storage_incarnation.is_valid()
            && header.block_size as usize == BLOCK_SIZE
            && header.block_table_start_block == BLOCK_TABLE_START_BLOCK
            && header.block_table_block_count == block_table_block_count(blocks)?
            && header.metadata_descs_start_block == metadata_desc_start_block(blocks)?
            && header.metadata_descs_block_count == METADATA_DESC_BLOCK_COUNT
            && header.num_descs == 1,
        "direct user region has noncanonical metadata geometry"
    );
    Ok(())
}

/// An owned, read-only `BlockRegionBackend` over a region's mapped source,
/// usable while the log is mutably borrowed or its lock released: block
/// metadata is decoded from the mapped block table, not from an allocator's
/// RAM copy.
///
/// **Selected by:** nothing configurable. Built by `from_view` from a native
/// region's view wherever a reader must not hold the region: the durable
/// log's `gc_reader_regions` (paged GC reads, control capture, the offset
/// address space), GC log stabilization, small-batch GC copy, object-table
/// chunk cleanup and recovery's nonobject sources. Fails for a region
/// without a mapped source (volatile, linear, projected).
///
/// **Compared with siblings:** the native regions answer `block_meta` from
/// RAM; this view rechecks the mapped `RegionHeader` (magic, block size,
/// block count) and reads the table entry on every call, and overrides
/// `block_metas` to read the whole table in one borrow. `ProjectedBlockRegion`
/// substitutes metadata instead. Writes, flushes, fences and allocation
/// refuse.
///
/// **State:** the source and the geometry captured at construction. The
/// caller retains quiescent admission; a geometry change (growth) makes
/// `block_meta` fail rather than return stale data. Plain `read` does not
/// revalidate.
///
/// **Hot path:** each `read` allocates a `Vec` and takes the source's mapped
/// borrow (for `FileBackedMapping`: the remap lock and, under
/// `transaction-address-offset`, the backing's exclusive `mapping_bytes`
/// lock); `block_meta` costs two such reads. Used on GC and recovery paths,
/// not per transaction.
///
/// Manual: M04 4.1 (`BlockRegionBackend`).
#[derive(Clone, Debug)]
pub(crate) struct MappedGcReadBackend {
    /// The region's mapped bytes (a metadata clone of its `FileBackedMapping`
    /// for a single region); also returned by `mapped_region_source`.
    source: Arc<dyn MappedRegionSource>,
    /// Bytes per block at construction (`BLOCK_SIZE`); checked against the
    /// mapped header on every metadata read.
    block_size: usize,
    /// Block count at construction; bounds `block_meta` and must equal the
    /// mapped header's `num_blocks`.
    num_blocks: usize,
}

impl MappedGcReadBackend {
    pub(crate) fn from_view(view: &BlockRegionBackendView<'_>) -> Result<Self> {
        Ok(Self {
            source: view
                .mapped_region_source()
                .context("GC reader requires mapped storage")?,
            block_size: view.block_size(),
            num_blocks: view.num_blocks(),
        })
    }
}

impl BlockRegionBackend for MappedGcReadBackend {
    fn mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>> {
        Some(self.source.clone())
    }
    fn block_size(&self) -> usize {
        self.block_size
    }
    fn num_blocks(&self) -> usize {
        self.num_blocks
    }
    fn bytes_len(&self) -> usize {
        self.num_blocks * self.block_size
    }
    fn line_mark_count(&self) -> usize {
        0
    }
    fn alloc_chunk(&mut self, _: usize) -> Result<RegionChunk> {
        bail!("read-only GC mapping")
    }
    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        let mut result = None;
        self.source.with_mapped_slice(offset, len, &mut |bytes| {
            result = Some(bytes.to_vec());
            Ok(())
        })?;
        result.context("GC mapping callback did not return bytes")
    }
    /// Rechecks the mapped `RegionHeader` against the captured geometry,
    /// then decodes the mapped table entry: two mapped reads per call.
    fn block_meta(&self, block: u32) -> Result<BlockMeta> {
        ensure!(
            (block as usize) < self.num_blocks,
            "GC reader block outside region"
        );
        let header = RegionHeader::from_bytes(self.read(0, size_of::<RegionHeader>())?)?;
        ensure!(
            header.magic == REGION_MAGIC
                && header.block_size as usize == self.block_size
                && header.num_blocks as usize == self.num_blocks,
            "GC reader region header changed"
        );
        let offset = header.block_table_start_block as usize * self.block_size
            + block as usize * BlockMeta::BYTE_LEN;
        BlockMeta::from_bytes(self.read(offset, BlockMeta::BYTE_LEN)?)
    }
    /// One header check and one block-table read, instead of two locked
    /// mapped reads per block. Same checks and bytes as `block_meta`.
    fn block_metas(&self) -> Result<Vec<BlockMeta>> {
        let header = RegionHeader::from_bytes(self.read(0, size_of::<RegionHeader>())?)?;
        ensure!(
            header.magic == REGION_MAGIC
                && header.block_size as usize == self.block_size
                && header.num_blocks as usize == self.num_blocks,
            "GC reader region header changed"
        );
        let offset = (header.block_table_start_block as usize)
            .checked_mul(self.block_size)
            .context("GC reader block table offset overflow")?;
        let len = self
            .num_blocks
            .checked_mul(BlockMeta::BYTE_LEN)
            .context("GC reader block table length overflow")?;
        let mut metas = Vec::with_capacity(self.num_blocks);
        self.source.with_mapped_slice(offset, len, &mut |table| {
            for entry in table.chunks_exact(BlockMeta::BYTE_LEN) {
                metas.push(BlockMeta::from_bytes(entry)?);
            }
            Ok(())
        })?;
        ensure!(
            metas.len() == self.num_blocks,
            "GC reader block table is truncated"
        );
        Ok(metas)
    }
    fn write(&mut self, _: usize, _: &[u8]) -> Result<()> {
        bail!("read-only GC mapping")
    }
    fn flush(&self, _: usize, _: usize) -> Result<()> {
        bail!("read-only GC mapping")
    }
    fn fence(&self) -> Result<()> {
        bail!("read-only GC mapping")
    }
}

/// Block-metadata access and chunk retirement for the persistent collector,
/// over a native region (`FileBackedMemoryBlockRegion`, `DaxPmemBlockRegion`;
/// tests add fault-injecting wrappers). Statically dispatched; no `Selected*`
/// alias (the region type follows the storage configuration). The durable
/// log reaches it through the native regions' `DurableRegionStorage` impl
/// (control records and GC retirement, `transaction/persist.rs`), which forward
/// to the provided retirement members, and through their inherent
/// `retire_*` wrappers; the allocator-image rebuild
/// (`apply_allocation_repair`) uses the primitives directly. Retirement is
/// the post-mark maintenance of M03 3.4.7 (whole-dead chunks, control
/// retirement) and post-commit `LinearUndo`/`RedoLog` cleanup (M02 2.3.4).
/// Each provided entry point writes the `Retired` gate words, flushes the
/// metadata range and fences before it reports success
/// (`retire_chunk_for_gc` alone leaves the fence to its caller).
///
/// # Implementing
///
/// Provide the metadata primitives (`gc_view`, `gc_num_blocks`,
/// `gc_block_meta`, `gc_mark_block_large_free`, `gc_write_block_meta`,
/// `gc_flush_block_meta_range`, `gc_fence`) and the stream tails
/// (`gc_current_log_block`, `gc_current_data_chunk`); the retirement members
/// are provided on top of them and must not be overridden to retire a
/// writable tail or a reused address. Checklist: component manual M04 4.7,
/// case B.
pub(crate) trait PersistentGcRegion {
    // ---- Metadata primitives ----
    /// A read view of the whole region (`BlockRegionBackendView` over the
    /// region's `BlockRegionBackend`). The provided members read chunk
    /// headers' stream ids, the storage incarnation and the committed
    /// metadata locations through it.
    fn gc_view(&self) -> BlockRegionBackendView<'_>;
    /// Blocks in the region, metadata blocks included: the bound every
    /// provided member checks a chunk's `chunk_start + chunk_blocks` against
    /// before touching a block. Same value as `BlockRegionBackend::num_blocks`.
    fn gc_num_blocks(&self) -> usize;
    /// Read current physical allocation metadata, not only allocator caches:
    /// the native regions decode the mapped block-table entry, unlike
    /// `BlockRegionBackend::block_meta`, which returns the allocator's RAM
    /// copy. Every retirement decision (state, kind, generation, chunk
    /// identity) is made on this value.
    fn gc_block_meta(&self, block: u32) -> Result<BlockMeta>;
    /// Return `block` to the allocator's large free list. RAM-only: it resets
    /// the handle's block entry and writes nothing durable, so it must follow
    /// (or accompany, under the same guard) the durable `Retired` gate write.
    /// Called per block by `retire_chunk_for_gc` and, after the fence, by
    /// control retirement.
    fn gc_mark_block_large_free(&mut self, block: usize) -> Result<()>;
    /// The native mutation guard a retirement holds for its whole
    /// read-check-write sequence, so execution ownership is enforced and no
    /// other mutation on the backing interleaves. The native regions override
    /// it; `None` (the default) is for test regions without execution
    /// ownership.
    fn gc_mutation_guard(&self) -> Result<Option<append_policy::NativeMutationGuard>> {
        Ok(None)
    }
    /// Write `block`'s metadata under the TRG5 rule: a non-`Free` body that
    /// differs is staged and fenced first (only allowed while the block is
    /// `Free`), then the gate word is stored. Durable after
    /// `gc_flush_block_meta_range` and `gc_fence`. Retirement writes
    /// `Retired` over an unchanged body, so only the gate word changes.
    fn gc_write_block_meta(&mut self, block: usize, meta: BlockMeta) -> Result<()>;
    /// Start write-back of `count` block-table entries from block `start`;
    /// durable after a later `gc_fence`. Called once per retired chunk and
    /// per repaired extent.
    fn gc_flush_block_meta_range(&self, start: usize, count: usize) -> Result<()>;
    /// Complete and order every earlier flush (the region mapping's
    /// `fence`). The provided members call it once per batch, after all of
    /// the batch's metadata flushes and before reporting success.
    fn gc_fence(&self) -> Result<()>;
    /// The writable (appendable) log block of `stream`, if any, from the
    /// region's RAM stream state. A retirement that would hit it returns
    /// `false` instead: the tail is never retired.
    fn gc_current_log_block(&self, stream: u32) -> Option<u32>;
    /// The writable data chunk of `stream`, if any, from the region's RAM
    /// stream state. As for `gc_current_log_block`, a retirement never
    /// retires it. The native regions' `DurableRegionStorage::gc_chunk_is_writable`
    /// also reads it, so GC copy treats a stream's live tail as writable.
    fn gc_current_data_chunk(&self, stream: u32) -> Option<u32>;

    // ---- Retirement (provided) ----
    /// Retire one extent named by a control seal (`key`: incarnation, chunk,
    /// span, generation), inside the payload (a log extent is one block), of
    /// kind log, object data, linear undo or redo image, whose blocks must
    /// all still read `Active`, `Sealed`
    /// or `Retired` with exactly `kind`, `owner` and the key's generation and
    /// span; any other state is an error. Returns `false` without writing if
    /// the extent is its stream's writable tail. Otherwise writes `Retired`,
    /// flushes, fences, then frees the blocks in RAM and returns `true`
    /// (idempotent on an already retired extent). Caller holds the scoped
    /// source-retirement token and selected authority; reached through
    /// `DurableRegionStorage::retire_control_extent` (control retirement, M03
    /// 3.4.7).
    fn retire_control_extent(
        &mut self,
        key: crate::runtime::transaction::SourceKey,
        kind: GcBlockKind,
        owner: u32,
    ) -> Result<bool> {
        control_retirement::retire(self, key, kind, owner)
    }

    /// Retirement authority comes from a durable replacement and its dependency
    /// checks. Never retire a writable tail, nor match an address after reuse.
    /// Retires the whole chunk starting at `block` (a log block if `log`,
    /// else an object-data chunk) only if its physical metadata is `Active`
    /// or `Sealed`, of that kind, at `generation`, and `block` is the chunk
    /// start and not its stream's writable tail; returns `false` otherwise,
    /// writing nothing. On `true` the retirement is fenced. Called by GC
    /// page/log retirement (`persist/gc_retirement.rs`) and GC copy
    /// (`persist/gc_copy.rs`) through `DurableRegionStorage::gc_retire_generation`.
    fn gc_retire_generation(&mut self, block: u32, generation: u32, log: bool) -> Result<bool> {
        let _mutation = self.gc_mutation_guard()?;
        let kind = if log {
            BlockKind::Log
        } else {
            BlockKind::ObjectData
        };
        let meta = self.gc_block_meta(block)?;
        if !meta.is_active_or_sealed()?
            || meta.generation != generation
            || meta.kind()? != kind
            || meta.chunk_start != block
        {
            return Ok(false);
        }
        let stream = if log {
            self.gc_view().log_block_header(block)?.stream_id
        } else {
            self.gc_view().data_chunk_header(block)?.stream_id
        };
        if (log && self.gc_current_log_block(stream) == Some(block))
            || (!log && self.gc_current_data_chunk(stream) == Some(block))
        {
            return Ok(false);
        }
        // Retirement updates the entire checked chunk metadata synchronously.
        // There is no arbitrary block-count cutoff; callers must not claim a
        // bounded allocator/retirement latency from object-byte slice budgets.
        self.retire_chunk_for_gc(block, kind)?;
        self.gc_fence()?;
        Ok(true)
    }

    /// `gc_block_meta` by `usize` index (an index above `u32::MAX` is an
    /// error): the physical read the provided members use when walking a
    /// chunk's blocks. Not meant to be overridden.
    fn gc_block_meta_at(&self, block: usize) -> Result<BlockMeta> {
        self.gc_block_meta(u32::try_from(block).context("persistent GC block index overflow")?)
    }

    /// Retire the chunk at `chunk_start_block` if it is active or sealed and
    /// of `expected_kind`, after validating every span.
    /// Silently does nothing (`Ok`) when the head is in another state or
    /// kind; errors if `chunk_start_block` is not the chunk's start or any
    /// block's identity (kind, generation, extent, owner) differs from the
    /// head's, before writing anything. Then, per block, frees it in RAM and
    /// writes the `Retired` gate, and flushes the chunk's metadata range. It
    /// does not fence: every provided caller fences once after its batch. A
    /// mutation or flush error can leave a torn retirement (no resumable
    /// free protocol).
    fn retire_chunk_for_gc(
        &mut self,
        chunk_start_block: u32,
        expected_kind: BlockKind,
    ) -> Result<()> {
        let _mutation = self.gc_mutation_guard()?;
        let meta = self.gc_block_meta(chunk_start_block)?;
        if !meta.is_active_or_sealed()? || meta.kind()? != expected_kind {
            return Ok(());
        }
        ensure!(
            meta.chunk_start == chunk_start_block,
            "persistent GC retired chunk input must point at the chunk start block"
        );

        let chunk_start = usize::try_from(chunk_start_block)
            .context("persistent GC retired chunk start block overflow")?;
        let chunk_blocks = usize::try_from(meta.chunk_blocks)
            .context("persistent GC retired chunk block count overflow")?;
        let chunk_end = chunk_start
            .checked_add(chunk_blocks)
            .context("persistent GC retired chunk block range overflow")?;
        ensure!(
            chunk_blocks > 0 && chunk_end <= self.gc_num_blocks(),
            "persistent GC retired chunk metadata range is out of bounds"
        );

        // Validate EVERY span before changing even one free-list entry or
        // metadata byte. A stale head proof must not retire a reused/corrupt
        // suffix. Admission keeps this allocation cut stable through mutation.
        for block in chunk_start..chunk_end {
            let span = self.gc_block_meta_at(block)?;
            ensure!(
                span.is_active_or_sealed()?
                    && span.kind == meta.kind
                    && span.generation == meta.generation
                    && span.chunk_start == chunk_start_block
                    && span.chunk_blocks == meta.chunk_blocks
                    && span.owner_thread == meta.owner_thread,
                "persistent GC retirement span identity or generation mismatch"
            );
        }
        // Mutation/flush errors can still leave a torn retirement. This is
        // inherited synchronous behavior, not a crash-resumable free protocol.
        let retired_meta = BlockMeta {
            state: BlockState::Retired as u8,
            kind: meta.kind,
            reserved0: 0,
            generation: meta.generation,
            owner_thread: meta.owner_thread,
            chunk_start: meta.chunk_start,
            chunk_blocks: meta.chunk_blocks,
            reserved1: 0,
        };
        for block in chunk_start..chunk_end {
            self.gc_mark_block_large_free(block)?;
            self.gc_write_block_meta(block, retired_meta)?;
        }
        self.gc_flush_block_meta_range(chunk_start, chunk_blocks)
    }

    /// Retire the linear-memory undo chunks at `chunk_starts`, returning
    /// those retired.
    /// Duplicates are skipped, as are starts that are not an `Active` or
    /// `Sealed` `LinearUndo` chunk (unlike
    /// `retire_linear_undo_chunk_generation`, a `RedoLog` chunk is not
    /// retired here). One fence covers the batch. Called through the native
    /// regions' inherent wrappers by `retire_completed_linear_undo_chunks`
    /// (committed chunks not needed for loose-end rollback).
    fn retire_linear_undo_chunks<I>(&mut self, chunk_starts: I) -> Result<Vec<u32>>
    where
        I: IntoIterator<Item = u32>,
    {
        let _mutation = self.gc_mutation_guard()?;
        let mut retired = Vec::new();
        let mut seen = BTreeSet::new();
        for chunk_start_block in chunk_starts {
            if !seen.insert(chunk_start_block) {
                continue;
            }
            let meta = self.gc_block_meta(chunk_start_block)?;
            if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::LinearUndo {
                continue;
            }
            self.retire_chunk_for_gc(chunk_start_block, BlockKind::LinearUndo)?;
            retired.push(chunk_start_block);
        }

        if !retired.is_empty() {
            self.gc_fence()?;
        }

        Ok(retired)
    }

    /// Retire one linear-memory image chunk (`LinearUndo` under Zero/Undo,
    /// `RedoLog` under Redo) if its kind and generation still match. Returns
    /// `true` once retired and fenced, also for a chunk already `Retired` at
    /// that generation (a retry, which flushes and fences the retired
    /// metadata again, as `retire_control_extent` does); `false` for a `Free`
    /// chunk, a generation mismatch or another kind. Called after commit,
    /// through the durable log's `retire_committed_linear_undo_chunk`, which
    /// treats `false` as an error.
    fn retire_linear_undo_chunk_generation(
        &mut self,
        chunk_start_block: u32,
        expected_generation: u32,
    ) -> Result<bool> {
        // Undo and Redo image chunks retire the same way, once whole.
        let meta = self.gc_block_meta(chunk_start_block)?;
        let kind = meta.kind()?;
        if !matches!(kind, BlockKind::LinearUndo | BlockKind::RedoLog)
            || meta.generation != expected_generation
        {
            return Ok(false);
        }
        match meta.state()? {
            BlockState::Active | BlockState::Sealed => {
                #[cfg(test)]
                crate::runtime::transaction::cost_probe::event("retire.image_chunk");
                self.retire_chunk_for_gc(chunk_start_block, kind)?;
                self.gc_fence()?;
                Ok(true)
            }
            // A retry: the earlier attempt stored the Retired gates, but its
            // flush or fence may have failed, leaving them only in the cache.
            // Re-establish durability before reporting success.
            BlockState::Retired => {
                refence_retired_chunk(self, meta)?;
                Ok(true)
            }
            BlockState::Free => Ok(false),
        }
    }

    /// Retire the object chunks that hold records in `unreachable` and none
    /// in `reachable`, returning their start blocks.
    /// A candidate is kept if any block of it holds a reachable record or if
    /// it holds a retained record (a GC-role record, a committed non-object
    /// metadata record, or any record of the GC copy stream;
    /// `chunk_contains_retained_records`). Records must lie inside region
    /// and chunk bounds, or the call errors. One fence covers the batch. The
    /// collector's whole-dead step (M03 3.4.7), through
    /// `DurableRegionStorage::retire_whole_dead_object_chunks`.
    fn retire_whole_dead_object_chunks(
        &mut self,
        reachable: &[PersistentRecoveredRecordLocation],
        unreachable: &[PersistentRecoveredRecordLocation],
    ) -> Result<Vec<u32>> {
        let mut live_blocks = vec![false; self.gc_num_blocks()];
        for location in reachable {
            let range = data_record_block_range(
                location.data_block,
                location.data_offset,
                location.record_len,
            )?;
            ensure!(
                range.end <= self.gc_num_blocks(),
                "persistent GC reachable object record blocks exceed region bounds"
            );
            for block in range {
                live_blocks[block] = true;
            }
        }

        let mut candidate_chunks = BTreeMap::<u32, usize>::new();
        for location in unreachable {
            let record_range = data_record_block_range(
                location.data_block,
                location.data_offset,
                location.record_len,
            )?;
            ensure!(
                record_range.end <= self.gc_num_blocks(),
                "persistent GC unreachable object record blocks exceed region bounds"
            );

            let meta = self.gc_block_meta(location.data_block)?;
            if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::ObjectData {
                continue;
            }

            let chunk_start = usize::try_from(meta.chunk_start)
                .context("persistent GC retired chunk start block overflow")?;
            let chunk_blocks = usize::try_from(meta.chunk_blocks)
                .context("persistent GC retired chunk block count overflow")?;
            let chunk_end = chunk_start
                .checked_add(chunk_blocks)
                .context("persistent GC retired chunk block range overflow")?;
            ensure!(
                chunk_end <= self.gc_num_blocks(),
                "persistent GC retired chunk metadata range is out of bounds"
            );
            ensure!(
                record_range.start >= chunk_start && record_range.end <= chunk_end,
                "persistent GC recovered object record extends outside chunk metadata"
            );

            candidate_chunks.insert(meta.chunk_start, chunk_blocks);
        }

        let mut retired = Vec::new();
        let metadata_locations = if candidate_chunks.is_empty() {
            BTreeSet::new()
        } else {
            super::recovery::committed_metadata_locations(&self.gc_view())?
        };
        for (chunk_start_block, chunk_blocks) in candidate_chunks {
            let chunk_start = usize::try_from(chunk_start_block)
                .context("persistent GC retired chunk start block overflow")?;
            let chunk_end = chunk_start
                .checked_add(chunk_blocks)
                .context("persistent GC retired chunk block range overflow")?;
            if live_blocks[chunk_start..chunk_end].iter().any(|live| *live) {
                continue;
            }
            if chunk_contains_retained_records(
                &self.gc_view(),
                chunk_start_block,
                &metadata_locations,
            )? {
                continue;
            }

            let meta = self.gc_block_meta_at(chunk_start)?;
            if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::ObjectData {
                continue;
            }

            self.retire_chunk_for_gc(chunk_start_block, BlockKind::ObjectData)?;
            retired.push(chunk_start_block);
        }

        if !retired.is_empty() {
            self.gc_fence()?;
        }

        Ok(retired)
    }
}

pub(crate) struct BlockRegionBackendView<'a> {
    backend: &'a dyn BlockRegionBackend,
}

impl<'a> BlockRegionBackendView<'a> {
    pub(crate) fn new(backend: &'a dyn BlockRegionBackend) -> Self {
        Self { backend }
    }

    pub(crate) fn block_size(&self) -> usize {
        self.backend.block_size()
    }

    /// Ordinary replay supports an explicitly volatile backend. Persistent
    /// incarnation failures propagate unchanged; there is no error fallback.
    pub(crate) fn replay_incarnation(&self) -> Result<StorageIncarnation> {
        if let Some(incarnation) = self.backend.volatile_replay_incarnation() {
            ensure!(
                incarnation.is_valid(),
                "invalid volatile replay incarnation"
            );
            return Ok(incarnation);
        }
        self.storage_incarnation()
    }

    pub(crate) fn storage_incarnation(&self) -> Result<StorageIncarnation> {
        let header = RegionHeader::from_bytes(self.read(0, size_of::<RegionHeader>())?)?;
        ensure!(
            header.magic == REGION_MAGIC && header.storage_incarnation.is_valid(),
            "GC discovery requires a valid persistent region incarnation"
        );
        Ok(header.storage_incarnation)
    }

    pub(crate) fn num_blocks(&self) -> usize {
        self.backend.num_blocks()
    }

    pub(crate) fn bytes_len(&self) -> usize {
        self.backend.bytes_len()
    }

    pub(crate) fn block_magic(&self, start_block: u32) -> Result<u32> {
        let bytes = self.read_header_bytes(start_block, size_of::<u32>())?;
        Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
    }

    pub(crate) fn log_block_header(&self, start_block: u32) -> Result<LogBlockHeader> {
        LogBlockHeader::from_bytes(
            self.read_header_bytes(start_block, size_of::<LogBlockHeader>())?,
        )
    }

    pub(crate) fn data_chunk_header(&self, start_block: u32) -> Result<DataChunkHeader> {
        DataChunkHeader::from_bytes(
            self.read_header_bytes(start_block, size_of::<DataChunkHeader>())?,
        )
    }

    pub(crate) fn block_meta(&self, block: u32) -> Result<BlockMeta> {
        self.backend.block_meta(block)
    }

    pub(crate) fn block_metas(&self) -> Result<Vec<BlockMeta>> {
        self.backend.block_metas()
    }

    pub(crate) fn block_generation(&self, block: u32) -> Result<u32> {
        Ok(self.block_meta(block)?.generation)
    }

    pub(crate) fn valid_data_chunk_header(
        &self,
        start_block: u32,
    ) -> Result<Option<DataChunkHeader>> {
        let header = self.data_chunk_header(start_block)?;
        Ok((header.magic == DATA_CHUNK_MAGIC).then_some(header))
    }

    pub(crate) fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        self.backend.read(offset, len)
    }

    pub(crate) fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        self.backend.with_mapped_slice(offset, len, f)
    }

    pub(crate) fn mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>> {
        self.backend.mapped_region_source()
    }

    pub(crate) fn log_block_entries(&self, start_block: u32) -> Result<Vec<TxLogEntry>> {
        let header = self.log_block_header(start_block)?;
        ensure!(
            header.magic == LOG_BLOCK_MAGIC,
            "transactional log block {start_block} has invalid magic"
        );
        let entry_count = usize::try_from(header.entry_count)
            .context("transactional log block entry count overflow")?;
        ensure!(
            entry_count <= self.log_entry_capacity(),
            "transactional log block {start_block} entry count exceeds capacity"
        );

        let mut entries = Vec::with_capacity(entry_count);
        let mut offset = self
            .block_offset(start_block)?
            .checked_add(size_of::<LogBlockHeader>())
            .context("transactional log block entry area overflow")?;
        for _entry_index in 0..entry_count {
            let bytes = self.backend.read(offset, size_of::<TxLogEntry>())?;
            let entry = decode_tx_log_entry(bytes)?;
            #[cfg(test)]
            if crate::runtime::transaction::recovery_measurement::is_active() {
                match (self.replay_incarnation(), self.block_meta(start_block)) {
                    (Ok(inc), Ok(meta)) => {
                        crate::runtime::transaction::recovery_measurement::entry(
                            (
                                [inc.high, inc.low],
                                header.stream_id,
                                start_block,
                                meta.generation,
                                _entry_index as u32,
                            ),
                            false,
                            entry.validate_crc32(),
                        )
                    }
                    _ => crate::runtime::transaction::recovery_measurement::native(|_, valid| {
                        *valid = false
                    }),
                }
            }
            entries.push(entry);
            offset = offset
                .checked_add(size_of::<TxLogEntry>())
                .context("transactional log block entry offset overflow")?;
        }
        Ok(entries)
    }

    /// Read one entry without allocating or reading a complete log block.
    pub(crate) fn log_block_entry(&self, start_block: u32, index: u32) -> Result<TxLogEntry> {
        let header = self.log_block_header(start_block)?;
        ensure!(
            header.magic == LOG_BLOCK_MAGIC
                && header.entry_count as usize <= self.log_entry_capacity()
                && index < header.entry_count,
            "invalid addressed log entry"
        );
        let offset = self
            .block_offset(start_block)?
            .checked_add(size_of::<LogBlockHeader>())
            .and_then(|offset| offset.checked_add(index as usize * size_of::<TxLogEntry>()))
            .context("addressed log entry offset overflow")?;
        let entry = decode_tx_log_entry(self.backend.read(offset, size_of::<TxLogEntry>())?)?;
        #[cfg(test)]
        if crate::runtime::transaction::recovery_measurement::is_active() {
            match (self.replay_incarnation(), self.block_meta(start_block)) {
                (Ok(inc), Ok(meta)) => {
                    crate::runtime::transaction::recovery_measurement::addressed_entry(
                        (
                            [inc.high, inc.low],
                            header.stream_id,
                            start_block,
                            meta.generation,
                            index,
                        ),
                        entry.validate_crc32(),
                    )
                }
                _ => crate::runtime::transaction::recovery_measurement::native(|_, valid| {
                    *valid = false
                }),
            }
        }
        Ok(entry)
    }

    fn last_stream_log_entry(
        &self,
        stream_id: u32,
        current_block: Option<u32>,
    ) -> Result<Option<TxLogEntry>> {
        if let Some(block) = current_block {
            let header = self.log_block_header(block)?;
            ensure!(header.stream_id == stream_id, "last log stream mismatch");
            if header.entry_count > 0 {
                return Ok(Some(self.log_block_entry(block, header.entry_count - 1)?));
            }
        } else {
            return Ok(None);
        }
        let mut latest = None;
        for block in 0..self.num_blocks() {
            let block = u32::try_from(block)?;
            let meta = self.block_meta(block)?;
            if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::Log {
                continue;
            }
            let header = self.log_block_header(block)?;
            if header.stream_id == stream_id
                && header.entry_count > 0
                && latest.is_none_or(|(sequence, _)| header.block_seq > sequence)
            {
                latest = Some((header.block_seq, block));
            }
        }
        match latest {
            Some((_, block)) => {
                let count = self.log_block_header(block)?.entry_count;
                Ok(Some(self.log_block_entry(block, count - 1)?))
            }
            None => Ok(None),
        }
    }

    fn log_entry_capacity(&self) -> usize {
        (self.block_size() - size_of::<LogBlockHeader>()) / size_of::<TxLogEntry>()
    }

    fn block_offset(&self, block: u32) -> Result<usize> {
        let block = usize::try_from(block).context("transactional block index overflow")?;
        ensure!(
            block < self.num_blocks(),
            "transactional block index out of bounds"
        );
        block
            .checked_mul(self.block_size())
            .context("transactional block offset overflow")
    }

    fn read_header_bytes(&self, start_block: u32, len: usize) -> Result<Vec<u8>> {
        self.backend.read(self.block_offset(start_block)?, len)
    }
}

fn decode_tx_log_entry(bytes: impl AsRef<[u8]>) -> Result<TxLogEntry> {
    TxLogEntry::from_bytes(bytes)
}

fn block_kind_for_data_record(bytes: &[u8]) -> Result<BlockKind> {
    let header = TxDataRecordHeader::from_bytes(
        bytes
            .get(..size_of::<TxDataRecordHeader>())
            .context("transactional data record is shorter than its header")?,
    )?;
    Ok(match header.role()? {
        TxDataRecordRole::TObjectPub | TxDataRecordRole::Gc => BlockKind::ObjectData,
        TxDataRecordRole::TMemoryUndo => BlockKind::LinearUndo,
        #[cfg(feature = "transaction-address-offset")]
        TxDataRecordRole::OffsetVersion => BlockKind::ObjectData,
        TxDataRecordRole::RedoImage => BlockKind::RedoLog,
    })
}

fn chunk_contains_retained_records(
    region: &BlockRegionBackendView<'_>,
    chunk_start: u32,
    metadata_locations: &BTreeSet<(u32, u32)>,
) -> Result<bool> {
    let header = region.data_chunk_header(chunk_start)?;
    // Recovery currently resolves final destinations before liveness filtering.
    // Until scan-native liveness supersedes those dependencies, even
    // a logically dead copied object must remain physically readable.
    if header.stream_id == 0x5fff_fffb {
        return Ok(true);
    }
    ensure!(
        header.magic == DATA_CHUNK_MAGIC,
        "invalid GC candidate chunk header"
    );
    let base = region.block_offset(chunk_start)?;
    let tail = usize::try_from(header.tail_block_delta)?
        .checked_mul(region.block_size())
        .and_then(|offset| offset.checked_add(header.tail_in_block as usize))
        .context("GC candidate chunk tail overflow")?;
    let capacity = usize::try_from(header.chunk_blocks)?
        .checked_mul(region.block_size())
        .context("GC candidate chunk capacity overflow")?;
    ensure!(
        tail >= size_of::<DataChunkHeader>() && tail <= capacity,
        "invalid GC candidate chunk tail"
    );
    let mut offset = size_of::<DataChunkHeader>();
    while offset < tail {
        let header_end = offset
            .checked_add(size_of::<TxDataRecordHeader>())
            .context("GC candidate record header overflow")?;
        ensure!(header_end <= tail, "truncated GC candidate record header");
        let record = TxDataRecordHeader::from_bytes(
            region.read(
                base.checked_add(offset)
                    .context("GC candidate record offset overflow")?,
                size_of::<TxDataRecordHeader>(),
            )?,
        )?;
        let role = record.role()?;
        if role == TxDataRecordRole::Gc
            || (role == TxDataRecordRole::TObjectPub
                && metadata_locations.contains(&(
                    chunk_start
                        .checked_add(u32::try_from(offset / region.block_size())?)
                        .context("GC candidate metadata block overflow")?,
                    u32::try_from(offset % region.block_size())?,
                ))
                && !matches!(
                    super::packed_granule_domain(record.logical_id),
                    Ok(PackedGranuleDomain::TStruct | PackedGranuleDomain::TArray)
                ))
        {
            return Ok(true);
        }
        offset = header_end
            .checked_add(record.payload_len as usize)
            .context("GC candidate record length overflow")?;
        ensure!(offset <= tail, "truncated GC candidate record");
    }
    Ok(false)
}

/// Block count of an existing region image, for both native regions. The
/// header is authoritative, not the file length: growth extends the file
/// (zero-filled, size durable) before it publishes the larger count in one
/// atomic header word (`publish_region_block_count`), so a crash in between
/// leaves a longer file whose tail is not yet part of the region. That tail
/// is not truncated here; another process may still map it.
fn existing_image_block_count(mapping: &impl DurableMappedBytes) -> Result<usize> {
    ensure!(
        mapping.len() % BLOCK_SIZE == 0,
        "transactional block region image length is not block-aligned"
    );
    let file_blocks = mapping.len() / BLOCK_SIZE;
    if mapping.len() < size_of::<RegionHeader>() {
        return Ok(file_blocks);
    }
    let header = RegionHeader::from_bytes(mapping.read(0, size_of::<RegionHeader>())?)?;
    let header_blocks =
        usize::try_from(header.num_blocks).context("transactional region block count overflow")?;
    if header.magic == REGION_MAGIC && header_blocks > 0 && header_blocks < file_blocks {
        return Ok(header_blocks);
    }
    // Equal, or malformed: header validation decides.
    Ok(file_blocks)
}

/// Publish a grown region's block count, the last durable step of a growth
/// (both native regions): one aligned atomic store of header bytes 8..16,
/// after the new blocks' Free descriptors are durable. `current` and `next`
/// may differ only there. The caller flushes the header and fences.
fn publish_region_block_count(
    mapping: &mut impl DurableMappedBytes,
    current: RegionHeader,
    next: RegionHeader,
) -> Result<()> {
    let (current, next) = (current.as_bytes(), next.as_bytes());
    ensure!(
        current[..8] == next[..8] && current[16..] == next[16..],
        "region header grow would change more than its block count"
    );
    let mut word = [0u8; 8];
    word.copy_from_slice(&next[8..16]);
    mapping.store_atomic_word(8, word)
}

/// Flush and fence the metadata of the chunk `meta` (its start block's,
/// already `Retired`) describes: the retry of
/// `PersistentGcRegion::retire_linear_undo_chunk_generation`, which, like
/// `control_retirement::retire`, must not report success on gates that may
/// still be only in the cache. Cold and out of line.
#[cold]
#[inline(never)]
fn refence_retired_chunk<R: PersistentGcRegion + ?Sized>(
    region: &R,
    meta: BlockMeta,
) -> Result<()> {
    let chunk_start = usize::try_from(meta.chunk_start)
        .context("persistent GC retired chunk start block overflow")?;
    let chunk_blocks = usize::try_from(meta.chunk_blocks)
        .context("persistent GC retired chunk block count overflow")?;
    region.gc_flush_block_meta_range(chunk_start, chunk_blocks)?;
    region.gc_fence()
}

/// The generation a Retired span is reused at, or `None` once its generation
/// is the last a log entry can encode (`TxEntryMeta::MAX_DATA_BLOCK_GENERATION`):
/// the span can then never be reused, and allocators skip it.
fn next_chunk_generation(generation: u32) -> Option<u32> {
    (generation < TxEntryMeta::MAX_DATA_BLOCK_GENERATION).then(|| generation + 1)
}

// TRG5 metadata persistence. The first aligned word is the only authority
// gate; bytes 8..32 are mutable only while that gate is durably Free.
fn block_meta_gate(meta: BlockMeta) -> [u8; 8] {
    meta.as_bytes()[..8].try_into().unwrap()
}
fn free_at_generation(generation: u32) -> BlockMeta {
    BlockMeta {
        generation,
        ..BlockMeta::free()
    }
}
fn stage_block_meta_body(
    mapping: &mut impl DurableMappedBytes,
    table: usize,
    start: usize,
    count: usize,
    meta: BlockMeta,
) -> Result<()> {
    let bytes = meta.as_bytes();
    for block in start..start + count {
        mapping.write(table + block * BlockMeta::BYTE_LEN + 8, &bytes[8..])?;
    }
    mapping.flush(
        table + start * BlockMeta::BYTE_LEN,
        count * BlockMeta::BYTE_LEN,
    )?;
    mapping.fence()
}
fn prepare_retired_reuse(
    mapping: &mut impl DurableMappedBytes,
    metas: &mut [BlockMeta],
    table: usize,
    start: usize,
    count: usize,
    generation: u32,
) -> Result<()> {
    let mut changed = false;
    for block in start..start + count {
        if metas[block].state()? == BlockState::Retired {
            ensure!(
                metas[block].generation.checked_add(1) == Some(generation),
                "retired reuse generation mismatch"
            );
            let free = free_at_generation(generation);
            mapping
                .store_atomic_word(table + block * BlockMeta::BYTE_LEN, block_meta_gate(free))?;
            metas[block] = free;
            changed = true;
        }
    }
    if changed {
        // This fence MUST precede replacement of even the old empty header.
        mapping.flush(
            table + start * BlockMeta::BYTE_LEN,
            count * BlockMeta::BYTE_LEN,
        )?;
        mapping.fence()?;
    }
    Ok(())
}
fn write_persistent_block_meta(
    mapping: &mut impl DurableMappedBytes,
    metas: &mut [BlockMeta],
    table: usize,
    block: usize,
    meta: BlockMeta,
) -> Result<()> {
    let offset = table + block * BlockMeta::BYTE_LEN;
    if meta.state()? != BlockState::Free {
        let bytes = meta.as_bytes();
        if mapping.read(offset + 8, 24)? != bytes[8..] {
            ensure!(
                metas[block].state()? == BlockState::Free,
                "cannot change live metadata body; stage through durable Free first"
            );
            // Non-batched initialization/repair still obeys the same protocol.
            // Normal chunk allocation stages the whole extent in one fence.
            stage_block_meta_body(mapping, table, block, 1, meta)?;
        }
    }
    // Free never clears body bytes: those stores could persist while the old
    // Active/Retired gate is still durable. Seal/retire also change only gate.
    mapping.store_atomic_word(offset, block_meta_gate(meta))?;
    metas[block] = meta;
    Ok(())
}

/// The generation a chunk over blocks `start..start + block_count` would be
/// allocated at, or `None` when the span is not reusable as one chunk: a live
/// block, mixed Free/Retired states or generations, a Retired extent of
/// another shape, or an exhausted generation (skipped, never an error).
fn reusable_chunk_generation(
    block_metas: &[BlockMeta],
    start: usize,
    block_count: usize,
) -> Result<Option<u32>> {
    let end = start
        .checked_add(block_count)
        .context("transactional chunk metadata range overflow")?;
    let chunk_start = u32::try_from(start).context("transactional chunk start block overflow")?;
    let chunk_blocks =
        u32::try_from(block_count).context("transactional chunk block count overflow")?;
    let mut chunk_state = None;
    let mut generation = None;

    for meta in &block_metas[start..end] {
        let state = meta.state()?;
        match state {
            BlockState::Free | BlockState::Retired => {}
            BlockState::Active | BlockState::Sealed => return Ok(None),
        }
        if let Some(expected_state) = chunk_state {
            if expected_state != state {
                return Ok(None);
            }
        } else {
            chunk_state = Some(state);
        }

        // Offset references have a smaller generation field than native LPs.
        // Exhaustion is permanent in the existing Free/Retired metadata: never
        // wrap, reset, or publish an unencodable allocation. Every native and
        // control-reservation allocator uses this pre-mutation eligibility check,
        // and skips an exhausted span in every build (the log entry's limit
        // below, the reference word's here).
        #[cfg(feature = "transaction-address-offset")]
        {
            let limit = crate::runtime::transaction::direct_address::MAX_DIRECT_GENERATION;
            if meta.generation > limit || (state == BlockState::Retired && meta.generation == limit)
            {
                return Ok(None);
            }
        }

        let block_generation = match state {
            BlockState::Free => meta.generation,
            BlockState::Retired => {
                if meta.chunk_start != chunk_start || meta.chunk_blocks != chunk_blocks {
                    return Ok(None);
                }
                let Some(next) = next_chunk_generation(meta.generation) else {
                    return Ok(None);
                };
                next
            }
            BlockState::Active | BlockState::Sealed => unreachable!(),
        };
        if let Some(expected_generation) = generation {
            if expected_generation != block_generation {
                return Ok(None);
            }
        } else {
            generation = Some(block_generation);
        }
    }

    Ok(generation)
}

fn data_record_block_range(
    data_block: u32,
    data_offset: u32,
    record_len: u64,
) -> Result<Range<usize>> {
    ensure!(
        record_len > 0,
        "transactional data record length must be nonzero"
    );

    let start_block =
        usize::try_from(data_block).context("transactional data record block overflow")?;
    let start_offset =
        usize::try_from(data_offset).context("transactional data record offset overflow")?;
    ensure!(
        start_offset < BLOCK_SIZE,
        "transactional data record offset exceeds block size"
    );
    let record_len =
        usize::try_from(record_len).context("transactional data record length overflow")?;
    let end_offset = start_offset
        .checked_add(record_len)
        .context("transactional data record length overflow")?;
    let covered_blocks = end_offset
        .checked_sub(1)
        .context("transactional data record length must be nonzero")?
        / BLOCK_SIZE;
    let end_block = start_block
        .checked_add(covered_blocks)
        .and_then(|last_block| last_block.checked_add(1))
        .context("transactional data record block range overflow")?;
    Ok(start_block..end_block)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RegionChunk {
    start_block: usize,
    block_count: usize,
}

impl RegionChunk {
    pub(crate) fn new(start_block: usize, block_count: usize) -> Self {
        Self {
            start_block,
            block_count,
        }
    }

    pub(crate) fn start_block(&self) -> usize {
        self.start_block
    }

    pub(crate) fn block_count(&self) -> usize {
        self.block_count
    }

    pub(crate) fn byte_range(&self) -> Range<usize> {
        let start = self.start_block * BLOCK_SIZE;
        start..start + self.block_count * BLOCK_SIZE
    }

    pub(crate) fn byte_len(&self) -> usize {
        self.block_count * BLOCK_SIZE
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ChunkList {
    chunks: Vec<RegionChunk>,
    logical_len: usize,
}

impl ChunkList {
    pub(crate) fn from_chunks(chunks: Vec<RegionChunk>) -> Result<Self> {
        let mut logical_len = 0usize;
        for chunk in &chunks {
            ensure!(
                chunk.block_count > 0,
                "transactional chunk list cannot contain empty chunks"
            );
            logical_len = logical_len
                .checked_add(chunk.byte_len())
                .context("transactional chunk list byte length overflow")?;
        }
        Ok(Self {
            chunks,
            logical_len,
        })
    }

    pub(crate) fn chunks(&self) -> &[RegionChunk] {
        &self.chunks
    }

    pub(crate) fn logical_len(&self) -> usize {
        self.logical_len
    }
}

/// A volatile block region: the region image in a heap `Vec<u8>`, with the
/// block table, line marks and stream state in RAM. Implements
/// `BlockRegionBackend` only (no `PersistentGcRegion`, no
/// `DurableRegionStorage`, no mapped source).
///
/// **Selected by:** `TMemoryBackend::VMemory`, the `TransactionConfig`
/// default, which every `TransactionStorageConfig::Volatile` store keeps:
/// `TMemoryRegion::new` builds one per volatile transactional linear memory
/// (`VMemory`) and takes its whole capacity as one payload chunk. The
/// volatile log does not use it (`InMemoryTxDurableLog`); tests drive its
/// log-stream helpers directly.
///
/// **Compared with siblings:** `FileBackedMemoryBlockRegion` and
/// `DaxPmemBlockRegion` keep the same allocator model over a durable mapped
/// image with a `RegionHeader`, a persistent block table and TRG5 metadata
/// writes; here the block table exists only in `block_metas`, nothing is
/// durable, `flush` only bounds-checks and `fence` does nothing. It is the
/// only backend that reports a `volatile_replay_incarnation`. The trade-off:
/// no locks, mapping or system calls, and no recovery.
///
/// **State:** owned and single-writer (`&mut self` for writes); no
/// interior locking. `data.len()` is always `num_blocks * BLOCK_SIZE`, and
/// the tables are kept the same length by `grow_to_blocks`.
///
/// **Hot path:** a read copies out of the `Vec` (`with_mapped_slice` borrows
/// it), a write is a bounds check and `copy_from_slice`; a persist costs
/// nothing (no flush, no fence). On the volatile linear-memory path, not on
/// the persistent log path.
///
/// Manual: M04 4.1 (Layers and key types), 4.4 (Backend comparison).
#[derive(Debug)]
pub(crate) struct VMemoryBlockRegion {
    /// Process-local identity of this image, returned as
    /// `volatile_replay_incarnation`. Created once and never serialized;
    /// moves and repeated views preserve it.
    replay_incarnation: StorageIncarnation,
    /// The region image, `num_blocks * BLOCK_SIZE` bytes, zero-filled at
    /// creation and on growth.
    data: Vec<u8>,
    /// Allocator entry per block (`used`, free-list kind); `used == 1` for
    /// allocated, reserved-metadata and grown blocks.
    block_entries: Vec<BlockEntry>,
    /// Block metadata per block, held only in RAM (no mapped block table):
    /// `Active` for allocated chunks, `Free` otherwise.
    block_metas: Vec<BlockMeta>,
    /// Immix line marks of the whole region, `bytes_len / IMMIX_LINE_SIZE`
    /// entries, reset to `IMMIX_LINE_MARK_RESET_VALUE`.
    line_marks: Vec<LineMark>,
    /// Log and data-chunk tails and sequence numbers per stream id.
    streams: BTreeMap<u32, StreamState>,
    /// Whether the reserved metadata blocks (descriptor table, type-layout
    /// block) have been written; set on the first
    /// `append_type_layout_metadata`. Until then type-layout loads return an
    /// empty registry.
    metadata_initialized: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StreamCursor {
    stream_id: u32,
}

impl StreamCursor {
    pub(crate) fn stream_id(self) -> u32 {
        self.stream_id
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct StreamState {
    next_log_block_seq: u32,
    current_log_block_start: Option<u32>,
    next_data_chunk_seq: u32,
    current_data_chunk_start: Option<u32>,
}

fn data_chunk_is_current_stream_tail(
    state: &StreamState,
    stream_id: u32,
    start_block: u32,
    kind: BlockKind,
    cached_meta: BlockMeta,
    current_meta: BlockMeta,
    header: DataChunkHeader,
) -> Result<bool> {
    Ok(state.current_data_chunk_start == Some(start_block)
        && cached_meta == current_meta
        && current_meta.is_active_or_sealed()?
        && current_meta.kind()? == kind
        && current_meta.chunk_start == start_block
        && current_meta.chunk_blocks > 0
        && header.magic == DATA_CHUNK_MAGIC
        && header.stream_id == stream_id
        && header.chunk_seq.checked_add(1) == Some(state.next_data_chunk_seq)
        && header.next_chunk == NO_NEXT_BLOCK
        && header.chunk_blocks == current_meta.chunk_blocks)
}

fn log_block_is_current_stream_tail(
    state: &StreamState,
    stream_id: u32,
    start_block: u32,
    cached_meta: BlockMeta,
    current_meta: BlockMeta,
    header: LogBlockHeader,
) -> Result<bool> {
    Ok(state.current_log_block_start == Some(start_block)
        && cached_meta == current_meta
        && current_meta.is_active_or_sealed()?
        && current_meta.kind()? == BlockKind::Log
        && current_meta.chunk_start == start_block
        && current_meta.chunk_blocks == 1
        && header.magic == LOG_BLOCK_MAGIC
        && header.stream_id == stream_id
        && header.block_seq.checked_add(1) == Some(state.next_log_block_seq)
        && header.next_block == NO_NEXT_BLOCK)
}

impl VMemoryBlockRegion {
    pub(crate) fn new(num_blocks: usize) -> Result<Self> {
        let bytes_len = num_blocks
            .checked_mul(BLOCK_SIZE)
            .context("transactional block region size overflow")?;
        let line_count = bytes_len / IMMIX_LINE_SIZE;
        Ok(Self {
            replay_incarnation: fresh_storage_incarnation(),
            data: vec![0; bytes_len],
            block_entries: vec![BlockEntry::default(); num_blocks],
            block_metas: vec![BlockMeta::free(); num_blocks],
            line_marks: vec![
                LineMark {
                    mark: IMMIX_LINE_MARK_RESET_VALUE,
                };
                line_count
            ],
            streams: BTreeMap::new(),
            metadata_initialized: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(num_blocks: usize) -> Result<Self> {
        Self::new(num_blocks)
    }

    #[cfg(test)]
    pub(crate) fn view(&self) -> BlockRegionBackendView<'_> {
        BlockRegionBackendView::new(self)
    }

    pub(crate) fn block_size(&self) -> usize {
        BLOCK_SIZE
    }

    pub(crate) fn num_blocks(&self) -> usize {
        self.block_entries.len()
    }

    pub(crate) fn bytes_len(&self) -> usize {
        self.data.len()
    }

    #[cfg(test)]
    pub(crate) fn lines_per_block(&self) -> usize {
        BLOCK_SIZE / IMMIX_LINE_SIZE
    }

    pub(crate) fn line_count(&self) -> usize {
        self.line_marks.len()
    }

    #[cfg(test)]
    pub(crate) fn alloc_log_block(&mut self, stream_id: u32, block_seq: u32) -> Result<u32> {
        let chunk = self.alloc_chunk_for_kind(1, BlockKind::Log, stream_id)?;
        let start_block = u32::try_from(chunk.start_block())
            .context("transactional log block start block overflow")?;
        let header = LogBlockHeader {
            magic: LOG_BLOCK_MAGIC,
            stream_id,
            block_seq,
            next_block: NO_NEXT_BLOCK,
            entry_count: 0,
        };
        self.write_log_block_header(start_block, header)?;
        Ok(start_block)
    }

    #[cfg(test)]
    pub(crate) fn alloc_data_chunk(
        &mut self,
        stream_id: u32,
        chunk_seq: u32,
        total_bytes: usize,
    ) -> Result<u32> {
        self.alloc_data_chunk_for_kind(stream_id, chunk_seq, BlockKind::ObjectData, total_bytes)
    }

    #[cfg(test)]
    fn alloc_data_chunk_for_kind(
        &mut self,
        stream_id: u32,
        chunk_seq: u32,
        kind: BlockKind,
        total_bytes: usize,
    ) -> Result<u32> {
        let class = if total_bytes <= SMALL_DATA_LIMIT {
            DataChunkClass::Small
        } else if total_bytes <= self.block_payload_capacity() {
            DataChunkClass::Medium
        } else {
            DataChunkClass::Large
        };
        self.alloc_data_chunk_for_class(stream_id, chunk_seq, class, kind, total_bytes)
    }

    #[cfg(test)]
    pub(crate) fn alloc_stream(&mut self, stream_id: u32) -> Result<StreamCursor> {
        ensure!(
            !self.streams.contains_key(&stream_id),
            "transactional stream {stream_id} already exists"
        );
        self.streams.insert(stream_id, StreamState::default());
        Ok(StreamCursor { stream_id })
    }

    #[cfg(test)]
    pub(crate) fn stream_cursor(&mut self, stream_id: u32) -> StreamCursor {
        self.streams.entry(stream_id).or_default();
        StreamCursor { stream_id }
    }

    #[cfg(test)]
    pub(crate) fn append_data_record_requires_allocation(
        &self,
        stream: StreamCursor,
        bytes: &[u8],
    ) -> Result<bool> {
        let kind = block_kind_for_data_record(bytes)?;
        let state = self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;
        let Some(start_block) = state.current_data_chunk_start else {
            return Ok(true);
        };
        let header = self.data_chunk_header(start_block)?;
        if !data_chunk_is_current_stream_tail(
            state,
            stream.stream_id,
            start_block,
            kind,
            self.block_meta(start_block)?,
            self.current_block_meta(start_block)?,
            header,
        )? {
            return Ok(true);
        }
        Ok(self.chunk_remaining_capacity(header)? < bytes.len())
    }

    #[cfg(test)]
    pub(crate) fn append_log_entry_requires_allocation(
        &self,
        stream: StreamCursor,
    ) -> Result<bool> {
        let state = self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;
        let Some(start_block) = state.current_log_block_start else {
            return Ok(true);
        };
        let header = self.log_block_header(start_block)?;
        if !log_block_is_current_stream_tail(
            state,
            stream.stream_id,
            start_block,
            self.block_meta(start_block)?,
            self.current_block_meta(start_block)?,
            header,
        )? {
            return Ok(true);
        }
        Ok(
            usize::try_from(header.entry_count)
                .context("transactional log entry count overflow")?
                >= self.log_entry_capacity(),
        )
    }

    #[cfg(test)]
    pub(crate) fn append_data_record(
        &mut self,
        stream: StreamCursor,
        bytes: &[u8],
    ) -> Result<DataRecordLocation> {
        let kind = block_kind_for_data_record(bytes)?;
        let mut state = *self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;

        let chunk_start_block = if let Some(start_block) = state.current_data_chunk_start {
            let header = self.data_chunk_header(start_block)?;
            let cached_meta = self.block_meta(start_block)?;
            let current_kind = cached_meta.kind()?;
            // A stale predecessor must neither receive bytes nor be relinked.
            // Validate its existing kind so a legitimate kind rollover can
            // still allocate a successor after this terminal-tail check.
            ensure!(
                data_chunk_is_current_stream_tail(
                    &state,
                    stream.stream_id,
                    start_block,
                    current_kind,
                    cached_meta,
                    self.current_block_meta(start_block)?,
                    header,
                )?,
                "transactional data stream tail is stale; refresh before append"
            );
            if current_kind == kind && self.chunk_remaining_capacity(header)? >= bytes.len() {
                start_block
            } else {
                let next_chunk_start = self.alloc_data_chunk_for_kind(
                    stream.stream_id,
                    state.next_data_chunk_seq,
                    kind,
                    bytes.len(),
                )?;
                let mut previous = header;
                previous.next_chunk = next_chunk_start;
                self.write_data_chunk_header(start_block, previous)?;
                state.next_data_chunk_seq = state
                    .next_data_chunk_seq
                    .checked_add(1)
                    .context("transactional data chunk sequence overflow")?;
                state.current_data_chunk_start = Some(next_chunk_start);
                next_chunk_start
            }
        } else {
            let start_block = self.alloc_data_chunk_for_kind(
                stream.stream_id,
                state.next_data_chunk_seq,
                kind,
                bytes.len(),
            )?;
            state.next_data_chunk_seq = state
                .next_data_chunk_seq
                .checked_add(1)
                .context("transactional data chunk sequence overflow")?;
            state.current_data_chunk_start = Some(start_block);
            start_block
        };

        let mut header = self.data_chunk_header(chunk_start_block)?;
        let record_start = self.chunk_tail_offset(header)?;
        let record_end = record_start
            .checked_add(bytes.len())
            .context("transactional data record length overflow")?;
        ensure!(
            record_end <= self.chunk_capacity_bytes(header)?,
            "transactional data record crosses chunk boundary"
        );
        let write_offset = self
            .block_offset(chunk_start_block)?
            .checked_add(record_start)
            .context("transactional data record write offset overflow")?;
        self.write(write_offset, bytes)?;
        header.tail_block_delta = u32::try_from(record_end / BLOCK_SIZE)
            .context("transactional data chunk tail block delta overflow")?;
        header.tail_in_block = u32::try_from(record_end % BLOCK_SIZE)
            .context("transactional data chunk tail offset overflow")?;
        self.write_data_chunk_header(chunk_start_block, header)?;
        self.streams.insert(stream.stream_id, state);

        let data_block = chunk_start_block
            .checked_add(
                u32::try_from(record_start / BLOCK_SIZE)
                    .context("transactional data record block delta overflow")?,
            )
            .context("transactional data record block index overflow")?;
        let data_offset = u32::try_from(record_start % BLOCK_SIZE)
            .context("transactional data record offset overflow")?;
        Ok(DataRecordLocation {
            chunk_start_block,
            data_block,
            data_offset,
        })
    }

    #[cfg(test)]
    pub(crate) fn append_log_entry(
        &mut self,
        stream: StreamCursor,
        entry: TxLogEntry,
    ) -> Result<u32> {
        let mut state = *self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;

        let log_block = if let Some(start_block) = state.current_log_block_start {
            let header = self.log_block_header(start_block)?;
            ensure!(
                log_block_is_current_stream_tail(
                    &state,
                    stream.stream_id,
                    start_block,
                    self.block_meta(start_block)?,
                    self.current_block_meta(start_block)?,
                    header,
                )?,
                "transactional log stream tail is stale; refresh before append"
            );
            if usize::try_from(header.entry_count)
                .context("transactional log entry count overflow")?
                < self.log_entry_capacity()
            {
                start_block
            } else {
                let next_block =
                    self.alloc_log_block(stream.stream_id, state.next_log_block_seq)?;
                let mut previous = header;
                previous.next_block = next_block;
                self.write_log_block_header(start_block, previous)?;
                state.next_log_block_seq = state
                    .next_log_block_seq
                    .checked_add(1)
                    .context("transactional log block sequence overflow")?;
                state.current_log_block_start = Some(next_block);
                next_block
            }
        } else {
            let start_block = self.alloc_log_block(stream.stream_id, state.next_log_block_seq)?;
            state.next_log_block_seq = state
                .next_log_block_seq
                .checked_add(1)
                .context("transactional log block sequence overflow")?;
            state.current_log_block_start = Some(start_block);
            start_block
        };

        let mut header = self.log_block_header(log_block)?;
        let entry_index = usize::try_from(header.entry_count)
            .context("transactional log entry count overflow")?;
        ensure!(
            entry_index < self.log_entry_capacity(),
            "transactional log block is full"
        );
        let write_offset = self
            .block_offset(log_block)?
            .checked_add(size_of::<LogBlockHeader>())
            .and_then(|offset| offset.checked_add(entry_index * size_of::<TxLogEntry>()))
            .context("transactional log entry write offset overflow")?;
        self.write(write_offset, &encode_tx_log_entry(entry))?;
        header.entry_count = header
            .entry_count
            .checked_add(1)
            .context("transactional log entry count overflow")?;
        self.write_log_block_header(log_block, header)?;
        self.streams.insert(stream.stream_id, state);

        Ok(log_block)
    }

    /// Capture the actual LP allocation before releasing the append guard.
    #[cfg(test)]
    pub(crate) fn append_log_entry_with_receipt(
        &mut self,
        stream: StreamCursor,
        entry: TxLogEntry,
    ) -> Result<NativeLogAppendReceipt> {
        let block = self.append_log_entry(stream, entry)?;
        NativeLogAppendReceipt::capture(&self.view(), stream.stream_id, block, entry)
    }

    #[cfg(test)]
    pub(crate) fn mark_last_log_entry_committed(
        &mut self,
        stream: StreamCursor,
        receipt: NativeLogAppendReceipt,
    ) -> Result<u32> {
        let state = *self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;
        let log_block = state
            .current_log_block_start
            .context("transactional commit LP requires a log entry")?;
        let header = self.log_block_header(log_block)?;
        ensure!(
            log_block_is_current_stream_tail(
                &state,
                stream.stream_id,
                log_block,
                self.block_meta(log_block)?,
                self.current_block_meta(log_block)?,
                header,
            )?,
            "transactional commit LP tail is stale; refusing mutation"
        );
        ensure!(
            header.entry_count > 0,
            "transactional commit LP requires a log entry"
        );
        let entry_index = usize::try_from(header.entry_count - 1)
            .context("transactional log entry count overflow")?;
        ensure!(
            entry_index < self.log_entry_capacity(),
            "transactional log block entry count exceeds capacity"
        );
        receipt.validate_position(
            &self.view(),
            stream.stream_id,
            log_block,
            header,
            u32::try_from(entry_index).context("commit LP index overflow")?,
        )?;
        let entry_offset = self
            .block_offset(log_block)?
            .checked_add(size_of::<LogBlockHeader>())
            .and_then(|offset| offset.checked_add(entry_index * size_of::<TxLogEntry>()))
            .context("transactional log entry write offset overflow")?;
        let mut entry = decode_tx_log_entry(self.read(entry_offset, size_of::<TxLogEntry>())?)?;
        ensure!(
            entry.validate_crc32(),
            "corrupt transactional commit LP entry"
        );
        receipt.validate_preimage(entry)?;
        entry.tx_meta |= 1;
        self.write(entry_offset, &encode_tx_log_entry(entry))?;
        Ok(log_block)
    }

    #[cfg(test)]
    pub(crate) fn log_block_header(&self, start_block: u32) -> Result<LogBlockHeader> {
        LogBlockHeader::from_bytes(
            self.read_header_bytes(start_block, size_of::<LogBlockHeader>())?,
        )
    }

    #[cfg(test)]
    pub(crate) fn data_chunk_header(&self, start_block: u32) -> Result<DataChunkHeader> {
        DataChunkHeader::from_bytes(
            self.read_header_bytes(start_block, size_of::<DataChunkHeader>())?,
        )
    }

    #[cfg(test)]
    pub(crate) fn load_type_layout_metadata(&self) -> Result<TypeLayoutRegistry> {
        if !self.metadata_initialized {
            return Ok(TypeLayoutRegistry::default());
        }
        let desc = self.validated_type_layout_metadata_desc()?;
        let offset =
            usize::try_from(desc.offset).context("transactional metadata offset overflow")?;
        let len = usize::try_from(TYPE_LAYOUT_METADATA_BLOCK_COUNT)
            .context("transactional metadata block count overflow")?
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata byte length overflow")?;
        load_type_layout_registry_from_block(&self.read(offset, len)?)
    }

    #[cfg(test)]
    pub(crate) fn append_type_layout_metadata(
        &mut self,
        layout: &PersistentTypeLayout,
    ) -> Result<()> {
        self.initialize_metadata_blocks()?;
        let desc = self.validated_type_layout_metadata_desc()?;
        let offset =
            usize::try_from(desc.offset).context("transactional metadata offset overflow")?;
        let len = usize::try_from(TYPE_LAYOUT_METADATA_BLOCK_COUNT)
            .context("transactional metadata block count overflow")?
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata byte length overflow")?;
        let mut bytes = self.read(offset, len)?;
        if append_type_layout_to_block(&mut bytes, layout)? {
            self.write(offset, &bytes)?;
        }
        Ok(())
    }

    pub(crate) fn alloc_chunk(&mut self, block_count: usize) -> Result<RegionChunk> {
        self.alloc_chunk_for_kind(block_count, BlockKind::ObjectData, 0)
    }

    fn alloc_chunk_for_kind(
        &mut self,
        block_count: usize,
        kind: BlockKind,
        owner_thread: u32,
    ) -> Result<RegionChunk> {
        ensure!(block_count > 0, "transactional chunk must contain a block");
        ensure!(
            block_count <= self.num_blocks(),
            "transactional chunk exceeds region size"
        );
        ensure!(
            kind != BlockKind::Free,
            "transactional chunk allocations require a durable non-free kind"
        );

        let last_start = self.num_blocks() - block_count;
        for start in 0..=last_start {
            let end = start + block_count;
            if self.block_entries[start..end]
                .iter()
                .all(|entry| entry.used == 0)
            {
                let Some(generation) =
                    reusable_chunk_generation(&self.block_metas, start, block_count)?
                else {
                    continue;
                };
                let chunk_start =
                    u32::try_from(start).context("transactional chunk start block overflow")?;
                let chunk_blocks = u32::try_from(block_count)
                    .context("transactional chunk block count overflow")?;
                for entry in &mut self.block_entries[start..end] {
                    entry.used = 1;
                    entry.list_num = ListKind::Used as i16;
                }
                let meta =
                    BlockMeta::active(kind, generation, owner_thread, chunk_start, chunk_blocks);
                for block_meta in &mut self.block_metas[start..end] {
                    *block_meta = meta;
                }
                return Ok(RegionChunk {
                    start_block: start,
                    block_count,
                });
            }
        }

        bail!("transactional block region is out of contiguous chunks")
    }

    #[cfg(test)]
    pub(crate) fn line_mark(&self, line_index: usize) -> Result<u8> {
        self.line_marks
            .get(line_index)
            .map(|mark| mark.mark)
            .context("transactional line mark index out of bounds")
    }

    #[cfg(test)]
    pub(crate) fn mark_line(&mut self, line_index: usize) -> Result<()> {
        let line = self
            .line_marks
            .get_mut(line_index)
            .context("transactional line mark index out of bounds")?;
        line.mark = LINE_MARKED;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn reset_line_marks(&mut self, chunk: RegionChunk) -> Result<()> {
        let start = chunk
            .start_block
            .checked_mul(self.lines_per_block())
            .context("transactional line mark range overflow")?;
        let len = chunk
            .block_count
            .checked_mul(self.lines_per_block())
            .context("transactional line mark range overflow")?;
        let end = start
            .checked_add(len)
            .context("transactional line mark range overflow")?;
        ensure!(
            end <= self.line_marks.len(),
            "transactional line mark range out of bounds"
        );
        for line in &mut self.line_marks[start..end] {
            line.mark = IMMIX_LINE_MARK_RESET_VALUE;
        }
        Ok(())
    }

    pub(crate) fn flush(&self, offset: usize, len: usize) -> Result<()> {
        let end = offset
            .checked_add(len)
            .context("transactional block flush range overflow")?;
        ensure!(
            end <= self.data.len(),
            "transactional block flush range out of bounds"
        );
        Ok(())
    }

    pub(crate) fn fence(&self) -> Result<()> {
        Ok(())
    }

    pub(crate) fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        let end = offset
            .checked_add(len)
            .context("transactional block read range overflow")?;
        ensure!(
            end <= self.data.len(),
            "transactional block read range out of bounds"
        );
        Ok(self.data[offset..end].to_vec())
    }

    pub(crate) fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        let end = offset
            .checked_add(bytes.len())
            .context("transactional block write range overflow")?;
        ensure!(
            end <= self.data.len(),
            "transactional block write range out of bounds"
        );
        self.data[offset..end].copy_from_slice(bytes);
        Ok(())
    }

    pub(crate) fn grow_to_blocks(&mut self, new_block_count: usize) -> Result<Option<RegionChunk>> {
        let old_block_count = self.num_blocks();
        ensure!(
            new_block_count >= old_block_count,
            "transactional block region cannot shrink"
        );
        if new_block_count == old_block_count {
            return Ok(None);
        }

        let bytes_len = new_block_count
            .checked_mul(BLOCK_SIZE)
            .context("transactional block region size overflow")?;
        let additional_blocks = new_block_count - old_block_count;
        self.data.resize(bytes_len, 0);
        self.block_entries
            .resize(new_block_count, BlockEntry::default());
        self.block_metas.resize(new_block_count, BlockMeta::free());
        for entry in &mut self.block_entries[old_block_count..new_block_count] {
            entry.used = 1;
            entry.list_num = ListKind::Used as i16;
        }

        let line_count = bytes_len / IMMIX_LINE_SIZE;
        self.line_marks.resize(
            line_count,
            LineMark {
                mark: IMMIX_LINE_MARK_RESET_VALUE,
            },
        );

        Ok(Some(RegionChunk {
            start_block: old_block_count,
            block_count: additional_blocks,
        }))
    }

    #[cfg(test)]
    fn alloc_data_chunk_for_class(
        &mut self,
        stream_id: u32,
        chunk_seq: u32,
        class: DataChunkClass,
        kind: BlockKind,
        total_bytes: usize,
    ) -> Result<u32> {
        let chunk_blocks = match class {
            DataChunkClass::Small | DataChunkClass::Medium => 1,
            DataChunkClass::Large => self.required_data_chunk_blocks(total_bytes)?,
        };
        let chunk = self.alloc_chunk_for_kind(chunk_blocks, kind, stream_id)?;
        let start_block = u32::try_from(chunk.start_block())
            .context("transactional data chunk start block overflow")?;
        let header = DataChunkHeader {
            magic: DATA_CHUNK_MAGIC,
            stream_id,
            chunk_seq,
            next_chunk: NO_NEXT_BLOCK,
            chunk_blocks: u32::try_from(chunk_blocks)
                .context("transactional data chunk block count overflow")?,
            tail_block_delta: 0,
            tail_in_block: u32::try_from(size_of::<DataChunkHeader>())
                .context("transactional data chunk header size overflow")?,
        };
        self.write_data_chunk_header(start_block, header)?;
        Ok(start_block)
    }

    #[cfg(test)]
    fn block_payload_capacity(&self) -> usize {
        BLOCK_SIZE - size_of::<DataChunkHeader>()
    }

    #[cfg(test)]
    fn required_data_chunk_blocks(&self, total_bytes: usize) -> Result<usize> {
        let first_block_capacity = self.block_payload_capacity();
        if total_bytes <= first_block_capacity {
            return Ok(1);
        }
        let extra_bytes = total_bytes - first_block_capacity;
        1usize
            .checked_add(extra_bytes.div_ceil(BLOCK_SIZE))
            .context("transactional data chunk block count overflow")
    }

    #[cfg(test)]
    fn chunk_tail_offset(&self, header: DataChunkHeader) -> Result<usize> {
        let block_delta = usize::try_from(header.tail_block_delta)
            .context("transactional data chunk tail block delta conversion overflow")?;
        let in_block = usize::try_from(header.tail_in_block)
            .context("transactional data chunk tail offset conversion overflow")?;
        block_delta
            .checked_mul(BLOCK_SIZE)
            .and_then(|offset| offset.checked_add(in_block))
            .context("transactional data chunk tail overflow")
    }

    #[cfg(test)]
    fn chunk_capacity_bytes(&self, header: DataChunkHeader) -> Result<usize> {
        usize::try_from(header.chunk_blocks)
            .context("transactional data chunk block count conversion overflow")?
            .checked_mul(BLOCK_SIZE)
            .context("transactional data chunk capacity overflow")
    }

    #[cfg(test)]
    fn chunk_remaining_capacity(&self, header: DataChunkHeader) -> Result<usize> {
        let capacity = self.chunk_capacity_bytes(header)?;
        let tail = self.chunk_tail_offset(header)?;
        ensure!(
            tail <= capacity,
            "transactional data chunk tail exceeds chunk capacity"
        );
        Ok(capacity - tail)
    }

    #[cfg(test)]
    fn log_entry_capacity(&self) -> usize {
        (BLOCK_SIZE - size_of::<LogBlockHeader>()) / size_of::<TxLogEntry>()
    }

    #[cfg(test)]
    fn initialize_metadata_blocks(&mut self) -> Result<()> {
        if self.metadata_initialized {
            return Ok(());
        }
        let reserved_metadata_blocks = reserved_metadata_blocks(self.num_blocks())?;
        ensure!(
            self.num_blocks() >= reserved_metadata_blocks,
            "transactional block region needs at least {reserved_metadata_blocks} blocks for metadata"
        );
        self.mark_blocks_used(0, reserved_metadata_blocks)?;
        self.write_metadata_desc_table()?;
        self.write_type_layout_metadata_block(&empty_type_layout_metadata_block())?;
        self.metadata_initialized = true;
        Ok(())
    }

    #[cfg(test)]
    fn mark_blocks_used(&mut self, start: usize, block_count: usize) -> Result<()> {
        let end = start
            .checked_add(block_count)
            .context("transactional used-block range overflow")?;
        ensure!(
            end <= self.block_entries.len(),
            "transactional used-block range out of bounds"
        );
        ensure!(
            self.block_entries[start..end]
                .iter()
                .all(|entry| entry.used == 0),
            "transactional used-block range overlaps existing chunk"
        );
        for entry in &mut self.block_entries[start..end] {
            entry.used = 1;
            entry.list_num = ListKind::Used as i16;
        }
        Ok(())
    }

    #[cfg(test)]
    fn type_layout_metadata_desc(&self) -> Result<MetaDataDesc> {
        let block = usize::try_from(metadata_desc_start_block(self.num_blocks())?)
            .context("transactional metadata descriptor start block overflow")?;
        let offset = block
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata descriptor offset overflow")?;
        MetaDataDesc::from_bytes(&self.read(offset, MetaDataDesc::BYTE_LEN)?)
    }

    #[cfg(test)]
    fn validated_type_layout_metadata_desc(&self) -> Result<MetaDataDesc> {
        let desc = self.type_layout_metadata_desc()?;
        validate_type_layout_metadata_desc(desc, self.num_blocks())?;
        Ok(desc)
    }

    #[cfg(test)]
    fn write_metadata_desc_table(&mut self) -> Result<()> {
        let block = usize::try_from(metadata_desc_start_block(self.num_blocks())?)
            .context("transactional metadata descriptor start block overflow")?;
        let offset = block
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata descriptor offset overflow")?;
        self.write(
            offset,
            &type_layout_metadata_desc(self.num_blocks())?.as_bytes(),
        )
    }

    #[cfg(test)]
    fn write_type_layout_metadata_block(&mut self, bytes: &[u8]) -> Result<()> {
        let block = usize::try_from(type_layout_metadata_start_block(self.num_blocks())?)
            .context("transactional metadata block start overflow")?;
        let offset = block
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata block offset overflow")?;
        self.write(offset, bytes)
    }

    #[cfg(test)]
    fn block_offset(&self, block: u32) -> Result<usize> {
        let block = usize::try_from(block).context("transactional block index overflow")?;
        ensure!(
            block < self.num_blocks(),
            "transactional block index out of bounds"
        );
        block
            .checked_mul(BLOCK_SIZE)
            .context("transactional block offset overflow")
    }

    #[cfg(test)]
    fn read_header_bytes(&self, start_block: u32, len: usize) -> Result<Vec<u8>> {
        self.read(self.block_offset(start_block)?, len)
    }

    pub(crate) fn block_meta(&self, block: u32) -> Result<BlockMeta> {
        let block = usize::try_from(block).context("transactional block index overflow")?;
        self.block_metas
            .get(block)
            .copied()
            .context("transactional block metadata index out of bounds")
    }

    #[cfg(test)]
    fn current_block_meta(&self, block: u32) -> Result<BlockMeta> {
        self.block_meta(block)
    }

    #[cfg(test)]
    pub(crate) fn block_meta_for_test(&self, block: usize) -> Result<BlockMeta> {
        self.block_metas
            .get(block)
            .copied()
            .context("test block metadata index out of bounds")
    }

    #[cfg(test)]
    pub(crate) fn bump_block_generation_for_test(&mut self, block: u32) -> Result<()> {
        let block = usize::try_from(block).context("test block index overflow")?;
        let meta = self
            .block_metas
            .get_mut(block)
            .context("test block metadata index out of bounds")?;
        meta.generation = meta
            .generation
            .checked_add(1)
            .context("test block generation overflow")?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn write_block_meta_for_test(&mut self, block: u32, meta: BlockMeta) -> Result<()> {
        let block = usize::try_from(block).context("test block index overflow")?;
        let dest = self
            .block_metas
            .get_mut(block)
            .context("test block metadata index out of bounds")?;
        *dest = meta;
        Ok(())
    }

    #[cfg(test)]
    fn write_log_block_header(&mut self, start_block: u32, header: LogBlockHeader) -> Result<()> {
        self.write(self.block_offset(start_block)?, &header.as_bytes())
    }

    #[cfg(test)]
    fn write_data_chunk_header(&mut self, start_block: u32, header: DataChunkHeader) -> Result<()> {
        self.write(self.block_offset(start_block)?, &header.as_bytes())
    }
}

impl BlockRegionBackend for VMemoryBlockRegion {
    fn volatile_replay_incarnation(&self) -> Option<StorageIncarnation> {
        Some(self.replay_incarnation)
    }

    fn block_size(&self) -> usize {
        self.block_size()
    }

    fn num_blocks(&self) -> usize {
        self.num_blocks()
    }

    fn bytes_len(&self) -> usize {
        self.bytes_len()
    }

    fn line_mark_count(&self) -> usize {
        self.line_count()
    }

    /// First-fit `ObjectData` chunk (owner 0) by a linear scan of the block
    /// entries; its `Active` metadata is set in RAM only.
    fn alloc_chunk(&mut self, block_count: usize) -> Result<RegionChunk> {
        self.alloc_chunk(block_count)
    }

    fn block_meta(&self, block: u32) -> Result<BlockMeta> {
        self.block_meta(block)
    }

    fn with_mapped_slice(
        &self,
        offset: usize,
        len: usize,
        f: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let end = offset
            .checked_add(len)
            .context("transactional block region read range overflow")?;
        ensure!(
            end <= self.data.len(),
            "transactional block region read range out of bounds"
        );
        f(&self.data[offset..end])
    }

    fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        self.read(offset, len)
    }

    fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        self.write(offset, bytes)
    }

    /// Bounds check only: nothing to write back.
    fn flush(&self, offset: usize, len: usize) -> Result<()> {
        self.flush(offset, len)
    }

    /// No-op.
    fn fence(&self) -> Result<()> {
        self.fence()
    }

    /// Resizes the `Vec` and tables; the new blocks are marked used (their
    /// metadata stays `Free`) and returned as one chunk.
    fn grow_to_blocks(&mut self, new_block_count: usize) -> Result<Option<RegionChunk>> {
        self.grow_to_blocks(new_block_count)
    }
}

/// A durable block region in persistent memory: the region image of M04 4.2
/// (`RegionHeader`, block table, metadata blocks, log blocks, data chunks)
/// over a `DaxPmemMapping`. Implements `BlockRegionBackend`,
/// `PersistentGcRegion` and `DurableRegionStorage` (`transaction/persist.rs`,
/// `native_region_storage!`), which makes
/// `DurableRegionLog<DaxPmemBlockRegion>` the log of native PMEM storage; it
/// also backs DAX linear memory.
///
/// **Selected by:** the run-time storage choice. `TransactionStorageConfig::OptanePmem`
/// and `CxlPmem` (`PersistentStorageBackend::OptanePmem`/`CxlPmem`, compiled in
/// by `transaction-storage-optane`/`transaction-storage-cxl`) create or open the
/// log with `create_persistent_log_for_execution`/`open_persistent_log_for_execution`;
/// Optane is the benchmark default storage. `TMemoryBackend::DaxPmem` (internal
/// `TransactionConfig`) builds one per linear memory, or one per region as
/// `CompositeLinearRegion` children for a region set. The same type serves
/// Optane, CXL and research mode: only the mapping's `PersistenceMode` and the
/// media policy differ.
///
/// **Compared with siblings:** `FileBackedMemoryBlockRegion` shares the image
/// format, allocator, arenas, journal, append policy and recovery code (the
/// same macros generate both). This region differs in its persistence: a flush
/// writes back only dirty cache lines (CLWB) and needs a `fence` (SFENCE)
/// before it orders later writes, so `flush_is_synchronous` stays `false`;
/// the file-backed region pays `msync` and `fdatasync` system calls instead.
/// It alone serves linear memory: one payload chunk after the metadata
/// blocks, grown in place crash-safely (`grow_linear_payload_to_blocks`), with
/// `resize_bytes` a no-op. `bytes_len` is the header's block count, not the
/// file length. `VMemoryBlockRegion` is the volatile counterpart.
///
/// **State:** a per-handle RAM image of the allocator (block entries, block
/// metadata, stream tails, line marks) over a backing that other handles
/// (other Stores, workers, metadata readers) may share. The shared
/// `NativeExclusion` coordinates them: execution ownership and capture
/// admission on every mutation, per-arena metadata locks, an allocation
/// journal and store counters that decide whether this handle's image is
/// current, can replay foreign journal entries, or must be rebuilt from the
/// mapped image (`refresh_from_image`). Durable metadata changes follow TRG5.
///
/// **Hot path:** on the Zero path with Optane storage. An append takes the
/// mutation guard, checks the stream version (one atomic load), reads the
/// tail chunk header and its mapped block-table entry, writes the record and
/// headers (each header write under its arena lock), and, as a trusted
/// operation, pushes one journal entry under the backing's journal mutex. A
/// persist is CLWB of the dirty lines of the flushed log block or data chunk
/// plus one SFENCE, with no system call; research mode skips both. Taking a
/// new chunk or log block adds arena locks and TRG5 metadata writes (a staged
/// body fenced before its gate word).
///
/// Manual: M04 4.1 (Storage backend component), 4.2 (Durable region layout),
/// 4.3 (Growth), 4.4 (Backend selection).
#[derive(Debug)]
pub(crate) struct DaxPmemBlockRegion {
    /// The DAX mapping (fsdax file, `MAP_SYNC`, CLWB/SFENCE engine). Every
    /// byte primitive forwards to it under this region's mutation guard.
    mapping: DaxPmemMapping,
    /// RAM copy of the allocator entry per block (`used`, free-list kind),
    /// rebuilt from the image on refresh; changed under the block's arena
    /// lock and journalled by trusted operations.
    block_entries: Vec<BlockEntry>,
    /// RAM copy of the mapped block table: what `BlockRegionBackend::block_meta`
    /// returns. Updated with the durable entry by `write_block_meta` (TRG5:
    /// a changed body is staged and fenced, then the gate word stored).
    block_metas: Vec<BlockMeta>,
    /// Immix line marks of the whole region, `bytes_len / IMMIX_LINE_SIZE`
    /// entries at creation; RAM only.
    line_marks: Vec<LineMark>,
    /// Allocator state per stream id: current log block and data chunk and
    /// their next sequence numbers. Rebuilt from chunk headers on refresh;
    /// `stream_cursor` inserts empty entries that carry no state.
    streams: BTreeMap<u32, StreamState>,
    /// The single linear-memory payload chunk: the `ObjectData` chunk that
    /// starts right after the reserved metadata blocks when this region backs
    /// DAX linear memory. Set by the first `alloc_chunk` there, restored from
    /// the image on open, widened by `grow_linear_payload_to_blocks`; the
    /// rebuild checks it block by block. `None` for a log region.
    linear_payload_chunk: Option<RegionChunk>,
    /// This handle's GC raw-copy claim (reserve, write, finish). While it is
    /// not idle the allocator image is never treated as current.
    raw_copy_slot: Arc<gc_copy::RawCopySlot>,
    /// The append-policy revision this handle's stream states were last
    /// refreshed to; compared with the shared `AppendPolicySlot` to tell
    /// whether a control capture installed a newer policy.
    append_policy_revision: AppendPolicyRevision,
    /// The backing's process-wide exclusion state, looked up by storage
    /// coordination key (the same object as the mapping's): dirty lines,
    /// store counter, allocation journal, arena table, stream versions,
    /// commit gate, capture admission.
    native_exclusion: Arc<append_policy::NativeExclusion>,
    /// The backing's shared append-policy slot, fetched from the
    /// process-wide registry on first use and then borrowed; its identity
    /// (backing key, incarnation) is rechecked on every use.
    append_policy_slot: std::sync::OnceLock<Arc<AppendPolicySlot>>,
    /// Allocator image currency, see `ImageStoreStamp`: store counts at the
    /// last full rebuild; `None` when no rebuild is trusted (none yet, or a
    /// trusted operation failed).
    image_stamp: Option<ImageStoreStamp>,
    /// Stores this handle made since `image_stamp` inside trusted
    /// (allocator-consistent) operations; reset by every rebuild or replay.
    trusted_stores: u64,
    /// Set only during a rebuild that follows this handle's own stores
    /// alone; the policy refresh then (outside offset addressing) keeps the
    /// slot's cached unsealed-control verification.
    rebuild_after_own_stores_only: bool,
    /// Allocation arenas (see `arenas`): the arena version this handle last
    /// re-read, per arena; an arena whose shared version differs is re-read.
    arena_seen: Vec<u64>,
    /// This handle's own reference to the backing's arena table (see
    /// `arenas::HandleRef`): per-arena metadata locks, versions, affinity.
    arena_handle: Arc<arenas::HandleRef<arenas::ArenaTable>>,
    /// This handle's reference to the backing's `CommitGate`: commits are
    /// admitted through it and exclusive maintenance drains it.
    gate_handle: Arc<arenas::HandleRef<arenas::CommitGate>>,
    /// Stream versions this handle's stream states reflect (see
    /// `arenas::StreamVersions`).
    stream_seen: Vec<u64>,
    /// Arenas this handle claimed affinity for and allocates in first;
    /// released on drop.
    affine_arenas: Vec<usize>,
    /// Arenas found full, with the arena version at that time; skipped by
    /// allocation until the version moves.
    full_arenas: BTreeMap<usize, u64>,
    /// Allocation journal (see `AllocJournal`): this handle's writer id,
    /// unique in the process; also its arena-lock and affinity owner id.
    journal_writer: u64,
    /// The next journal entry this handle has not applied.
    journal_next: u64,
    /// True while a trusted operation runs: block and stream changes are
    /// then recorded into `touched_blocks`/`touched_streams`.
    journal_recording: bool,
    /// Blocks the trusted operation in progress changed; published as one
    /// journal entry when it succeeds with stores.
    touched_blocks: Vec<usize>,
    /// Streams the trusted operation in progress changed.
    touched_streams: Vec<u32>,
}

impl DaxPmemBlockRegion {
    /// Shared DAX allocator layout, qualified by a dedicated native media
    /// policy. The public capacity is the total block count, matching file logs.
    pub(crate) fn create_persistent_log_for_execution(
        path: PathBuf,
        num_blocks: usize,
        owner: Arc<StorageExecutionOwner>,
        backend: crate::runtime::transaction::storage::PersistentStorageBackend,
    ) -> Result<Self> {
        ensure!(
            num_blocks > reserved_metadata_blocks(num_blocks)?,
            "persistent memory log has no data capacity"
        );
        let len = num_blocks
            .checked_mul(BLOCK_SIZE)
            .context("PMEM log size overflow")?;
        let mapping = DaxPmemMapping::new_qualified_pmem_path(path, len, owner, backend)?;
        let mut region = Self::with_mapping(mapping, num_blocks)?;
        region.initialize_region_image()?;
        Ok(region)
    }
    pub(crate) fn open_persistent_log_for_execution(
        path: PathBuf,
        owner: Arc<StorageExecutionOwner>,
        backend: crate::runtime::transaction::storage::PersistentStorageBackend,
    ) -> Result<Self> {
        let mapping = DaxPmemMapping::open_qualified_pmem_path(path, owner, backend)?;
        let count = existing_image_block_count(&mapping)?;
        ensure!(
            count > reserved_metadata_blocks(count)?,
            "PMEM log has no data capacity"
        );
        let mut region = Self::with_mapping(mapping, count)?;
        region.load_region_image()?;
        Ok(region)
    }
    pub(crate) fn persistence_mode(&self) -> PersistenceMode {
        self.mapping.persist.mode()
    }

    pub(crate) fn new_research_with_execution_owner(
        payload_blocks: usize,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        if payload_blocks == 0 {
            return Self::with_mapping(
                DaxPmemMapping::new_research_temp_with_execution_owner(0, requested)?,
                0,
            );
        }
        let count = dax_pmem_region_blocks_for_payload(payload_blocks)?;
        let bytes = count
            .checked_mul(BLOCK_SIZE)
            .context("owned DAX region length overflow")?;
        let mut region = Self::with_mapping(
            DaxPmemMapping::new_research_temp_with_execution_owner(bytes, requested)?,
            count,
        )?;
        region.initialize_region_image()?;
        Ok(region)
    }
    pub(crate) fn create_fsdax_path_with_execution_owner(
        path: PathBuf,
        payload_blocks: usize,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let count = dax_pmem_region_blocks_for_payload(payload_blocks)?;
        let bytes = count
            .checked_mul(BLOCK_SIZE)
            .context("owned DAX region length overflow")?;
        let mut region = Self::with_mapping(
            DaxPmemMapping::new_fsdax_path_with_execution_owner(path, bytes, requested)?,
            count,
        )?;
        region.initialize_region_image()?;
        Ok(region)
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn create_fsdax_path_in_window_with_execution_owner(
        path: PathBuf,
        payload_blocks: usize,
        window: MappedAddressWindow,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let count = dax_pmem_region_blocks_for_payload(payload_blocks)?;
        let bytes = count
            .checked_mul(BLOCK_SIZE)
            .context("owned DAX region length overflow")?;
        let mut region = Self::with_mapping(
            DaxPmemMapping::new_fsdax_path_in_window_with_execution_owner(
                path, bytes, window, requested,
            )?,
            count,
        )?;
        region.initialize_region_image()?;
        Ok(region)
    }
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn create_fsdax_path_in_window_with_execution_owner(
        _path: PathBuf,
        _payload_blocks: usize,
        _window: MappedAddressWindow,
        _requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        bail!("{FIXED_WINDOW_TMEMORY_UNSUPPORTED_MESSAGE}")
    }
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn open_fsdax_path_in_window_with_role_and_execution_owner(
        _path: PathBuf,
        _payload_blocks: usize,
        _window: MappedAddressWindow,
        _linear_memory: bool,
        _requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        bail!("{FIXED_WINDOW_TMEMORY_UNSUPPORTED_MESSAGE}")
    }
    fn with_mapping(mapping: DaxPmemMapping, num_blocks: usize) -> Result<Self> {
        let bytes_len = num_blocks
            .checked_mul(BLOCK_SIZE)
            .context("transactional DAX PMEM block region size overflow")?;
        ensure!(
            mapping.len() >= bytes_len,
            "transactional DAX PMEM block region mapping is smaller than requested size"
        );
        let line_count = bytes_len / IMMIX_LINE_SIZE;
        let native_exclusion =
            append_policy::NativeExclusion::shared(mapping.mapping.storage_coordination_key()?)?;
        let arena_handle = arenas::HandleRef::new(native_exclusion.arenas());
        let gate_handle = arenas::HandleRef::new(native_exclusion.commit_gate().clone());
        Ok(Self {
            mapping,
            block_entries: vec![BlockEntry::default(); num_blocks],
            block_metas: vec![BlockMeta::free(); num_blocks],
            line_marks: vec![
                LineMark {
                    mark: IMMIX_LINE_MARK_RESET_VALUE,
                };
                line_count
            ],
            streams: BTreeMap::new(),
            native_exclusion,
            append_policy_slot: std::sync::OnceLock::new(),
            image_stamp: None,
            trusted_stores: 0,
            rebuild_after_own_stores_only: false,
            arena_seen: Vec::new(),
            arena_handle,
            gate_handle,
            stream_seen: Vec::new(),
            affine_arenas: Vec::new(),
            full_arenas: BTreeMap::new(),
            journal_writer: next_journal_writer(),
            journal_next: 0,
            journal_recording: false,
            touched_blocks: Vec::new(),
            touched_streams: Vec::new(),
            append_policy_revision: AppendPolicyRevision::default(),
            raw_copy_slot: Arc::new(gc_copy::RawCopySlot::default()),
            linear_payload_chunk: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_research(payload_blocks: usize) -> Result<Self> {
        if payload_blocks == 0 {
            return Self::with_mapping(DaxPmemMapping::new_research_temp(0)?, 0);
        }
        let num_blocks = dax_pmem_region_blocks_for_payload(payload_blocks)?;
        let bytes_len = num_blocks
            .checked_mul(BLOCK_SIZE)
            .context("transactional DAX PMEM block region size overflow")?;
        let mut region =
            Self::with_mapping(DaxPmemMapping::new_research_temp(bytes_len)?, num_blocks)?;
        region.initialize_region_image()?;
        Ok(region)
    }

    #[cfg(test)]
    pub(crate) fn create_fsdax_path(path: PathBuf, payload_blocks: usize) -> Result<Self> {
        let num_blocks = dax_pmem_region_blocks_for_payload(payload_blocks)?;
        let bytes_len = num_blocks
            .checked_mul(BLOCK_SIZE)
            .context("transactional DAX PMEM block region size overflow")?;
        let mut region =
            Self::with_mapping(DaxPmemMapping::new_fsdax_path(path, bytes_len)?, num_blocks)?;
        region.initialize_region_image()?;
        Ok(region)
    }

    #[cfg(test)]
    pub(crate) fn open_fsdax_path(path: PathBuf, payload_blocks: usize) -> Result<Self> {
        Self::open_fsdax_path_with_role(path, payload_blocks, false)
    }

    pub(crate) fn bind_execution_owner(
        &self,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<()> {
        if let Some(owner) = &requested {
            // Per transaction: skip the re-claim (descriptor duplication,
            // stats, the process-wide registry) once this mapping is bound to
            // an owner that already holds the backing.
            if self.mapping.mapping.is_bound_to(owner)?
                && owner.owns_all(&[self.mapping.mapping.storage_coordination_key()?])?
            {
                return Ok(());
            }
            owner.claim(vec![self.mapping.mapping.backing_lifetime_pin()?])?;
        }
        self.mapping.mapping.bind_execution_owner(requested)?;
        Ok(())
    }
    pub(crate) fn open_fsdax_path_with_role_and_execution_owner(
        path: PathBuf,
        payload_blocks: usize,
        linear_memory: bool,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let mut mapping = DaxPmemMapping::open_existing_fsdax_path(path)?;
        if let Some(owner) = &requested {
            owner.claim(vec![mapping.mapping.backing_lifetime_pin()?])?;
        }
        mapping.mapping = mapping.mapping.with_execution_owner(requested)?;
        let num_blocks = existing_image_block_count(&mapping)?;
        ensure!(
            num_blocks >= dax_pmem_region_blocks_for_payload(payload_blocks)?,
            "transactional DAX PMEM region image is smaller than requested capacity"
        );
        let mut region = Self::with_mapping(mapping, num_blocks)?;
        if linear_memory {
            region.load_region_image_with_linear_payload(payload_blocks)?;
        } else {
            region.load_region_image()?;
        }
        Ok(region)
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn open_fsdax_path_in_window_with_role_and_execution_owner(
        path: PathBuf,
        payload_blocks: usize,
        window: MappedAddressWindow,
        linear_memory: bool,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let mut mapping = DaxPmemMapping::open_existing_fsdax_path_in_window(path, window)?;
        if let Some(owner) = &requested {
            owner.claim(vec![mapping.mapping.backing_lifetime_pin()?])?;
        }
        mapping.mapping = mapping.mapping.with_execution_owner(requested)?;
        let num_blocks = existing_image_block_count(&mapping)?;
        ensure!(
            num_blocks >= dax_pmem_region_blocks_for_payload(payload_blocks)?,
            "transactional DAX PMEM region image is smaller than requested capacity"
        );
        let mut region = Self::with_mapping(mapping, num_blocks)?;
        if linear_memory {
            region.load_region_image_with_linear_payload(payload_blocks)?;
        } else {
            region.load_region_image()?;
        }
        Ok(region)
    }

    /// A reopenable research region on an ordinary file, opened through the
    /// same header-authoritative path as fsdax (`existing_image_block_count`,
    /// linear-payload load and repair). Tests that cut growth reopen with it.
    #[cfg(all(test, unix))]
    pub(crate) fn create_research_linear_path_for_test(
        path: PathBuf,
        payload_blocks: usize,
    ) -> Result<Self> {
        let num_blocks = dax_pmem_region_blocks_for_payload(payload_blocks)?;
        let mapping = DaxPmemMapping::research_path_for_test(path, Some(num_blocks * BLOCK_SIZE))?;
        let mut region = Self::with_mapping(mapping, num_blocks)?;
        region.initialize_region_image()?;
        region.existing_payload_chunk_from_image(payload_blocks)?;
        Ok(region)
    }

    #[cfg(all(test, unix))]
    pub(crate) fn open_research_linear_path_for_test(
        path: PathBuf,
        payload_blocks: usize,
    ) -> Result<Self> {
        let mapping = DaxPmemMapping::research_path_for_test(path, None)?;
        let num_blocks = existing_image_block_count(&mapping)?;
        let mut region = Self::with_mapping(mapping, num_blocks)?;
        region.load_region_image_with_linear_payload(payload_blocks)?;
        Ok(region)
    }

    #[cfg(test)]
    fn open_fsdax_path_with_role(
        path: PathBuf,
        payload_blocks: usize,
        linear_memory: bool,
    ) -> Result<Self> {
        let mapping = DaxPmemMapping::open_existing_fsdax_path(path)?;
        let num_blocks = existing_image_block_count(&mapping)?;
        let required_blocks = dax_pmem_region_blocks_for_payload(payload_blocks)?;
        ensure!(
            num_blocks >= required_blocks,
            "transactional DAX PMEM block region image is smaller than requested capacity"
        );
        let mut region = Self::with_mapping(mapping, num_blocks)?;
        if linear_memory {
            region.load_region_image_with_linear_payload(payload_blocks)?;
        } else {
            region.load_region_image()?;
        }
        Ok(region)
    }

    #[cfg(test)]
    #[cfg(target_os = "linux")]
    pub(crate) fn open_fsdax_path_in_window(
        path: PathBuf,
        payload_blocks: usize,
        window: MappedAddressWindow,
    ) -> Result<Self> {
        Self::open_fsdax_path_in_window_with_role(path, payload_blocks, window, false)
    }

    #[cfg(test)]
    #[cfg(target_os = "linux")]
    fn open_fsdax_path_in_window_with_role(
        path: PathBuf,
        payload_blocks: usize,
        window: MappedAddressWindow,
        linear_memory: bool,
    ) -> Result<Self> {
        let mapping = DaxPmemMapping::open_existing_fsdax_path_in_window(path, window)?;
        let num_blocks = existing_image_block_count(&mapping)?;
        let required_blocks = dax_pmem_region_blocks_for_payload(payload_blocks)?;
        ensure!(
            num_blocks >= required_blocks,
            "transactional DAX PMEM block region image is smaller than requested capacity"
        );
        let mut region = Self::with_mapping(mapping, num_blocks)?;
        if linear_memory {
            region.load_region_image_with_linear_payload(payload_blocks)?;
        } else {
            region.load_region_image()?;
        }
        Ok(region)
    }

    #[cfg(test)]
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn open_fsdax_path_in_window(
        _path: PathBuf,
        _payload_blocks: usize,
        _window: MappedAddressWindow,
    ) -> Result<Self> {
        bail!("{FIXED_WINDOW_TMEMORY_UNSUPPORTED_MESSAGE}")
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(num_blocks: usize) -> Result<Self> {
        Self::new_research(num_blocks)
    }

    pub(crate) fn bytes_len(&self) -> usize {
        // The header-authoritative region; a crash-interrupted growth can
        // leave a longer file (`existing_image_block_count`).
        self.num_blocks() * BLOCK_SIZE
    }

    pub(crate) fn alloc_chunk(&mut self, block_count: usize) -> Result<RegionChunk> {
        let chunk = self.alloc_chunk_for_kind(block_count, BlockKind::ObjectData, 0)?;
        if self.linear_payload_chunk.is_none()
            && chunk.start_block() == reserved_metadata_blocks(self.num_blocks())?
        {
            self.linear_payload_chunk = Some(chunk);
        }
        Ok(chunk)
    }

    fn alloc_chunk_for_kind_with_initializer(
        &mut self,
        block_count: usize,
        kind: BlockKind,
        owner_thread: u32,
        initialize: impl FnOnce(&mut Self, u32) -> Result<()>,
    ) -> Result<RegionChunk> {
        let _mutation = self.native_mutation_guard()?;
        ensure!(
            block_count > 0,
            "transactional DAX PMEM chunk must contain a block"
        );
        ensure!(
            block_count <= self.num_blocks(),
            "transactional DAX PMEM chunk exceeds region size"
        );
        ensure!(
            kind != BlockKind::Free,
            "transactional DAX PMEM chunk allocations require a durable non-free kind"
        );

        // Allocate only inside arenas held locked (see `arenas`): preferred
        // arenas first, then one newly claimed, then any other.
        let arena_table = self.arena_handle.clone();
        let holder = self.journal_writer;
        // First this handle's arenas and one newly claimed; only if none
        // fits, every other run.
        for stage in 0..3 {
        for run in self.allocation_arena_runs(block_count, stage)? {
            let _arenas = arenas::ArenaGuard::lock(&arena_table, holder, run.clone())?;
            self.resync_arenas(run.clone())?;
            let num_blocks = self.num_blocks();
            let span = arena_table.arena_blocks(run.start, num_blocks).start
                ..arena_table.arena_blocks(run.end - 1, num_blocks).end;
            if span.len() < block_count {
                continue;
            }
            for start in span.start..=span.end - block_count {
            let end = start + block_count;
            if self.block_entries[start..end]
                .iter()
                .all(|entry| entry.used == 0)
            {
                let Some(generation) =
                    reusable_chunk_generation(&self.block_metas, start, block_count)?
                else {
                    continue;
                };
                let chunk_start =
                    u32::try_from(start).context("transactional chunk start block overflow")?;
                let chunk_blocks = u32::try_from(block_count)
                    .context("transactional chunk block count overflow")?;
                // The cache only proposes an extent. Another sequential native
                // alias may already have consumed it. Check EVERY physical span
                // before reserving RAM or overwriting even an empty header.
                // The managed durable-log caller additionally serializes and
                // refreshes under its shared operation lock; this comparison is
                // not a raw cross-thread allocation protocol.
                for block in start..end {
                    ensure!(
                        self.current_block_meta(
                            u32::try_from(block).context("allocation preimage block overflow")?
                        )? == self.block_metas[block],
                        "transactional allocation preimage is stale; refresh before allocation"
                    );
                }
                for entry in &mut self.block_entries[start..end] {
                    entry.used = 1;
                    entry.list_num = ListKind::Used as i16;
                }
                // Persist fresh EMPTY framing before ANY new Active span. A
                // failure leaves RAM and durable state apart: every handle,
                // this one included, re-reads the arenas involved.
                let staged = (|| -> Result<()> {
                    let table = self.block_table_offset();
                    prepare_retired_reuse(
                        &mut self.mapping,
                        &mut self.block_metas,
                        table,
                        start,
                        block_count,
                        generation,
                    )?;
                    initialize(self, chunk_start)?;
                    let meta = BlockMeta::active(
                        kind,
                        generation,
                        owner_thread,
                        chunk_start,
                        chunk_blocks,
                    );
                    stage_block_meta_body(&mut self.mapping, table, start, block_count, meta)?;
                    for block in start..end {
                        self.write_block_meta(block, meta)?;
                    }
                    self.flush_block_meta_range(start, block_count)?;
                    self.fence()
                })();
                if let Err(error) = staged {
                    self.invalidate_arenas_after_failure(start..end);
                    return Err(error);
                }
                return Ok(RegionChunk {
                    start_block: start,
                    block_count,
                });
            }
            }
            self.note_arena_run_full(run);
        }
        }

        bail!("transactional DAX PMEM block region is out of contiguous chunks")
    }

    fn rebuild_from_image(&mut self) -> Result<()> {
        self.load_region_image()
    }

    fn image_store_stamp(&self) -> ImageStoreStamp {
        self.mapping.mapping.image_store_stamp(self.num_blocks())
    }

    fn own_store_count(&self) -> u64 {
        self.mapping.mapping.own_store_count()
    }

    #[cfg(test)]
    fn image_snapshot_for_check(&self) -> impl PartialEq + core::fmt::Debug + use<> {
        (
            self.block_entries.clone(),
            self.block_metas.clone(),
            self.line_marks.clone(),
            live_streams(&self.streams),
            self.append_policy_revision,
            self.linear_payload_chunk,
        )
    }

    pub(crate) fn append_data_record(
        &mut self,
        stream: StreamCursor,
        bytes: &[u8],
    ) -> Result<DataRecordLocation> {
        let _mutation = self.native_mutation_guard()?;
        self.refresh_stream_before_use(stream.stream_id)?;
        self.policy_check_data_kind(stream.stream_id, block_kind_for_data_record(bytes)?)?;
        self.policy_before_append(stream.stream_id)?;
        let kind = block_kind_for_data_record(bytes)?;
        let mut state = *self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;

        let chunk_start_block = if let Some(start_block) = state.current_data_chunk_start {
            let header = self.data_chunk_header(start_block)?;
            let cached_meta = self.block_meta(start_block)?;
            let current_kind = cached_meta.kind()?;
            // A stale predecessor must neither receive bytes nor be relinked.
            // Validate its existing kind so a legitimate kind rollover can
            // still allocate a successor after this terminal-tail check.
            ensure!(
                data_chunk_is_current_stream_tail(
                    &state,
                    stream.stream_id,
                    start_block,
                    current_kind,
                    cached_meta,
                    self.current_block_meta(start_block)?,
                    header,
                )?,
                "transactional data stream tail is stale; refresh before append"
            );
            if current_kind == kind && self.chunk_remaining_capacity(header)? >= bytes.len() {
                start_block
            } else {
                let next_chunk_start = self.alloc_data_chunk_for_kind(
                    stream.stream_id,
                    state.next_data_chunk_seq,
                    kind,
                    bytes.len(),
                )?;
                let mut previous = header;
                previous.next_chunk = next_chunk_start;
                self.write_data_chunk_header(start_block, previous)?;
                // The link is a hint (recovery orders a stream by its
                // sequence numbers) in a chunk no later flush of this
                // stream covers: write its line back here, so the dirty
                // set stays bounded. The next fence orders it.
                self.flush(
                    self.block_offset(start_block)?,
                    size_of::<DataChunkHeader>(),
                )?;
                state.next_data_chunk_seq = state
                    .next_data_chunk_seq
                    .checked_add(1)
                    .context("transactional data chunk sequence overflow")?;
                state.current_data_chunk_start = Some(next_chunk_start);
                next_chunk_start
            }
        } else {
            let start_block = self.alloc_data_chunk_for_kind(
                stream.stream_id,
                state.next_data_chunk_seq,
                kind,
                bytes.len(),
            )?;
            state.next_data_chunk_seq = state
                .next_data_chunk_seq
                .checked_add(1)
                .context("transactional data chunk sequence overflow")?;
            state.current_data_chunk_start = Some(start_block);
            start_block
        };

        let mut header = self.data_chunk_header(chunk_start_block)?;
        let record_start = self.chunk_tail_offset(header)?;
        let record_end = record_start
            .checked_add(bytes.len())
            .context("transactional data record length overflow")?;
        ensure!(
            record_end <= self.chunk_capacity_bytes(header)?,
            "transactional data record crosses chunk boundary"
        );
        let write_offset = self
            .block_offset(chunk_start_block)?
            .checked_add(record_start)
            .context("transactional data record write offset overflow")?;
        self.write(write_offset, bytes)?;
        header.tail_block_delta = u32::try_from(record_end / BLOCK_SIZE)
            .context("transactional data chunk tail block delta overflow")?;
        header.tail_in_block = u32::try_from(record_end % BLOCK_SIZE)
            .context("transactional data chunk tail offset overflow")?;
        self.write_data_chunk_header(chunk_start_block, header)?;
        self.streams.insert(stream.stream_id, state);

        let data_block = chunk_start_block
            .checked_add(
                u32::try_from(record_start / BLOCK_SIZE)
                    .context("transactional data record block delta overflow")?,
            )
            .context("transactional data record block index overflow")?;
        let data_offset = u32::try_from(record_start % BLOCK_SIZE)
            .context("transactional data record offset overflow")?;
        Ok(DataRecordLocation {
            chunk_start_block,
            data_block,
            data_offset,
        })
    }

    pub(crate) fn append_log_entry(
        &mut self,
        stream: StreamCursor,
        entry: TxLogEntry,
    ) -> Result<u32> {
        let _mutation = self.native_mutation_guard()?;
        self.refresh_stream_before_use(stream.stream_id)?;
        self.policy_check_log_role(stream.stream_id)?;
        self.policy_before_append(stream.stream_id)?;
        let mut state = *self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;

        let log_block = if let Some(start_block) = state.current_log_block_start {
            let header = self.log_block_header(start_block)?;
            ensure!(
                log_block_is_current_stream_tail(
                    &state,
                    stream.stream_id,
                    start_block,
                    self.block_meta(start_block)?,
                    self.current_block_meta(start_block)?,
                    header,
                )?,
                "transactional log stream tail is stale; refresh before append"
            );
            if usize::try_from(header.entry_count)
                .context("transactional log entry count overflow")?
                < self.log_entry_capacity()
            {
                start_block
            } else {
                let next_block =
                    self.alloc_log_block(stream.stream_id, state.next_log_block_seq)?;
                let mut previous = header;
                previous.next_block = next_block;
                self.write_log_block_header(start_block, previous)?;
                // As for a data chunk link (`append_data_record`).
                self.flush(self.block_offset(start_block)?, size_of::<LogBlockHeader>())?;
                state.next_log_block_seq = state
                    .next_log_block_seq
                    .checked_add(1)
                    .context("transactional log block sequence overflow")?;
                state.current_log_block_start = Some(next_block);
                next_block
            }
        } else {
            let start_block = self.alloc_log_block(stream.stream_id, state.next_log_block_seq)?;
            state.next_log_block_seq = state
                .next_log_block_seq
                .checked_add(1)
                .context("transactional log block sequence overflow")?;
            state.current_log_block_start = Some(start_block);
            start_block
        };

        let mut header = self.log_block_header(log_block)?;
        let entry_index = usize::try_from(header.entry_count)
            .context("transactional log entry count overflow")?;
        ensure!(
            entry_index < self.log_entry_capacity(),
            "transactional log block is full"
        );
        let write_offset = self
            .block_offset(log_block)?
            .checked_add(size_of::<LogBlockHeader>())
            .and_then(|offset| offset.checked_add(entry_index * size_of::<TxLogEntry>()))
            .context("transactional log entry write offset overflow")?;
        self.write(write_offset, &encode_tx_log_entry(entry))?;
        // A durable count must not expose an old CRC-valid LP in this slot.
        self.flush(write_offset, size_of::<TxLogEntry>())?;
        self.fence()?;
        header.entry_count = header
            .entry_count
            .checked_add(1)
            .context("transactional log entry count overflow")?;
        self.write_log_block_header(log_block, header)?;
        self.streams.insert(stream.stream_id, state);

        Ok(log_block)
    }

    pub(crate) fn mark_last_log_entry_committed(
        &mut self,
        stream: StreamCursor,
        receipt: NativeLogAppendReceipt,
    ) -> Result<u32> {
        let _mutation = self.native_mutation_guard()?;
        self.refresh_stream_before_use(stream.stream_id)?;
        self.policy_check_log_role(stream.stream_id)?;
        self.policy_before_lp(stream.stream_id, receipt)?;
        let state = *self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;
        let log_block = state
            .current_log_block_start
            .context("transactional commit LP requires a log entry")?;
        let header = self.log_block_header(log_block)?;
        ensure!(
            log_block_is_current_stream_tail(
                &state,
                stream.stream_id,
                log_block,
                self.block_meta(log_block)?,
                self.current_block_meta(log_block)?,
                header,
            )?,
            "transactional commit LP tail is stale; refusing mutation"
        );
        ensure!(
            header.entry_count > 0,
            "transactional commit LP requires a log entry"
        );
        let entry_index = usize::try_from(header.entry_count - 1)
            .context("transactional log entry count overflow")?;
        ensure!(
            entry_index < self.log_entry_capacity(),
            "transactional log block entry count exceeds capacity"
        );
        receipt.validate_position(
            &self.view(),
            stream.stream_id,
            log_block,
            header,
            u32::try_from(entry_index).context("commit LP index overflow")?,
        )?;
        let entry_offset = self
            .block_offset(log_block)?
            .checked_add(size_of::<LogBlockHeader>())
            .and_then(|offset| offset.checked_add(entry_index * size_of::<TxLogEntry>()))
            .context("transactional log entry write offset overflow")?;
        let mut entry = decode_tx_log_entry(self.read(entry_offset, size_of::<TxLogEntry>())?)?;
        ensure!(
            entry.validate_crc32(),
            "corrupt transactional commit LP entry"
        );
        receipt.validate_preimage(entry)?;
        entry.tx_meta |= 1;
        self.write(entry_offset, &encode_tx_log_entry(entry))?;
        Ok(log_block)
    }

    fn write_log_block_header(&mut self, start_block: u32, header: LogBlockHeader) -> Result<()> {
        let _arena = self.lock_block_arena_ref(start_block as usize)?;
        self.write(self.block_offset(start_block)?, &header.as_bytes())?;
        self.note_stream_changed(header.stream_id);
        Ok(())
    }

    fn write_data_chunk_header(&mut self, start_block: u32, header: DataChunkHeader) -> Result<()> {
        let _arena = self.lock_block_arena_ref(start_block as usize)?;
        self.write(self.block_offset(start_block)?, &header.as_bytes())?;
        self.note_stream_changed(header.stream_id);
        Ok(())
    }

    pub(crate) fn load_type_layout_metadata(&self) -> Result<TypeLayoutRegistry> {
        let header = self.region_header()?;
        self.validate_region_header(header)?;
        let descs = self.read_metadata_descs(header)?;
        let desc = *descs
            .first()
            .context("transactional DAX PMEM region image must contain metadata descriptor")?;
        validate_type_layout_metadata_desc(desc, self.num_blocks())?;
        let offset =
            usize::try_from(desc.offset).context("transactional metadata offset overflow")?;
        let len = usize::try_from(TYPE_LAYOUT_METADATA_BLOCK_COUNT)
            .context("transactional metadata block count overflow")?
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata byte length overflow")?;
        load_type_layout_registry_from_block(&self.read(offset, len)?)
    }

    pub(crate) fn append_type_layout_metadata(
        &mut self,
        layout: &PersistentTypeLayout,
    ) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        let header = self.region_header()?;
        self.validate_region_header(header)?;
        let descs = self.read_metadata_descs(header)?;
        let desc = *descs
            .first()
            .context("transactional DAX PMEM region image must contain metadata descriptor")?;
        validate_type_layout_metadata_desc(desc, self.num_blocks())?;
        let offset =
            usize::try_from(desc.offset).context("transactional metadata offset overflow")?;
        let len = usize::try_from(TYPE_LAYOUT_METADATA_BLOCK_COUNT)
            .context("transactional metadata block count overflow")?
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata byte length overflow")?;
        let mut bytes = self.read(offset, len)?;
        if append_type_layout_to_block(&mut bytes, layout)? {
            self.write(offset, &bytes)?;
            self.flush(offset, len)?;
            self.fence()?;
        }
        Ok(())
    }

    /// `read` into a fixed-size array, without allocating.
    pub(crate) fn read_array<const N: usize>(&self, offset: usize) -> Result<[u8; N]> {
        let end = offset
            .checked_add(N)
            .context("transactional DAX PMEM block read range overflow")?;
        ensure!(
            end <= self.mapping.len(),
            "transactional DAX PMEM block read range out of bounds"
        );
        self.mapping.mapping.read_array(offset)
    }

    pub(crate) fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        let end = offset
            .checked_add(len)
            .context("transactional DAX PMEM block read range overflow")?;
        ensure!(
            end <= self.mapping.len(),
            "transactional DAX PMEM block read range out of bounds"
        );
        self.mapping.read(offset, len)
    }

    pub(crate) fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        let end = offset
            .checked_add(bytes.len())
            .context("transactional DAX PMEM block write range overflow")?;
        ensure!(
            end <= self.mapping.len(),
            "transactional DAX PMEM block write range out of bounds"
        );
        self.mapping.write(offset, bytes)
    }

    pub(crate) fn flush(&self, offset: usize, len: usize) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        let end = offset
            .checked_add(len)
            .context("transactional DAX PMEM block flush range overflow")?;
        ensure!(
            end <= self.mapping.len(),
            "transactional DAX PMEM block flush range out of bounds"
        );
        self.mapping.flush(offset, len)
    }

    pub(crate) fn fence(&self) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.mapping.fence()
    }

    pub(crate) fn grow_to_blocks(&mut self, new_block_count: usize) -> Result<Option<RegionChunk>> {
        let _mutation = self.native_mutation_guard()?;
        let old_block_count = self.num_blocks();
        ensure!(
            new_block_count >= old_block_count,
            "transactional DAX PMEM block region cannot shrink"
        );
        if new_block_count == old_block_count {
            return Ok(None);
        }
        ensure!(
            block_table_block_count(old_block_count)? == block_table_block_count(new_block_count)?
                && metadata_desc_start_block(old_block_count)?
                    == metadata_desc_start_block(new_block_count)?
                && type_layout_metadata_start_block(old_block_count)?
                    == type_layout_metadata_start_block(new_block_count)?
                && reserved_metadata_blocks(old_block_count)?
                    == reserved_metadata_blocks(new_block_count)?,
            "DAX PMEM block region grow would require metadata table relocation"
        );

        let bytes_len = new_block_count
            .checked_mul(BLOCK_SIZE)
            .context("transactional DAX PMEM block region size overflow")?;
        self.mapping.remap_len(bytes_len)?;

        let additional_blocks = new_block_count - old_block_count;
        self.block_entries
            .resize(new_block_count, BlockEntry::default());
        self.block_metas.resize(new_block_count, BlockMeta::free());
        for entry in &mut self.block_entries[old_block_count..new_block_count] {
            entry.used = 1;
            entry.list_num = ListKind::Used as i16;
        }
        for block in old_block_count..new_block_count {
            self.write_block_meta(block, BlockMeta::free())?;
        }

        let line_count = bytes_len / IMMIX_LINE_SIZE;
        self.line_marks.resize(
            line_count,
            LineMark {
                mark: IMMIX_LINE_MARK_RESET_VALUE,
            },
        );
        // The new Free descriptors lie beyond the old header, so they are
        // durable before the larger block count is published in one atomic
        // header word; open trusts the header over a longer file.
        self.flush_block_meta_range(old_block_count, additional_blocks)?;
        self.fence()?;
        self.publish_region_block_count(new_block_count)?;
        self.flush(0, size_of::<RegionHeader>())?;
        self.fence()?;

        Ok(Some(RegionChunk {
            start_block: old_block_count,
            block_count: additional_blocks,
        }))
    }

    pub(crate) fn grow_linear_payload_to_blocks(
        &mut self,
        new_payload_block_count: usize,
    ) -> Result<Option<RegionChunk>> {
        let _mutation = self.native_mutation_guard()?;
        if self.num_blocks() == 0 {
            if new_payload_block_count == 0 {
                return Ok(None);
            }
            let new_block_count = dax_pmem_region_blocks_for_payload(new_payload_block_count)?;
            let bytes_len = new_block_count
                .checked_mul(BLOCK_SIZE)
                .context("transactional DAX PMEM block region size overflow")?;
            self.mapping.remap_len(bytes_len)?;
            self.block_entries
                .resize(new_block_count, BlockEntry::default());
            self.block_metas.resize(new_block_count, BlockMeta::free());
            self.line_marks.resize(
                bytes_len / IMMIX_LINE_SIZE,
                LineMark {
                    mark: IMMIX_LINE_MARK_RESET_VALUE,
                },
            );
            self.initialize_region_image()?;
            return Ok(Some(self.alloc_chunk(new_payload_block_count)?));
        }

        let old_block_count = self.num_blocks();
        let payload_start = reserved_metadata_blocks(old_block_count)?;
        let (old_payload_block_count, first_meta) = if payload_start < old_block_count {
            let first_meta = self.block_metas[payload_start];
            if first_meta.state()? == BlockState::Free {
                (0, first_meta)
            } else {
                ensure!(
                    first_meta.state()? == BlockState::Active
                        && first_meta.kind()? == BlockKind::ObjectData,
                    "transactional DAX PMEM region image has no active payload chunk"
                );
                (
                    usize::try_from(first_meta.chunk_blocks)
                        .context("transactional DAX PMEM payload chunk block count overflow")?,
                    first_meta,
                )
            }
        } else {
            (0, BlockMeta::free())
        };
        ensure!(
            new_payload_block_count >= old_payload_block_count,
            "transactional DAX PMEM payload grow cannot shrink"
        );
        if new_payload_block_count == old_payload_block_count {
            return Ok(None);
        }

        // Crash-safe growth from N to M payload blocks. Each step ends with a
        // fence; recovery (`repair_interrupted_linear_payload_growth`) decides
        // by the first payload block's `chunk_blocks` word, the commit point.
        //   1. Extend the file (zero-filled, size durable). The header still
        //      names the old block count, so the tail is not yet region.
        //   2. Stage the extension blocks as Active with `chunk_blocks = M`:
        //      beyond the old header, or Free blocks recovery rolls back.
        //      A new first payload block (N = 0) is staged last, in step 4.
        //   3. Publish the larger block count in one atomic header word.
        //   4. Commit: one atomic store of the first block's `chunk_blocks`.
        //   5. Rewrite the other old blocks' `chunk_blocks`, one atomic word
        //      each; recovery completes any it did not reach.
        // Only the 8-byte word holding `chunk_blocks` changes in a live body;
        // owner and chunk start stay fixed, so no live body is ever torn.
        let old_payload_end = payload_start
            .checked_add(old_payload_block_count)
            .context("transactional DAX PMEM payload chunk range overflow")?;
        let new_block_count =
            dax_pmem_region_blocks_for_payload(new_payload_block_count)?.max(old_block_count);
        ensure!(
            block_table_block_count(old_block_count)? == block_table_block_count(new_block_count)?
                && metadata_desc_start_block(old_block_count)?
                    == metadata_desc_start_block(new_block_count)?
                && type_layout_metadata_start_block(old_block_count)?
                    == type_layout_metadata_start_block(new_block_count)?
                && reserved_metadata_blocks(old_block_count)?
                    == reserved_metadata_blocks(new_block_count)?,
            "DAX PMEM payload grow would require metadata table relocation"
        );
        let payload_end = payload_start
            .checked_add(new_payload_block_count)
            .context("transactional DAX PMEM payload chunk range overflow")?;
        ensure!(
            payload_end <= new_block_count,
            "transactional DAX PMEM payload chunk exceeds grown region"
        );
        for meta in &self.block_metas[old_payload_end.min(old_block_count)..payload_end.min(old_block_count)] {
            ensure!(
                meta.state()? == BlockState::Free,
                "transactional DAX PMEM payload grow target blocks are not free"
            );
        }

        // This linear-payload extension publishes metadata directly rather than
        // using the chunk allocator. Reject exhausted physical spans before
        // remapping or replacing any metadata in an offset build.
        #[cfg(feature = "transaction-address-offset")]
        for meta in &self.block_metas[payload_start..payload_end.min(old_block_count)] {
            ensure!(
                meta.generation
                    <= crate::runtime::transaction::direct_address::MAX_DIRECT_GENERATION
                    && !(meta.state()? == BlockState::Retired
                        && meta.generation
                            == crate::runtime::transaction::direct_address::MAX_DIRECT_GENERATION),
                "direct generation exhausted for linear payload allocation"
            );
        }

        // Step 1.
        let bytes_len = new_block_count
            .checked_mul(BLOCK_SIZE)
            .context("transactional DAX PMEM block region size overflow")?;
        if bytes_len > self.mapping.len() {
            self.mapping.remap_len(bytes_len)?;
        } else if new_block_count > old_block_count {
            // Reusing a tail left by an interrupted growth: no remap, but the
            // block count still changes for every handle's allocator image.
            self.mapping
                .mapping
                .inner
                .native_exclusion
                .count_layout_change();
        }
        self.block_entries
            .resize(new_block_count, BlockEntry::default());
        self.block_metas.resize(new_block_count, BlockMeta::free());
        self.line_marks.resize(
            bytes_len / IMMIX_LINE_SIZE,
            LineMark {
                mark: IMMIX_LINE_MARK_RESET_VALUE,
            },
        );
        for entry in &mut self.block_entries[payload_start..payload_end] {
            entry.used = 1;
            entry.list_num = ListKind::Used as i16;
        }

        let chunk_start = u32::try_from(payload_start)
            .context("transactional DAX PMEM payload chunk overflow")?;
        let chunk_blocks = u32::try_from(new_payload_block_count)
            .context("transactional DAX PMEM payload chunk block count overflow")?;
        let meta = BlockMeta::active(
            BlockKind::ObjectData,
            first_meta.generation,
            first_meta.owner_thread,
            chunk_start,
            chunk_blocks,
        );

        // Step 2.
        let staged_start = if old_payload_block_count == 0 {
            payload_start + 1
        } else {
            old_payload_end
        };
        for block in staged_start..payload_end {
            dax_growth_cut_point()?;
            self.write_block_meta(block, meta)?;
        }
        for block in payload_end.max(old_block_count)..new_block_count {
            dax_growth_cut_point()?;
            self.write_block_meta(block, BlockMeta::free())?;
        }
        if staged_start < new_block_count {
            self.flush_block_meta_range(staged_start, new_block_count - staged_start)?;
        }
        self.fence()?;

        // Step 3.
        if new_block_count > old_block_count {
            dax_growth_cut_point()?;
            self.publish_region_block_count(new_block_count)?;
            self.flush(0, size_of::<RegionHeader>())?;
            self.fence()?;
        }

        // Step 4: the commit point.
        dax_growth_cut_point()?;
        if old_payload_block_count == 0 {
            self.write_block_meta(payload_start, meta)?;
        } else {
            self.write_live_chunk_blocks(payload_start, chunk_blocks)?;
        }
        self.flush_block_meta_range(payload_start, 1)?;
        self.fence()?;

        // Step 5.
        if old_payload_block_count > 1 {
            for block in payload_start + 1..old_payload_end {
                dax_growth_cut_point()?;
                self.write_live_chunk_blocks(block, chunk_blocks)?;
            }
            self.flush_block_meta_range(payload_start + 1, old_payload_block_count - 1)?;
            self.fence()?;
        }
        self.linear_payload_chunk = Some(RegionChunk::new(payload_start, new_payload_block_count));

        Ok(Some(RegionChunk {
            start_block: payload_start + old_payload_block_count,
            block_count: new_payload_block_count - old_payload_block_count,
        }))
    }

    /// Change only the `chunk_blocks` word of a live block's metadata: bytes
    /// 16..24 hold `chunk_blocks` and zero padding, so one aligned atomic
    /// store publishes it. Owner and chunk start must stay as they are.
    fn write_live_chunk_blocks(&mut self, block: usize, chunk_blocks: u32) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.note_block_touched(block);
        let _arena = self.lock_block_arena_ref(block)?;
        let old = self.block_metas[block];
        ensure!(
            old.state()? == BlockState::Active && old.kind()? == BlockKind::ObjectData,
            "live chunk resize requires an active payload block"
        );
        let new = BlockMeta {
            chunk_blocks,
            ..old
        };
        let mut word = [0u8; 8];
        word.copy_from_slice(&new.as_bytes()[16..24]);
        let offset = self.block_meta_offset(block)? + 16;
        if let Err(error) = self.mapping.store_atomic_word(offset, word) {
            self.invalidate_arenas_after_failure(block..block + 1);
            return Err(error);
        }
        self.block_metas[block] = new;
        self.note_meta_streams_changed(old, new)?;
        self.note_arena_changed(block)
    }

    /// Publish a new block count. Bytes 8..16 of the header hold `num_blocks`
    /// and `block_table_start_block`; every other field must be unchanged.
    fn publish_region_block_count(&mut self, num_blocks: usize) -> Result<()> {
        let current = self.region_header()?;
        let next = region_header_for_num_blocks(num_blocks, self.storage_incarnation()?)?;
        publish_region_block_count(&mut self.mapping, current, next)
    }

    /// Complete or roll back a linear payload growth cut by a crash (see
    /// `grow_linear_payload_to_blocks`). The first payload block's
    /// `chunk_blocks` is authoritative: older blocks that still record a
    /// smaller extent are rolled forward, and staged extension blocks beyond it
    /// return to Free at their generation. Every repair is one atomic word, so
    /// a crash during repair leaves an image this repair accepts again.
    fn repair_interrupted_linear_payload_growth(&mut self) -> Result<()> {
        let start = reserved_metadata_blocks(self.num_blocks())?;
        if start >= self.num_blocks() {
            return Ok(());
        }
        let chunk_start =
            u32::try_from(start).context("transactional DAX PMEM payload chunk start overflow")?;
        let first = self.block_metas[start];
        let committed = if first.state()? == BlockState::Active
            && first.kind()? == BlockKind::ObjectData
            && first.chunk_start == chunk_start
        {
            usize::try_from(first.chunk_blocks)
                .context("transactional DAX PMEM payload chunk block count overflow")?
        } else if first.state()? == BlockState::Free {
            0
        } else {
            // Not a payload image this protocol produced; validation rejects it.
            return Ok(());
        };
        let end = start.saturating_add(committed).min(self.num_blocks());
        let table = self.block_table_offset();
        let mut repaired = false;
        for block in start + 1..self.num_blocks() {
            let meta = self.block_metas[block];
            if meta.state()? != BlockState::Active
                || meta.kind()? != BlockKind::ObjectData
                || meta.chunk_start != chunk_start
            {
                continue;
            }
            let recorded = usize::try_from(meta.chunk_blocks)
                .context("transactional DAX PMEM payload chunk block count overflow")?;
            if block < end
                && recorded < committed
                && block < start + recorded
                && meta.generation == first.generation
                && meta.owner_thread == first.owner_thread
            {
                // Inside the older extent; the committed growth had not yet
                // rewritten this block (step 5).
                let new = BlockMeta {
                    chunk_blocks: first.chunk_blocks,
                    ..meta
                };
                let mut word = [0u8; 8];
                word.copy_from_slice(&new.as_bytes()[16..24]);
                self.mapping
                    .store_atomic_word(table + block * BlockMeta::BYTE_LEN + 16, word)?;
                self.block_metas[block] = new;
                repaired = true;
            } else if block >= end && recorded > committed && block < start + recorded {
                // Staged by a growth that never reached its commit word.
                let free = free_at_generation(meta.generation);
                self.mapping.store_atomic_word(
                    table + block * BlockMeta::BYTE_LEN,
                    block_meta_gate(free),
                )?;
                self.block_metas[block] = free;
                repaired = true;
            }
        }
        if repaired {
            self.flush_block_meta_range(0, self.num_blocks())?;
            self.fence()?;
        }
        Ok(())
    }

    pub(crate) fn block_meta(&self, block: u32) -> Result<BlockMeta> {
        let block = usize::try_from(block).context("transactional block index overflow")?;
        self.block_metas
            .get(block)
            .copied()
            .context("transactional DAX PMEM block metadata index out of bounds")
    }

    fn initialize_region_image(&mut self) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        let reserved_metadata_blocks = reserved_metadata_blocks(self.num_blocks())?;
        ensure!(
            self.num_blocks() >= reserved_metadata_blocks,
            "transactional DAX PMEM region needs at least {reserved_metadata_blocks} blocks for metadata"
        );
        self.mark_blocks_used(0, reserved_metadata_blocks)?;
        self.write_region_header(region_header_for_num_blocks(
            self.num_blocks(),
            fresh_storage_incarnation(),
        )?)?;
        for block in 0..self.num_blocks() {
            self.write_block_meta(block, BlockMeta::free())?;
        }
        for block in 0..reserved_metadata_blocks {
            self.write_block_meta(
                block,
                BlockMeta::active(BlockKind::Metadata, 0, 0, u32::try_from(block).unwrap(), 1),
            )?;
        }
        self.write_metadata_desc_table()?;
        self.write_type_layout_metadata_block(&empty_type_layout_metadata_block())?;
        self.flush(
            REGION_HEADER_BLOCK as usize * BLOCK_SIZE,
            reserved_metadata_blocks * BLOCK_SIZE,
        )?;
        self.fence()
    }

    fn load_region_image(&mut self) -> Result<()> {
        // Other handles of this backing may be committing: hold every arena
        // from the block-table read through the rebuild, so the arena versions
        // the rebuild records describe exactly the entries read here.
        let _mutation = self.native_mutation_guard()?;
        let _arenas = self.exclusive_arenas_ref()?;
        let header = self.region_header()?;
        self.validate_region_header(header)?;
        self.load_block_meta_table(header)?;
        self.validate_reserved_metadata_block_metas()?;
        self.rebuild_state_from_image()
    }

    fn load_region_image_with_linear_payload(
        &mut self,
        minimum_payload_blocks: usize,
    ) -> Result<()> {
        // Other handles of this backing may be committing: hold every arena
        // from the block-table read through the rebuild, so the arena versions
        // the rebuild records describe exactly the entries read here.
        let _mutation = self.native_mutation_guard()?;
        let _arenas = self.exclusive_arenas_ref()?;
        let header = self.region_header()?;
        self.validate_region_header(header)?;
        self.load_block_meta_table(header)?;
        self.validate_reserved_metadata_block_metas()?;
        self.repair_interrupted_linear_payload_growth()?;
        self.restore_linear_payload_chunk_from_metadata(minimum_payload_blocks)?;
        self.rebuild_state_from_image()
    }

    fn restore_linear_payload_chunk_from_metadata(
        &mut self,
        minimum_payload_blocks: usize,
    ) -> Result<()> {
        let start = reserved_metadata_blocks(self.num_blocks())?;
        if start >= self.num_blocks() || self.block_metas[start].state()? == BlockState::Free {
            ensure!(
                minimum_payload_blocks == 0,
                "transactional DAX PMEM region image has no payload blocks"
            );
            self.linear_payload_chunk = None;
            return Ok(());
        }
        let meta = self.block_metas[start];
        let block_count = usize::try_from(meta.chunk_blocks)
            .context("transactional DAX PMEM payload chunk block count overflow")?;
        let chunk_start =
            u32::try_from(start).context("transactional DAX PMEM payload chunk start overflow")?;
        ensure!(
            meta.state()? == BlockState::Active
                && meta.kind()? == BlockKind::ObjectData
                && meta.chunk_start == chunk_start
                && block_count >= minimum_payload_blocks
                && block_count > 0
                && start + block_count <= self.num_blocks(),
            "transactional DAX PMEM region image has malformed payload chunk metadata"
        );
        self.linear_payload_chunk = Some(RegionChunk::new(start, block_count));
        Ok(())
    }

    fn validate_reserved_metadata_block_metas(&self) -> Result<()> {
        for block in 0..reserved_metadata_blocks(self.num_blocks())? {
            let expected_start = u32::try_from(block)
                .context("transactional DAX PMEM reserved metadata block index overflow")?;
            let meta = self.block_metas[block];
            ensure!(
                meta.state()? == BlockState::Active
                    && meta.kind()? == BlockKind::Metadata
                    && meta.chunk_start == expected_start
                    && meta.chunk_blocks == 1,
                "transactional DAX PMEM region image has malformed reserved metadata block metadata"
            );
        }
        Ok(())
    }

    fn rebuild_state_from_image(&mut self) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        // A whole-image rebuild reads and repairs every arena: hold them all
        // so no other handle's allocation is half-written underneath it.
        let _arenas = self.exclusive_arenas_ref()?;
        // The schema selects the global header-before-Active protocol. No old
        // image may enter repair merely because its bytes resemble an empty tail.
        ensure!(
            self.region_header()?.magic == REGION_MAGIC,
            "unsupported allocation publication region schema"
        );
        self.gc_validate_live_copy_before_rebuild()?;
        let reserved_metadata_blocks = reserved_metadata_blocks(self.num_blocks())?;
        let reuse_free_plan =
            retirement_repair::plan_reuse_free(&self.block_metas, reserved_metadata_blocks)?;
        let allocation_plan = allocation_repair::plan(
            &self.view(),
            reuse_free_plan.projected_metas(),
            reserved_metadata_blocks,
        )?;
        let retirement_plan =
            retirement_repair::plan(allocation_plan.projected_metas(), reserved_metadata_blocks)?;
        let free_runs = retirement_repair::free_runs(
            allocation_plan.projected_metas(),
            reserved_metadata_blocks,
        )?;
        let mut projected = allocation_plan.projected_metas().to_vec();
        for retired in &retirement_plan {
            let start = retired.chunk_start as usize;
            projected[start..start + retired.chunk_blocks as usize].fill(*retired);
        }
        // Validate strict selected authority on the COMPLETE proposed image
        // before the first allocation/retirement write, flush or allocator reset.
        let (policy_revision, policy_states) = {
            let physical = self.view();
            let projection = ProjectedBlockRegion {
                physical: &physical,
                metas: &projected,
            };
            self.prepare_policy_refresh_from(&BlockRegionBackendView::new(&projection))?
        };
        retirement_repair::apply_reuse_free(self, &reuse_free_plan)?;
        apply_allocation_repair(self, &allocation_plan)?;
        retirement_repair::apply_for_rebuild(self, &retirement_plan, &free_runs)?;
        self.reset_recovered_state();
        self.mark_blocks_used(0, reserved_metadata_blocks)?;

        let mut chunk_tails = BTreeMap::<u32, (u32, u32)>::new();
        let mut log_tails = BTreeMap::<u32, (u32, u32)>::new();
        let mut covered_blocks = vec![false; self.num_blocks()];
        let mut block = reserved_metadata_blocks;
        while block < self.num_blocks() {
            let start_block = u32::try_from(block).context("transactional block index overflow")?;
            let meta = self.block_metas[block];
            if !meta.is_active_or_sealed()? {
                block += 1;
                continue;
            }
            if let Some(payload) = self
                .linear_payload_chunk
                .filter(|payload| payload.start_block() == block)
            {
                let chunk_start = u32::try_from(payload.start_block())
                    .context("transactional DAX PMEM payload chunk start overflow")?;
                let chunk_blocks = u32::try_from(payload.block_count())
                    .context("transactional DAX PMEM payload chunk block count overflow")?;
                ensure!(
                    self.block_metas[block..block + payload.block_count()]
                        .iter()
                        .all(|meta| meta.state().ok() == Some(BlockState::Active)
                            && meta.kind().ok() == Some(BlockKind::ObjectData)
                            && meta.chunk_start == chunk_start
                            && meta.chunk_blocks == chunk_blocks),
                    "transactional DAX PMEM region image has malformed payload chunk metadata"
                );
                covered_blocks[block..block + payload.block_count()].fill(true);
                self.mark_blocks_used(block, payload.block_count())?;
                block += payload.block_count();
                continue;
            }
            match self.block_magic(start_block)? {
                LOG_BLOCK_MAGIC => {
                    if meta.kind()? != BlockKind::Log {
                        block += 1;
                        continue;
                    }
                    let header = self.log_block_header(start_block)?;
                    covered_blocks[block] = true;
                    self.mark_blocks_used(block, 1)?;
                    let state = self.streams.entry(header.stream_id).or_default();
                    let next_log_seq = header
                        .block_seq
                        .checked_add(1)
                        .context("transactional log block sequence overflow")?;
                    state.next_log_block_seq = state.next_log_block_seq.max(next_log_seq);
                    match log_tails.get(&header.stream_id) {
                        Some((current_seq, _)) if *current_seq >= header.block_seq => {}
                        _ => {
                            log_tails.insert(header.stream_id, (header.block_seq, start_block));
                        }
                    }
                    block += 1;
                }
                DATA_CHUNK_MAGIC => {
                    if !matches!(
                        meta.kind()?,
                        BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog
                    ) {
                        block += 1;
                        continue;
                    }
                    let header = self.data_chunk_header(start_block)?;
                    let chunk_blocks = usize::try_from(header.chunk_blocks)
                        .context("transactional data chunk block count overflow")?;
                    ensure!(
                        chunk_blocks > 0,
                        "transactional data chunk at block {start_block} has zero blocks"
                    );
                    ensure!(
                        block + chunk_blocks <= self.num_blocks(),
                        "transactional data chunk at block {start_block} exceeds region"
                    );
                    covered_blocks[block..block + chunk_blocks].fill(true);
                    self.mark_blocks_used(block, chunk_blocks)?;
                    let state = self.streams.entry(header.stream_id).or_default();
                    let next_chunk_seq = header
                        .chunk_seq
                        .checked_add(1)
                        .context("transactional data chunk sequence overflow")?;
                    state.next_data_chunk_seq = state.next_data_chunk_seq.max(next_chunk_seq);
                    match chunk_tails.get(&header.stream_id) {
                        Some((current_seq, _)) if *current_seq >= header.chunk_seq => {}
                        _ => {
                            chunk_tails.insert(header.stream_id, (header.chunk_seq, start_block));
                        }
                    }
                    block += chunk_blocks;
                }
                _ => block += 1,
            }
        }

        let mut repaired_runs = Vec::new();
        let mut repair_start = None;
        let mut repair_len = 0usize;
        for (block, covered) in covered_blocks
            .iter()
            .copied()
            .enumerate()
            .skip(reserved_metadata_blocks)
        {
            let meta = self.block_metas[block];
            let state = meta.state()?;
            let kind = meta.kind()?;
            let orphaned_reservation = !covered
                && kind != BlockKind::Metadata
                && matches!(state, BlockState::Active | BlockState::Sealed);
            if orphaned_reservation {
                self.write_block_meta(block, retirement_repair::orphan_free(meta))?;
                self.block_entries[block] = BlockEntry::default();
                if let Some(start) = repair_start {
                    if start + repair_len == block {
                        repair_len += 1;
                    } else {
                        repaired_runs.push((start, repair_len));
                        repair_start = Some(block);
                        repair_len = 1;
                    }
                } else {
                    repair_start = Some(block);
                    repair_len = 1;
                }
            }
        }
        if let Some(start) = repair_start {
            repaired_runs.push((start, repair_len));
        }
        if !repaired_runs.is_empty() {
            for (start, len) in repaired_runs {
                self.flush_block_meta_range(start, len)?;
            }
            self.fence()?;
        }

        for (stream_id, (_, start_block)) in chunk_tails {
            self.streams
                .entry(stream_id)
                .or_default()
                .current_data_chunk_start = Some(start_block);
        }
        for (stream_id, (_, start_block)) in log_tails {
            self.streams
                .entry(stream_id)
                .or_default()
                .current_log_block_start = Some(start_block);
        }

        if let Some(states) = policy_states {
            self.streams = states;
        }
        self.append_policy_revision = policy_revision;
        self.gc_finish_copy_rebuild()?;
        self.full_arenas.clear();
        self.sync_stream_versions();
        self.sync_arena_versions()
    }

    fn mark_blocks_used(&mut self, start: usize, block_count: usize) -> Result<()> {
        let end = start
            .checked_add(block_count)
            .context("transactional DAX PMEM used-block range overflow")?;
        ensure!(
            end <= self.block_entries.len(),
            "transactional DAX PMEM used-block range out of bounds"
        );
        ensure!(
            self.block_entries[start..end]
                .iter()
                .all(|entry| entry.used == 0),
            "transactional DAX PMEM used-block range overlaps existing chunk"
        );
        for entry in &mut self.block_entries[start..end] {
            entry.used = 1;
            entry.list_num = ListKind::Used as i16;
        }
        Ok(())
    }

    fn block_meta_offset(&self, block: usize) -> Result<usize> {
        self.block_table_offset()
            .checked_add(
                block
                    .checked_mul(BlockMeta::BYTE_LEN)
                    .context("DAX PMEM block metadata offset overflow")?,
            )
            .context("DAX PMEM block metadata offset overflow")
    }

    fn write_block_meta(&mut self, block: usize, meta: BlockMeta) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.note_block_touched(block);
        let _arena = self.lock_block_arena_ref(block)?;
        let old = self.block_metas[block];
        let table = self.block_table_offset();
        if let Err(error) =
            write_persistent_block_meta(&mut self.mapping, &mut self.block_metas, table, block, meta)
        {
            self.invalidate_arenas_after_failure(block..block + 1);
            self.note_meta_streams_changed(old, meta)?;
            return Err(error);
        }
        self.note_meta_streams_changed(old, meta)?;
        self.note_arena_changed(block)
    }

    fn flush_block_meta_range(&self, start: usize, count: usize) -> Result<()> {
        let offset = self.block_meta_offset(start)?;
        let len = count
            .checked_mul(BlockMeta::BYTE_LEN)
            .context("DAX PMEM block metadata flush length overflow")?;
        self.flush(offset, len)
    }

    fn load_block_meta_table(&mut self, header: RegionHeader) -> Result<()> {
        let table_blocks = usize::try_from(header.block_table_block_count)
            .context("transactional DAX PMEM block table block count overflow")?;
        ensure!(
            table_blocks > 0,
            "transactional DAX PMEM region has no block metadata table"
        );
        let table_bytes = table_blocks
            .checked_mul(BLOCK_SIZE)
            .context("transactional DAX PMEM block table byte length overflow")?;
        let bytes = self.read(self.block_table_offset(), table_bytes)?;
        for block in 0..self.num_blocks() {
            let start = block
                .checked_mul(BlockMeta::BYTE_LEN)
                .context("DAX PMEM block metadata decode offset overflow")?;
            let end = start + BlockMeta::BYTE_LEN;
            self.block_metas[block] = BlockMeta::from_bytes(&bytes[start..end])?;
        }
        Ok(())
    }

    fn region_header(&self) -> Result<RegionHeader> {
        RegionHeader::from_bytes(self.mapping.mapping.read_array::<{ size_of::<RegionHeader>() }>(0)?)
    }

    pub(crate) fn storage_incarnation(&self) -> Result<StorageIncarnation> {
        let incarnation = self.region_header()?.storage_incarnation;
        ensure!(
            incarnation.is_valid(),
            "transactional DAX PMEM region image has no storage incarnation"
        );
        Ok(incarnation)
    }

    pub(crate) fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        self.mapping.mapping.storage_coordination_key()
    }

    fn write_region_header(&mut self, header: RegionHeader) -> Result<()> {
        self.mapping.write(0, &header.as_bytes())
    }

    pub(crate) fn existing_payload_chunk_from_image(
        &mut self,
        payload_blocks: usize,
    ) -> Result<Option<RegionChunk>> {
        let start = reserved_metadata_blocks(self.num_blocks())?;
        if start >= self.num_blocks() {
            ensure!(
                payload_blocks == 0,
                "transactional DAX PMEM region image has no payload blocks"
            );
            return Ok(None);
        }
        let minimum_end = start
            .checked_add(payload_blocks)
            .context("transactional DAX PMEM minimum payload chunk range overflow")?;
        ensure!(
            minimum_end <= self.num_blocks(),
            "transactional DAX PMEM minimum payload chunk exceeds region size"
        );

        let first_meta = self.block_metas[start];
        if first_meta.state()? == BlockState::Free {
            if payload_blocks == 0 {
                return Ok(None);
            }
            return Ok(Some(self.alloc_chunk(payload_blocks)?));
        }

        let chunk_start = u32::try_from(start)
            .context("transactional DAX PMEM payload chunk start conversion overflow")?;
        let chunk_blocks = usize::try_from(first_meta.chunk_blocks)
            .context("transactional DAX PMEM payload chunk block count overflow")?;
        ensure!(
            first_meta.state()? == BlockState::Active
                && first_meta.kind()? == BlockKind::ObjectData
                && first_meta.chunk_start == chunk_start
                && chunk_blocks >= payload_blocks
                && chunk_blocks > 0,
            "transactional DAX PMEM region image has malformed payload chunk metadata"
        );
        let end = start
            .checked_add(chunk_blocks)
            .context("transactional DAX PMEM payload chunk range overflow")?;
        ensure!(
            end <= self.num_blocks(),
            "transactional DAX PMEM payload chunk exceeds region size"
        );
        for meta in &self.block_metas[start..end] {
            ensure!(
                meta.state()? == BlockState::Active
                    && meta.kind()? == BlockKind::ObjectData
                    && meta.chunk_start == chunk_start
                    && usize::try_from(meta.chunk_blocks).ok() == Some(chunk_blocks),
                "transactional DAX PMEM region image has malformed payload chunk metadata"
            );
        }
        let chunk = RegionChunk::new(start, chunk_blocks);
        self.linear_payload_chunk = Some(chunk);
        Ok(Some(chunk))
    }

    #[cfg(test)]
    pub(crate) fn payload_chunk_from_image(
        &mut self,
        payload_blocks: usize,
    ) -> Result<RegionChunk> {
        self.existing_payload_chunk_from_image(payload_blocks)?
            .context("transactional DAX PMEM region image has no payload chunk")
    }

    fn validate_region_header(&self, header: RegionHeader) -> Result<()> {
        ensure!(
            header.magic == REGION_MAGIC,
            "transactional DAX PMEM region image has invalid magic"
        );
        ensure!(
            header.storage_incarnation.is_valid(),
            "transactional DAX PMEM region image has no storage incarnation"
        );
        ensure!(
            usize::try_from(header.block_size).ok() == Some(BLOCK_SIZE),
            "transactional DAX PMEM region image has unexpected block size"
        );
        ensure!(
            header.block_table_start_block == BLOCK_TABLE_START_BLOCK
                && header.block_table_block_count == block_table_block_count(self.num_blocks())?
                && header.metadata_descs_start_block
                    == metadata_desc_start_block(self.num_blocks())?
                && header.metadata_descs_block_count == METADATA_DESC_BLOCK_COUNT
                && header.num_descs == 1,
            "transactional DAX PMEM region image has malformed metadata descriptor table header"
        );
        let expected_blocks = usize::try_from(header.num_blocks)
            .context("transactional DAX PMEM region block count overflow")?;
        ensure!(
            expected_blocks == self.num_blocks(),
            "transactional DAX PMEM region image length does not match header"
        );
        let descs = self.read_metadata_descs(header)?;
        ensure!(
            descs.len() == 1,
            "transactional DAX PMEM region image must contain exactly one metadata descriptor"
        );
        validate_type_layout_metadata_desc(descs[0], self.num_blocks())?;
        Ok(())
    }

    fn read_metadata_descs(&self, header: RegionHeader) -> Result<Vec<MetaDataDesc>> {
        let start_block = usize::try_from(header.metadata_descs_start_block)
            .context("transactional DAX PMEM metadata descriptor start block overflow")?;
        let offset = start_block
            .checked_mul(BLOCK_SIZE)
            .context("transactional DAX PMEM metadata descriptor offset overflow")?;
        let desc_count = usize::try_from(header.num_descs)
            .context("transactional DAX PMEM metadata descriptor count overflow")?;
        let byte_len = desc_count
            .checked_mul(MetaDataDesc::BYTE_LEN)
            .context("transactional DAX PMEM metadata descriptor table length overflow")?;
        let table_capacity = usize::try_from(header.metadata_descs_block_count)
            .context("transactional DAX PMEM metadata descriptor block count overflow")?
            .checked_mul(BLOCK_SIZE)
            .context("transactional DAX PMEM metadata descriptor table capacity overflow")?;
        ensure!(
            byte_len <= table_capacity,
            "transactional DAX PMEM metadata descriptor table exceeds reserved blocks"
        );

        let bytes = self.read(offset, byte_len)?;
        let mut descs = Vec::with_capacity(desc_count);
        for chunk in bytes.chunks_exact(MetaDataDesc::BYTE_LEN) {
            descs.push(MetaDataDesc::from_bytes(chunk)?);
        }
        Ok(descs)
    }

    fn write_metadata_desc_table(&mut self) -> Result<()> {
        let offset = self.block_offset(metadata_desc_start_block(self.num_blocks())?)?;
        let mut bytes = vec![0; BLOCK_SIZE];
        bytes[..MetaDataDesc::BYTE_LEN]
            .copy_from_slice(&type_layout_metadata_desc(self.num_blocks())?.as_bytes());
        self.write(offset, &bytes)
    }

    fn block_offset(&self, block: u32) -> Result<usize> {
        let block =
            usize::try_from(block).context("transactional DAX PMEM block index overflow")?;
        ensure!(
            block < self.num_blocks(),
            "transactional DAX PMEM block index out of bounds"
        );
        block
            .checked_mul(BLOCK_SIZE)
            .context("transactional DAX PMEM block offset overflow")
    }
}

#[cfg(test)]
std::thread_local! {
    /// Durable steps left before an injected power cut in DAX payload growth.
    static DAX_GROWTH_CUT: core::cell::Cell<Option<usize>> = const { core::cell::Cell::new(None) };
}

/// Fail before the next durable metadata store once the armed count reaches
/// zero; everything already stored stays in the file, like a power cut.
fn dax_growth_cut_point() -> Result<()> {
    #[cfg(test)]
    if let Some(left) = DAX_GROWTH_CUT.with(|cut| cut.get()) {
        if left == 0 {
            DAX_GROWTH_CUT.with(|cut| cut.set(None));
            bail!("injected power cut during DAX payload growth");
        }
        DAX_GROWTH_CUT.with(|cut| cut.set(Some(left - 1)));
    }
    Ok(())
}

fn dax_pmem_region_blocks_for_payload(payload_blocks: usize) -> Result<usize> {
    let mut total_blocks = payload_blocks;
    loop {
        let reserved_blocks = reserved_metadata_blocks(total_blocks)?;
        let needed_blocks = payload_blocks
            .checked_add(reserved_blocks)
            .context("transactional DAX PMEM region block count overflow")?;
        if needed_blocks == total_blocks {
            return Ok(total_blocks);
        }
        total_blocks = needed_blocks;
    }
}

impl BlockRegionBackend for DaxPmemBlockRegion {
    native_backend_shared_members!();

    /// An `ObjectData` chunk (owner 0), durably `Active` before it returns.
    /// The first one placed right after the reserved metadata blocks becomes
    /// the linear payload chunk.
    fn alloc_chunk(&mut self, block_count: usize) -> Result<RegionChunk> {
        self.alloc_chunk(block_count)
    }

    /// CLWB of the range's dirty lines (`DaxPmemMapping::flush`), under the
    /// region's mutation guard.
    fn flush(&self, offset: usize, len: usize) -> Result<()> {
        self.flush(offset, len)
    }

    /// SFENCE (`DaxPmemMapping::fence`), under the region's mutation guard.
    fn fence(&self) -> Result<()> {
        self.fence()
    }

    /// Accepts any length as a no-op: the mapping grows in
    /// `grow_linear_payload_to_blocks`.
    fn resize_bytes(&mut self, _new_len: usize) -> Result<()> {
        Ok(())
    }

    /// A metadata clone of the wrapped `FileBackedMapping`: same backing, no
    /// owner, no preparation grant, its own zero store count.
    fn mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>> {
        Some(Arc::new(self.mapping.mapping.metadata_clone()) as Arc<dyn MappedRegionSource>)
    }

    /// Refuses growth that would move the metadata tables. Remaps, writes the
    /// new entries `Free`, flushes and fences them, then publishes the block
    /// count in one atomic header word, flushed and fenced.
    fn grow_to_blocks(&mut self, new_block_count: usize) -> Result<Option<RegionChunk>> {
        self.grow_to_blocks(new_block_count)
    }

    /// Counts payload blocks after the reserved metadata blocks and grows the
    /// one payload chunk in place: file extended, new blocks staged `Active`,
    /// header count published, then the commit point, one atomic store of the
    /// first payload block's `chunk_blocks`, each step fenced. An empty region
    /// is initialized and allocated instead.
    fn grow_linear_payload_to_blocks(
        &mut self,
        new_payload_block_count: usize,
    ) -> Result<Option<RegionChunk>> {
        self.grow_linear_payload_to_blocks(new_payload_block_count)
    }
}

/// A durable block region in a regular file: the region image of M04 4.2
/// (`RegionHeader`, block table, metadata blocks, log blocks, data chunks)
/// over a `FileBackedMapping`. Implements `BlockRegionBackend`,
/// `PersistentGcRegion` and `DurableRegionStorage` (`transaction/persist.rs`,
/// `native_region_storage!`), which makes
/// `DurableRegionLog<FileBackedMemoryBlockRegion>` the file-backed log.
///
/// **Selected by:** the run-time storage choice
/// `TransactionStorageConfig::FileBacked` (`PersistentStorageBackend::FileBacked`),
/// also chosen by `Store::create_transaction_storage`/`open_transaction_storage`;
/// always compiled, needs Unix shared mappings. The durable log creates it
/// with `create_for_execution_owner` and opens it with
/// `open_with_execution_owner`. It is not used for linear memory
/// (`FileBackedLinearRegion` is).
///
/// **Compared with siblings:** `DaxPmemBlockRegion` shares the image format,
/// allocator, arenas, journal, append policy and recovery code (the same
/// macros generate both). This region persists through the kernel: a flush is
/// `msync(MS_SYNC)` and is durable on return, so it alone reports
/// `flush_is_synchronous` (a flush orders later writes without a fence), and
/// a fence is `fdatasync`. It runs on any filesystem but pays system calls
/// where the DAX region pays CLWB and SFENCE. It has no linear payload chunk:
/// `resize_bytes` refuses and payload growth is plain `grow_to_blocks`.
/// `bytes_len` is the mapped file length. `VMemoryBlockRegion` is the volatile
/// counterpart.
///
/// **State:** a per-handle RAM image of the allocator (block entries, block
/// metadata, stream tails, line marks) over a backing that other handles
/// (other Stores, workers, metadata readers) may share. The shared
/// `NativeExclusion` coordinates them: execution ownership and capture
/// admission on every mutation, per-arena metadata locks, an allocation
/// journal and store counters that decide whether this handle's image is
/// current, can replay foreign journal entries, or must be rebuilt from the
/// mapped image (`refresh_from_image`). Durable metadata changes follow TRG5.
///
/// **Hot path:** on the Zero path with FileBacked storage. Appends cost what
/// they cost on `DaxPmemBlockRegion` (mutation guard, stream-version load,
/// mapped tail checks, arena-locked header writes, one journal entry under the
/// backing's journal mutex). A persist is one `msync(MS_SYNC)` over the whole
/// flushed log block or data chunk (page-aligned, at least one 512 KiB block)
/// and one `fdatasync` per fence: two system calls, against CLWB of the dirty
/// lines and one SFENCE on DAX.
///
/// Manual: M04 4.1 (Storage backend component), 4.2 (Durable region layout),
/// 4.4 (Backend selection).
#[derive(Debug)]
pub(crate) struct FileBackedMemoryBlockRegion {
    /// The file mapping (`msync`/`fdatasync`). Every byte primitive forwards
    /// to it, mutations under this region's mutation guard.
    mapping: FileBackedMapping,
    /// RAM copy of the allocator entry per block (`used`, free-list kind),
    /// rebuilt from the image on refresh; changed under the block's arena
    /// lock and journalled by trusted operations.
    block_entries: Vec<BlockEntry>,
    /// RAM copy of the mapped block table: what `BlockRegionBackend::block_meta`
    /// returns. Updated with the durable entry by `write_block_meta` (TRG5:
    /// a changed body is staged and fenced, then the gate word stored).
    block_metas: Vec<BlockMeta>,
    /// Immix line marks of the whole region, `bytes_len / IMMIX_LINE_SIZE`
    /// entries at creation; RAM only.
    line_marks: Vec<LineMark>,
    /// Allocator state per stream id: current log block and data chunk and
    /// their next sequence numbers. Rebuilt from chunk headers on refresh;
    /// `stream_cursor` inserts empty entries that carry no state.
    streams: BTreeMap<u32, StreamState>,
    /// This handle's GC raw-copy claim (reserve, write, finish). While it is
    /// not idle the allocator image is never treated as current.
    raw_copy_slot: Arc<gc_copy::RawCopySlot>,
    /// The append-policy revision this handle's stream states were last
    /// refreshed to; compared with the shared `AppendPolicySlot` to tell
    /// whether a control capture installed a newer policy.
    append_policy_revision: AppendPolicyRevision,
    /// The backing's process-wide exclusion state, looked up by storage
    /// coordination key (the same object as the mapping's): dirty lines,
    /// store counter, allocation journal, arena table, stream versions,
    /// commit gate, capture admission.
    native_exclusion: Arc<append_policy::NativeExclusion>,
    /// The backing's shared append-policy slot, fetched from the
    /// process-wide registry on first use and then borrowed; its identity
    /// (backing key, incarnation) is rechecked on every use.
    append_policy_slot: std::sync::OnceLock<Arc<AppendPolicySlot>>,
    /// Allocator image currency, see `ImageStoreStamp`: store counts at the
    /// last full rebuild; `None` when no rebuild is trusted (none yet, or a
    /// trusted operation failed).
    image_stamp: Option<ImageStoreStamp>,
    /// Stores this handle made since `image_stamp` inside trusted
    /// (allocator-consistent) operations; reset by every rebuild or replay.
    trusted_stores: u64,
    /// Set only during a rebuild that follows this handle's own stores
    /// alone; the policy refresh then (outside offset addressing) keeps the
    /// slot's cached unsealed-control verification.
    rebuild_after_own_stores_only: bool,
    /// Allocation arenas (see `arenas`): the arena version this handle last
    /// re-read, per arena; an arena whose shared version differs is re-read.
    arena_seen: Vec<u64>,
    /// This handle's own reference to the backing's arena table (see
    /// `arenas::HandleRef`): per-arena metadata locks, versions, affinity.
    arena_handle: Arc<arenas::HandleRef<arenas::ArenaTable>>,
    /// This handle's reference to the backing's `CommitGate`: commits are
    /// admitted through it and exclusive maintenance drains it.
    gate_handle: Arc<arenas::HandleRef<arenas::CommitGate>>,
    /// Stream versions this handle's stream states reflect (see
    /// `arenas::StreamVersions`).
    stream_seen: Vec<u64>,
    /// Arenas this handle claimed affinity for and allocates in first;
    /// released on drop.
    affine_arenas: Vec<usize>,
    /// Arenas found full, with the arena version at that time; skipped by
    /// allocation until the version moves.
    full_arenas: BTreeMap<usize, u64>,
    /// Allocation journal (see `AllocJournal`): this handle's writer id,
    /// unique in the process; also its arena-lock and affinity owner id.
    journal_writer: u64,
    /// The next journal entry this handle has not applied.
    journal_next: u64,
    /// True while a trusted operation runs: block and stream changes are
    /// then recorded into `touched_blocks`/`touched_streams`.
    journal_recording: bool,
    /// Blocks the trusted operation in progress changed; published as one
    /// journal entry when it succeeds with stores.
    touched_blocks: Vec<usize>,
    /// Streams the trusted operation in progress changed.
    touched_streams: Vec<u32>,
}

impl FileBackedMemoryBlockRegion {
    fn with_mapping(mapping: FileBackedMapping, num_blocks: usize) -> Result<Self> {
        let bytes_len = num_blocks
            .checked_mul(BLOCK_SIZE)
            .context("transactional FileBackedMemory block region size overflow")?;
        ensure!(
            mapping.len() >= bytes_len,
            "transactional file-backed region mapping is smaller than requested size"
        );
        let line_count = bytes_len / IMMIX_LINE_SIZE;
        let native_exclusion =
            append_policy::NativeExclusion::shared(mapping.storage_coordination_key()?)?;
        let arena_handle = arenas::HandleRef::new(native_exclusion.arenas());
        let gate_handle = arenas::HandleRef::new(native_exclusion.commit_gate().clone());
        Ok(Self {
            mapping,
            block_entries: vec![BlockEntry::default(); num_blocks],
            block_metas: vec![BlockMeta::free(); num_blocks],
            line_marks: vec![
                LineMark {
                    mark: IMMIX_LINE_MARK_RESET_VALUE,
                };
                line_count
            ],
            streams: BTreeMap::new(),
            native_exclusion,
            append_policy_slot: std::sync::OnceLock::new(),
            image_stamp: None,
            trusted_stores: 0,
            rebuild_after_own_stores_only: false,
            arena_seen: Vec::new(),
            arena_handle,
            gate_handle,
            stream_seen: Vec::new(),
            affine_arenas: Vec::new(),
            full_arenas: BTreeMap::new(),
            journal_writer: next_journal_writer(),
            journal_next: 0,
            journal_recording: false,
            touched_blocks: Vec::new(),
            touched_streams: Vec::new(),
            append_policy_revision: AppendPolicyRevision::default(),
            raw_copy_slot: Arc::new(gc_copy::RawCopySlot::default()),
        })
    }

    pub(crate) fn new(num_blocks: usize, mode: FileBackedRegionMode) -> Result<Self> {
        let bytes_len = num_blocks
            .checked_mul(BLOCK_SIZE)
            .context("transactional FileBackedMemory block region size overflow")?;
        Self::with_mapping(FileBackedMapping::new(mode, bytes_len)?, num_blocks)
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(num_blocks: usize, mode: FileBackedRegionMode) -> Result<Self> {
        Self::new(num_blocks, mode)
    }

    pub(crate) fn bytes_len(&self) -> usize {
        // The header-authoritative region; a crash-interrupted growth can
        // leave a longer file (`existing_image_block_count`).
        self.num_blocks() * BLOCK_SIZE
    }

    pub(crate) fn create_for_execution_owner(
        path: &Path,
        num_blocks: u32,
        owner: Arc<StorageExecutionOwner>,
    ) -> Result<Self> {
        let count = usize::try_from(num_blocks)?;
        ensure!(
            count >= reserved_metadata_blocks(count)?,
            "file-backed region lacks reserved metadata blocks"
        );
        let mapping = FileBackedMapping::new_path_with_execution_owner(
            path.to_path_buf(),
            count
                .checked_mul(BLOCK_SIZE)
                .context("owned region length overflow")?,
            Some(owner),
        )?;
        let mut region = Self::with_mapping(mapping, count)?;
        region.initialize_region_image()?;
        Ok(region)
    }
    pub(crate) fn create_for_test(path: &Path, num_blocks: u32) -> Result<Self> {
        let num_blocks = usize::try_from(num_blocks)
            .context("transactional file-backed region size overflow")?;
        let reserved_metadata_blocks = reserved_metadata_blocks(num_blocks)?;
        ensure!(
            num_blocks >= reserved_metadata_blocks,
            "transactional file-backed region must have at least {reserved_metadata_blocks} blocks"
        );
        let mut region = Self::new(num_blocks, FileBackedRegionMode::Path(path.to_path_buf()))?;
        region.initialize_region_image()?;
        Ok(region)
    }

    #[cfg(test)]
    #[cfg(target_os = "linux")]
    pub(crate) fn create_in_window(
        path: &Path,
        num_blocks: u32,
        window: MappedAddressWindow,
    ) -> Result<Self> {
        let num_blocks = usize::try_from(num_blocks)
            .context("transactional file-backed region size overflow")?;
        let reserved_metadata_blocks = reserved_metadata_blocks(num_blocks)?;
        ensure!(
            num_blocks >= reserved_metadata_blocks,
            "transactional file-backed region must have at least {reserved_metadata_blocks} blocks"
        );
        let bytes_len = num_blocks
            .checked_mul(BLOCK_SIZE)
            .context("transactional FileBackedMemory block region size overflow")?;
        let mut region = Self::with_mapping(
            FileBackedMapping::new_path_in_window(path.to_path_buf(), bytes_len, window)?,
            num_blocks,
        )?;
        region.initialize_region_image()?;
        Ok(region)
    }

    #[cfg(test)]
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn create_in_window(
        _path: &Path,
        _num_blocks: u32,
        _window: MappedAddressWindow,
    ) -> Result<Self> {
        bail!("{FIXED_WINDOW_TMEMORY_UNSUPPORTED_MESSAGE}")
    }

    pub(crate) fn open_with_execution_owner(
        path: &Path,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let mapping = FileBackedMapping::open_existing_path_with_execution_owner(
            path.to_path_buf(),
            requested,
        )?;
        Self::open_from_mapping(mapping)
    }
    #[cfg(test)]
    #[cfg(target_os = "linux")]
    pub(crate) fn open_in_window_with_execution_owner(
        path: &Path,
        window: MappedAddressWindow,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        let mapping = FileBackedMapping::open_existing_path_in_window_with_execution_owner(
            path.to_path_buf(),
            window,
            requested,
        )?;
        Self::open_from_mapping(mapping)
    }
    #[cfg(test)]
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn open_in_window_with_execution_owner(
        _path: &Path,
        _window: MappedAddressWindow,
        _requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<Self> {
        bail!("{FIXED_WINDOW_TMEMORY_UNSUPPORTED_MESSAGE}")
    }
    pub(crate) fn bind_execution_owner(
        &self,
        requested: Option<Arc<StorageExecutionOwner>>,
    ) -> Result<()> {
        if let Some(owner) = &requested {
            // Per transaction: skip the re-claim (descriptor duplication,
            // stats, the process-wide registry) once this mapping is bound to
            // an owner that already holds the backing.
            if self.mapping.is_bound_to(owner)?
                && owner.owns_all(&[self.mapping.storage_coordination_key()?])?
            {
                return Ok(());
            }
            owner.claim(vec![self.mapping.backing_lifetime_pin()?])?;
        }
        self.mapping.bind_execution_owner(requested)?;
        Ok(())
    }

    pub(crate) fn open_for_test(path: &Path) -> Result<Self> {
        let mapping = FileBackedMapping::open_existing_path(path.to_path_buf())?;
        Self::open_from_mapping(mapping)
    }

    #[cfg(test)]
    #[cfg(target_os = "linux")]
    pub(crate) fn open_in_window(path: &Path, window: MappedAddressWindow) -> Result<Self> {
        let mapping = FileBackedMapping::open_existing_path_in_window(path.to_path_buf(), window)?;
        Self::open_from_mapping(mapping)
    }

    #[cfg(test)]
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn open_in_window(_path: &Path, _window: MappedAddressWindow) -> Result<Self> {
        bail!("{FIXED_WINDOW_TMEMORY_UNSUPPORTED_MESSAGE}")
    }

    fn open_from_mapping(mapping: FileBackedMapping) -> Result<Self> {
        ensure!(
            mapping.len() >= BLOCK_SIZE,
            "transactional file-backed region image is smaller than one block"
        );
        // The header's count, not the file length: a crash in a growth can
        // leave a longer file (`existing_image_block_count`).
        let num_blocks = existing_image_block_count(&mapping)?;
        let mut region = Self::with_mapping(mapping, num_blocks)?;
        region.rebuild_from_image()?;
        Ok(region)
    }

    fn rebuild_from_image(&mut self) -> Result<()> {
        // Other handles of this backing may be committing: hold every arena
        // from the block-table read through the rebuild, so the arena versions
        // the rebuild records describe exactly the entries read here.
        let _mutation = self.native_mutation_guard()?;
        let _arenas = self.exclusive_arenas_ref()?;
        let header = self.region_header()?;
        self.validate_region_header(header)?;
        self.load_block_meta_table(header)?;
        self.rebuild_state_from_image()
    }

    fn image_store_stamp(&self) -> ImageStoreStamp {
        self.mapping.image_store_stamp(self.num_blocks())
    }

    fn own_store_count(&self) -> u64 {
        self.mapping.own_store_count()
    }

    #[cfg(test)]
    fn image_snapshot_for_check(&self) -> impl PartialEq + core::fmt::Debug + use<> {
        (
            self.block_entries.clone(),
            self.block_metas.clone(),
            self.line_marks.clone(),
            live_streams(&self.streams),
            self.append_policy_revision,
        )
    }

    pub(crate) fn alloc_chunk(&mut self, block_count: usize) -> Result<RegionChunk> {
        self.alloc_chunk_for_kind(block_count, BlockKind::ObjectData, 0)
    }

    fn alloc_chunk_for_kind_with_initializer(
        &mut self,
        block_count: usize,
        kind: BlockKind,
        owner_thread: u32,
        initialize: impl FnOnce(&mut Self, u32) -> Result<()>,
    ) -> Result<RegionChunk> {
        let _mutation = self.native_mutation_guard()?;
        ensure!(
            block_count > 0,
            "transactional FileBackedMemory chunk must contain a block"
        );
        ensure!(
            block_count <= self.num_blocks(),
            "transactional FileBackedMemory chunk exceeds region size"
        );
        ensure!(
            kind != BlockKind::Free,
            "transactional FileBackedMemory chunk allocations require a durable non-free kind"
        );

        // Allocate only inside arenas held locked (see `arenas`): preferred
        // arenas first, then one newly claimed, then any other.
        let arena_table = self.arena_handle.clone();
        let holder = self.journal_writer;
        // First this handle's arenas and one newly claimed; only if none
        // fits, every other run.
        for stage in 0..3 {
        for run in self.allocation_arena_runs(block_count, stage)? {
            let _arenas = arenas::ArenaGuard::lock(&arena_table, holder, run.clone())?;
            self.resync_arenas(run.clone())?;
            let num_blocks = self.num_blocks();
            let span = arena_table.arena_blocks(run.start, num_blocks).start
                ..arena_table.arena_blocks(run.end - 1, num_blocks).end;
            if span.len() < block_count {
                continue;
            }
            for start in span.start..=span.end - block_count {
            let end = start + block_count;
            if self.block_entries[start..end]
                .iter()
                .all(|entry| entry.used == 0)
            {
                let Some(generation) =
                    reusable_chunk_generation(&self.block_metas, start, block_count)?
                else {
                    continue;
                };
                let chunk_start =
                    u32::try_from(start).context("transactional chunk start block overflow")?;
                let chunk_blocks = u32::try_from(block_count)
                    .context("transactional chunk block count overflow")?;
                // The cache only proposes an extent. Another sequential native
                // alias may already have consumed it. Check EVERY physical span
                // before reserving RAM or overwriting even an empty header.
                // The managed durable-log caller additionally serializes and
                // refreshes under its shared operation lock; this comparison is
                // not a raw cross-thread allocation protocol.
                for block in start..end {
                    ensure!(
                        self.current_block_meta(
                            u32::try_from(block).context("allocation preimage block overflow")?
                        )? == self.block_metas[block],
                        "transactional allocation preimage is stale; refresh before allocation"
                    );
                }
                for entry in &mut self.block_entries[start..end] {
                    entry.used = 1;
                    entry.list_num = ListKind::Used as i16;
                }
                // Persist fresh EMPTY framing before ANY new Active span. A
                // failure leaves RAM and durable state apart: every handle,
                // this one included, re-reads the arenas involved.
                let staged = (|| -> Result<()> {
                    let table = self.block_table_offset();
                    prepare_retired_reuse(
                        &mut self.mapping,
                        &mut self.block_metas,
                        table,
                        start,
                        block_count,
                        generation,
                    )?;
                    initialize(self, chunk_start)?;
                    let meta = BlockMeta::active(
                        kind,
                        generation,
                        owner_thread,
                        chunk_start,
                        chunk_blocks,
                    );
                    stage_block_meta_body(&mut self.mapping, table, start, block_count, meta)?;
                    for block in start..end {
                        self.write_block_meta(block, meta)?;
                    }
                    self.flush_block_meta_range(start, block_count)?;
                    self.fence()
                })();
                if let Err(error) = staged {
                    self.invalidate_arenas_after_failure(start..end);
                    return Err(error);
                }
                return Ok(RegionChunk {
                    start_block: start,
                    block_count,
                });
            }
            }
            self.note_arena_run_full(run);
        }
        }

        bail!("transactional FileBackedMemory block region is out of contiguous chunks")
    }

    #[cfg(test)]
    pub(crate) fn alloc_data_chunk(
        &mut self,
        stream_id: u32,
        chunk_seq: u32,
        total_bytes: usize,
    ) -> Result<u32> {
        self.alloc_data_chunk_for_kind(stream_id, chunk_seq, BlockKind::ObjectData, total_bytes)
    }

    pub(crate) fn alloc_stream(&mut self, stream_id: u32) -> Result<StreamCursor> {
        ensure!(
            !self.streams.contains_key(&stream_id),
            "transactional stream {stream_id} already exists"
        );
        self.streams.insert(stream_id, StreamState::default());
        Ok(StreamCursor { stream_id })
    }

    pub(crate) fn append_data_record(
        &mut self,
        stream: StreamCursor,
        bytes: &[u8],
    ) -> Result<DataRecordLocation> {
        let _mutation = self.native_mutation_guard()?;
        self.refresh_stream_before_use(stream.stream_id)?;
        self.policy_check_data_kind(stream.stream_id, block_kind_for_data_record(bytes)?)?;
        self.policy_before_append(stream.stream_id)?;
        let kind = block_kind_for_data_record(bytes)?;
        let mut state = *self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;

        let chunk_start_block = if let Some(start_block) = state.current_data_chunk_start {
            let header = self.data_chunk_header(start_block)?;
            let cached_meta = self.block_meta(start_block)?;
            let current_kind = cached_meta.kind()?;
            // A stale predecessor must neither receive bytes nor be relinked.
            // Validate its existing kind so a legitimate kind rollover can
            // still allocate a successor after this terminal-tail check.
            ensure!(
                data_chunk_is_current_stream_tail(
                    &state,
                    stream.stream_id,
                    start_block,
                    current_kind,
                    cached_meta,
                    self.current_block_meta(start_block)?,
                    header,
                )?,
                "transactional data stream tail is stale; refresh before append"
            );
            if current_kind == kind && self.chunk_remaining_capacity(header)? >= bytes.len() {
                start_block
            } else {
                let next_chunk_start = self.alloc_data_chunk_for_kind(
                    stream.stream_id,
                    state.next_data_chunk_seq,
                    kind,
                    bytes.len(),
                )?;
                let mut previous = header;
                previous.next_chunk = next_chunk_start;
                self.write_data_chunk_header(start_block, previous)?;
                // The link is a hint (recovery orders a stream by its
                // sequence numbers) in a chunk no later flush of this
                // stream covers: write its line back here, so the dirty
                // set stays bounded. The next fence orders it.
                self.flush(
                    self.block_offset(start_block)?,
                    size_of::<DataChunkHeader>(),
                )?;
                state.next_data_chunk_seq = state
                    .next_data_chunk_seq
                    .checked_add(1)
                    .context("transactional data chunk sequence overflow")?;
                state.current_data_chunk_start = Some(next_chunk_start);
                next_chunk_start
            }
        } else {
            let start_block = self.alloc_data_chunk_for_kind(
                stream.stream_id,
                state.next_data_chunk_seq,
                kind,
                bytes.len(),
            )?;
            state.next_data_chunk_seq = state
                .next_data_chunk_seq
                .checked_add(1)
                .context("transactional data chunk sequence overflow")?;
            state.current_data_chunk_start = Some(start_block);
            start_block
        };

        let mut header = self.data_chunk_header(chunk_start_block)?;
        let record_start = self.chunk_tail_offset(header)?;
        let record_end = record_start
            .checked_add(bytes.len())
            .context("transactional data record length overflow")?;
        ensure!(
            record_end <= self.chunk_capacity_bytes(header)?,
            "transactional data record crosses chunk boundary"
        );
        let write_offset = self
            .block_offset(chunk_start_block)?
            .checked_add(record_start)
            .context("transactional data record write offset overflow")?;
        #[cfg(test)]
        let _io_class = io_measurement::classify(io_measurement::WriteClass::RecordAppend);
        self.write(write_offset, bytes)?;
        header.tail_block_delta = u32::try_from(record_end / BLOCK_SIZE)
            .context("transactional data chunk tail block delta overflow")?;
        header.tail_in_block = u32::try_from(record_end % BLOCK_SIZE)
            .context("transactional data chunk tail offset overflow")?;
        self.write_data_chunk_header(chunk_start_block, header)?;
        self.streams.insert(stream.stream_id, state);

        let data_block = chunk_start_block
            .checked_add(
                u32::try_from(record_start / BLOCK_SIZE)
                    .context("transactional data record block delta overflow")?,
            )
            .context("transactional data record block index overflow")?;
        let data_offset = u32::try_from(record_start % BLOCK_SIZE)
            .context("transactional data record offset overflow")?;
        Ok(DataRecordLocation {
            chunk_start_block,
            data_block,
            data_offset,
        })
    }

    pub(crate) fn append_log_entry(
        &mut self,
        stream: StreamCursor,
        entry: TxLogEntry,
    ) -> Result<u32> {
        let _mutation = self.native_mutation_guard()?;
        self.refresh_stream_before_use(stream.stream_id)?;
        self.policy_check_log_role(stream.stream_id)?;
        self.policy_before_append(stream.stream_id)?;
        let mut state = *self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;

        let log_block = if let Some(start_block) = state.current_log_block_start {
            let header = self.log_block_header(start_block)?;
            ensure!(
                log_block_is_current_stream_tail(
                    &state,
                    stream.stream_id,
                    start_block,
                    self.block_meta(start_block)?,
                    self.current_block_meta(start_block)?,
                    header,
                )?,
                "transactional log stream tail is stale; refresh before append"
            );
            if usize::try_from(header.entry_count)
                .context("transactional log entry count overflow")?
                < self.log_entry_capacity()
            {
                start_block
            } else {
                let next_block =
                    self.alloc_log_block(stream.stream_id, state.next_log_block_seq)?;
                let mut previous = header;
                previous.next_block = next_block;
                self.write_log_block_header(start_block, previous)?;
                // As for a data chunk link (`append_data_record`).
                self.flush(self.block_offset(start_block)?, size_of::<LogBlockHeader>())?;
                state.next_log_block_seq = state
                    .next_log_block_seq
                    .checked_add(1)
                    .context("transactional log block sequence overflow")?;
                state.current_log_block_start = Some(next_block);
                next_block
            }
        } else {
            let start_block = self.alloc_log_block(stream.stream_id, state.next_log_block_seq)?;
            state.next_log_block_seq = state
                .next_log_block_seq
                .checked_add(1)
                .context("transactional log block sequence overflow")?;
            state.current_log_block_start = Some(start_block);
            start_block
        };

        let mut header = self.log_block_header(log_block)?;
        let entry_index = usize::try_from(header.entry_count)
            .context("transactional log entry count overflow")?;
        ensure!(
            entry_index < self.log_entry_capacity(),
            "transactional log block is full"
        );
        let write_offset = self
            .block_offset(log_block)?
            .checked_add(size_of::<LogBlockHeader>())
            .and_then(|offset| offset.checked_add(entry_index * size_of::<TxLogEntry>()))
            .context("transactional log entry write offset overflow")?;
        #[cfg(test)]
        let _io_class = io_measurement::classify(io_measurement::WriteClass::LogAppend);
        self.write(write_offset, &encode_tx_log_entry(entry))?;
        // A durable count must not expose an old CRC-valid LP in this slot.
        self.flush(write_offset, size_of::<TxLogEntry>())?;
        self.fence()?;
        header.entry_count = header
            .entry_count
            .checked_add(1)
            .context("transactional log entry count overflow")?;
        self.write_log_block_header(log_block, header)?;
        self.streams.insert(stream.stream_id, state);

        Ok(log_block)
    }

    pub(crate) fn mark_last_log_entry_committed(
        &mut self,
        stream: StreamCursor,
        receipt: NativeLogAppendReceipt,
    ) -> Result<u32> {
        let _mutation = self.native_mutation_guard()?;
        self.refresh_stream_before_use(stream.stream_id)?;
        self.policy_check_log_role(stream.stream_id)?;
        self.policy_before_lp(stream.stream_id, receipt)?;
        let state = *self.streams.get(&stream.stream_id).with_context(|| {
            format!("transactional stream {} is not allocated", stream.stream_id)
        })?;
        let log_block = state
            .current_log_block_start
            .context("transactional commit LP requires a log entry")?;
        let header = self.log_block_header(log_block)?;
        ensure!(
            log_block_is_current_stream_tail(
                &state,
                stream.stream_id,
                log_block,
                self.block_meta(log_block)?,
                self.current_block_meta(log_block)?,
                header,
            )?,
            "transactional commit LP tail is stale; refusing mutation"
        );
        ensure!(
            header.entry_count > 0,
            "transactional commit LP requires a log entry"
        );
        let entry_index = usize::try_from(header.entry_count - 1)
            .context("transactional log entry count overflow")?;
        ensure!(
            entry_index < self.log_entry_capacity(),
            "transactional log block entry count exceeds capacity"
        );
        receipt.validate_position(
            &self.view(),
            stream.stream_id,
            log_block,
            header,
            u32::try_from(entry_index).context("commit LP index overflow")?,
        )?;
        let entry_offset = self
            .block_offset(log_block)?
            .checked_add(size_of::<LogBlockHeader>())
            .and_then(|offset| offset.checked_add(entry_index * size_of::<TxLogEntry>()))
            .context("transactional log entry write offset overflow")?;
        let mut entry = decode_tx_log_entry(self.read(entry_offset, size_of::<TxLogEntry>())?)?;
        ensure!(
            entry.validate_crc32(),
            "corrupt transactional commit LP entry"
        );
        receipt.validate_preimage(entry)?;
        entry.tx_meta |= 1;
        #[cfg(test)]
        let _io_class = io_measurement::classify(io_measurement::WriteClass::Visibility);
        self.write(entry_offset, &encode_tx_log_entry(entry))?;
        Ok(log_block)
    }

    pub(crate) fn retire_linear_undo_chunks<I>(&mut self, chunk_starts: I) -> Result<Vec<u32>>
    where
        I: IntoIterator<Item = u32>,
    {
        <Self as PersistentGcRegion>::retire_linear_undo_chunks(self, chunk_starts)
    }

    #[cfg(test)]
    pub(crate) fn retire_linear_undo_chunk_generation(
        &mut self,
        chunk_start_block: u32,
        expected_generation: u32,
    ) -> Result<bool> {
        <Self as PersistentGcRegion>::retire_linear_undo_chunk_generation(
            self,
            chunk_start_block,
            expected_generation,
        )
    }

    pub(crate) fn load_type_layout_metadata(&self) -> Result<TypeLayoutRegistry> {
        let desc = self.load_validated_type_layout_metadata_desc()?;
        let offset =
            usize::try_from(desc.offset).context("transactional metadata offset overflow")?;
        let len = usize::try_from(TYPE_LAYOUT_METADATA_BLOCK_COUNT)
            .context("transactional metadata block count overflow")?
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata byte length overflow")?;
        load_type_layout_registry_from_block(&self.read(offset, len)?)
    }

    pub(crate) fn append_type_layout_metadata(
        &mut self,
        layout: &PersistentTypeLayout,
    ) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        let desc = self.load_validated_type_layout_metadata_desc()?;
        let offset =
            usize::try_from(desc.offset).context("transactional metadata offset overflow")?;
        let len = usize::try_from(TYPE_LAYOUT_METADATA_BLOCK_COUNT)
            .context("transactional metadata block count overflow")?
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata byte length overflow")?;
        let mut bytes = self.read(offset, len)?;
        if append_type_layout_to_block(&mut bytes, layout)? {
            self.write(offset, &bytes)?;
            self.flush(offset, len)?;
            self.fence()?;
        }
        Ok(())
    }

    /// `read` into a fixed-size array, without allocating.
    pub(crate) fn read_array<const N: usize>(&self, offset: usize) -> Result<[u8; N]> {
        self.mapping.read_array(offset)
    }

    pub(crate) fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>> {
        self.mapping.read(offset, len)
    }

    pub(crate) fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.mapping.write(offset, bytes)
    }

    pub(crate) fn flush(&self, offset: usize, len: usize) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        let end = offset
            .checked_add(len)
            .context("transactional FileBackedMemory block flush range overflow")?;
        ensure!(
            end <= self.mapping.len(),
            "transactional FileBackedMemory block flush range out of bounds"
        );
        self.mapping.flush(offset, len)
    }

    pub(crate) fn fence(&self) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.mapping.fence_data()
    }

    fn block_meta_offset(&self, block: usize) -> Result<usize> {
        self.block_table_offset()
            .checked_add(
                block
                    .checked_mul(BlockMeta::BYTE_LEN)
                    .context("durable block metadata offset overflow")?,
            )
            .context("durable block metadata offset overflow")
    }

    fn write_block_meta(&mut self, block: usize, meta: BlockMeta) -> Result<()> {
        self.note_block_touched(block);
        #[cfg(test)]
        let _io_class =
            io_measurement::classify(if matches!(meta.state(), Ok(BlockState::Retired)) {
                io_measurement::WriteClass::Retirement
            } else {
                io_measurement::WriteClass::Allocator
            });
        let _mutation = self.native_mutation_guard()?;
        let _arena = self.lock_block_arena_ref(block)?;
        let old = self.block_metas[block];
        let table = self.block_table_offset();
        if let Err(error) =
            write_persistent_block_meta(&mut self.mapping, &mut self.block_metas, table, block, meta)
        {
            self.invalidate_arenas_after_failure(block..block + 1);
            self.note_meta_streams_changed(old, meta)?;
            return Err(error);
        }
        self.note_meta_streams_changed(old, meta)?;
        self.note_arena_changed(block)
    }

    fn flush_block_meta_range(&self, start: usize, count: usize) -> Result<()> {
        let offset = self.block_meta_offset(start)?;
        let len = count
            .checked_mul(BlockMeta::BYTE_LEN)
            .context("durable block metadata flush length overflow")?;
        self.flush(offset, len)
    }

    fn load_block_meta_table(&mut self, header: RegionHeader) -> Result<()> {
        let table_blocks = usize::try_from(header.block_table_block_count)
            .context("transactional block table block count overflow")?;
        ensure!(
            table_blocks > 0,
            "transactional region has no block metadata table"
        );
        let table_bytes = table_blocks
            .checked_mul(BLOCK_SIZE)
            .context("transactional block table byte length overflow")?;
        let bytes = self.read(self.block_table_offset(), table_bytes)?;
        for block in 0..self.num_blocks() {
            let start = block
                .checked_mul(BlockMeta::BYTE_LEN)
                .context("durable block metadata decode offset overflow")?;
            let end = start + BlockMeta::BYTE_LEN;
            self.block_metas[block] = BlockMeta::from_bytes(&bytes[start..end])?;
        }
        Ok(())
    }

    pub(crate) fn grow_to_blocks(&mut self, new_block_count: usize) -> Result<Option<RegionChunk>> {
        let _mutation = self.native_mutation_guard()?;
        let old_block_count = self.num_blocks();
        ensure!(
            new_block_count >= old_block_count,
            "transactional FileBackedMemory block region cannot shrink"
        );
        if new_block_count == old_block_count {
            return Ok(None);
        }
        ensure!(
            block_table_block_count(old_block_count)? == block_table_block_count(new_block_count)?
                && metadata_desc_start_block(old_block_count)?
                    == metadata_desc_start_block(new_block_count)?
                && type_layout_metadata_start_block(old_block_count)?
                    == type_layout_metadata_start_block(new_block_count)?
                && reserved_metadata_blocks(old_block_count)?
                    == reserved_metadata_blocks(new_block_count)?,
            "file-backed block region grow would require metadata table relocation"
        );

        let bytes_len = new_block_count
            .checked_mul(BLOCK_SIZE)
            .context("transactional FileBackedMemory block region size overflow")?;
        // A crash in an earlier growth can have left the file longer already;
        // its zero tail is reused, never truncated.
        if self.mapping.len() < bytes_len {
            self.mapping.remap_len(bytes_len)?;
        }

        let additional_blocks = new_block_count - old_block_count;
        self.block_entries
            .resize(new_block_count, BlockEntry::default());
        self.block_metas.resize(new_block_count, BlockMeta::free());
        for entry in &mut self.block_entries[old_block_count..new_block_count] {
            entry.used = 1;
            entry.list_num = ListKind::Used as i16;
        }
        for block in old_block_count..new_block_count {
            self.write_block_meta(block, BlockMeta::free())?;
        }

        let line_count = bytes_len / IMMIX_LINE_SIZE;
        self.line_marks.resize(
            line_count,
            LineMark {
                mark: IMMIX_LINE_MARK_RESET_VALUE,
            },
        );
        // As on DAX: the new Free descriptors are durable before the larger
        // block count is published in one atomic header word, so no crash
        // image counts a block whose descriptor is not durable. Open trusts
        // the header over the longer file (`existing_image_block_count`).
        self.flush_block_meta_range(old_block_count, additional_blocks)?;
        self.fence()?;
        let current = self.region_header()?;
        let next = region_header_for_num_blocks(new_block_count, self.storage_incarnation()?)?;
        publish_region_block_count(&mut self.mapping, current, next)?;
        self.flush(0, size_of::<RegionHeader>())?;
        self.fence()?;

        Ok(Some(RegionChunk {
            start_block: old_block_count,
            block_count: additional_blocks,
        }))
    }

    /// Deliberately bypass the checked metadata publisher for corrupt-image tests.
    #[cfg(test)]
    pub(crate) fn corrupt_block_meta_for_test(
        &mut self,
        block: usize,
        meta: BlockMeta,
    ) -> Result<()> {
        let offset = self.block_meta_offset(block)?;
        self.write(offset, &meta.as_bytes())?;
        self.block_metas[block] = meta;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn block_meta_for_test(&self, block: usize) -> Result<BlockMeta> {
        self.block_metas
            .get(block)
            .copied()
            .context("test block metadata index out of bounds")
    }

    fn initialize_region_image(&mut self) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        self.reset_recovered_state();
        let reserved_metadata_blocks = reserved_metadata_blocks(self.num_blocks())?;
        ensure!(
            self.num_blocks() >= reserved_metadata_blocks,
            "transactional file-backed region needs at least {reserved_metadata_blocks} blocks for metadata"
        );
        self.mark_blocks_used(0, reserved_metadata_blocks)?;
        self.write_region_header(region_header_for_num_blocks(
            self.num_blocks(),
            fresh_storage_incarnation(),
        )?)?;
        for block in 0..self.num_blocks() {
            self.write_block_meta(block, BlockMeta::free())?;
        }
        for block in 0..reserved_metadata_blocks {
            self.write_block_meta(
                block,
                BlockMeta::active(
                    super::durable_log::BlockKind::Metadata,
                    0,
                    0,
                    u32::try_from(block).unwrap(),
                    1,
                ),
            )?;
        }
        self.write_metadata_desc_table()?;
        self.write_type_layout_metadata_block(&empty_type_layout_metadata_block())?;
        self.flush_block_meta_range(0, self.num_blocks())?;
        self.flush(
            REGION_HEADER_BLOCK as usize * BLOCK_SIZE,
            reserved_metadata_blocks * BLOCK_SIZE,
        )?;
        self.fence()
    }

    fn region_header(&self) -> Result<RegionHeader> {
        RegionHeader::from_bytes(self.mapping.read_array::<{ size_of::<RegionHeader>() }>(0)?)
    }

    pub(crate) fn storage_incarnation(&self) -> Result<StorageIncarnation> {
        let incarnation = self.region_header()?.storage_incarnation;
        ensure!(
            incarnation.is_valid(),
            "transactional file-backed region image has no storage incarnation"
        );
        Ok(incarnation)
    }

    pub(crate) fn storage_coordination_key(&self) -> Result<StorageCoordinationKey> {
        self.mapping.storage_coordination_key()
    }

    fn write_region_header(&mut self, header: RegionHeader) -> Result<()> {
        #[cfg(test)]
        let _io_class = io_measurement::classify(io_measurement::WriteClass::Bootstrap);
        self.mapping.write(0, &header.as_bytes())
    }

    fn validate_region_header(&self, header: RegionHeader) -> Result<()> {
        ensure!(
            header.magic == REGION_MAGIC,
            "transactional file-backed region image has invalid magic"
        );
        ensure!(
            header.storage_incarnation.is_valid(),
            "transactional file-backed region image has no storage incarnation"
        );
        ensure!(
            usize::try_from(header.block_size).ok() == Some(BLOCK_SIZE),
            "transactional file-backed region image has unexpected block size"
        );
        // Research file-backed region images intentionally require the current
        // single type-layout descriptor shape; legacy zero-metadata images are rejected.
        ensure!(
            header.block_table_start_block == BLOCK_TABLE_START_BLOCK
                && header.block_table_block_count == block_table_block_count(self.num_blocks())?
                && header.metadata_descs_start_block
                    == metadata_desc_start_block(self.num_blocks())?
                && header.metadata_descs_block_count == METADATA_DESC_BLOCK_COUNT
                && header.num_descs == 1,
            "transactional file-backed region image has malformed metadata descriptor table header"
        );
        let expected_blocks = usize::try_from(header.num_blocks)
            .context("transactional file-backed region block count overflow")?;
        ensure!(
            expected_blocks == self.num_blocks(),
            "transactional file-backed region image length does not match header"
        );
        let descs = self.read_metadata_descs(header)?;
        ensure!(
            descs.len() == 1,
            "transactional file-backed region image must contain exactly one metadata descriptor"
        );
        validate_type_layout_metadata_desc(descs[0], self.num_blocks())?;
        Ok(())
    }

    fn rebuild_state_from_image(&mut self) -> Result<()> {
        let _mutation = self.native_mutation_guard()?;
        // A whole-image rebuild reads and repairs every arena: hold them all
        // so no other handle's allocation is half-written underneath it.
        let _arenas = self.exclusive_arenas_ref()?;
        // The schema selects the global header-before-Active protocol. No old
        // image may enter repair merely because its bytes resemble an empty tail.
        ensure!(
            self.region_header()?.magic == REGION_MAGIC,
            "unsupported allocation publication region schema"
        );
        self.gc_validate_live_copy_before_rebuild()?;
        let reserved_metadata_blocks = reserved_metadata_blocks(self.num_blocks())?;
        let reuse_free_plan =
            retirement_repair::plan_reuse_free(&self.block_metas, reserved_metadata_blocks)?;
        let allocation_plan = allocation_repair::plan(
            &self.view(),
            reuse_free_plan.projected_metas(),
            reserved_metadata_blocks,
        )?;
        let retirement_plan =
            retirement_repair::plan(allocation_plan.projected_metas(), reserved_metadata_blocks)?;
        let free_runs = retirement_repair::free_runs(
            allocation_plan.projected_metas(),
            reserved_metadata_blocks,
        )?;
        let mut projected = allocation_plan.projected_metas().to_vec();
        for retired in &retirement_plan {
            let start = retired.chunk_start as usize;
            projected[start..start + retired.chunk_blocks as usize].fill(*retired);
        }
        // Validate strict selected authority on the COMPLETE proposed image
        // before the first allocation/retirement write, flush or allocator reset.
        let (policy_revision, policy_states) = {
            let physical = self.view();
            let projection = ProjectedBlockRegion {
                physical: &physical,
                metas: &projected,
            };
            self.prepare_policy_refresh_from(&BlockRegionBackendView::new(&projection))?
        };
        retirement_repair::apply_reuse_free(self, &reuse_free_plan)?;
        apply_allocation_repair(self, &allocation_plan)?;
        retirement_repair::apply_for_rebuild(self, &retirement_plan, &free_runs)?;
        self.reset_recovered_state();
        self.mark_blocks_used(0, reserved_metadata_blocks)?;

        let mut chunk_tails = BTreeMap::<u32, (u32, u32)>::new();
        let mut log_tails = BTreeMap::<u32, (u32, u32)>::new();
        let mut covered_blocks = vec![false; self.num_blocks()];
        let mut block = reserved_metadata_blocks;
        while block < self.num_blocks() {
            let start_block = u32::try_from(block).context("transactional block index overflow")?;
            let meta = self.block_metas[block];
            if !meta.is_active_or_sealed()? {
                block += 1;
                continue;
            }
            match self.block_magic(start_block)? {
                LOG_BLOCK_MAGIC => {
                    if meta.kind()? != BlockKind::Log {
                        block += 1;
                        continue;
                    }
                    let header = self.log_block_header(start_block)?;
                    covered_blocks[block] = true;
                    self.mark_blocks_used(block, 1)?;
                    let state = self.streams.entry(header.stream_id).or_default();
                    let next_log_seq = header
                        .block_seq
                        .checked_add(1)
                        .context("transactional log block sequence overflow")?;
                    state.next_log_block_seq = state.next_log_block_seq.max(next_log_seq);
                    match log_tails.get(&header.stream_id) {
                        Some((current_seq, _)) if *current_seq >= header.block_seq => {}
                        _ => {
                            log_tails.insert(header.stream_id, (header.block_seq, start_block));
                        }
                    }
                    block += 1;
                }
                DATA_CHUNK_MAGIC => {
                    if !matches!(
                        meta.kind()?,
                        BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog
                    ) {
                        block += 1;
                        continue;
                    }
                    let header = self.data_chunk_header(start_block)?;
                    let chunk_blocks = usize::try_from(header.chunk_blocks)
                        .context("transactional data chunk block count overflow")?;
                    ensure!(
                        chunk_blocks > 0,
                        "transactional data chunk at block {start_block} has zero blocks"
                    );
                    ensure!(
                        block + chunk_blocks <= self.num_blocks(),
                        "transactional data chunk at block {start_block} exceeds region"
                    );
                    covered_blocks[block..block + chunk_blocks].fill(true);
                    self.mark_blocks_used(block, chunk_blocks)?;
                    let state = self.streams.entry(header.stream_id).or_default();
                    let next_chunk_seq = header
                        .chunk_seq
                        .checked_add(1)
                        .context("transactional data chunk sequence overflow")?;
                    state.next_data_chunk_seq = state.next_data_chunk_seq.max(next_chunk_seq);
                    match chunk_tails.get(&header.stream_id) {
                        Some((current_seq, _)) if *current_seq >= header.chunk_seq => {}
                        _ => {
                            chunk_tails.insert(header.stream_id, (header.chunk_seq, start_block));
                        }
                    }
                    block += chunk_blocks;
                }
                _ => {
                    block += 1;
                }
            }
        }

        let mut repaired_runs = Vec::new();
        let mut repair_start = None;
        let mut repair_len = 0usize;
        for (block, covered) in covered_blocks
            .iter()
            .copied()
            .enumerate()
            .skip(reserved_metadata_blocks)
        {
            let meta = self.block_metas[block];
            let state = meta.state()?;
            let kind = meta.kind()?;
            let orphaned_reservation = !covered
                && kind != BlockKind::Metadata
                && matches!(state, BlockState::Active | BlockState::Sealed);
            if orphaned_reservation {
                self.write_block_meta(block, retirement_repair::orphan_free(meta))?;
                self.block_entries[block] = BlockEntry::default();
                if let Some(start) = repair_start {
                    if start + repair_len == block {
                        repair_len += 1;
                    } else {
                        repaired_runs.push((start, repair_len));
                        repair_start = Some(block);
                        repair_len = 1;
                    }
                } else {
                    repair_start = Some(block);
                    repair_len = 1;
                }
            }
        }
        if let Some(start) = repair_start {
            repaired_runs.push((start, repair_len));
        }
        if !repaired_runs.is_empty() {
            for (start, len) in repaired_runs {
                self.flush_block_meta_range(start, len)?;
            }
            self.fence()?;
        }

        for (stream_id, (_, start_block)) in chunk_tails {
            self.streams
                .entry(stream_id)
                .or_default()
                .current_data_chunk_start = Some(start_block);
        }
        for (stream_id, (_, start_block)) in log_tails {
            self.streams
                .entry(stream_id)
                .or_default()
                .current_log_block_start = Some(start_block);
        }

        if let Some(states) = policy_states {
            self.streams = states;
        }
        self.append_policy_revision = policy_revision;
        self.gc_finish_copy_rebuild()?;
        self.full_arenas.clear();
        self.sync_stream_versions();
        self.sync_arena_versions()
    }

    fn mark_blocks_used(&mut self, start: usize, block_count: usize) -> Result<()> {
        let end = start
            .checked_add(block_count)
            .context("transactional used-block range overflow")?;
        ensure!(
            end <= self.block_entries.len(),
            "transactional used-block range out of bounds"
        );
        ensure!(
            self.block_entries[start..end]
                .iter()
                .all(|entry| entry.used == 0),
            "transactional used-block range overlaps existing chunk"
        );
        for entry in &mut self.block_entries[start..end] {
            entry.used = 1;
            entry.list_num = ListKind::Used as i16;
        }
        Ok(())
    }

    fn load_validated_type_layout_metadata_desc(&self) -> Result<MetaDataDesc> {
        let header = self.region_header()?;
        self.validate_region_header(header)?;
        let mut descs = self.read_metadata_descs(header)?;
        Ok(descs.remove(0))
    }

    fn read_metadata_descs(&self, header: RegionHeader) -> Result<Vec<MetaDataDesc>> {
        let start_block = usize::try_from(header.metadata_descs_start_block)
            .context("transactional metadata descriptor start block overflow")?;
        let offset = start_block
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata descriptor offset overflow")?;
        let desc_count = usize::try_from(header.num_descs)
            .context("transactional metadata descriptor count overflow")?;
        let byte_len = desc_count
            .checked_mul(MetaDataDesc::BYTE_LEN)
            .context("transactional metadata descriptor table length overflow")?;
        let table_capacity = usize::try_from(header.metadata_descs_block_count)
            .context("transactional metadata descriptor block count overflow")?
            .checked_mul(BLOCK_SIZE)
            .context("transactional metadata descriptor table capacity overflow")?;
        ensure!(
            byte_len <= table_capacity,
            "transactional metadata descriptor table exceeds reserved blocks"
        );

        let bytes = self.read(offset, byte_len)?;
        let mut descs = Vec::with_capacity(desc_count);
        for chunk in bytes.chunks_exact(MetaDataDesc::BYTE_LEN) {
            descs.push(MetaDataDesc::from_bytes(chunk)?);
        }
        Ok(descs)
    }

    fn write_metadata_desc_table(&mut self) -> Result<()> {
        #[cfg(test)]
        let _io_class = io_measurement::classify(io_measurement::WriteClass::Bootstrap);
        let offset = self.block_offset(metadata_desc_start_block(self.num_blocks())?)?;
        let mut bytes = vec![0; BLOCK_SIZE];
        bytes[..MetaDataDesc::BYTE_LEN]
            .copy_from_slice(&type_layout_metadata_desc(self.num_blocks())?.as_bytes());
        self.write(offset, &bytes)
    }

    fn block_offset(&self, block: u32) -> Result<usize> {
        let block = usize::try_from(block).context("transactional block index overflow")?;
        ensure!(
            block < self.num_blocks(),
            "transactional block index out of bounds"
        );
        block
            .checked_mul(BLOCK_SIZE)
            .context("transactional block offset overflow")
    }

    pub(crate) fn block_meta(&self, block: u32) -> Result<BlockMeta> {
        let block = usize::try_from(block).context("transactional block index overflow")?;
        self.block_metas
            .get(block)
            .copied()
            .context("transactional FileBackedMemory block metadata index out of bounds")
    }

    fn write_log_block_header(&mut self, start_block: u32, header: LogBlockHeader) -> Result<()> {
        let _arena = self.lock_block_arena_ref(start_block as usize)?;
        #[cfg(test)]
        let _io_class = io_measurement::classify(io_measurement::WriteClass::Visibility);
        self.write(self.block_offset(start_block)?, &header.as_bytes())?;
        self.note_stream_changed(header.stream_id);
        Ok(())
    }

    fn write_data_chunk_header(&mut self, start_block: u32, header: DataChunkHeader) -> Result<()> {
        let _arena = self.lock_block_arena_ref(start_block as usize)?;
        #[cfg(test)]
        let _io_class = io_measurement::classify(io_measurement::WriteClass::Visibility);
        self.write(self.block_offset(start_block)?, &header.as_bytes())?;
        self.note_stream_changed(header.stream_id);
        Ok(())
    }
}

impl BlockRegionBackend for FileBackedMemoryBlockRegion {
    native_backend_shared_members!();

    fn alloc_chunk(&mut self, block_count: usize) -> Result<RegionChunk> {
        self.alloc_chunk(block_count)
    }

    /// `msync(MS_SYNC)` of the page-aligned range (`FileBackedMapping::flush`),
    /// under the region's mutation guard: durable on return.
    fn flush(&self, offset: usize, len: usize) -> Result<()> {
        self.flush(offset, len)
    }

    /// `fdatasync` (`FileBackedMapping::fence_data`), under the region's
    /// mutation guard.
    fn fence(&self) -> Result<()> {
        self.fence()
    }

    /// A metadata clone of the mapping: same backing, no owner, no
    /// preparation grant, its own zero store count.
    fn mapped_region_source(&self) -> Option<Arc<dyn MappedRegionSource>> {
        Some(Arc::new(self.mapping.metadata_clone()) as Arc<dyn MappedRegionSource>)
    }

    /// Refuses growth that would move the metadata tables. Remaps, writes the
    /// new entries `Free`, rewrites the whole `RegionHeader`, then flushes the
    /// entries and the header and fences once.
    fn grow_to_blocks(&mut self, new_block_count: usize) -> Result<Option<RegionChunk>> {
        self.grow_to_blocks(new_block_count)
    }
}

fn type_layout_metadata_desc(num_blocks: usize) -> Result<MetaDataDesc> {
    Ok(MetaDataDesc {
        kind: TYPE_LAYOUT_META_KIND,
        fixed_bytes: 4,
        unit_size: 1,
        bytes_per_unit: 1,
        padding: 0,
        offset: u64::try_from(
            usize::try_from(type_layout_metadata_start_block(num_blocks)?).unwrap() * BLOCK_SIZE,
        )
        .unwrap(),
    })
}

fn region_header_for_num_blocks(
    num_blocks: usize,
    storage_incarnation: StorageIncarnation,
) -> Result<RegionHeader> {
    Ok(RegionHeader {
        magic: REGION_MAGIC,
        block_size: u32::try_from(BLOCK_SIZE).unwrap(),
        num_blocks: u32::try_from(num_blocks)
            .context("transactional file-backed region block count overflow")?,
        block_table_start_block: BLOCK_TABLE_START_BLOCK,
        block_table_block_count: block_table_block_count(num_blocks)?,
        metadata_descs_start_block: metadata_desc_start_block(num_blocks)?,
        metadata_descs_block_count: METADATA_DESC_BLOCK_COUNT,
        num_descs: 1,
        storage_incarnation,
    })
}

#[cfg(test)]
pub(crate) fn file_backed_region_storage_incarnation(path: &Path) -> Result<StorageIncarnation> {
    let mut file = File::open(path).with_context(|| {
        format!(
            "failed to open transactional file-backed region {}",
            path.display()
        )
    })?;
    let mut bytes = vec![0; size_of::<RegionHeader>()];
    file.read_exact(&mut bytes).with_context(|| {
        format!(
            "failed to read transactional file-backed region header {}",
            path.display()
        )
    })?;
    let header = RegionHeader::from_bytes(bytes)?;
    ensure!(
        header.magic == REGION_MAGIC && header.block_size == u32::try_from(BLOCK_SIZE).unwrap(),
        "transactional file-backed region image has an invalid header"
    );
    ensure!(
        header.storage_incarnation.is_valid(),
        "transactional file-backed region image has no storage incarnation"
    );
    Ok(header.storage_incarnation)
}

pub(crate) fn validate_type_layout_metadata_desc(
    desc: MetaDataDesc,
    num_blocks: usize,
) -> Result<()> {
    match desc.kind {
        TYPE_LAYOUT_META_KIND => {}
        kind => {
            bail!(
                "transactional file-backed region image has unknown metadata descriptor kind {kind:#x}"
            )
        }
    }
    ensure!(
        desc.fixed_bytes == 4 && desc.unit_size == 1 && desc.bytes_per_unit == 1,
        "transactional file-backed region image has malformed type-layout metadata descriptor"
    );

    let start = usize::try_from(desc.offset).context("transactional metadata offset overflow")?;
    ensure!(
        start % BLOCK_SIZE == 0,
        "transactional metadata descriptor offset must be block-aligned"
    );
    let start_block = start / BLOCK_SIZE;
    let block_count = usize::try_from(TYPE_LAYOUT_METADATA_BLOCK_COUNT)
        .context("transactional metadata block count overflow")?;
    let end_block = start_block
        .checked_add(block_count)
        .context("transactional metadata descriptor block range overflow")?;
    ensure!(
        end_block <= num_blocks,
        "transactional metadata descriptor exceeds region bounds"
    );
    ensure!(
        start_block >= 1,
        "transactional metadata descriptor overlaps region header block"
    );
    let type_layout_metadata_start_block =
        usize::try_from(type_layout_metadata_start_block(num_blocks)?)
            .context("transactional metadata start block overflow")?;
    let reserved_metadata_blocks = reserved_metadata_blocks(num_blocks)?;
    ensure!(
        start_block == type_layout_metadata_start_block && end_block <= reserved_metadata_blocks,
        "transactional metadata descriptor overlaps log or data blocks"
    );
    Ok(())
}

/// Narrow recovered-winner summary exported for file-backed persistence tests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransactionPersistenceRecoveredWinner {
    /// Logical granule or object identifier chosen by recovery.
    pub logical_id: u64,
    /// Committed version chosen by recovery.
    pub version: u32,
}

/// Narrow recovered object-winner summary exported for file-backed persistence tests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransactionPersistenceRecoveredObjectWinner {
    /// Persistent object identity selected by recovery.
    pub object_id: u64,
    /// Committed object version selected by recovery.
    pub version: u32,
    /// Serialized object record bytes selected by recovery.
    pub record_bytes: Vec<u8>,
}

/// Narrow recovered linear-memory undo rollback summary exported for
/// file-backed persistence tests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransactionPersistenceRecoveredTMemoryUndoRollback {
    /// Logical tmemory granule identifier selected for rollback.
    pub logical_id: u64,
    /// Undo-record version selected for rollback.
    pub version: u32,
    /// Old committed granule bytes that should be restored.
    pub old_granule_bytes: Vec<u8>,
}

/// Narrow recovered-region summary exported for file-backed persistence tests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransactionPersistenceRecoveredRegion {
    /// Winners selected by chunk-scan plus log replay recovery.
    pub winners: Vec<TransactionPersistenceRecoveredWinner>,
    /// Persistent object winners selected by recovery.
    pub object_winners: Vec<TransactionPersistenceRecoveredObjectWinner>,
    /// Persistent object ids recovered from root-bearing globals/tables.
    pub root_object_ids: Vec<u64>,
    /// TMemory undo records from transactions that did not publish LP.
    pub tmemory_undo_rollbacks: Vec<TransactionPersistenceRecoveredTMemoryUndoRollback>,
    /// Largest committed file-backed tmemory size recovered from size publications.
    pub committed_tmemory_pages: Option<u64>,
}

/// Creates a file-backed durable region image for restart smoke tests.
pub fn create_file_backed_region_image(path: &Path, num_blocks: u32) -> Result<()> {
    let _log = crate::runtime::transaction::TxDurableLog::create_file_backed(path, num_blocks)?;
    Ok(())
}

/// Publishes one committed tmemory update into a file-backed durable region image.
pub fn publish_committed_tmemory_update(
    path: &Path,
    stream_id: u32,
    logical_id: u64,
    version: u32,
    payload: &[u8],
) -> Result<()> {
    publish_committed_data_record(
        path,
        stream_id,
        logical_id,
        version,
        PackedGranuleDomain::TMemory as u16,
        0,
        payload,
    )
}

/// Publishes one committed tmemory undo record into a file-backed durable region image.
pub fn publish_committed_tmemory_undo_for_test(
    path: &Path,
    stream_id: u32,
    logical_id: u64,
    version: u32,
    payload: &[u8],
) -> Result<()> {
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path)?;
    let stream = region.alloc_stream(0x8000_0000 | stream_id)?;
    let record = TMemory::encode_granule_undo_data_record(
        logical_id,
        version,
        PackedGranuleDomain::TMemory as u16,
        0,
        payload,
    )?;
    let location = region.append_data_record(stream, &record)?;
    let log_block = region.alloc_log_block(stream_id, 0)?;
    let mut entry = TMemory::publication_log_entry(
        logical_id,
        version,
        stream_id << 1,
        location.data_block,
        location.data_offset,
        region.block_generation(location.data_block)?,
        true,
    )?;
    entry.set_role(TxLogEntryRole::TMemoryUndo);
    entry.seal_crc32();
    flush_chunk_for_recovery(&region, location.chunk_start_block)?;
    region.fence()?;
    write_log_entries_to_file_backed_region(&mut region, log_block, &[entry])?;
    region.flush(region.block_offset(log_block)?, BLOCK_SIZE)?;
    region.fence()?;
    Ok(())
}

/// Publishes one committed persistent struct object into a file-backed region.
pub fn publish_committed_struct_object(
    path: &Path,
    stream_id: u32,
    object_id: u64,
    version: u32,
    type_info: u32,
    payload: &[u8],
) -> Result<()> {
    let fields = payload
        .iter()
        .map(|byte| ObjectValue::I32(i32::from(*byte)))
        .collect::<Vec<_>>();
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path)?;
    region.append_type_layout_metadata(&scalar_struct_type_layout_for_test(
        type_info,
        fields.len(),
    )?)?;
    let object_record = encode_object_record_for_recovery(
        object_id,
        version,
        ObjectKind::Struct as u16,
        type_info,
        &ObjectPayload::Struct(fields),
    )?;
    #[cfg(feature = "transaction-address-offset")]
    {
        use crate::runtime::transaction::direct_address::DirectRef;
        use crate::runtime::transaction::direct_chain::DirectPublicationKey;
        use crate::runtime::transaction::persist::direct_chain_format;

        // This diagnostic fixture has scalar fields only. Select the actual
        // committed predecessor and a stamp above retained selected members;
        // neither a synthetic address nor a legacy DIRECT-only frame suffices.
        let recovered = recover_file_backed_region_snapshot(&region)?;
        let mut predecessor = 0;
        let mut timestamp = 1;
        for source in recovered.object_metadata.direct_chain_sources()? {
            let DirectRef::Persistent(reference) = DirectRef::decode(source.raw)? else {
                unreachable!()
            };
            let at = usize::try_from(reference.file_offset())?;
            let outer =
                TxDataRecordHeader::from_bytes(&region.read(at, size_of::<TxDataRecordHeader>())?)?;
            let aux_at = at
                .checked_add(size_of::<TxDataRecordHeader>())
                .and_then(|at| at.checked_add(outer.payload_len as usize))
                .context("fixture chain auxiliary offset overflow")?;
            let metadata = direct_chain_format::metadata_from_aux(
                outer,
                &region.read(aux_at, direct_chain_format::AUX_IMMUTABLE_BYTES)?,
            )?;
            timestamp = timestamp.max(
                metadata
                    .timestamp
                    .checked_add(1)
                    .context("fixture stamp overflow")?,
            );
            if source.object == object_id {
                // Canonical sources are ordered by object/version.
                predecessor = source.raw;
            }
        }
        let record = TMemory::encode_publication_data_record(
            pack_object_granule_id(PackedGranuleDomain::TStruct, object_id)?,
            version,
            PackedGranuleDomain::TStruct as u16,
            type_info,
            &object_record,
        )?;
        let allocation = direct_chain_format::encode_version_record(
            record,
            direct_chain_format::VersionMetadata {
                predecessor,
                timestamp,
                publication: DirectPublicationKey {
                    stream: stream_id,
                    transaction: stream_id,
                },
            },
        )?;
        return publish_committed_encoded_record_into_region(&mut region, stream_id, &allocation);
    }
    #[cfg(not(feature = "transaction-address-offset"))]
    publish_committed_data_record_into_region(
        &mut region,
        stream_id,
        pack_object_granule_id(PackedGranuleDomain::TStruct, object_id)?,
        version,
        PackedGranuleDomain::TStruct as u16,
        type_info,
        &object_record,
    )
}

/// Publishes one committed global root pointing at a persistent object.
pub fn publish_committed_global_object_root(
    path: &Path,
    stream_id: u32,
    object_id: u64,
) -> Result<()> {
    let mut payload = Vec::new();
    #[cfg(feature = "transaction-address-offset")]
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path)?;
    #[cfg(feature = "transaction-address-offset")]
    {
        let recovered = recover_file_backed_region_snapshot(&region)?;
        let winner = recovered
            .winners
            .iter()
            .find(|winner| {
                super::unpack_object_granule_id(winner.logical_id)
                    .is_ok_and(|(_, id)| id == object_id)
            })
            .context("global root target has no committed object publication")?;
        let meta = region.view().block_meta(winner.data_block)?;
        let offset = u64::from(winner.data_block)
            .checked_mul(BLOCK_SIZE as u64)
            .and_then(|at| at.checked_add(u64::from(winner.data_offset)))
            .context("global root target offset overflow")?;
        let raw = crate::runtime::transaction::direct_address::PersistentDirectRef::new(
            offset,
            meta.generation,
        )?
        .as_raw();
        payload.extend_from_slice(&raw.to_le_bytes());
    }
    payload.extend_from_slice(
        &object_id
            .checked_add(1)
            .context("object root encoding overflow")?
            .to_le_bytes(),
    );
    #[cfg(feature = "transaction-address-offset")]
    return publish_committed_data_record_into_region(
        &mut region,
        stream_id,
        (PackedGranuleDomain::TGlobal as u64) << 60,
        1,
        PackedGranuleDomain::TGlobal as u16,
        0,
        &payload,
    );
    #[cfg(not(feature = "transaction-address-offset"))]
    publish_committed_data_record(
        path,
        stream_id,
        (PackedGranuleDomain::TGlobal as u64) << 60,
        1,
        PackedGranuleDomain::TGlobal as u16,
        0,
        &payload,
    )
}

fn publish_committed_data_record(
    path: &Path,
    stream_id: u32,
    logical_id: u64,
    version: u32,
    kind: u16,
    type_info: u32,
    payload: &[u8],
) -> Result<()> {
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path)?;
    publish_committed_data_record_into_region(
        &mut region,
        stream_id,
        logical_id,
        version,
        kind,
        type_info,
        payload,
    )
}

fn publish_committed_data_record_into_region(
    region: &mut FileBackedMemoryBlockRegion,
    stream_id: u32,
    logical_id: u64,
    version: u32,
    kind: u16,
    type_info: u32,
    payload: &[u8],
) -> Result<()> {
    let record =
        TMemory::encode_publication_data_record(logical_id, version, kind, type_info, payload)?;
    publish_committed_encoded_record_into_region(region, stream_id, &record)
}

// Preserve generic raw-frame injection: only the typed struct fixture above
// supplies native auxiliary bytes. Corruption helpers must not repair inputs.
fn publish_committed_encoded_record_into_region(
    region: &mut FileBackedMemoryBlockRegion,
    stream_id: u32,
    record: &[u8],
) -> Result<()> {
    let header = TxDataRecordHeader::from_bytes(&record[..size_of::<TxDataRecordHeader>()])?;
    let stream = region.alloc_stream(0x4000_0000 | stream_id)?;
    let location = region.append_data_record(stream, record)?;
    let log_block = region.alloc_log_block(stream_id, 0)?;
    let entry = TMemory::publication_log_entry(
        header.logical_id,
        header.version,
        stream_id << 1,
        location.data_block,
        location.data_offset,
        region.block_generation(location.data_block)?,
        true,
    )?;
    flush_chunk_for_recovery(region, location.chunk_start_block)?;
    region.fence()?;
    write_log_entries_to_file_backed_region(&mut *region, log_block, &[entry])?;
    region.flush(region.block_offset(log_block)?, BLOCK_SIZE)?;
    region.fence()?;
    Ok(())
}

fn scalar_struct_type_layout_for_test(
    type_layout_id: u32,
    field_count: usize,
) -> Result<PersistentTypeLayout> {
    let mut fields = Vec::with_capacity(field_count);
    for field_index in 0..field_count {
        let field_index = u32::try_from(field_index).context("test struct field index overflow")?;
        fields.push(StructTraceField {
            field_index,
            field_offset: field_index
                .checked_mul(4)
                .context("test struct field offset overflow")?,
            value_size: 4,
            kind: TraceSlotKind::Scalar,
        });
    }
    Ok(PersistentTypeLayout::Struct {
        id: TypeLayoutId::new(type_layout_id)
            .context("test struct type layout id cannot be zero")?,
        fingerprint: 0x7478_5f73_7472_0000
            ^ u64::from(type_layout_id)
            ^ (u64::try_from(field_count).context("test struct field count overflow")? << 32),
        body_size: u32::try_from(field_count)
            .context("test struct field count exceeds u32")?
            .checked_mul(4)
            .context("test struct body size overflow")?,
        fields,
    })
}

/// Corrupts the first durable log-entry CRC in a file-backed region image.
pub fn corrupt_first_log_crc(path: &Path) -> Result<()> {
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path)?;
    let mut block = 1usize;
    while block < region.num_blocks() {
        let start_block = u32::try_from(block).context("transactional block index overflow")?;
        match region.block_magic(start_block)? {
            LOG_BLOCK_MAGIC => {
                let entry_offset = region
                    .block_offset(start_block)?
                    .checked_add(size_of::<LogBlockHeader>())
                    .and_then(|offset| offset.checked_add(24))
                    .context("transactional log crc offset overflow")?;
                let mut crc_byte = region.read(entry_offset, 1)?;
                crc_byte[0] ^= 0x01;
                region.write(entry_offset, &crc_byte)?;
                region.flush(region.block_offset(start_block)?, BLOCK_SIZE)?;
                region.fence()?;
                return Ok(());
            }
            DATA_CHUNK_MAGIC => {
                let chunk_blocks =
                    usize::try_from(region.data_chunk_header(start_block)?.chunk_blocks)
                        .context("transactional data chunk block count overflow")?;
                ensure!(
                    chunk_blocks > 0,
                    "transactional data chunk at block {start_block} has zero blocks"
                );
                block += chunk_blocks;
            }
            _ => {
                block += 1;
            }
        }
    }

    bail!("transactional file-backed region image does not contain a log block")
}

/// Bumps the first object-data block generation in a file-backed region image.
pub fn bump_first_object_data_block_generation_for_test(path: &Path) -> Result<()> {
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path)?;
    for block in 0..region.num_blocks() {
        let meta = region
            .block_meta(u32::try_from(block).context("transactional block index overflow")?)?;
        if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::ObjectData {
            continue;
        }
        let chunk_start =
            usize::try_from(meta.chunk_start).context("object-data chunk start block overflow")?;
        let chunk_blocks =
            usize::try_from(meta.chunk_blocks).context("object-data chunk block count overflow")?;
        let chunk_end = chunk_start
            .checked_add(chunk_blocks)
            .context("object-data chunk block range overflow")?;
        ensure!(
            chunk_end <= region.num_blocks(),
            "object-data chunk metadata range is out of bounds"
        );
        let next_generation = meta
            .generation
            .checked_add(1)
            .context("object-data block generation overflow")?;
        let updated = BlockMeta::active(
            BlockKind::ObjectData,
            next_generation,
            meta.owner_thread,
            meta.chunk_start,
            meta.chunk_blocks,
        );
        for chunk_block in chunk_start..chunk_end {
            region.write_block_meta(chunk_block, updated)?;
        }
        region.flush_block_meta_range(chunk_start, chunk_blocks)?;
        region.fence()?;
        return Ok(());
    }

    bail!("transactional file-backed region image does not contain an object-data block")
}

/// Reopens a file-backed durable region image and runs region recovery.
pub fn reopen_and_recover_file_backed_region(
    path: &Path,
) -> Result<TransactionPersistenceRecoveredRegion> {
    let recovered = reopen_and_recover_file_backed_region_for_runtime(path)?;
    let objects = recovered.materialize_reachable_objects()?;
    summarize_recovered_region(recovered, objects)
}

/// Inspect committed publication bodies for storage/parser tests. This is
/// deliberately separate from persistent runtime recovery and liveness.
#[cfg(test)]
pub(crate) fn reopen_and_inspect_file_backed_publications_for_test(
    path: &Path,
) -> Result<TransactionPersistenceRecoveredRegion> {
    let region = FileBackedMemoryBlockRegion::open_for_test(path)?;
    let recovered = recover_file_backed_region_snapshot(&region)?;
    let objects = recovered.materialize_objects_for_diagnostics(&region.view())?;
    summarize_recovered_region(recovered, objects)
}

fn summarize_recovered_region(
    recovered: super::recovery::RecoveredRegion,
    objects: Vec<super::recovery::RecoveredObjectWinner>,
) -> Result<TransactionPersistenceRecoveredRegion> {
    let committed_tmemory_pages = recovered.committed_file_backed_tmemory_pages()?;
    let mapped_source = recovered
        .cloned_mapped_region_source()
        .context("recovered file-backed region does not expose a mapped region source")?;
    Ok(TransactionPersistenceRecoveredRegion {
        winners: recovered
            .winners
            .into_iter()
            .map(|winner| TransactionPersistenceRecoveredWinner {
                logical_id: winner.logical_id,
                version: winner.version,
            })
            .collect(),
        object_winners: objects
            .into_iter()
            .map(|winner| {
                let mut record_bytes = Vec::new();
                winner.with_source_record_bytes(mapped_source.as_ref(), &mut |bytes| {
                    record_bytes.extend_from_slice(bytes);
                    Ok(())
                })?;
                Ok(TransactionPersistenceRecoveredObjectWinner {
                    object_id: winner.object_id,
                    version: winner.version,
                    record_bytes,
                })
            })
            .collect::<Result<Vec<_>>>()?,
        root_object_ids: recovered.root_object_ids,
        tmemory_undo_rollbacks: recovered
            .tmemory_undo_rollbacks
            .into_iter()
            .map(
                |rollback| TransactionPersistenceRecoveredTMemoryUndoRollback {
                    logical_id: rollback.logical_id,
                    version: rollback.version,
                    old_granule_bytes: rollback.old_granule_bytes,
                },
            )
            .collect(),
        committed_tmemory_pages,
    })
}

/// Retires committed linear undo chunks that are not still needed for loose-end rollback.
pub(crate) fn retire_completed_linear_undo_chunks(
    region: &mut FileBackedMemoryBlockRegion,
) -> Result<Vec<u32>> {
    let (committed_chunks, loose_end_chunks) = collect_linear_undo_chunk_starts(region)?;
    region.retire_linear_undo_chunks(
        committed_chunks
            .difference(&loose_end_chunks)
            .copied()
            .collect::<Vec<_>>(),
    )
}

/// Retires committed linear undo chunks in a file-backed test image.
pub fn retire_completed_linear_undo_chunks_for_test(path: &Path) -> Result<Vec<u32>> {
    let mut region = FileBackedMemoryBlockRegion::open_for_test(path)?;
    retire_completed_linear_undo_chunks(&mut region)
}

fn collect_linear_undo_chunk_starts(
    region: &FileBackedMemoryBlockRegion,
) -> Result<(BTreeSet<u32>, BTreeSet<u32>)> {
    let view = region.view();
    let mut log_blocks_by_stream = BTreeMap::<u32, Vec<(u32, u32)>>::new();
    let mut block = 1usize;

    while block < view.num_blocks() {
        let start_block = u32::try_from(block).context("transactional block index overflow")?;
        let meta = view.block_meta(start_block)?;
        if !meta.is_active_or_sealed()? {
            block += 1;
            continue;
        }

        match view.block_magic(start_block)? {
            LOG_BLOCK_MAGIC => {
                if meta.kind()? != BlockKind::Log {
                    block += 1;
                    continue;
                }
                let header = view.log_block_header(start_block)?;
                log_blocks_by_stream
                    .entry(header.stream_id)
                    .or_default()
                    .push((header.block_seq, start_block));
                block += 1;
            }
            DATA_CHUNK_MAGIC => {
                if !matches!(
                        meta.kind()?,
                        BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog
                    ) {
                    block += 1;
                    continue;
                }
                let chunk_blocks =
                    usize::try_from(view.data_chunk_header(start_block)?.chunk_blocks)
                        .context("transactional data chunk block count overflow")?;
                ensure!(
                    chunk_blocks > 0,
                    "transactional data chunk at block {start_block} has zero blocks"
                );
                block += chunk_blocks;
            }
            _ => {
                block += 1;
            }
        }
    }

    let mut committed_chunks = BTreeSet::new();
    let mut loose_end_chunks = BTreeSet::new();
    for (stream_id, mut log_blocks) in log_blocks_by_stream {
        log_blocks.sort_unstable();
        let mut pending_txid = None;
        let mut pending_chunks = BTreeSet::new();

        for (_, log_block) in log_blocks {
            for entry in view.log_block_entries(log_block)? {
                ensure!(
                    entry.validate_crc32(),
                    "transactional recovery found corrupt log entry in stream {} block {}",
                    stream_id,
                    log_block
                );
                let txid = entry.tx_meta >> 1;
                if pending_txid.is_some_and(|current| current != txid) {
                    loose_end_chunks.extend(pending_chunks.iter().copied());
                    pending_chunks.clear();
                }
                pending_txid = Some(txid);

                if let Some(chunk_start_block) = linear_undo_chunk_start_for_entry(region, entry)? {
                    pending_chunks.insert(chunk_start_block);
                }

                if (entry.tx_meta & 1) != 0 {
                    committed_chunks.extend(pending_chunks.iter().copied());
                    pending_chunks.clear();
                    pending_txid = None;
                }
            }
        }

        if pending_txid.is_some() {
            loose_end_chunks.extend(pending_chunks);
        }
    }

    Ok((committed_chunks, loose_end_chunks))
}

fn linear_undo_chunk_start_for_entry(
    region: &FileBackedMemoryBlockRegion,
    entry: TxLogEntry,
) -> Result<Option<u32>> {
    if entry.role()? != TxLogEntryRole::TMemoryUndo {
        return Ok(None);
    }

    let meta = region.block_meta(entry.data_block)?;
    if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::LinearUndo {
        return Ok(None);
    }
    if meta.generation != entry.data_block_generation() {
        return Ok(None);
    }

    Ok(Some(meta.chunk_start))
}

pub(crate) fn reopen_and_recover_file_backed_region_for_runtime(
    path: &Path,
) -> Result<super::recovery::RecoveredRegion> {
    let region = FileBackedMemoryBlockRegion::open_for_test(path)?;
    recover_file_backed_region_snapshot(&region)
}

pub(crate) fn recover_file_backed_region_snapshot(
    region: &FileBackedMemoryBlockRegion,
) -> Result<super::recovery::RecoveredRegion> {
    recover_file_backed_region_snapshot_with_options(
        region,
        super::recovery::RecoveryOptions::default(),
    )
}

pub(crate) fn recover_file_backed_region_snapshot_with_options(
    region: &FileBackedMemoryBlockRegion,
    options: super::recovery::RecoveryOptions,
) -> Result<super::recovery::RecoveredRegion> {
    super::recovery::recover_region_with_options(
        &region.view(),
        region.load_type_layout_metadata()?,
        options,
    )
}

pub(crate) fn recover_dax_pmem_region_snapshot(
    region: &DaxPmemBlockRegion,
) -> Result<super::recovery::RecoveredRegion> {
    recover_dax_pmem_region_snapshot_with_options(
        region,
        super::recovery::RecoveryOptions::default(),
    )
}

pub(crate) fn recover_dax_pmem_region_snapshot_with_options(
    region: &DaxPmemBlockRegion,
    options: super::recovery::RecoveryOptions,
) -> Result<super::recovery::RecoveredRegion> {
    super::recovery::recover_region_with_options(
        &region.view(),
        region.load_type_layout_metadata()?,
        options,
    )
}

#[cfg(test)]
pub(crate) fn reopen_and_recover_file_backed_region_for_test(
    path: &Path,
) -> Result<super::recovery::RecoveredRegion> {
    reopen_and_recover_file_backed_region_for_runtime(path)
}

#[cfg(test)]
pub(crate) fn reopen_and_recover_file_backed_object_winners_for_test(
    path: &Path,
) -> Result<Vec<super::recovery::RecoveredObjectWinner>> {
    let recovered = reopen_and_recover_file_backed_region_for_test(path)?;
    recovered.committed_object_winners()
}

fn flush_chunk_for_recovery(
    region: &FileBackedMemoryBlockRegion,
    chunk_start_block: u32,
) -> Result<()> {
    let header = region.data_chunk_header(chunk_start_block)?;
    let chunk_blocks = usize::try_from(header.chunk_blocks)
        .context("transactional data chunk block count overflow")?;
    let flush_len = chunk_blocks
        .checked_mul(BLOCK_SIZE)
        .context("transactional data chunk flush length overflow")?;
    region.flush(region.block_offset(chunk_start_block)?, flush_len)
}

fn write_log_entries_to_file_backed_region(
    region: &mut FileBackedMemoryBlockRegion,
    start_block: u32,
    entries: &[TxLogEntry],
) -> Result<()> {
    let mut header = region.log_block_header(start_block)?;
    header.entry_count =
        u32::try_from(entries.len()).context("transactional log entry count overflow")?;
    let block_offset = region.block_offset(start_block)?;
    let mut offset = block_offset
        .checked_add(size_of::<LogBlockHeader>())
        .context("transactional log entry write offset overflow")?;
    ensure!(
        entries.len() <= region.log_entry_capacity(),
        "transactional helper log block is full"
    );
    let entries_start = offset;
    for entry in entries {
        region.write(offset, &encode_tx_log_entry(*entry))?;
        offset = offset
            .checked_add(size_of::<TxLogEntry>())
            .context("transactional log entry write offset overflow")?;
    }
    if offset > entries_start {
        region.flush(entries_start, offset - entries_start)?;
        region.fence()?;
    }
    region.write(block_offset, &header.as_bytes())?;
    Ok(())
}

fn encode_tx_log_entry(entry: TxLogEntry) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[0..8].copy_from_slice(&entry.logical_id.to_le_bytes());
    bytes[8..12].copy_from_slice(&entry.version.to_le_bytes());
    bytes[12..16].copy_from_slice(&entry.tx_meta.to_le_bytes());
    bytes[16..20].copy_from_slice(&entry.data_block.to_le_bytes());
    bytes[20..24].copy_from_slice(&entry.data_offset.to_le_bytes());
    bytes[24..28].copy_from_slice(&entry.crc32.to_le_bytes());
    bytes[28..32].copy_from_slice(&entry.entry_meta.to_le_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::transaction::type_layout::{
        PersistentTypeKind, PersistentTypeLayout, StructTraceField, TraceSlotKind, TypeLayoutId,
    };
    use crate::runtime::vm::memory::tmemory::DataChunkHeader;
    use crate::runtime::vm::memory::tmemory::durable_log::{BlockKind, BlockMeta};
    use crate::runtime::vm::memory::tmemory::metadata::{
        TYPE_LAYOUT_META_KIND, TYPE_LAYOUT_METADATA_HEADER_LEN, metadata_desc_start_block,
        reserved_metadata_blocks, type_layout_metadata_start_block,
    };
    use core::mem::size_of;
    use std::sync::{Mutex, OnceLock};

    const SMALL_DATA_RECORD_BYTES: usize = IMMIX_LINE_SIZE;
    const MEDIUM_DATA_RECORD_BYTES: usize = BLOCK_SIZE - size_of::<DataChunkHeader>();
    const LARGE_DATA_RECORD_BYTES: usize = MEDIUM_DATA_RECORD_BYTES + 1;

    #[cfg(unix)]
    #[test]
    fn io_measurement_file_backed_actual_ranges_flushes_and_fences() {
        // Created before begin: enrollment is by first use, not constructor.
        let page = rustix::param::page_size();
        let mut mapping = FileBackedMapping::new_temp(page * 3).unwrap();
        let run = io_measurement::begin();
        {
            let _outer = io_measurement::classify(io_measurement::WriteClass::Allocator);
            let _inner = io_measurement::classify(io_measurement::WriteClass::RecordAppend);
            mapping.write(8, &[1; 8]).unwrap();
        }
        mapping.write(12, &[2; 8]).unwrap(); // overlap with preceding write
        mapping.write(4, &[3; 4]).unwrap(); // backward, no overlap
        mapping.write(8, &[4; 4]).unwrap(); // adjacent
        assert!(mapping.write(page * 3, &[9]).is_err());
        assert!(mapping.write(usize::MAX, &[9]).is_err());
        mapping.write(page * 3, &[]).unwrap();
        assert_eq!(mapping.read(4, 4).unwrap(), [3; 4]);
        assert!(mapping.read(page * 3, 1).is_err());
        // Valid range exposure counts even if the consumer rejects its data.
        assert!(
            mapping
                .with_mapped_slice(4, 4, &mut |_| {
                    bail!("consumer rejected valid mapped bytes")
                })
                .is_err()
        );
        mapping.flush(1, 1).unwrap();
        mapping.flush(page - 1, 2).unwrap();
        mapping.flush(page * 3, 0).unwrap(); // no msync
        assert!(mapping.flush(page * 3, 1).is_err());
        assert!(mapping.flush(usize::MAX, 1).is_err());
        mapping.fence_data().unwrap();
        mapping.fence_all().unwrap();
        let c = io_measurement::snapshot();
        assert_eq!((c.write_attempted_calls, c.write_attempted_bytes), (7, 26));
        assert_eq!(
            (c.write_successful_calls, c.write_successful_bytes),
            (5, 24)
        );
        assert_eq!((c.read_attempted_calls, c.read_attempted_bytes), (3, 9));
        assert_eq!((c.read_successful_calls, c.read_successful_bytes), (2, 8));
        assert_eq!(
            (c.flush_attempted_calls, c.flush_attempted_requested_bytes),
            (5, 5)
        );
        assert_eq!(
            (c.flush_successful_calls, c.flush_successful_requested_bytes),
            (3, 3)
        );
        assert_eq!(c.flush_msync_attempted_calls, 2);
        assert_eq!(c.flush_msync_successful_calls, 2);
        assert_eq!(c.flush_expanded_page_bytes, (3 * page) as u64);
        assert_eq!(c.flush_attempted_expanded_page_bytes, (3 * page) as u64);
        assert_eq!(c.flush_msync_successful_argument_bytes, (page + 3) as u64);
        assert_eq!(c.fence_data_attempted_calls, 1);
        assert_eq!(c.fence_data_successful_calls, 1);
        assert_eq!(c.fence_all_attempted_calls, 1);
        assert_eq!(c.fence_all_successful_calls, 1);
        assert_eq!(c.write_adjacent_transitions, 1);
        assert_eq!(c.write_nonadjacent_transitions, 2);
        assert_eq!(c.write_backward_transitions, 1);
        assert_eq!(c.write_overlap_previous_calls, 1);
        assert_eq!(
            c.by_class[io_measurement::WriteClass::RecordAppend as usize].write_successful_bytes,
            8
        );
        assert_eq!(
            c.by_class[io_measurement::WriteClass::Unclassified as usize].write_successful_bytes,
            16
        );
        assert_eq!(c.write_classification, "PrimitiveCallsiteV1");
        assert_eq!(
            c.by_class
                .iter()
                .map(|v| v.write_attempted_calls)
                .sum::<u64>(),
            c.write_attempted_calls
        );
        assert_eq!(
            c.by_class
                .iter()
                .map(|v| v.write_attempted_bytes)
                .sum::<u64>(),
            c.write_attempted_bytes
        );
        assert_eq!(
            c.by_class
                .iter()
                .map(|v| v.write_successful_calls)
                .sum::<u64>(),
            c.write_successful_calls
        );
        assert_eq!(
            c.by_class
                .iter()
                .map(|v| v.write_successful_bytes)
                .sum::<u64>(),
            c.write_successful_bytes
        );
        assert!(
            !c.dax_supported && !c.device_bytes_supported && !c.filesystem_operations_supported
        );
        assert!(!c.counter_overflowed);
        drop(run);
        let _next = io_measurement::begin();
        assert_eq!(io_measurement::snapshot().write_attempted_calls, 0);
    }

    #[cfg(unix)]
    #[test]
    fn io_measurement_tracks_clones_threads_and_excludes_dax() {
        let page = rustix::param::page_size();
        let mut mapping = FileBackedMapping::new_temp(page).unwrap();
        let _run = io_measurement::begin();
        mapping.write(0, &[1; 4]).unwrap();
        let mut clone = mapping.clone();
        std::thread::spawn(move || {
            clone.write(4, &[2; 4]).unwrap();
            // An unrelated worker mapping is not attributed to this run.
            FileBackedMapping::new_temp(page)
                .unwrap()
                .write(0, &[9; 100])
                .unwrap();
        })
        .join()
        .unwrap();
        let mut other = FileBackedMapping::new_temp(page).unwrap();
        other.write(0, &[3; 4]).unwrap();
        mapping.write(8, &[4; 4]).unwrap();
        let mut dax = DaxPmemMapping::new_research_temp(page).unwrap();
        dax.write(0, &[9; 100]).unwrap();
        dax.flush(0, 100).unwrap();
        dax.fence().unwrap();
        let c = io_measurement::snapshot();
        assert_eq!(c.write_successful_bytes, 16);
        assert_eq!(c.write_successful_calls, 4);
        assert_eq!(c.registered_mappings, 2);
        assert_eq!(c.write_adjacent_transitions, 2);
        assert_eq!(c.write_mapping_switches, 2);
        assert!(c.dax_operations_excluded >= 1);
        assert_eq!(c.flush_attempted_calls, 0);
    }

    fn assert_sync<T: Sync>() {}

    fn file_backed_temp_test_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn mapped_source_bytes(source: &dyn MappedRegionSource, offset: usize, len: usize) -> Vec<u8> {
        let mut observed = Vec::new();
        source
            .with_mapped_slice(offset, len, &mut |bytes| {
                observed.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();
        observed
    }

    fn sample_struct_layout(id: u32, fingerprint: u64) -> PersistentTypeLayout {
        PersistentTypeLayout::Struct {
            id: TypeLayoutId::new(id).unwrap(),
            fingerprint,
            body_size: 24,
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

    fn sample_scalar_layout(id: u32, fingerprint: u64) -> PersistentTypeLayout {
        PersistentTypeLayout::Scalar {
            id: TypeLayoutId::new(id).unwrap(),
            fingerprint,
            kind: PersistentTypeKind::Extern,
        }
    }

    #[test]
    fn volatile_replay_identity_is_stable_distinct_and_not_persistent() {
        let mut first = VMemoryBlockRegion::new_for_test(1).unwrap();
        let second = VMemoryBlockRegion::new_for_test(1).unwrap();
        let identity = first.view().replay_incarnation().unwrap();
        assert!(identity.is_valid());
        assert_eq!(first.volatile_replay_incarnation(), Some(identity));
        assert_eq!(first.view().replay_incarnation().unwrap(), identity);
        assert_ne!(second.view().replay_incarnation().unwrap(), identity);
        assert!(first.view().storage_incarnation().is_err());
        first.write(0, &[0xff; 48]).unwrap();
        let moved = first;
        assert_eq!(moved.view().replay_incarnation().unwrap(), identity);
        assert!(moved.view().storage_incarnation().is_err());
        let empty = VMemoryBlockRegion::new_for_test(0).unwrap();
        assert!(empty.view().replay_incarnation().unwrap().is_valid());
        assert!(empty.view().storage_incarnation().is_err());
    }

    #[test]
    fn persistent_replay_identity_never_falls_back_on_corrupt_header() {
        let directory = tempfile::tempdir().unwrap();
        let mut region = FileBackedMemoryBlockRegion::create_for_test(
            &directory.path().join("replay-identity"),
            32,
        )
        .unwrap();
        let original = region.read(0, size_of::<RegionHeader>()).unwrap();
        let identity = region.view().storage_incarnation().unwrap();
        assert_eq!(region.volatile_replay_incarnation(), None);
        assert_eq!(region.view().replay_incarnation().unwrap(), identity);
        // Both a legacy magic and invalid current magic fail strictly.
        for magic in [0x5452_4547u32, 0] {
            region.write(0, &magic.to_le_bytes()).unwrap();
            assert!(region.view().storage_incarnation().is_err());
            assert!(region.view().replay_incarnation().is_err());
        }
        let mut header = RegionHeader::from_bytes(&original).unwrap();
        header.storage_incarnation = StorageIncarnation { high: 0, low: 0 };
        region.write(0, &header.as_bytes()).unwrap();
        assert!(region.view().replay_incarnation().is_err());
        region.write(0, &original).unwrap();
        assert_eq!(region.view().replay_incarnation().unwrap(), identity);
    }

    /// A handle opened while another handle of the backing changes a
    /// block-table entry must not record the arena as current with the old
    /// entry cached (its next allocation there would fail as stale). The
    /// writer holds every arena across the change; the open must not read the
    /// table before it can take them.
    #[test]
    fn file_backed_open_reads_block_table_under_every_arena() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("region");
        let mut writer = FileBackedMemoryBlockRegion::create_for_test(&path, 64)?;
        let block = reserved_metadata_blocks(writer.num_blocks())?;
        let old = writer.block_metas[block];
        ensure!(old == BlockMeta::free(), "fixture block is not free");
        let arenas = writer.exclusive_arenas_ref()?;
        let opener = std::thread::spawn({
            let path = path.clone();
            move || FileBackedMemoryBlockRegion::open_for_test(&path)
        });
        // Give the opener time to reach the arenas (and, before the fix, to
        // read the table first).
        std::thread::sleep(std::time::Duration::from_millis(300));
        let changed = BlockMeta {
            generation: old.generation + 1,
            ..old
        };
        writer.write_block_meta(block, changed)?;
        drop(arenas);
        let opened = opener.join().unwrap()?;
        ensure!(
            opened.block_metas[block] == changed
                && opened.current_block_meta(u32::try_from(block)?)? == changed,
            "opened handle cached {:?} for a block now {changed:?}",
            opened.block_metas[block]
        );
        Ok(())
    }

    #[test]
    fn vmemory_block_region_allocates_single_and_multi_block_chunks() {
        let mut region = VMemoryBlockRegion::new(8).unwrap();

        assert_eq!(region.block_size(), BLOCK_SIZE);
        assert_eq!(region.num_blocks(), 8);
        assert_eq!(region.bytes_len(), 8 * BLOCK_SIZE);

        let single = region.alloc_chunk(1).unwrap();
        assert_eq!(single.start_block(), 0);
        assert_eq!(single.block_count(), 1);
        assert_eq!(single.byte_range(), 0..BLOCK_SIZE);

        let multi = region.alloc_chunk(3).unwrap();
        assert_eq!(multi.start_block(), 1);
        assert_eq!(multi.block_count(), 3);
        assert_eq!(multi.byte_range(), BLOCK_SIZE..(4 * BLOCK_SIZE));
    }

    #[test]
    fn vmemory_block_region_grows_and_returns_new_chunk() {
        let mut region = VMemoryBlockRegion::new(1).unwrap();
        let first = region.alloc_chunk(1).unwrap();
        let first_range = first.byte_range();
        region.write(first_range.start + 16, &[1, 2, 3, 4]).unwrap();

        let grown = region.grow_to_blocks(3).unwrap().unwrap();

        assert_eq!(grown.start_block(), 1);
        assert_eq!(grown.block_count(), 2);
        assert_eq!(region.num_blocks(), 3);
        assert_eq!(
            region.read(first_range.start + 16, 4).unwrap(),
            vec![1, 2, 3, 4]
        );
        region
            .write(grown.byte_range().start, &[5, 6, 7, 8])
            .unwrap();
        assert_eq!(
            region.read(grown.byte_range().start, 4).unwrap(),
            vec![5, 6, 7, 8]
        );
    }

    #[test]
    fn allocates_single_block_log_chunks() {
        let mut region = VMemoryBlockRegion::new_for_test(64).unwrap();
        let first = region.alloc_log_block(3, 0).unwrap();
        let second = region.alloc_log_block(3, 1).unwrap();
        assert_ne!(first, second);
        assert_eq!(region.log_block_header(first).unwrap().block_seq, 0);
        assert_eq!(region.log_block_header(second).unwrap().block_seq, 1);
    }

    #[test]
    fn dispatches_small_medium_and_large_data_chunks() {
        let mut region = VMemoryBlockRegion::new_for_test(128).unwrap();
        let small = region
            .alloc_data_chunk(7, 0, SMALL_DATA_RECORD_BYTES)
            .unwrap();
        let medium = region
            .alloc_data_chunk(7, 1, MEDIUM_DATA_RECORD_BYTES)
            .unwrap();
        let large = region
            .alloc_data_chunk(7, 2, LARGE_DATA_RECORD_BYTES)
            .unwrap();

        assert_eq!(region.data_chunk_header(small).unwrap().chunk_blocks, 1);
        assert_eq!(region.data_chunk_header(medium).unwrap().chunk_blocks, 1);
        assert!(region.data_chunk_header(large).unwrap().chunk_blocks > 1);
    }

    #[test]
    fn data_record_never_crosses_chunk_boundary() {
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();
        let stream = region.alloc_stream(9).unwrap();
        let first = region
            .append_data_record(stream, &vec![0u8; MEDIUM_DATA_RECORD_BYTES])
            .unwrap();
        let second = region
            .append_data_record(stream, &vec![0u8; MEDIUM_DATA_RECORD_BYTES])
            .unwrap();
        assert_ne!(first.chunk_start_block, second.chunk_start_block);
    }

    #[test]
    fn block_region_tracks_log_and_data_chunk_kinds() {
        let mut region = VMemoryBlockRegion::new_for_test(16).unwrap();
        let stream = region.alloc_stream(3).unwrap();

        let object_record = TMemory::encode_publication_data_record(
            0x6000_0000_0000_002a,
            1,
            PackedGranuleDomain::TStruct as u16,
            11,
            &[1, 2, 3],
        )
        .unwrap();
        let object_location = region.append_data_record(stream, &object_record).unwrap();
        let log_block = region.alloc_log_block(3, 0).unwrap();

        assert_eq!(
            region
                .block_meta_for_test(usize::try_from(object_location.data_block).unwrap())
                .unwrap()
                .kind()
                .unwrap(),
            BlockKind::ObjectData
        );
        assert_eq!(
            region
                .block_meta_for_test(usize::try_from(log_block).unwrap())
                .unwrap()
                .kind()
                .unwrap(),
            BlockKind::Log
        );
    }

    #[test]
    fn block_region_tracks_linear_undo_chunk_kind() {
        let mut region = VMemoryBlockRegion::new_for_test(16).unwrap();
        let stream = region.alloc_stream(9).unwrap();
        let undo_record = TMemory::encode_granule_undo_data_record(
            0x1000_0000_0000_0007,
            2,
            PackedGranuleDomain::TMemory as u16,
            0,
            &[0xaa; 16],
        )
        .unwrap();

        let location = region.append_data_record(stream, &undo_record).unwrap();

        assert_eq!(
            region
                .block_meta_for_test(usize::try_from(location.data_block).unwrap())
                .unwrap()
                .kind()
                .unwrap(),
            BlockKind::LinearUndo
        );
    }

    #[test]
    fn vmemory_block_region_initializes_line_marks() {
        let mut region = VMemoryBlockRegion::new(2).unwrap();
        let chunk = region.alloc_chunk(1).unwrap();

        assert_eq!(region.lines_per_block(), BLOCK_SIZE / IMMIX_LINE_SIZE);
        assert_eq!(region.line_count(), 2 * (BLOCK_SIZE / IMMIX_LINE_SIZE));
        assert_eq!(region.line_mark(0).unwrap(), LINE_FREE);

        region.mark_line(0).unwrap();
        assert_eq!(region.line_mark(0).unwrap(), LINE_MARKED);

        region.reset_line_marks(chunk).unwrap();
        assert_eq!(region.line_mark(0).unwrap(), LINE_FREE);
    }

    #[test]
    fn vmemory_block_region_flush_and_fence_are_supported_noops() {
        let region = VMemoryBlockRegion::new(1).unwrap();

        region.flush(0, 64).unwrap();
        region.fence().unwrap();
    }

    #[test]
    fn pmem_research_mode_allows_non_durable_flush_engine() {
        let engine = PersistEngine::for_mode(PersistenceMode::ResearchPretendDaxPmem).unwrap();

        assert_eq!(engine.mode(), PersistenceMode::ResearchPretendDaxPmem);
        engine
            .flush(core::ptr::NonNull::<u8>::dangling(), 0)
            .unwrap();
        engine.fence().unwrap();
    }

    #[test]
    fn pmem_research_mode_allows_nonzero_non_durable_flush() {
        let engine = PersistEngine::for_mode(PersistenceMode::ResearchPretendDaxPmem).unwrap();
        let mut bytes = [1u8, 2, 3, 4];
        let ptr = core::ptr::NonNull::from(&mut bytes[0]);

        engine.flush(ptr, bytes.len()).unwrap();
        engine.fence().unwrap();
        assert_eq!(bytes, [1, 2, 3, 4]);
    }

    #[test]
    fn pmem_real_mode_reports_platform_availability() {
        let result = PersistEngine::for_mode(PersistenceMode::RequireDaxPmem);

        #[cfg(target_arch = "x86_64")]
        {
            if PersistEngine::hardware_flush_available() {
                assert!(result.is_ok());
            } else {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("CLWB"));
            }
        }

        #[cfg(not(target_arch = "x86_64"))]
        {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("DAX PMEM is unsupported"));
        }
    }

    #[test]
    fn block_region_view_is_sync_for_parallel_recovery() {
        assert_sync::<BlockRegionBackendView<'_>>();
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_mapping_exposes_with_mapped_slice() {
        let mut mapping = FileBackedMapping::new_temp(4096).unwrap();
        mapping.write(128, b"mapped-file").unwrap();

        let mut observed = Vec::new();
        mapping
            .with_mapped_slice(128, b"mapped-file".len(), &mut |bytes| {
                observed.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();

        assert_eq!(observed, b"mapped-file");
    }

    #[cfg(unix)]
    #[test]
    fn dax_research_mapping_exposes_with_mapped_slice() {
        let mut mapping = DaxPmemMapping::new_research_temp(4096).unwrap();
        mapping.write(256, b"mapped-dax").unwrap();

        let mut observed = Vec::new();
        mapping
            .with_mapped_slice(256, b"mapped-dax".len(), &mut |bytes| {
                observed.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();

        assert_eq!(observed, b"mapped-dax");
    }

    #[test]
    fn block_region_view_exposes_with_mapped_slice() {
        let mut region = VMemoryBlockRegion::new_for_test(1).unwrap();
        region.write(512, b"mapped-view").unwrap();

        let mut observed = Vec::new();
        region
            .view()
            .with_mapped_slice(512, b"mapped-view".len(), &mut |bytes| {
                observed.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();

        assert_eq!(observed, b"mapped-view");
    }

    #[cfg(unix)]
    #[test]
    fn dax_pmem_block_region_allocates_and_persists_writes_in_research_mode() {
        let mut region = DaxPmemBlockRegion::new_for_test(2).unwrap();
        let chunk = region.alloc_chunk(1).unwrap();
        let range = chunk.byte_range();

        region.write(range.start, &[1, 2, 3, 4]).unwrap();
        region.flush(range.start, 4).unwrap();
        region.fence().unwrap();

        assert_eq!(region.read(range.start, 4).unwrap(), vec![1, 2, 3, 4]);
        assert_eq!(region.block_size(), BLOCK_SIZE);
        assert!(region.num_blocks() >= 2);
    }

    #[cfg(unix)]
    #[test]
    fn dax_pmem_block_region_rejects_out_of_bounds_flush() {
        let region = DaxPmemBlockRegion::new_for_test(1).unwrap();

        let error = region.flush(region.bytes_len(), 1).unwrap_err().to_string();
        assert!(error.contains("flush range out of bounds"));
    }

    #[cfg(unix)]
    #[test]
    fn dax_pmem_block_region_persists_chunk_allocation_metadata() {
        let mut region = DaxPmemBlockRegion::new_for_test(2).unwrap();

        let chunk = region.alloc_chunk(1).unwrap();
        let offset = region.block_meta_offset(chunk.start_block()).unwrap();
        let bytes = region.read(offset, BlockMeta::BYTE_LEN).unwrap();
        let stored = BlockMeta::from_bytes(&bytes).unwrap();

        assert_eq!(stored.state().unwrap(), BlockState::Active);
        assert_eq!(stored.kind().unwrap(), BlockKind::ObjectData);
        assert_eq!(
            stored.chunk_start,
            u32::try_from(chunk.start_block()).unwrap()
        );
        assert_eq!(
            stored.chunk_blocks,
            u32::try_from(chunk.block_count()).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn dax_pmem_payload_chunk_from_image_uses_persisted_chunk_capacity() {
        let mut region = DaxPmemBlockRegion::new_for_test(2).unwrap();
        let original = region.alloc_chunk(2).unwrap();

        let reopened = region.payload_chunk_from_image(1).unwrap();

        assert_eq!(reopened.start_block(), original.start_block());
        assert_eq!(reopened.block_count(), original.block_count());
    }

    #[cfg(unix)]
    #[test]
    fn dax_pmem_rebuild_never_interprets_linear_payload_magic_as_log_metadata() {
        for magic in [LOG_BLOCK_MAGIC, DATA_CHUNK_MAGIC] {
            let mut region = DaxPmemBlockRegion::new_for_test(2).unwrap();
            let payload = region.alloc_chunk(2).unwrap();
            region
                .write(payload.start_block() * BLOCK_SIZE, &magic.to_le_bytes())
                .unwrap();

            region.load_region_image().unwrap();

            for block in payload.start_block()..payload.start_block() + payload.block_count() {
                let meta = region.block_meta(u32::try_from(block).unwrap()).unwrap();
                assert_eq!(meta.state().unwrap(), BlockState::Active);
                assert_eq!(meta.kind().unwrap(), BlockKind::ObjectData);
                assert_eq!(region.block_entries[block].used, 1);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn dax_pmem_payload_grow_extends_persisted_chunk_capacity() {
        let mut region = DaxPmemBlockRegion::new_for_test(1).unwrap();
        let original = region.alloc_chunk(1).unwrap();

        let grown = region.grow_linear_payload_to_blocks(2).unwrap().unwrap();

        assert_eq!(grown.start_block(), original.start_block() + 1);
        assert_eq!(grown.block_count(), 1);

        region.load_region_image().unwrap();
        let reopened = region.payload_chunk_from_image(2).unwrap();
        assert_eq!(reopened.start_block(), original.start_block());
        assert_eq!(reopened.block_count(), 2);
        for block in original.start_block()..original.start_block() + 2 {
            let meta = region.block_meta(u32::try_from(block).unwrap()).unwrap();
            assert_eq!(meta.state().unwrap(), BlockState::Active);
            assert_eq!(meta.kind().unwrap(), BlockKind::ObjectData);
            assert_eq!(
                meta.chunk_start,
                u32::try_from(original.start_block()).unwrap()
            );
            assert_eq!(meta.chunk_blocks, 2);
        }
    }

    #[cfg(unix)]
    #[test]
    fn dax_pmem_metadata_only_image_grows_first_payload_chunk() {
        let num_blocks = dax_pmem_region_blocks_for_payload(0).unwrap();
        let bytes_len = num_blocks * BLOCK_SIZE;
        let mut region = DaxPmemBlockRegion::with_mapping(
            DaxPmemMapping::new_research_temp(bytes_len).unwrap(),
            num_blocks,
        )
        .unwrap();
        region.initialize_region_image().unwrap();

        assert!(
            region
                .existing_payload_chunk_from_image(0)
                .unwrap()
                .is_none()
        );

        let grown = region.grow_linear_payload_to_blocks(1).unwrap().unwrap();

        assert_eq!(
            grown.start_block(),
            reserved_metadata_blocks(num_blocks).unwrap()
        );
        assert_eq!(grown.block_count(), 1);

        region.load_region_image().unwrap();
        let reopened = region
            .existing_payload_chunk_from_image(0)
            .unwrap()
            .unwrap();
        assert_eq!(reopened.start_block(), grown.start_block());
        assert_eq!(reopened.block_count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn dax_pmem_reopen_rejects_free_reserved_metadata_block_meta() {
        let mut region = DaxPmemBlockRegion::new_for_test(2).unwrap();
        let reserved_blocks = reserved_metadata_blocks(region.num_blocks()).unwrap();
        let corrupt_block = reserved_blocks - 1;

        region
            .write_block_meta(corrupt_block, BlockMeta::free())
            .unwrap();
        region.flush_block_meta_range(corrupt_block, 1).unwrap();
        region.fence().unwrap();

        let err = region.load_region_image().unwrap_err().to_string();
        assert!(
            err.contains("malformed reserved metadata block metadata"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_block_region_allocates_and_flushes_writes() {
        let directory = tempfile::tempdir().unwrap();
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("allocation"), 8)
                .unwrap();
        let chunk = region.alloc_chunk(1).unwrap();
        let range = chunk.byte_range();

        region.write(range.start + 8, &[5, 6, 7, 8]).unwrap();
        region.flush(range.start + 8, 4).unwrap();
        region.fence().unwrap();

        assert_eq!(region.read(range.start + 8, 4).unwrap(), vec![5, 6, 7, 8]);
        assert_eq!(region.block_size(), BLOCK_SIZE);
        assert_eq!(region.num_blocks(), 8);
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_block_region_rejects_out_of_bounds_flush() {
        let region =
            FileBackedMemoryBlockRegion::new_for_test(1, FileBackedRegionMode::Temp).unwrap();

        let error = region.flush(BLOCK_SIZE, 1).unwrap_err().to_string();
        assert!(error.contains("flush range out of bounds"));
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_block_region_grows_existing_mapping_and_preserves_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("grow-block-region.tmemory");
        let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 5).unwrap();
        let chunk = region.alloc_chunk(1).unwrap();
        let range = chunk.byte_range();

        region.write(range.start + 16, &[1, 2, 3, 4]).unwrap();
        region.flush(range.start + 16, 4).unwrap();
        region.fence().unwrap();

        let grown = region
            .grow_to_blocks(region.num_blocks() + 1)
            .unwrap()
            .unwrap();

        assert_eq!(grown.byte_range(), (5 * BLOCK_SIZE)..(6 * BLOCK_SIZE));
        assert_eq!(region.num_blocks(), 6);
        assert_eq!(region.bytes_len(), 6 * BLOCK_SIZE);
        assert_eq!(region.read(range.start + 16, 4).unwrap(), vec![1, 2, 3, 4]);

        region
            .write(grown.byte_range().start, &[5, 6, 7, 8])
            .unwrap();
        region.flush(grown.byte_range().start, 4).unwrap();
        region.fence().unwrap();

        let bytes = std::fs::read(path).unwrap();
        assert_eq!(&bytes[range.start + 16..range.start + 20], &[1, 2, 3, 4]);
        assert_eq!(
            &bytes[grown.byte_range().start..grown.byte_range().start + 4],
            &[5, 6, 7, 8]
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_mapped_source_outlives_region_backend() {
        let mut region =
            FileBackedMemoryBlockRegion::new_for_test(2, FileBackedRegionMode::Temp).unwrap();
        region.write(64, b"source-bytes").unwrap();
        let source = region.view().mapped_region_source().unwrap();

        drop(region);

        assert_eq!(
            mapped_source_bytes(source.as_ref(), 64, b"source-bytes".len()),
            b"source-bytes"
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_mapped_source_survives_region_grow() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mapped-source-grow.tmemory");
        let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 5).unwrap();
        let source = region.view().mapped_region_source().unwrap();

        region.write(32, b"old!").unwrap();
        let grown = region
            .grow_to_blocks(region.num_blocks() + 1)
            .unwrap()
            .unwrap();
        region
            .write(grown.byte_range().start + 24, b"new!")
            .unwrap();

        assert_eq!(mapped_source_bytes(source.as_ref(), 32, 4), b"old!");
        assert_eq!(
            mapped_source_bytes(source.as_ref(), grown.byte_range().start + 24, 4),
            b"new!"
        );
    }

    #[cfg(unix)]
    #[test]
    fn dax_pmem_mapped_source_survives_region_grow() {
        let mut region = DaxPmemBlockRegion::new_for_test(5).unwrap();
        let source = region.view().mapped_region_source().unwrap();

        region.write(32, b"old!").unwrap();
        let grown = region
            .grow_to_blocks(region.num_blocks() + 1)
            .unwrap()
            .unwrap();
        region
            .write(grown.byte_range().start + 24, b"new!")
            .unwrap();

        assert_eq!(mapped_source_bytes(source.as_ref(), 32, 4), b"old!");
        assert_eq!(
            mapped_source_bytes(source.as_ref(), grown.byte_range().start + 24, 4),
            b"new!"
        );
    }

    #[test]
    fn synthetic_recovered_winner_sources_are_isolated() {
        let first = new_synthetic_recovered_winner_source_for_test();
        let second = new_synthetic_recovered_winner_source_for_test();

        let first_offset =
            register_synthetic_recovered_winner_data_record_for_test(&first, b"alpha");
        let second_offset =
            register_synthetic_recovered_winner_data_record_for_test(&second, b"beta");

        assert_eq!(first_offset, 0);
        assert_eq!(second_offset, 0);
        assert_eq!(mapped_source_bytes(first.as_ref(), 0, 5), b"alpha");
        assert_eq!(mapped_source_bytes(second.as_ref(), 0, 4), b"beta");
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_shared_mapping_writes_through_to_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mapping.tmemory");
        let mut mapping = FileBackedMapping::new_path(path.clone(), 4096).unwrap();

        mapping.write(16, &[1, 2, 3, 4]).unwrap();
        mapping.flush(16, 4).unwrap();
        mapping.fence_data().unwrap();

        let bytes = std::fs::read(path).unwrap();
        assert_eq!(&bytes[16..20], &[1, 2, 3, 4]);
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_shared_mapping_rejects_out_of_bounds_flush() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mapping = FileBackedMapping::new_temp(4096).unwrap();

        let error = mapping.flush(4096, 1).unwrap_err().to_string();
        assert!(error.contains("file-backed mapping flush range out of bounds"));
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_shared_mapping_remap_preserves_file_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remap.tmemory");
        let mut mapping = FileBackedMapping::new_path(path.clone(), 4096).unwrap();

        mapping.write(32, &[9, 8, 7, 6]).unwrap();
        mapping.flush(32, 4).unwrap();
        mapping.fence_data().unwrap();
        mapping.remap_len(8192).unwrap();

        assert_eq!(mapping.read(32, 4).unwrap(), vec![9, 8, 7, 6]);
        assert_eq!(std::fs::metadata(path).unwrap().len(), 8192);
    }

    #[cfg(target_os = "linux")]
    fn map_sync_non_dax_file() -> File {
        use std::os::fd::FromRawFd;
        // memfd is shmem, independent of TMPDIR (which may itself be fsdax).
        let fd = unsafe {
            libc::memfd_create(
                b"tmemory-map-sync-test\0".as_ptr().cast(),
                libc::MFD_CLOEXEC,
            )
        };
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        unsafe { File::from_raw_fd(fd) }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn map_sync_ordinary_file_rejects_without_shared_fallback() {
        let file = map_sync_non_dax_file();
        let len = rustix::param::page_size();
        file.set_len(len as u64).unwrap();
        let ordinary = unsafe { map_shared_file(&file, len, FileMappingPolicy::Shared) }.unwrap();
        unsafe { unmap_shared_file(ordinary) }.unwrap();
        let error = unsafe { map_shared_file(&file, len, FileMappingPolicy::SyncDax) }.unwrap_err();
        assert!(error.to_string().contains("SyncDax"), "{error:?}");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn map_sync_remap_retains_policy_and_rolls_back_length() {
        let file = map_sync_non_dax_file();
        let observer = file.try_clone().unwrap();
        // Empty mappings defer the kernel check, but MUST retain the requirement
        // for the first nonempty map. This tests a real MAP_SYNC rejection.
        let mut mapping = finish_file_backed_mapping(
            file,
            PathBuf::from("memfd-map-sync"),
            0,
            false,
            FileMappingPolicy::SyncDax,
        )
        .unwrap();
        let alias = mapping.clone();
        assert!(mapping.remap_len(rustix::param::page_size()).is_err());
        assert_eq!(mapping.len(), 0);
        assert_eq!(observer.metadata().unwrap().len(), 0);
        assert_eq!(alias.inner.mapping_policy, FileMappingPolicy::SyncDax);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn map_sync_fixed_window_rejects_and_releases_reservation() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let file = map_sync_non_dax_file();
        let len = rustix::param::page_size();
        file.set_len(len as u64).unwrap();
        for _ in 0..32 {
            let window = MappedAddressWindow {
                base: reserve_test_window(len * 2),
                reserved_len: len * 2,
            };
            let error = unsafe {
                map_new_shared_file_in_window(&file, len, window, FileMappingPolicy::SyncDax)
            }
            .unwrap_err();
            if error.to_string().contains("failed to reserve") {
                continue;
            }
            assert!(
                error.to_string().contains("failed to mmap fixed shared"),
                "{error:?}"
            );
            // A racing unrelated mmap may take the just-freed address; retry.
            if unsafe { reserve_mapped_window(window) }.is_err() {
                continue;
            }
            unsafe { unmap_mapped_window(window) }.unwrap();
            return;
        }
        panic!("could not observe released failed MAP_SYNC fixed window");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn map_sync_fixed_remap_retains_policy_and_rolls_back_length() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let file = map_sync_non_dax_file();
        let observer = file.try_clone().unwrap();
        let len = rustix::param::page_size();
        for _ in 0..32 {
            let window = MappedAddressWindow {
                base: reserve_test_window(len * 2),
                reserved_len: len * 2,
            };
            let mut mapping = match finish_file_backed_mapping_in_window(
                file.try_clone().unwrap(),
                PathBuf::from("memfd-fixed-map-sync"),
                0,
                false,
                window,
                FileMappingPolicy::SyncDax,
            ) {
                Ok(mapping) => mapping,
                Err(error) if error.to_string().contains("failed to reserve") => continue,
                Err(error) => panic!("{error:?}"),
            };
            assert!(mapping.remap_len(len).is_err());
            assert_eq!(mapping.len(), 0);
            assert_eq!(observer.metadata().unwrap().len(), 0);
            assert_eq!(mapping.inner.mapping_policy, FileMappingPolicy::SyncDax);
            assert!(unsafe { reserve_mapped_window(window) }.is_err());
            return;
        }
        panic!("could not reserve MAP_SYNC fixed-remap test window");
    }

    #[test]
    #[cfg(unix)]
    fn map_sync_research_profile_keeps_shared_mapping() {
        let mut mapping = DaxPmemMapping::new_research_temp(4096).unwrap();
        assert_eq!(
            mapping.mapping.inner.mapping_policy,
            FileMappingPolicy::Shared
        );
        mapping.write(0, b"research").unwrap();
        mapping.flush(0, 8).unwrap();
        mapping.fence().unwrap();
        assert_eq!(mapping.read(0, 8).unwrap(), b"research");
    }

    /// `DurableMappedBytes::flush` leaves its range dirty on failure: a DAX
    /// write-back that fails part-way keeps the failing range and every later
    /// one dirty, and a retried flush writes exactly those back.
    #[test]
    #[cfg(unix)]
    fn dax_flush_failure_keeps_unflushed_lines_dirty() {
        use pmem_flush_counters_for_test as flushes;
        let mut mapping = DaxPmemMapping::new_research_temp(4096).unwrap();
        // Three non-adjacent lines: three write-back ranges.
        for offset in [0, 1024, 2048] {
            mapping.write(offset, &[7; 8]).unwrap();
        }
        let native = mapping.mapping.inner.native_exclusion.clone();
        let (calls, bytes) = flushes::snapshot();
        let fault = pmem_flush_fault_for_test::fail_nth(2);
        assert!(mapping.flush(0, 4096).is_err());
        drop(fault);
        // The first range was written back; the second failed; the third
        // was not reached.
        assert_eq!(flushes::snapshot(), (calls + 1, bytes + 64));
        let dirty = native.take_dirty(0, 4096).unwrap();
        assert_eq!(dirty.to_vec(), vec![1024..1088, 2048..2112]);
        for range in &dirty {
            native.mark_dirty(range.start, range.end - range.start).unwrap();
        }
        mapping.flush(0, 4096).unwrap();
        assert_eq!(flushes::snapshot(), (calls + 3, bytes + 3 * 64));
        assert!(native.take_dirty(0, 4096).unwrap().is_empty());
        mapping.fence().unwrap();
    }

    /// A DAX flush never relies on another thread's unfenced write-back
    /// (`dirty_lines`): thread W takes a line that this thread stored, as an
    /// owner's whole-chunk flush takes the line of another store's home
    /// write, and stops before its CLWB. This thread's flush of the line then
    /// finds it clean, and must still write it back itself, because its fence
    /// orders only its own CLWBs. Once W has fenced, the line is durable and
    /// a further flush writes nothing back.
    #[test]
    #[cfg(unix)]
    fn dax_flush_writes_back_lines_another_thread_took_and_has_not_fenced() {
        use pmem_flush_counters_for_test as flushes;
        use std::sync::mpsc::channel;
        let mut mapping = DaxPmemMapping::new_research_temp(8192).unwrap();
        // This thread's store: one line in the second block.
        mapping.write(4096 + 256, &[7; 8]).unwrap();
        let mapping = &mapping;
        let (taken_tx, taken_rx) = channel();
        let (resume_tx, resume_rx) = channel();
        let (fenced_tx, fenced_rx) = channel();
        std::thread::scope(|scope| {
            let other = scope.spawn(move || {
                let before = flushes::snapshot();
                dax_flush_pause_for_test::pause_next_flush(taken_tx, resume_rx);
                // Takes the line, then waits before its CLWB.
                mapping.flush(0, 8192).unwrap();
                let after_flush = flushes::snapshot();
                mapping.fence().unwrap();
                fenced_tx.send(()).unwrap();
                (before, after_flush)
            });
            taken_rx.recv().unwrap();
            // The line is no longer dirty and the other thread has not
            // written it back: this flush must. (Checked after the other
            // thread is released, so a failure does not leave it waiting.)
            let start = flushes::snapshot();
            let first = mapping.flush(4096 + 256, 8).map(|()| flushes::snapshot());
            let first_fence = mapping.fence();
            // Still in flight for the other thread: flushed again, written
            // back again.
            let second = mapping.flush(4096 + 256, 8).map(|()| flushes::snapshot());
            resume_tx.send(()).unwrap();
            fenced_rx.recv().unwrap();
            // The taker fenced: the line is durable, nothing to write back.
            let third = mapping.flush(0, 8192).map(|()| flushes::snapshot());
            let third_fence = mapping.fence();
            let (other_before, other_after) = other.join().unwrap();
            let (calls, bytes) = start;
            assert_eq!(
                first.unwrap(),
                (calls + 1, bytes + 64),
                "the flush relied on a write-back another thread had not issued"
            );
            first_fence.unwrap();
            assert_eq!(second.unwrap(), (calls + 2, bytes + 128));
            assert_eq!(third.unwrap(), (calls + 2, bytes + 128));
            third_fence.unwrap();
            // The taker wrote its line back once, as before.
            assert_eq!(other_after, (other_before.0 + 1, other_before.1 + 64));
        });
    }

    #[cfg(all(test, target_os = "linux"))]
    fn reserve_test_window(len: usize) -> usize {
        unsafe {
            let ptr = libc::mmap(
                core::ptr::null_mut(),
                len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(ptr, libc::MAP_FAILED);
            libc::munmap(ptr, len);
            ptr as usize
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    fn new_fixed_test_mapping(
        path: PathBuf,
        len: usize,
        reserved_len: usize,
    ) -> (FileBackedMapping, usize) {
        const MAX_ATTEMPTS: usize = 32;
        let mut last_reservation_collision = None;
        for _ in 0..MAX_ATTEMPTS {
            let base = reserve_test_window(reserved_len);
            match FileBackedMapping::new_path_in_window(
                path.clone(),
                len,
                MappedAddressWindow { base, reserved_len },
            ) {
                Ok(mapping) => return (mapping, base),
                Err(error) => {
                    let rendered = format!("{error:?}");
                    if rendered
                        .contains("failed to reserve fixed file-backed tmemory address window")
                        && rendered.contains("File exists")
                    {
                        last_reservation_collision = Some(rendered);
                        continue;
                    }
                    panic!("failed to create fixed test mapping: {rendered}");
                }
            }
        }
        panic!(
            "failed to reserve fixed test mapping after {MAX_ATTEMPTS} attempts: {last_reservation_collision:?}"
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn file_backed_mapping_uses_requested_fixed_window() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let len = 4096;
        let path = unique_temp_file_path();
        let (mut mapping, base) = new_fixed_test_mapping(path.clone(), len, len);
        assert_eq!(mapping.base_addr_for_test(), Some(base));
        mapping.write(0, b"fixed").unwrap();
        mapping.flush(0, 5).unwrap();
        mapping.fence_all().unwrap();
        drop(mapping);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn file_backed_mapping_grow_keeps_fixed_base() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let initial_len = 4096;
        let reserved_len = 8192;
        let path = unique_temp_file_path();
        let (mut mapping, base) = new_fixed_test_mapping(path.clone(), initial_len, reserved_len);
        assert_eq!(mapping.base_addr_for_test(), Some(base));

        mapping.write(32, b"old!").unwrap();
        mapping.flush(32, 4).unwrap();
        mapping.fence_all().unwrap();

        mapping.remap_len(8192).unwrap();
        assert_eq!(mapping.base_addr_for_test(), Some(base));
        assert_eq!(mapping.read(32, 4).unwrap(), b"old!");
        mapping.write(4096, b"grow").unwrap();
        mapping.flush(4096, 4).unwrap();
        mapping.fence_all().unwrap();
        drop(mapping);

        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[32..36], b"old!");
        assert_eq!(&bytes[4096..4100], b"grow");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn file_backed_mapping_reopen_fixed_window_rejects_tail_collision() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let len = 4096;
        let reserved_len = 8192;
        let path = unique_temp_file_path();
        drop(FileBackedMapping::new_path(path.clone(), len).unwrap());

        const MAX_ATTEMPTS: usize = 32;
        let mut reopen_error = None;
        for _ in 0..MAX_ATTEMPTS {
            let base = reserve_test_window(reserved_len);
            let tail_ptr = unsafe {
                libc::mmap(
                    (base + len) as *mut libc::c_void,
                    reserved_len - len,
                    libc::PROT_NONE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
                    -1,
                    0,
                )
            };
            if tail_ptr == libc::MAP_FAILED {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EEXIST) {
                    continue;
                }
                panic!("failed to map fixed-window tail collision: {error}");
            }

            assert_eq!(tail_ptr as usize, base + len);
            reopen_error = Some(
                FileBackedMapping::open_existing_path_in_window(
                    path.clone(),
                    MappedAddressWindow { base, reserved_len },
                )
                .unwrap_err()
                .to_string(),
            );
            let rc = unsafe { libc::munmap(tail_ptr, reserved_len - len) };
            assert_eq!(rc, 0);
            break;
        }

        let error =
            reopen_error.expect("failed to establish a fixed-window tail collision for reopen");
        assert!(
            error.contains("failed to reserve fixed file-backed tmemory address window"),
            "{error}"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[cfg(unix)]
    fn file_backed_mapping_remap_failure_restores_state() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let path = unique_temp_file_path();
        let mut mapping = FileBackedMapping::new_path(path.clone(), 4096).unwrap();

        mapping.write(32, b"old!").unwrap();
        mapping.flush(32, 4).unwrap();
        mapping.fence_all().unwrap();

        let _mmap_failure = inject_next_file_backed_mmap_failure_for_test();
        let error = mapping.remap_len(8192).unwrap_err().to_string();
        assert!(error.contains("injected file-backed mmap failure"));
        assert_eq!(mapping.len(), 4096);
        assert_eq!(mapping.read(32, 4).unwrap(), b"old!");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);

        drop(mapping);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn file_backed_fixed_mapping_remap_failure_restores_state() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let path = unique_temp_file_path();
        let (mut mapping, base) = new_fixed_test_mapping(path.clone(), 4096, 8192);

        mapping.write(32, b"old!").unwrap();
        mapping.flush(32, 4).unwrap();
        mapping.fence_all().unwrap();

        let _mmap_failure = inject_next_file_backed_mmap_failure_for_test();
        let error = mapping.remap_len(8192).unwrap_err().to_string();
        assert!(error.contains("injected file-backed mmap failure"));
        assert_eq!(mapping.len(), 4096);
        assert_eq!(mapping.base_addr_for_test(), Some(base));
        assert_eq!(mapping.read(32, 4).unwrap(), b"old!");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 4096);

        drop(mapping);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn file_backed_mmap_failure_guard_clears_unconsumed_hook() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let path = unique_temp_file_path();
        let (mut mapping, base) = new_fixed_test_mapping(path.clone(), 4096, 8192);

        {
            let _mmap_failure = inject_next_file_backed_mmap_failure_for_test();
            let error = mapping.remap_len(4097).unwrap_err().to_string();
            assert!(error.contains("page aligned"));
        }

        mapping.remap_len(8192).unwrap();
        assert_eq!(mapping.len(), 8192);
        assert_eq!(mapping.base_addr_for_test(), Some(base));

        drop(mapping);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn file_backed_mapping_fixed_window_rejects_shrink_without_state_change() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let len = 8192;
        let path = unique_temp_file_path();
        let (mut mapping, _) = new_fixed_test_mapping(path.clone(), len, len);
        mapping.write(4096, b"keep").unwrap();

        let error = mapping.remap_len(4096).unwrap_err().to_string();
        assert!(error.contains("does not support shrinking"));
        assert_eq!(mapping.len(), len);
        assert_eq!(mapping.read(4096, 4).unwrap(), b"keep");

        drop(mapping);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn file_backed_mapping_fixed_window_rejects_unaligned_len_without_state_change() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let len = 4096;
        let path = unique_temp_file_path();
        let (mut mapping, _) = new_fixed_test_mapping(path.clone(), len, len * 2);
        mapping.write(0, b"keep").unwrap();

        let error = mapping.remap_len(4097).unwrap_err().to_string();
        assert!(error.contains("page aligned"));
        assert_eq!(mapping.len(), len);
        assert_eq!(mapping.read(0, 4).unwrap(), b"keep");

        drop(mapping);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn file_backed_mapping_fixed_window_rejects_unaligned_base() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let len = 4096;
        let path = unique_temp_file_path();
        let base = reserve_test_window(len) + 1;

        let error = FileBackedMapping::new_path_in_window(
            path.clone(),
            len,
            MappedAddressWindow {
                base,
                reserved_len: len,
            },
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains("page aligned"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn fixed_window_address_mismatch_error_mentions_different_address() {
        let mut unmapped = None;
        let error = ensure_fixed_mmap_address(
            0x2000usize as *mut libc::c_void,
            0x1000usize,
            4096,
            "test mmap",
            |ptr, len| {
                unmapped = Some((ptr as usize, len));
                Ok(())
            },
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains("different address"));
        assert_eq!(unmapped, Some((0x2000usize, 4096usize)));
    }

    #[test]
    #[cfg(unix)]
    fn file_backed_len_rollback_error_mentions_mmap_and_restore_failure() {
        let error =
            restore_file_backed_len_after_mmap_error(Error::msg("mmap failed"), 4096, |_old_len| {
                bail!("rollback failed")
            })
            .unwrap_err()
            .to_string();

        assert!(error.contains("mmap failed"));
        assert!(error.contains("failed to restore file-backed tmemory length"));
        assert!(error.contains("rollback failed"));
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_shared_mapping_tail_flush_range_stays_within_mapping() {
        let page_size = rustix::param::page_size();
        let (aligned_start, aligned_len) =
            file_backed_flush_range(4097, 4096, 1, page_size).unwrap();

        assert_eq!(aligned_start, 4096);
        assert_eq!(aligned_len, 1);
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_shared_mapping_flushes_tail_of_non_page_aligned_len() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tail-flush.tmemory");
        let mut mapping = FileBackedMapping::new_path(path.clone(), 4097).unwrap();

        mapping.write(4096, &[0x5a]).unwrap();
        mapping.flush(4096, 1).unwrap();
        mapping.fence_data().unwrap();

        let bytes = std::fs::read(path).unwrap();
        assert_eq!(bytes.len(), 4097);
        assert_eq!(bytes[4096], 0x5a);
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_image_initializes_type_layout_metadata_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata-init.tmemory");
        let region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
        let metadata_desc_start_block = metadata_desc_start_block(region.num_blocks()).unwrap();
        let type_layout_metadata_start_block =
            type_layout_metadata_start_block(region.num_blocks()).unwrap();
        let reserved_metadata_blocks = reserved_metadata_blocks(region.num_blocks()).unwrap();

        let header = region.region_header().unwrap();
        assert_eq!(header.metadata_descs_start_block, metadata_desc_start_block);
        assert_eq!(header.metadata_descs_block_count, 1);
        assert_eq!(header.num_descs, 1);

        let desc_offset = usize::try_from(metadata_desc_start_block).unwrap() * BLOCK_SIZE;
        let desc =
            MetaDataDesc::from_bytes(&region.read(desc_offset, META_DATA_DESC_SIZE).unwrap())
                .unwrap();
        assert_eq!(desc.kind, TYPE_LAYOUT_META_KIND);
        assert_eq!(
            desc.offset,
            u64::try_from(usize::try_from(type_layout_metadata_start_block).unwrap() * BLOCK_SIZE)
                .unwrap()
        );

        let metadata_offset =
            usize::try_from(type_layout_metadata_start_block).unwrap() * BLOCK_SIZE;
        let metadata = region
            .read(metadata_offset, TYPE_LAYOUT_METADATA_HEADER_LEN)
            .unwrap();
        assert_eq!(metadata, 0u32.to_le_bytes());

        let reserved = region
            .block_entries
            .iter()
            .take(reserved_metadata_blocks)
            .filter(|entry| entry.used == 1)
            .count();
        assert_eq!(reserved, reserved_metadata_blocks);
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_reopen_loads_empty_type_layout_registry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata-empty.tmemory");
        FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();

        let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let registry = region.load_type_layout_metadata().unwrap();

        assert_eq!(registry.iter().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_persists_block_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("block-meta-region.bin");

        {
            let region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
            assert_eq!(
                region.block_meta_for_test(0).unwrap().kind().unwrap(),
                BlockKind::Metadata
            );
            assert_eq!(
                region.block_meta_for_test(1).unwrap().kind().unwrap(),
                BlockKind::Metadata
            );
        }

        let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();

        assert_eq!(
            region.block_meta_for_test(0).unwrap().kind().unwrap(),
            BlockKind::Metadata
        );
        assert_eq!(
            region.block_meta_for_test(1).unwrap().kind().unwrap(),
            BlockKind::Metadata
        );
        assert_eq!(region.block_meta_for_test(8).unwrap(), BlockMeta::free());
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_grow_persists_new_free_block_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("block-meta-grow-region.bin");

        {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
            let grown = region.grow_to_blocks(64).unwrap().unwrap();
            assert_eq!(grown.start_block(), 32);
            assert_eq!(grown.block_count(), 32);
        }

        let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();

        assert_eq!(region.num_blocks(), 64);
        assert_eq!(region.block_meta_for_test(63).unwrap(), BlockMeta::free());
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_reopen_repairs_orphaned_active_block_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orphan-block-meta-region.bin");
        let orphan_block;

        {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
            orphan_block = reserved_metadata_blocks(region.num_blocks()).unwrap();
            region
                .write_block_meta(
                    orphan_block,
                    BlockMeta::active(
                        BlockKind::ObjectData,
                        7,
                        11,
                        u32::try_from(orphan_block).unwrap(),
                        1,
                    ),
                )
                .unwrap();
            region.flush_block_meta_range(orphan_block, 1).unwrap();
            region.fence().unwrap();
        }

        {
            let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
            assert_eq!(
                region.block_meta_for_test(orphan_block).unwrap(),
                BlockMeta {
                    generation: 7,
                    ..BlockMeta::free()
                }
            );
            assert_eq!(region.block_entries[orphan_block].used, 0);
        }

        let recovered = reopen_and_recover_file_backed_region_for_test(&path).unwrap();
        assert!(recovered.streams.is_empty());
        assert!(recovered.winners.is_empty());

        let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let stream = region.alloc_stream(5).unwrap();
        let record = TMemory::encode_publication_data_record(
            0x6000_0000_0000_0005,
            1,
            PackedGranuleDomain::TStruct as u16,
            17,
            &[1, 2, 3, 4],
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();

        assert_eq!(
            usize::try_from(location.chunk_start_block).unwrap(),
            orphan_block
        );
        assert_eq!(
            region
                .block_meta_for_test(orphan_block)
                .unwrap()
                .kind()
                .unwrap(),
            BlockKind::ObjectData
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_reuses_retired_object_chunk_with_incremented_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retired-object-reuse-region.bin");
        let retired_chunk;
        let old_generation;

        {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
            let stream = region.alloc_stream(7).unwrap();
            let record = TMemory::encode_publication_data_record(
                pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
                1,
                PackedGranuleDomain::TStruct as u16,
                19,
                &[1, 2, 3, 4],
            )
            .unwrap();
            let location = region.append_data_record(stream, &record).unwrap();
            retired_chunk = location.chunk_start_block;
            old_generation = region
                .block_meta_for_test(usize::try_from(location.data_block).unwrap())
                .unwrap()
                .generation;
            region
                .retire_whole_dead_object_chunks(
                    &[],
                    &[PersistentRecoveredRecordLocation {
                        object_id: crate::runtime::transaction::ObjectId { object_index: 41 },
                        version: 1,
                        data_block: location.data_block,
                        data_offset: location.data_offset,
                        record_len: u64::try_from(record.len()).unwrap(),
                    }],
                )
                .unwrap();
        }

        let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let stream = region.alloc_stream(8).unwrap();
        let record = TMemory::encode_publication_data_record(
            pack_object_granule_id(PackedGranuleDomain::TStruct, 42).unwrap(),
            1,
            PackedGranuleDomain::TStruct as u16,
            19,
            &[5, 6, 7, 8],
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();

        assert_eq!(location.chunk_start_block, retired_chunk);
        assert_eq!(
            region
                .block_meta_for_test(usize::try_from(location.data_block).unwrap())
                .unwrap()
                .generation,
            old_generation + 1
        );
    }

    fn assert_persistent_gc_region_trait<R: PersistentGcRegion>(_region: &mut R) {}

    #[cfg(unix)]
    #[test]
    fn dax_pmem_region_reuses_retired_object_chunk_with_incremented_generation() {
        let mut region = DaxPmemBlockRegion::new_for_test(32).unwrap();
        assert_persistent_gc_region_trait(&mut region);

        let stream = region.stream_cursor(7);
        let record = TMemory::encode_publication_data_record(
            pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap(),
            1,
            PackedGranuleDomain::TStruct as u16,
            19,
            &[1, 2, 3, 4],
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();
        let retired_chunk = location.chunk_start_block;
        let old_generation = region.block_meta(location.data_block).unwrap().generation;

        let retired = region
            .retire_whole_dead_object_chunks(
                &[],
                &[PersistentRecoveredRecordLocation {
                    object_id: crate::runtime::transaction::ObjectId { object_index: 41 },
                    version: 1,
                    data_block: location.data_block,
                    data_offset: location.data_offset,
                    record_len: u64::try_from(record.len()).unwrap(),
                }],
            )
            .unwrap();

        assert_eq!(retired, vec![retired_chunk]);

        region.load_region_image().unwrap();
        let stream = region.stream_cursor(8);
        let record = TMemory::encode_publication_data_record(
            pack_object_granule_id(PackedGranuleDomain::TStruct, 42).unwrap(),
            1,
            PackedGranuleDomain::TStruct as u16,
            19,
            &[5, 6, 7, 8],
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();

        assert_eq!(location.chunk_start_block, retired_chunk);
        assert_eq!(
            region.block_meta(location.data_block).unwrap().generation,
            old_generation + 1
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_reuses_retired_linear_undo_chunk_with_incremented_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retired-linear-undo-reuse-region.bin");
        let retired_chunk;
        let old_generation;

        {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
            let stream = region.alloc_stream(7).unwrap();
            let record = TMemory::encode_granule_undo_data_record(
                0x1000_0000_0000_0007,
                1,
                PackedGranuleDomain::TMemory as u16,
                0,
                &[1, 2, 3, 4],
            )
            .unwrap();
            let location = region.append_data_record(stream, &record).unwrap();
            retired_chunk = location.chunk_start_block;
            old_generation = region
                .block_meta_for_test(usize::try_from(location.data_block).unwrap())
                .unwrap()
                .generation;
            region
                .retire_linear_undo_chunks([location.chunk_start_block])
                .unwrap();
        }

        let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let stream = region.alloc_stream(8).unwrap();
        let record = TMemory::encode_granule_undo_data_record(
            0x1000_0000_0000_0008,
            1,
            PackedGranuleDomain::TMemory as u16,
            0,
            &[5, 6, 7, 8],
        )
        .unwrap();
        let location = region.append_data_record(stream, &record).unwrap();

        assert_eq!(location.chunk_start_block, retired_chunk);
        assert_eq!(
            region
                .block_meta_for_test(usize::try_from(location.data_block).unwrap())
                .unwrap()
                .generation,
            old_generation + 1
        );

        assert!(
            !region
                .retire_linear_undo_chunk_generation(retired_chunk, old_generation)
                .unwrap()
        );
        let reused_meta = region
            .block_meta_for_test(usize::try_from(location.data_block).unwrap())
            .unwrap();
        assert_eq!(reused_meta.kind().unwrap(), BlockKind::LinearUndo);
        assert!(reused_meta.is_active_or_sealed().unwrap());
        assert_eq!(reused_meta.generation, old_generation + 1);
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_reopen_keeps_multiblock_data_chunk_covered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("multiblock-coverage-region.bin");
        let chunk_start_block;
        let chunk_blocks;

        {
            let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
            let stream = region.alloc_stream(7).unwrap();
            let record = TMemory::encode_publication_data_record(
                0x6000_0000_0000_0007,
                1,
                PackedGranuleDomain::TStruct as u16,
                19,
                &vec![0x5a; LARGE_DATA_RECORD_BYTES],
            )
            .unwrap();
            let location = region.append_data_record(stream, &record).unwrap();
            chunk_start_block = location.chunk_start_block;
            chunk_blocks = region
                .data_chunk_header(chunk_start_block)
                .unwrap()
                .chunk_blocks;
            region.flush_data_chunk(chunk_start_block).unwrap();
            region.fence().unwrap();
        }

        let mut region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        assert!(chunk_blocks > 1);
        for block in usize::try_from(chunk_start_block).unwrap()
            ..usize::try_from(chunk_start_block).unwrap() + usize::try_from(chunk_blocks).unwrap()
        {
            let meta = region.block_meta_for_test(block).unwrap();
            assert_eq!(meta.kind().unwrap(), BlockKind::ObjectData);
            assert_eq!(meta.state().unwrap(), BlockState::Active);
            assert_eq!(region.block_entries[block].used, 1);
        }

        let next_chunk = region.alloc_chunk(1).unwrap();
        assert_eq!(
            next_chunk.start_block(),
            usize::try_from(chunk_start_block).unwrap() + usize::try_from(chunk_blocks).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_rejects_malformed_metadata_descriptor_header_values() {
        let dir = tempfile::tempdir().unwrap();

        for (suffix, offset, bytes, expected) in [
            (
                "bad-start",
                20usize,
                0u32.to_le_bytes().to_vec(),
                "malformed metadata descriptor table header",
            ),
            (
                "bad-count",
                24usize,
                0u32.to_le_bytes().to_vec(),
                "malformed metadata descriptor table header",
            ),
            (
                "bad-num-descs",
                28usize,
                2u32.to_le_bytes().to_vec(),
                "malformed metadata descriptor table header",
            ),
        ] {
            let path = dir.path().join(format!("{suffix}.tmemory"));
            let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
            region.write(offset, &bytes).unwrap();
            region.flush(0, size_of::<RegionHeader>()).unwrap();
            region.fence().unwrap();
            drop(region);

            let err = FileBackedMemoryBlockRegion::open_for_test(&path)
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{suffix}: {err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_rejects_invalid_metadata_descriptor_kind_or_offset() {
        let dir = tempfile::tempdir().unwrap();
        let desc_offset =
            usize::try_from(metadata_desc_start_block(32).unwrap()).unwrap() * BLOCK_SIZE;

        for (suffix, field_offset, bytes, expected) in [
            (
                "bad-kind",
                0usize,
                0xffff_ffff_ffff_ffffu64.to_le_bytes().to_vec(),
                "unknown metadata descriptor kind",
            ),
            (
                "bad-offset",
                24usize,
                0u64.to_le_bytes().to_vec(),
                "overlaps region header block",
            ),
        ] {
            let path = dir.path().join(format!("{suffix}.tmemory"));
            let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
            region.write(desc_offset + field_offset, &bytes).unwrap();
            region.flush(desc_offset, META_DATA_DESC_SIZE).unwrap();
            region.fence().unwrap();
            drop(region);

            let err = FileBackedMemoryBlockRegion::open_for_test(&path)
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{suffix}: {err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_publication_helpers_create_canonical_inventory_roles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("helper-roles");
        create_file_backed_region_image(&path, 64).unwrap();
        publish_committed_struct_object(&path, 7, 41, 1, 101, &[7, 9]).unwrap();
        publish_committed_global_object_root(&path, 8, 41).unwrap();
        publish_committed_tmemory_undo_for_test(&path, 9, 0, 1, &[1; 8]).unwrap();
        let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let inventory = ControlPhysicalInventory::scan(&region.view(), 0).unwrap();
        assert_eq!(inventory.streams.len(), 3);
        for stream in [7, 8, 9] {
            let physical = &inventory.streams[&stream];
            assert_eq!(physical.logs.len(), 1);
            assert_eq!(physical.next_log_sequence, 1);
            assert_eq!(
                region
                    .log_block_header(physical.logs[0].block)
                    .unwrap()
                    .stream_id,
                stream
            );
            if stream == 9 {
                assert!(physical.object_chunks.is_empty());
                assert_eq!(physical.next_undo_sequence, 1);
                let (chunk, _) = physical.undo_chunks[&0];
                assert_eq!(
                    region.data_chunk_header(chunk).unwrap().stream_id,
                    0x8000_0000 | stream
                );
            } else {
                assert!(physical.undo_chunks.is_empty());
                assert_eq!(physical.next_object_sequence, 1);
                let (chunk, _) = physical.object_chunks[&0];
                assert_eq!(
                    region.data_chunk_header(chunk).unwrap().stream_id,
                    0x4000_0000 | stream
                );
            }
        }
    }

    #[cfg(all(unix, feature = "transaction-address-offset"))]
    #[test]
    fn file_backed_struct_fixture_writes_chain_aux_and_actual_previous_source() -> Result<()> {
        use crate::runtime::transaction::direct_address::DirectRef;
        use crate::runtime::transaction::direct_chain::DirectPublicationKey;
        use crate::runtime::transaction::persist::direct_chain_format;

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("helper-chain");
        create_file_backed_region_image(&path, 64)?;
        publish_committed_struct_object(&path, 7, 41, 1, 101, &[7, 9])?;
        publish_committed_struct_object(&path, 8, 41, 2, 101, &[8, 9])?;
        let region = FileBackedMemoryBlockRegion::open_for_test(&path)?;
        let recovered = recover_file_backed_region_snapshot(&region)?;
        let sources = recovered.object_metadata.direct_chain_sources()?;
        assert_eq!(sources.len(), 2);
        let mut previous = 0;
        let mut previous_timestamp = 0;
        for (source, stream) in sources.iter().zip([7, 8]) {
            let DirectRef::Persistent(reference) = DirectRef::decode(source.raw)? else {
                unreachable!()
            };
            let at = usize::try_from(reference.file_offset())?;
            let outer =
                TxDataRecordHeader::from_bytes(&region.read(at, size_of::<TxDataRecordHeader>())?)?;
            let inner =
                crate::runtime::transaction::TxObjectHeader::read_from_prefix(&region.read(
                    at + size_of::<TxDataRecordHeader>(),
                    size_of::<crate::runtime::transaction::TxObjectHeader>(),
                )?)?;
            assert_ne!(inner.flags & direct_chain_format::CHAIN_RECORD_FLAG, 0);
            let immutable_len = direct_chain_format::immutable_record_len(outer, inner)?;
            let allocation =
                region.read(at, immutable_len + direct_chain_format::AUX_RESERVED_BYTES)?;
            let metadata = direct_chain_format::metadata(&allocation)?.unwrap();
            assert_eq!(metadata.predecessor, previous);
            assert!(metadata.timestamp > previous_timestamp);
            assert_eq!(
                metadata.publication,
                DirectPublicationKey {
                    stream,
                    transaction: stream,
                }
            );
            assert_eq!(
                &allocation[immutable_len..],
                &[0; direct_chain_format::AUX_RESERVED_BYTES]
            );
            previous = source.raw;
            previous_timestamp = metadata.timestamp;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_type_layout_metadata_round_trips_one_layout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata-one.tmemory");
        let layout = sample_struct_layout(11, 0x1111_2222_3333_4444);

        let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
        region.append_type_layout_metadata(&layout).unwrap();
        drop(region);

        let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let registry = region.load_type_layout_metadata().unwrap();
        let layouts = registry.iter().cloned().collect::<Vec<_>>();

        assert_eq!(layouts, vec![layout]);
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_type_layout_metadata_round_trips_two_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata-two.tmemory");
        let first = sample_struct_layout(21, 0xaaaa_bbbb_cccc_dddd);
        let second = sample_scalar_layout(22, 0xeeee_ffff_0000_1111);

        let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
        region.append_type_layout_metadata(&first).unwrap();
        region.append_type_layout_metadata(&second).unwrap();
        drop(region);

        let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let registry = region.load_type_layout_metadata().unwrap();
        let layouts = registry.iter().cloned().collect::<Vec<_>>();

        assert_eq!(layouts, vec![first, second]);
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_region_rejects_corrupt_type_layout_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata-corrupt.tmemory");
        let layout = sample_struct_layout(31, 0x0123_4567_89ab_cdef);

        let mut region = FileBackedMemoryBlockRegion::create_for_test(&path, 32).unwrap();
        region.append_type_layout_metadata(&layout).unwrap();

        let corrupt_offset =
            usize::try_from(type_layout_metadata_start_block(32).unwrap()).unwrap() * BLOCK_SIZE
                + TYPE_LAYOUT_METADATA_HEADER_LEN
                + 12;
        region
            .write(corrupt_offset, &0xffff_u16.to_le_bytes())
            .unwrap();
        region.flush(corrupt_offset, 2).unwrap();
        region.fence().unwrap();
        drop(region);

        let region = FileBackedMemoryBlockRegion::open_for_test(&path).unwrap();
        let err = region.load_type_layout_metadata().unwrap_err().to_string();

        assert!(err.contains("unknown persistent type kind"));
    }

    #[test]
    fn vmemory_type_layout_metadata_round_trips_one_layout() {
        let layout = sample_struct_layout(41, 0x5566_7788_99aa_bbcc);
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();

        region.append_type_layout_metadata(&layout).unwrap();

        let registry = region.load_type_layout_metadata().unwrap();
        let layouts = registry.iter().cloned().collect::<Vec<_>>();

        assert_eq!(layouts, vec![layout]);
    }

    #[test]
    fn vmemory_rejects_corrupt_type_layout_metadata_descriptor() {
        let layout = sample_struct_layout(43, 0x7788_99aa_bbcc_ddee);
        let mut region = VMemoryBlockRegion::new_for_test(32).unwrap();

        region.append_type_layout_metadata(&layout).unwrap();

        let corrupt_offset =
            usize::try_from(metadata_desc_start_block(32).unwrap()).unwrap() * BLOCK_SIZE;
        region
            .write(corrupt_offset, &0xffff_u64.to_le_bytes())
            .unwrap();

        let err = region.load_type_layout_metadata().unwrap_err().to_string();
        assert!(err.contains("unknown metadata descriptor kind"), "{err}");
    }

    #[test]
    fn vmemory_type_layout_metadata_requires_reserved_blocks_before_other_allocations() {
        let layout = sample_struct_layout(42, 0x6677_8899_aabb_ccdd);
        let mut region = VMemoryBlockRegion::new_for_test(4).unwrap();

        let _chunk = region.alloc_chunk(1).unwrap();

        let err = region
            .append_type_layout_metadata(&layout)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("used-block range overlaps existing chunk")
                || err.contains("blocks for metadata"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_initialized_region_requires_reserved_metadata_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("too-small-metadata.tmemory");

        let err = FileBackedMemoryBlockRegion::create_for_test(&path, 2)
            .unwrap_err()
            .to_string();
        let required = reserved_metadata_blocks(2).unwrap();
        assert!(
            err.contains(&format!("at least {required} blocks")) || err.contains("metadata"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_shared_mapping_zero_len_supports_empty_operations() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut mapping = FileBackedMapping::new_temp(0).unwrap();

        assert_eq!(mapping.len(), 0);
        assert_eq!(mapping.read(0, 0).unwrap(), Vec::<u8>::new());
        mapping.write(0, &[]).unwrap();
        mapping.flush(0, 0).unwrap();
        mapping.fence_data().unwrap();
        mapping.fence_all().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_pmem_mapping_rejects_non_dax_path_in_real_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("non-dax-pmem.bin");

        let error = DaxPmemMapping::new_fsdax_path(path.clone(), 4096)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("does not have the DAX inode attribute")
                || error.contains("failed to statx DAX PMEM fsdax path")
                || error.contains("failed to create DAX PMEM fsdax file"),
            "unexpected error: {error}"
        );
        assert!(!path.exists(), "constructor left behind {}", path.display());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_pmem_mapping_rejects_non_dax_existing_path_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing-non-dax-pmem.bin");
        std::fs::write(&path, b"keep-me").unwrap();

        let error = DaxPmemMapping::new_fsdax_path(path.clone(), 4096)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("does not have the DAX inode attribute")
                || error.contains("failed to statx DAX PMEM fsdax path")
                || error.contains("failed to create DAX PMEM fsdax file"),
            "unexpected error: {error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"keep-me");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dax_pmem_mapping_create_mode_rejects_existing_path_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing-create-mode-pmem.bin");
        std::fs::write(&path, b"keep-me").unwrap();

        let error = DaxPmemMapping::new_fsdax_path(path.clone(), 4096)
            .unwrap_err()
            .to_string();

        assert!(
            error.contains("failed to create DAX PMEM fsdax file") || error.contains("File exists"),
            "unexpected error: {error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"keep-me");
    }

    #[cfg(unix)]
    #[test]
    fn dax_pmem_mapping_research_temp_allows_non_dax_storage() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut mapping = DaxPmemMapping::new_research_temp(16).unwrap();

        mapping.write(4, &[1, 2, 3, 4]).unwrap();
        mapping.flush(4, 4).unwrap();
        mapping.fence().unwrap();

        assert_eq!(mapping.read(4, 4).unwrap(), vec![1, 2, 3, 4]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires real fsdax PMEM and WASMTIME_TEST_REAL_PMEM=1"]
    fn dax_pmem_mapping_accepts_real_fsdax_path() {
        if std::env::var_os("WASMTIME_TEST_REAL_PMEM").is_none() {
            eprintln!("set WASMTIME_TEST_REAL_PMEM=1 to run this test");
            return;
        }
        let root = std::env::var_os("WASMTIME_TEST_DAX_PMEM_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/pmem0/wasmtime-dcpmm"));
        let path = root.join("dax-pmem-mapping.tmemory");
        let _ = std::fs::remove_file(&path);

        let mapping_len = 4096;
        let mut mapping = DaxPmemMapping::new_fsdax_path(path.clone(), mapping_len).unwrap();
        assert_eq!(mapping.persist.mode(), PersistenceMode::RequireDaxPmem);
        let flush_kind = mapping.persist.flush_kind;
        #[cfg(target_arch = "x86_64")]
        assert_eq!(flush_kind, PersistFlushKind::X86Clwb);
        let mut expected = vec![0u8; mapping_len];
        let writes = [
            (128, b"dax!".to_vec()),
            (PMEM_CACHE_LINE_SIZE - 1, vec![0x11, 0x22, 0x33]),
            (
                mapping_len - PMEM_CACHE_LINE_SIZE - 1,
                (0..=PMEM_CACHE_LINE_SIZE).map(|i| i as u8 ^ 0xa5).collect(),
            ),
        ];
        for (offset, bytes) in &writes {
            mapping.write(*offset, bytes).unwrap();
            mapping.flush(*offset, bytes.len()).unwrap();
            mapping.fence().unwrap();
            expected[*offset..*offset + bytes.len()].copy_from_slice(bytes);
        }
        drop(mapping);

        let reopened = DaxPmemMapping::open_existing_fsdax_path(path.clone()).unwrap();
        assert_eq!(reopened.persist.mode(), PersistenceMode::RequireDaxPmem);
        assert_eq!(reopened.persist.flush_kind, flush_kind);
        assert_eq!(reopened.read(0, mapping_len).unwrap(), expected);
        drop(reopened);
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        println!(
            "dax_pmem_flush_boundary_witness mode={:?} flush_kind={flush_kind:?} cache_line_bytes={} mapping_bytes={mapping_len} ranges={:?} reopened_exact_bytes=true",
            PersistenceMode::RequireDaxPmem,
            PMEM_CACHE_LINE_SIZE,
            writes
                .iter()
                .map(|(offset, bytes)| (*offset, bytes.len()))
                .collect::<Vec<_>>(),
        );
        let _ = std::fs::remove_file(path);
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_shared_mapping_temp_mode_does_not_clobber_existing_file() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let counter = FILE_BACKED_TEMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let stale_path = std::env::temp_dir().join(format!(
            "wasmtime-transaction-tmemory-{}-{counter}.bin",
            std::process::id()
        ));
        std::fs::write(&stale_path, b"stale-bytes").unwrap();

        let mapping = FileBackedMapping::new_temp(16).unwrap();

        assert_ne!(mapping.path(), stale_path.as_path());
        assert_eq!(std::fs::read(&stale_path).unwrap(), b"stale-bytes");

        std::fs::remove_file(stale_path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_shared_mapping_temp_mode_unlinks_file_immediately() {
        let _guard = file_backed_temp_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut mapping = FileBackedMapping::new_temp(16).unwrap();

        assert!(!mapping.path().exists());

        mapping.write(0, &[1, 2, 3, 4]).unwrap();
        mapping.flush(0, 4).unwrap();
        mapping.fence_data().unwrap();
        assert_eq!(mapping.read(0, 4).unwrap(), vec![1, 2, 3, 4]);
    }

    #[cfg(not(unix))]
    #[test]
    fn file_backed_shared_mapping_is_unsupported_on_non_unix() {
        let error = FileBackedMapping::new_temp(4096).unwrap_err().to_string();
        assert!(error.contains("unsupported"));
    }
}
