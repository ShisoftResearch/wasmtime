#![allow(dead_code)]

use crate::prelude::*;
use crate::runtime::store::InstanceId;
use crate::runtime::vm::{PackedGranuleDomain, TMemory};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::mem;
#[cfg(test)]
use std::path::Path;

#[cfg(feature = "transaction-read-cost")]
pub mod read_cost;

// Completely absent from ordinary builds. Counter-enabled executions are
// separate diagnostic observations, never the primary latency measurement.
macro_rules! read_cost_event {
    ($name:ident) => {
        $crate::runtime::transaction::read_cost_event!($name, 1)
    };
    ($name:ident, $amount:expr) => {{
        #[cfg(feature = "transaction-read-counts")]
        $crate::runtime::transaction::read_cost::event(
            $crate::runtime::transaction::read_cost::Counter::$name,
            $amount as u64,
        );
    }};
}
pub(crate) use read_cost_event;

/// Diagnostic-only and UNSAFE: skip the direct-offset checks that exist because
/// a reference word names storage (segment admission, guard/source binding and
/// owner validation). Shared user permits, CC and language permissions remain.
/// Only for measuring what these checks cost; never enable in a real build.
pub(crate) const UNCHECKED_DIRECT_ADMISSION: bool =
    cfg!(feature = "transaction-diag-unchecked-direct-admission");
/// Diagnostic-only and UNSAFE: skip direct-offset frame authentication (block
/// proofs, chunk framing, header consistency, chain-position and identity
/// checks). Record bounds checks and all decoding remain.
pub(crate) const UNCHECKED_DIRECT_AUTHENTICATION: bool =
    cfg!(feature = "transaction-diag-unchecked-direct-authentication");

#[cfg(feature = "transaction")]
pub(crate) mod addressing;
#[cfg(all(test, target_os = "linux"))]
mod allocation_measurement;
#[cfg(test)]
mod benchmark;
// Measurement-only commit step profiler (logging cost model, 2026-11-27).
#[cfg(test)]
pub(crate) mod cost_probe;
pub(crate) mod collector;
pub(crate) mod commit_record;
#[cfg(feature = "transaction")]
mod components;
mod concurrency;
pub use collector::{TransactionGcReclamation, TransactionPersistentCollector};
#[cfg(feature = "transaction-address-offset")]
pub(crate) mod chain_test_api;
mod config;
mod copy_batch;
pub(crate) mod direct_address;
pub(crate) mod direct_chain;
#[allow(dead_code)]
mod direct_gc;
pub(crate) mod durable_gc;
mod durable_ref;
#[cfg(test)]
pub(crate) mod gc_test_support;
mod gc_step;
mod granule;
mod home_versions;
// The single-version commit sequence of every scheme (`vm/libcalls/commit_sequence`).
#[cfg(not(feature = "transaction-mvcc"))]
pub(crate) use home_versions::{HomeLoc, SelectedHomeStore, InstallGroup};
mod ids;
pub(crate) mod logging;
mod moving_epoch;
#[cfg(feature = "transaction-mvcc")]
mod mvcc;
mod object_directory;
mod object_gc;
pub use object_gc::TransactionGcReport;
#[cfg(feature = "transaction-gc-offset-moving")]
mod direct_move_install;
#[cfg(all(test, feature = "cranelift", feature = "gc", feature = "wat", unix))]
mod durable_gc_integration_tests;
#[cfg(all(
    test,
    feature = "cranelift",
    feature = "gc",
    feature = "wat",
    target_os = "linux"
))]
mod durable_gc_interruption_measurement_tests;
#[cfg(all(test, feature = "cranelift", feature = "gc", feature = "wat", unix))]
mod durable_gc_measurement_tests;
#[cfg(all(test, feature = "cranelift", feature = "gc", feature = "wat", unix))]
mod durable_gc_sparse_measurement_tests;
mod object_heap;
mod object_table;
mod object_value;
#[cfg(feature = "transaction")]
pub(crate) use addressing::{
    Addressing, CommitStaging, ExternAddressing, GcRecordFormat, MutatorAddressing,
    ObjectAccessAddressing, ObjectFieldRead, RecoveryStaging, RefClass, RefWord,
    ReferenceAddressing, SelectedAddressing, SelectedCommitStaging, SelectedGcFormat,
    SelectedRecoveryStaging, SelectedRef,
};
#[cfg(feature = "transaction-mvcc")]
pub(crate) use addressing::{MvccCommitStaging, MvccExternAddressing};
pub(crate) use object_value::ObjectRead;
pub(crate) mod persist;
pub(crate) use persist::{
    GC_COPY_STREAM, GC_RELOCATION_STREAM, GcManifestScanCursor, GcPageRef, PAGED_GC_STREAM,
    read_gc_record_in_view, scan_gc_manifests_in_view,
};
#[cfg(test)]
pub(crate) use persist::{
    GcCopyCertificate, GcObjectRecordRef, GcPublicationOrigin, read_gc_object_ref_in_view,
};
mod persist_region_set;
mod promotion;
#[cfg(test)]
pub(crate) mod recovery_measurement;
mod region_runtime;
#[cfg(feature = "transaction")]
pub(crate) mod reopen;
mod retained_view;
pub(crate) use retained_view::SourcePreparation;
mod state;
pub(crate) mod storage;
#[cfg(test)]
mod trace_measurement;
pub(crate) mod type_layout;
mod version_chain;
pub(crate) mod version_store;
mod visibility;
#[cfg(feature = "transaction")]
pub(crate) use visibility::{SelectedVisibility, Visibility};
mod wasmtime_layout;
#[cfg(feature = "transaction")]
pub use components::{
    TransactionAddressingMode, TransactionBuildComponents, TransactionComponentConfig,
    TransactionStorageConfig, TransactionStorageMode, TransactionVisibilityMode,
};
#[cfg(feature = "transaction")]
pub use logging::TransactionLoggingScheme;
pub(crate) use logging::{LoggingScheme, SelectedLoggingScheme};
pub(crate) use components::bundle::{BuildComponents, SelectedComponents, TransactionComponents};
pub(crate) use components::compatibility;
pub(crate) use components::derived;
use concurrency::{ConcurrencyControlState, ConcurrencyControlStateG};
#[cfg(all(test, feature = "transaction-cc-lockbased"))]
use concurrency::{LockBased, LockBasedConflictKindForTest, LockBasedSnapshotForTest};
#[cfg(all(test, feature = "transaction-cc-nowait-abort"))]
use concurrency::{NoWaitAbort, NoWaitAbortConflictKindForTest};
#[cfg(all(test, feature = "transaction-cc-optimistic-validation"))]
use concurrency::{OptimisticValidation, OptimisticValidationConflictKindForTest};
#[cfg(all(test, feature = "transaction-cc-strict-2pl"))]
use concurrency::{StrictTwoPhaseLocking, StrictTwoPhaseLockingConflictKindForTest};
#[cfg(all(test, feature = "transaction-cc-timestamp-ordering"))]
use concurrency::{TimestampOrdering, TimestampOrderingConflictKindForTest};
#[cfg(all(test, feature = "transaction-cc-wait-die"))]
use concurrency::{WaitDie, WaitDieConflictKindForTest};
#[cfg(all(test, feature = "transaction-cc-wound-wait"))]
use concurrency::{WoundWait, WoundWaitConflictKindForTest};
pub use config::TransactionConcurrencyPolicy;
#[cfg(test)]
use config::{ConflictPolicy, DurabilityPolicy, ObjectIndexPersistencePolicy};
pub(crate) use config::{
    TMemoryBackend, TMemoryDaxPmemBacking, TMemoryFileBacking, TMemoryPersistenceMode,
    TMemoryRegionConfig, TransactionConfig,
};
#[cfg(test)]
pub(crate) use granule::TMEMORY_GRANULE_SHIFT;
pub(crate) use granule::{
    GranuleId, TMEMORY_GRANULE_SIZE, TMemoryAccessSnapshot, TMemoryGranuleSnapshot,
    TableGranuleSnapshot,
};
use granule::{PendingMemoryStore, TTABLE_GRANULE_SHIFT, TableElementKey};
pub(crate) use ids::{ObjectId, TransactionId};
#[cfg(test)]
use ids::{
    clear_current_thread_transaction_for_test, clear_current_thread_transaction_on_drop_for_test,
    current_thread_transaction_for_test,
};
use ids::{current_thread_transaction, replace_current_thread_transaction};
#[cfg(test)]
pub(crate) use object_directory::PersistentObjectMetadata;
pub(crate) use object_directory::{
    PersistentObjectDirectoryEntry, PersistentObjectRecordLocation, PersistentObjectRecordSource,
};
#[cfg(any(test, feature = "transaction-mvcc"))]
use object_gc::GcMvccMode;
#[cfg(test)]
use object_gc::PersistentObjectEdge;
#[cfg(test)]
use object_gc::PersistentObjectMarker;
#[cfg(test)]
pub(crate) use object_gc::PersistentRecoveryGcReport;
use object_gc::{CurrentStatePersistentGc, MvccGcMetadata, TransactionPersistentGc};
#[cfg(test)]
pub(crate) use object_gc::{
    DanglingObjectRef, DanglingObjectRefKind, PersistentRootError, PersistentRootErrorKind,
};
pub(crate) use object_gc::{
    PersistentGcBudget, PersistentGcCommitDelta, PersistentGcState, PersistentGcStepReport,
    PersistentRecoveredRecordLocation,
};
#[cfg(test)]
pub(crate) use object_value::I31Value;
#[cfg(test)]
use object_value::OBJECT_VALUE_ABI_TAG_I31;
#[cfg(test)]
pub(crate) use object_value::PersistentObjectRefRaw;
use object_value::VOLATILE_GC_REF_PROMOTION_UNIMPLEMENTED;
#[cfg(test)]
use object_value::{FIRST_TRANSACTION_OBJECT_REF_HANDLE, object_kind_from_u16};
pub(crate) use object_value::{
    OBJECT_VALUE_ABI_LIVE_REF_KIND_EXTERN, OBJECT_VALUE_ABI_LIVE_REF_KIND_FUNC,
    OBJECT_VALUE_ABI_LIVE_REF_KIND_GC, OBJECT_VALUE_ABI_LIVE_REF_KIND_I31,
    OBJECT_VALUE_ABI_LIVE_REF_KIND_PERSISTENT_OBJECT, OBJECT_VALUE_ABI_LIVE_REF_KIND_UNTYPED,
    OBJECT_VALUE_ABI_TAG_F32, OBJECT_VALUE_ABI_TAG_F64, OBJECT_VALUE_ABI_TAG_I32,
    OBJECT_VALUE_ABI_TAG_I64, OBJECT_VALUE_ABI_TAG_REF, OBJECT_VALUE_ABI_TAG_V128, ObjectKind,
    ObjectPayload, ObjectValue, ObjectValueAbi, TransactionObjectRefRaw,
};
pub(crate) use wasmtime_layout::{
    PERSISTENT_OBJECT_ABI_SLOT_SIZE, WasmtimePersistentFieldLayout,
    WasmtimePersistentFieldLayoutAbi,
};
#[cfg(test)]
use wasmtime_layout::{
    persistent_layout_for_wasmtime_array_type, persistent_layout_for_wasmtime_struct_type,
    wasmtime_array_layout_fingerprint, wasmtime_struct_layout_fingerprint,
};
#[cfg(test)]
pub(crate) type PersistentObjectMarkReport = object_gc::PersistentObjectMarkReport;
pub(crate) type PersistentObjectCompactionReport = object_gc::PersistentObjectCompactionReport;
#[cfg(test)]
pub(crate) type PersistentMarkSweepReport = object_gc::PersistentMarkSweepReport;
#[cfg(test)]
pub(crate) type PersistentVolatileSweepReport = object_gc::PersistentVolatileSweepReport;
#[cfg(feature = "gc")]
pub(crate) use durable_ref::DurableExternRefHostData;
#[cfg(all(feature = "gc", feature = "transaction"))]
pub(crate) use durable_ref::TransactionExternalizedRefHostData;
pub(crate) use durable_ref::{
    DurableExternIdentity, DurableFuncIdentity, DurableReferenceRegistry,
};
#[cfg(all(test, feature = "transaction-mvcc"))]
pub(crate) use mvcc::{CommitState, MvccCommitFaultPoint, MvccCommitTestHook};
#[cfg(feature = "transaction-mvcc")]
pub(crate) use mvcc::{
    DomainShardSet, InstalledDomainKeys, MvccRuntime, PreparedDomainValues, PreparedObjectValue, PreparedValue,
};
pub(crate) use object_heap::TxObjectHeader;
pub(crate) use object_heap::encode_object_record as encode_object_record_for_recovery;
#[cfg(test)]
pub(crate) use object_heap::encode_object_record_for_test;
pub(crate) use object_table::{ObjectHomeUpdate, ObjectTable};
use object_table::recovered_record_location_from_winner;
#[cfg(feature = "transaction")]
pub use object_table::retire_unreachable_object_chunks_for_test;
#[cfg(all(test, feature = "transaction-mvcc"))]
pub(crate) use persist::PendingPublication;
pub(crate) use persist::{
    PendingCommitLogEntry, PendingGranuleRedo, PendingGranuleUndo, StreamPublisher, TxDurableLog,
};
pub(crate) use promotion::{
    OrdinaryGcPromotionAdapter, OrdinaryGcPromotionSource, OrdinaryGcPromotionValue,
};
#[cfg(test)]
pub(crate) use region_runtime::TRANSACTION_TEST_GATE_TIMEOUT;
pub(crate) use region_runtime::{
    DurableStreamAllocatorSnapshot, DurableStreamIssuer, PersistentGcCaptureSession,
    PersistentGcRegionPermit, PreparedControlRuntimeAuthority, SourceKey, TransactionRegionRuntime,
};
use type_layout::TypeLayoutId;
#[cfg(test)]
use type_layout::{PersistentTypeKind, PersistentTypeLayout, TraceSlotKind, TypeLayoutRegistry};

pub(crate) use state::PersistentRootKey;
#[cfg(feature = "transaction-gc-offset-moving")]
pub(crate) use state::{DirectMovingAdmission, moving_test_crash};
pub(crate) use state::{
    GlobalSnapshot, StagedObjectRecord, StagedRecord, TableElementSnapshot, TransactionState,
};
#[cfg(feature = "transaction-mvcc")]
pub(crate) use state::{
    MvccInPlaceHomes, MvccState, MvccTerminalDecision,
    SelectedMvccTerminalCommitState,
};
pub(crate) use state::NativeExternRoot;
#[cfg(feature = "transaction-address-offset")]
pub(crate) use state::PreparedDirectCommit;
pub use state::{TransactionPersistentGcConfig, TransactionPersistentGcReport};

pub(crate) fn combine_operation_and_cleanup_results<T>(
    operation: Result<T>,
    cleanup: Result<()>,
    cleanup_context: &str,
) -> Result<T> {
    match (operation, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
        (Err(error), Err(cleanup_error)) => Err(crate::format_err!(
            "{error:#}; {cleanup_context}: {cleanup_error:#}"
        )),
    }
}

pub(crate) fn collect_tmemory_access_snapshot(
    tmemory: &TMemory,
    addr: u64,
    len: usize,
) -> Result<TMemoryAccessSnapshot> {
    let range = checked_tmemory_range(addr, len, tmemory.byte_len())?;
    let bytes = tmemory.read_committed(range.clone())?;
    let mut granules = Vec::new();
    let mut current = range.start;

    while current < range.end {
        let granule_index = current / TMEMORY_GRANULE_SIZE;
        let granule_range = tmemory_granule_backing_range(granule_index, tmemory.byte_len())?;
        granules.push(TMemoryGranuleSnapshot {
            granule_index,
            range: granule_range.clone(),
            version: tmemory.granule_version(granule_index)?,
            bytes: tmemory.read_committed(granule_range)?,
        });
        current = range.end.min(granules.last().unwrap().range.end);
    }

    Ok(TMemoryAccessSnapshot {
        base: addr,
        bytes,
        byte_len: tmemory.byte_len(),
        granules,
    })
}

pub(crate) fn collect_tmemory_access_versions(
    tmemory: &TMemory,
    addr: u64,
    len: usize,
) -> Result<Vec<(usize, u64)>> {
    let range = checked_tmemory_range(addr, len, tmemory.byte_len())?;
    let mut versions = Vec::new();
    let mut current = range.start;

    while current < range.end {
        let granule_index = current / TMEMORY_GRANULE_SIZE;
        let granule_range = tmemory_granule_backing_range(granule_index, tmemory.byte_len())?;
        versions.push((granule_index, tmemory.granule_version(granule_index)?));
        current = range.end.min(granule_range.end);
    }

    Ok(versions)
}

fn checked_tmemory_range(
    addr: u64,
    len: usize,
    backing_len: usize,
) -> Result<core::ops::Range<usize>> {
    let start = usize::try_from(addr).context("tmemory address does not fit host usize")?;
    let end = start.checked_add(len).context("tmemory address overflow")?;
    ensure!(
        end <= backing_len,
        "out of bounds tmemory access: range {start}..{end} exceeds backing length {backing_len}"
    );
    Ok(start..end)
}

fn granule_instance(owner_instance: Option<InstanceId>) -> Option<u32> {
    owner_instance.map(InstanceId::as_u32)
}

fn granule_owner_instance(instance: Option<u32>) -> Option<InstanceId> {
    instance.map(InstanceId::from_u32)
}

fn global_granule_id(owner_instance: Option<InstanceId>, global_index: u32) -> GranuleId {
    GranuleId::TGlobal {
        volatile_owner: None,
        instance: granule_instance(owner_instance),
        global_index,
    }
}

fn object_granule_object_id(granule: GranuleId) -> Option<ObjectId> {
    match granule {
        GranuleId::Object { object_id } | GranuleId::VolatileObject { object_id, .. } => {
            Some(object_id)
        }
        GranuleId::TMemory { .. }
        | GranuleId::TMemorySize { .. }
        | GranuleId::TGlobal { .. }
        | GranuleId::TTable { .. }
        | GranuleId::TTableSize { .. }
        | GranuleId::TData { .. }
        | GranuleId::TElem { .. } => None,
    }
}

fn granule_uses_transaction_state_version(granule: GranuleId) -> bool {
    matches!(
        granule,
        GranuleId::TMemorySize { .. }
            | GranuleId::TGlobal { .. }
            | GranuleId::TTable { .. }
            | GranuleId::TTableSize { .. }
            | GranuleId::TData { .. }
            | GranuleId::TElem { .. }
    )
}

fn tdata_granule_id(owner_instance: Option<InstanceId>, data_index: u32) -> GranuleId {
    GranuleId::TData {
        instance: granule_instance(owner_instance),
        data_index,
    }
}

fn telem_granule_id(owner_instance: Option<InstanceId>, elem_index: u32) -> GranuleId {
    GranuleId::TElem {
        instance: granule_instance(owner_instance),
        elem_index,
    }
}

fn checked_array_range_end(start: usize, len: usize) -> Result<usize> {
    start.checked_add(len).context("out of bounds array access")
}

fn memory_size_granule_id(owner_instance: Option<InstanceId>, memory_index: u32) -> GranuleId {
    GranuleId::TMemorySize {
        instance: granule_instance(owner_instance),
        memory_index,
    }
}

fn table_granule_id(
    owner_instance: Option<InstanceId>,
    table_index: u32,
    element_index: u64,
) -> GranuleId {
    table_granule_id_from_u64(
        owner_instance,
        table_index,
        element_index >> TTABLE_GRANULE_SHIFT,
    )
}

fn table_granule_id_from_u64(
    owner_instance: Option<InstanceId>,
    table_index: u32,
    granule_index: u64,
) -> GranuleId {
    GranuleId::TTable {
        instance: granule_instance(owner_instance),
        table_index,
        granule_index,
    }
}

fn table_element_key(
    owner_instance: Option<InstanceId>,
    table_index: u32,
    element_index: u64,
) -> TableElementKey {
    TableElementKey {
        instance: granule_instance(owner_instance),
        table_index,
        element_index,
    }
}

fn pack_persistent_global_root_index(instance: Option<u32>, global_index: u32) -> Result<u64> {
    Ok((persistent_root_instance_code(instance)? << 32) | u64::from(global_index))
}

fn unpack_persistent_global_root_index(root_index: u64) -> Result<PersistentRootKey> {
    ensure!(
        root_index < (1u64 << 52),
        "persistent global root index does not fit in packed coordinate payload"
    );
    Ok(PersistentRootKey::Global {
        instance: persistent_root_instance_from_code(root_index >> 32)?,
        global_index: root_index as u32,
    })
}

fn pack_persistent_table_root_index(key: TableElementKey) -> Result<u64> {
    // Mirror the packed tmemory logical-id layout so table root records stay
    // unique across instance/table/element coordinates within the 60-bit
    // payload budget.
    let instance_code = persistent_root_instance_code(key.instance)?;
    ensure!(
        key.table_index < (1u32 << 12),
        "persistent table root table index does not fit in packed granule id payload"
    );
    ensure!(
        key.element_index < (1u64 << 28),
        "persistent table root element index does not fit in packed granule id payload"
    );
    Ok((instance_code << 40) | (u64::from(key.table_index) << 28) | key.element_index)
}

fn unpack_persistent_table_root_index(root_index: u64) -> Result<PersistentRootKey> {
    ensure!(
        root_index < (1u64 << 60),
        "persistent table root index does not fit in packed coordinate payload"
    );
    Ok(PersistentRootKey::TableElement(TableElementKey {
        instance: persistent_root_instance_from_code(root_index >> 40)?,
        table_index: ((root_index >> 28) & ((1u64 << 12) - 1)) as u32,
        element_index: root_index & ((1u64 << 28) - 1),
    }))
}

fn persistent_root_instance_code(instance: Option<u32>) -> Result<u64> {
    let code = match instance {
        Some(instance) => u64::from(instance)
            .checked_add(1)
            .context("persistent root instance id overflow")?,
        None => 0,
    };
    ensure!(
        code < (1u64 << 20),
        "persistent root instance id does not fit in packed granule id payload"
    );
    Ok(code)
}

fn persistent_root_instance_from_code(code: u64) -> Result<Option<u32>> {
    ensure!(
        code < (1u64 << 20),
        "persistent root instance id does not fit in packed granule id payload"
    );
    if code == 0 {
        Ok(None)
    } else {
        Ok(Some(
            u32::try_from(code - 1).context("persistent root instance id overflow")?,
        ))
    }
}

/// Encode the same typed root coordinates used by ordinary publications.
/// Recovered aggregate roots are process-local and have no durable logical key.
pub(crate) fn persistent_root_logical_id(key: PersistentRootKey) -> Result<u64> {
    let (domain, index) = match key {
        PersistentRootKey::Global {
            instance,
            global_index,
        } => (
            PackedGranuleDomain::TGlobal,
            pack_persistent_global_root_index(instance, global_index)?,
        ),
        PersistentRootKey::TableElement(key) => (
            PackedGranuleDomain::TTable,
            pack_persistent_table_root_index(key)?,
        ),
        PersistentRootKey::Recovered => bail!("aggregate recovered roots have no publication key"),
    };
    Ok(((domain as u64) << 60) | index)
}

pub(crate) fn persistent_root_key_from_logical_id(
    logical_id: u64,
) -> Result<Option<PersistentRootKey>> {
    let domain = match logical_id >> 60 {
        value if value == PackedGranuleDomain::TGlobal as u64 => PackedGranuleDomain::TGlobal,
        value if value == PackedGranuleDomain::TTable as u64 => PackedGranuleDomain::TTable,
        _ => return Ok(None),
    };
    let root_index = logical_id & ((1u64 << 60) - 1);
    match domain {
        PackedGranuleDomain::TGlobal => Ok(Some(unpack_persistent_global_root_index(root_index)?)),
        PackedGranuleDomain::TTable => Ok(Some(unpack_persistent_table_root_index(root_index)?)),
        _ => Ok(None),
    }
}

fn table_size_granule_id(owner_instance: Option<InstanceId>, table_index: u32) -> GranuleId {
    GranuleId::TTableSize {
        instance: granule_instance(owner_instance),
        table_index,
    }
}

#[cfg(test)]
fn memory_granule_id_from_u64(
    owner_instance: Option<InstanceId>,
    memory_index: u32,
    granule_index: u64,
) -> GranuleId {
    GranuleId::TMemory {
        instance: granule_instance(owner_instance),
        memory_index,
        granule_index,
    }
}

fn memory_granule_id_for_instance(
    instance: Option<u32>,
    memory_index: u32,
    granule_index: usize,
) -> Result<GranuleId> {
    Ok(GranuleId::TMemory {
        instance,
        memory_index,
        granule_index: u64::try_from(granule_index)
            .context("tmemory granule index does not fit u64")?,
    })
}

fn memory_granule_key(
    owner_instance: Option<InstanceId>,
    memory_index: u32,
    granule_index: usize,
) -> Result<GranuleId> {
    memory_granule_id_for_instance(
        granule_instance(owner_instance),
        memory_index,
        granule_index,
    )
}

fn tmemory_granule_backing_range(
    granule_index: usize,
    backing_len: usize,
) -> Result<core::ops::Range<usize>> {
    let start = granule_index
        .checked_mul(TMEMORY_GRANULE_SIZE)
        .context("tmemory granule byte offset overflow")?;
    let end = start.saturating_add(TMEMORY_GRANULE_SIZE).min(backing_len);
    Ok(start..end)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod exception_payload_tests;
#[cfg(test)]
mod global_read_tests;
#[cfg(test)]
mod restart_undo_tests;
#[cfg(test)]
mod in_place_home_tests;
// Commits after a persistent GC skip the publication rescan (F4, 2026-11-28).
#[cfg(all(test, feature = "cranelift", feature = "gc", feature = "wat", unix))]
mod gc_after_commit_tests;
// Reads of born and promoted objects at snapshots, by identity and by word,
// every build (2026-11-28, follow-up of matrix finding F3).
#[cfg(test)]
mod graph_commit_read_tests;
// In-place homes on persistent offsets with Undo or Redo logging (design
// 2026-11-20, phases 1 and 2).
#[cfg(all(
    test,
    feature = "transaction-address-offset",
    any(
        feature = "transaction-logging-undo",
        feature = "transaction-logging-redo"
    )
))]
mod in_place_offset_tests;
// Rule B (aborted births) on persistent offsets, every logging scheme, with
// and without MVCC (design 2026-11-20, Phase 3c notes).
#[cfg(all(test, unix, feature = "transaction-address-offset"))]
mod offset_repromotion_tests;
#[cfg(all(
    test,
    any(
        feature = "transaction-logging-undo",
        feature = "transaction-logging-redo"
    ),
    feature = "cranelift",
    feature = "gc",
    feature = "wat",
    unix
))]
mod in_place_gc_tests;
// Zero logging with object-table addressing: NonMoving reclamation through
// the witnessing control capture (item D).
#[cfg(all(
    test,
    not(any(
        feature = "transaction-logging-undo",
        feature = "transaction-logging-redo",
        feature = "transaction-address-offset"
    )),
    feature = "cranelift",
    feature = "gc",
    feature = "wat",
    unix
))]
mod zero_nonmoving_gc_tests;
#[cfg(all(test, target_os = "linux", feature = "transaction-storage-optane"))]
mod optane_home_recovery_tests;
// Per-object direct-chain gates end to end (2026-11-28), every scheme.
#[cfg(all(
    test,
    unix,
    feature = "transaction-address-offset",
    feature = "cranelift",
    feature = "gc",
    feature = "wat"
))]
mod zero_offset_gate_tests;
// Measurement-only object commit profile (logging cost model, 2026-11-27).
#[cfg(all(
    test,
    target_os = "linux",
    feature = "transaction-storage-optane",
    feature = "cranelift",
    feature = "gc",
    feature = "wat"
))]
mod logging_cost_profile_tests;
#[cfg(all(
    test,
    any(
        feature = "transaction-logging-undo",
        feature = "transaction-logging-redo"
    ),
    feature = "transaction-mvcc",
    feature = "cranelift",
    feature = "gc",
    feature = "wat",
    unix
))]
mod in_place_mvcc_tests;
#[cfg(all(
    test,
    feature = "transaction-logging-redo",
    feature = "transaction-mvcc",
    feature = "cranelift",
    feature = "gc",
    feature = "wat",
    unix
))]
mod in_place_mvcc_redo_tests;
#[cfg(all(
    test,
    any(
        feature = "transaction-logging-undo",
        feature = "transaction-logging-redo"
    ),
    any(
        feature = "transaction-cc-optimistic-validation",
        feature = "transaction-cc-timestamp-ordering"
    ),
    feature = "cranelift",
    feature = "gc",
    feature = "wat",
    unix
))]
mod in_place_occ_tests;
// Held image streams: Undo and Redo object commits keep their stream.
#[cfg(all(
    test,
    any(
        feature = "transaction-logging-undo",
        feature = "transaction-logging-redo"
    ),
    feature = "cranelift",
    feature = "gc",
    feature = "wat",
    unix
))]
mod held_image_stream_tests;

#[cfg(all(
    test,
    feature = "cranelift",
    feature = "gc",
    feature = "wat",
    target_os = "linux"
))]
mod cxl_failure_tests;

/// Whether a transaction error is a concurrency-control conflict (the
/// transaction may be retried), as opposed to a failed abort or another error.
pub(crate) fn transaction_error_is_conflict(error: &Error) -> bool {
    const CONFLICT_MARKERS: &[&str] = &[
        "transaction read conflict",
        "transaction write conflict",
        "transaction conflict would wait",
        "transaction was conflict-aborted",
        "transaction MVCC certification conflict",
    ];

    let mut conflict = false;
    for cause in error.chain() {
        let message = cause.to_string();
        if message.contains("failed to abort") {
            return false;
        }
        conflict |= CONFLICT_MARKERS
            .iter()
            .any(|marker| message.contains(marker));
    }
    conflict
}
