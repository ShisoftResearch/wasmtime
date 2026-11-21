use super::object_value::{ObjectRead, ObjectReadResult};
use crate::runtime::transaction::concurrency::TransactionConflictAction;
use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicU64, Ordering};
use wasmtime_environ::{TransactionRefBits, VMSharedTypeIndex};

use super::collector::TransactionPersistentCollector;
use super::durable_gc::context::{
    self, ContextBuilder as GcRootBuilder, ContextTag, blob_len as gc_blob_len,
    read_blob_leaf as read_gc_blob_leaf,
};
use super::durable_gc::page_store::GcPageRef;
use super::durable_gc::paged::{PagedDurableGc, PagedGcConfig};
use super::object_table::default_type_layout_id_for_kind;
use super::retained_view::RetainedGraphView;
#[cfg(feature = "transaction-mvcc")]
use super::visibility::CommitTimestamp;
use super::visibility::{
    SelectedVisibility, SelectedVisibilitySnapshot, Visibility,
    VisibilityReadContext,
};
use super::*;

#[cfg(feature = "transaction-gc-parallel")]
mod parallel_snapshot;
#[cfg(feature = "transaction-gc-reference")]
mod reference;
#[cfg(feature = "transaction-gc-retained")]
mod retained_graph;
use crate::runtime::vm::retained::RetainedObjectCut;

mod control_capture;
#[cfg(feature = "transaction-gc-offset-moving")]
mod direct_moving_gc;
#[cfg(feature = "transaction-address-offset")]
mod direct_refs;
mod mutator;
#[cfg(all(
    test,
    not(feature = "transaction-address-offset"),
    not(feature = "transaction-mvcc")
))]
mod table_backoff_tests;
mod table_mutator;
pub(crate) use table_mutator::TableMutatorState;
#[cfg(feature = "transaction-address-offset")]
pub(crate) use direct_refs::{DirectStateExt, PreparedDirectCommit};
#[cfg(feature = "transaction-address-offset")]
mod direct_chain_install;
#[cfg(feature = "transaction-address-offset")]
pub(crate) use direct_chain_install::PreparedDirectChainInstall;
#[cfg(feature = "transaction-address-offset")]
mod direct_chain_read;
#[cfg(feature = "transaction-address-offset")]
pub(crate) use direct_chain_read::DirectReferenceRead;
#[cfg(feature = "transaction-address-offset")]
mod direct_mutator;
#[cfg(feature = "transaction-address-offset")]
pub(crate) use direct_mutator::DirectMutatorState;
#[cfg(feature = "transaction-gc-offset-moving")]
mod direct_trace_rebind;
#[cfg(feature = "transaction-gc-offset-moving")]
pub(crate) use direct_moving_gc::{DirectMovingAdmission, moving_test_crash};
mod frontier;
#[cfg(feature = "transaction-mvcc")]
mod gc_admission_mvcc;
#[cfg(feature = "transaction-mvcc")]
mod mvcc_in_place;
#[cfg(feature = "transaction-mvcc")]
pub(crate) use mvcc_in_place::{MvccInPlaceHomes, MvccTerminalHomes};
#[cfg(not(feature = "transaction-mvcc"))]
mod gc_admission_single_version;
mod recovered_install;
mod retained_closing;
#[cfg(all(feature = "std", panic = "unwind"))]
mod unwind;
pub(crate) use recovered_install::PreparedRecoveredState;
use retained_closing::RetainedClosing;

const TRANSACTION_LOCAL_OBJECT_ID_BASE: u64 = 1u64 << 63;
static NEXT_VOLATILE_GLOBAL_DOMAIN: AtomicU64 = AtomicU64::new(1);

fn fresh_gc_epoch(previous: u64, selected_floor: u64) -> Result<u64> {
    let epoch = previous
        .checked_add(1)
        .context("GC epoch overflow")?
        .max(selected_floor);
    epoch.checked_add(1).context("GC epoch exhausted")?;
    Ok(epoch)
}

/// Work and durability budgets for quiescent persistent collection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransactionPersistentGcConfig {
    /// Start a one-Store retained-graph cycle that admits transactions between marking
    /// increments. The selected mode is durable and remains fixed for a cycle.
    /// Copying and reclamation still require exclusive host-boundary calls.
    /// Direct-offset closing conservatively keeps all republished records.
    pub interleave_transactions: bool,
    /// How a new cycle reclaims storage after marking: `Compacting` (the
    /// default) moves the survivors of mixed chunks out; `NonMoving` retires
    /// whole dead chunks only and never moves an object. Durable and fixed
    /// for a cycle like `interleave_transactions`: a cycle continues with the
    /// mode it started with. Validated by the compatibility matrix (rule 5).
    pub reclamation: super::TransactionGcReclamation,
    /// Maximum object payload bytes inspected by one incremental scan slice.
    /// Reference tracing is a synchronous full pass; this still limits the
    /// common capture/publication/maintenance operations where applicable.
    pub slice_bytes: u64,
    /// Maximum incremental root/object slots or maintenance work units per slice.
    /// A maintenance lookup may read a bounded index path, not just one page.
    pub slice_work: u64,
    /// Number of scan slices combined into a durable progress batch.
    pub slices_per_batch: u64,
    /// Optional experimental collector metadata RAM budget; None (the default)
    /// lets the dirty buffer grow. Explicit budgets include fixed scratch and
    /// root buffers, but exclude recovery, object tables, and source frontiers.
    pub metadata_cache_bytes: Option<usize>,
    /// Maximum incremental graph or completed-mark import work buffered before
    /// a metadata publication. Reference's full in-memory trace is not published
    /// or bounded by this limit; its later completed-mark import is.
    pub metadata_work: u64,
    /// Optional limit on preparation, scan, checkpoint, and cleanup slices.
    /// Store handle enumeration, storage recovery, and MVCC rebasing are outside it.
    /// With `transaction-gc-offset-moving`, the final full-graph moving epoch
    /// is synchronous and outside this marking/maintenance slice limit.
    /// Reference collection requires None: it does not expose partial slices.
    pub max_slices: Option<u64>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum GcAdmissionMode {
    Exclusive,
    Durable,
    RetainedTrace,
    RetainedPreparation,
}

impl Default for TransactionPersistentGcConfig {
    fn default() -> Self {
        Self {
            interleave_transactions: false,
            reclamation: super::TransactionGcReclamation::Compacting,
            slice_bytes: 64 * 1024,
            slice_work: 1024,
            slices_per_batch: 8,
            metadata_cache_bytes: None,
            metadata_work: 16 * 1024,
            max_slices: None,
        }
    }
}

impl TransactionPersistentGcConfig {
    pub(crate) fn validate(self) -> Result<()> {
        ensure!(
            self.slice_bytes >= 56
                && self.slice_work > 0
                && self.slices_per_batch > 0
                && self.metadata_work > 0,
            "persistent GC requires valid slice, cache, and work budgets"
        );
        paged_gc_config(self)?;
        Ok(())
    }
}

fn gc_measurement_nanos(start: std::time::Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Progress and physical reclamation performed by persistent collection.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TransactionPersistentGcReport {
    /// Coordinator wall time for the completed immutable parallel mark, emitted once.
    #[cfg(feature = "transaction-gc-batching-experiment")]
    pub parallel_mark_wall_nanos: u64,
    /// Discovery/final-publication mutex acquisitions, excluding claims and waits.
    #[cfg(feature = "transaction-gc-batching-experiment")]
    pub parallel_publication_locks: u64,
    /// Discovered IDs after the existing consecutive-target shortcut, before batch dedup.
    #[cfg(feature = "transaction-gc-batching-experiment")]
    pub parallel_discovery_input_ids: u64,
    /// IDs submitted to the shared seen set, after optional local deduplication.
    #[cfg(feature = "transaction-gc-batching-experiment")]
    pub parallel_published_ids: u64,
    /// Whether ordinary application transactions may run after this call.
    /// Capture, recovery, final sealing and physical cleanup keep admission closed.
    pub transactions_allowed: bool,
    /// Durable cycle identity.
    pub epoch: u64,
    /// Preparation, scan, checkpoint, and cleanup steps performed by this invocation.
    pub slices: u64,
    /// Complete Store root inventories enumerated by this invocation.
    pub root_inventories: u64,
    /// Registered, global, table and passive-element handles in those inventories.
    pub root_handles: u64,
    /// Store root enumeration time, outside the scan slice budget.
    pub root_enumeration_nanos: u64,
    /// Inclusive Store adapter time; contains state time and root enumeration. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_store_nanos: u64,
    /// Inclusive state entry through admission-wrapper return, including teardown. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_state_nanos: u64,
    /// Whole admission callback, including its local destructors. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_operation_nanos: u64,
    /// Typed root authentication inside the admission callback. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_root_auth_nanos: u64,
    /// Initial history stabilization, snapshot/cut, and optional manifest recovery. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_entry_probe_nanos: u64,
    /// Child of entry probe: log-history stabilization. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_stabilize_nanos: u64,
    /// Child of entry probe: entire recovered-snapshot call, callback and destruction. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_snapshot_nanos: u64,
    /// Child of entry probe: manifest recovery when present. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_manifest_recovery_nanos: u64,
    /// Capture construction, including synchronous physical epoch observation. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_capture_begin_nanos: u64,
    /// Capture advancement, excluding capture construction. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_capture_step_nanos: u64,
    /// Child of control preparation: initialization constructor. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_control_init_begin_nanos: u64,
    /// Child of control preparation: guarded initialization step. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_control_init_step_nanos: u64,
    /// Child of control preparation: completed initialization handoff. Diagnostic wall time, not an admission-wait measurement.
    pub measurement_control_init_finish_nanos: u64,
    /// Whole initial recovered-snapshot callback, including its owned argument/local drops.
    /// A child of measurement_snapshot_nanos, never additive to that parent.
    pub measurement_snapshot_callback_nanos: u64,
    /// PreparedCaptureCut::new only; a child of the initial snapshot callback.
    pub measurement_prepared_cut_nanos: u64,
    /// Successful paged_gc Option::take plus the existing context conversion.
    pub measurement_cycle_take_nanos: u64,
    /// Existing paged_gc assignment sites, including old Option destruction if any.
    /// The terminal None branch's unused local cycle still drops at callback tail.
    pub measurement_cycle_restore_nanos: u64,
    /// Compile-time RuntimePagedGc size, not bytes copied or device traffic.
    /// Diagnostic drivers retain this scalar once rather than summing it.
    pub measurement_cycle_size_bytes: u64,
    /// Snapshot of control_finalize_nanos before returning from the state operation.
    /// The Store's later moving wrapper may extend the legacy total; this value
    /// remains the finalization child of measurement_operation_nanos.
    pub measurement_control_finalize_in_operation_nanos: u64,
    /// Paged mark manifest publications committed by this invocation.
    pub durable_batches: u64,
    /// Mark, context, and manifest payload bytes appended, excluding framing
    /// and backend metadata. Relocation decisions and object copies are separate.
    pub durable_metadata_bytes: u64,
    /// Payload/prefix bytes charged while preparing retained sources, including
    /// ranged validation. Fixed allocator metadata reads are separate.
    /// Source preparation consumes slices before edge traversal starts.
    pub source_preparation_bytes: u64,
    /// Bounded source admission/validation work performed by this invocation.
    pub source_preparation_work: u64,
    /// Whether tracing, resident cleanup, and conservative reclamation finished.
    pub complete: bool,
    /// Durable identities marked in the current cycle.
    pub marked_objects: u64,
    /// Whole object-data chunks safely retired by this invocation.
    pub reclaimed_chunks: Vec<u32>,
    /// Objects whose complete relocation and resident source refresh committed.
    /// Always zero for a `NonMoving` cycle.
    pub copied_objects: u64,
    /// Complete encoded object-record bytes relocated by this invocation.
    pub copied_bytes: u64,
    /// Existing committed certificates carried forward after full ranged body
    /// validation. These are not newly copied objects or newly published LPs.
    pub reused_copy_certificates: u64,
    /// Survivors certified where they lie by a new in-place witness (GCIP1)
    /// that the control seal carries: no copy, no write, no standalone LP.
    /// Offset builds, and object-table `NonMoving` cycles under Zero logging.
    pub witnessed_objects: u64,
    /// Cleaner candidates retained because an object exceeds the copy size limit.
    pub retained_oversize_chunks: u64,
    /// The reclamation mode of the cycle this call advanced (the cycle's own,
    /// fixed when it started; it can differ from the call's config).
    pub reclamation: super::TransactionGcReclamation,
    /// `NonMoving` cycles: object-data chunks left unreclaimed because they
    /// hold both a live and a dead object record (mixed chunks). Counted once
    /// per cycle: in-place builds after the whole-dead pass (selected records
    /// only); builds with a control capture when control retirement keeps a
    /// chunk below the floor only because a live record lies in it. Zero
    /// otherwise.
    pub unreclaimed_mixed_chunks: u64,
    /// Encoded bytes of the live records in those chunks.
    pub unreclaimed_mixed_live_bytes: u64,
    /// Bytes in those chunks not held by a live record (dead records; with a
    /// control capture also superseded versions and other records the seal
    /// replaces): storage a compacting cycle would have reclaimed.
    pub unreclaimed_mixed_dead_bytes: u64,
    /// Whether opening this Store performed a fresh reachability trace.
    pub recovery_retraced: bool,
    /// Complete encoded control carrier/seal data bytes, excluding LPs and
    /// allocator metadata. Re-encoding after capacity refusal is counted again.
    pub control_capture_encoded_bytes: u64,
    /// Number of encoded carrier and seal records, including repeated encoding.
    pub control_capture_encoded_records: u64,
    /// Synchronous metadata, reconciliation and encoding wall time; includes
    /// actual rollback I/O and is outside the payload slice byte budget.
    pub control_capture_synchronous_nanos: u64,
    /// Linear undo payload bytes restored and fenced during control capture.
    pub control_capture_rollback_bytes: u64,
    /// Physical bytes retired under freshly installed control authority.
    pub control_retired_bytes: u64,
    /// Fact-preserving control successors installed to forget retired names.
    pub control_forget_batches: u64,
    /// Wall time spent sealing the retained E/PostE union at F in this call.
    pub retained_close_nanos: u64,
    /// Private F preparations discarded after an intervening publication.
    pub closing_retries: u64,
    /// Wall time removing dead object slots and resident metadata in this call.
    pub resident_cleanup_nanos: u64,
    /// Wall time inspecting/retiring whole dead object chunks in this call.
    pub whole_dead_nanos: u64,
    /// Wall time cleaning mixed object chunks in this call.
    pub mixed_clean_nanos: u64,
    /// Wall time preparing/copying control survivors, including initial setup.
    pub control_prepare_nanos: u64,
    /// Existing moving selected-C validation still runs synchronously; these
    /// calls are explicitly outside the cooperative metadata budget.
    pub control_prepare_unbounded_calls: u64,
    /// Wall time in the explicitly unbounded moving selected-C calls.
    pub control_prepare_unbounded_nanos: u64,
    /// Wall time encoding, publishing, verifying and installing final control.
    pub control_finalize_nanos: u64,
    /// Wall time retiring history under installed control authority.
    pub control_retire_nanos: u64,
    /// Wall time preparing/publishing a fact-preserving forget successor.
    pub forget_control_nanos: u64,
    /// Control preparation transitions, including initial setup.
    pub control_prepare_calls: u64,
    /// Control finalization transitions.
    pub control_finalize_calls: u64,
}

/// One object-data chunk in a liveness inventory (in-place compaction and
/// NonMoving fragmentation accounting).
#[derive(Default)]
struct PersistentObjectChunkCandidate {
    reachable_objects: BTreeSet<ObjectId>,
    old_locations: Vec<PersistentRecoveredRecordLocation>,
    has_unreachable: bool,
    /// Encoded bytes of the reachable selected records.
    live_bytes: u64,
    /// Encoded bytes of the unreachable selected records still present.
    dead_bytes: u64,
}

#[derive(Debug)]
pub(super) struct RuntimePagedGc {
    collector: PagedDurableGc,
    #[cfg(feature = "transaction-gc-parallel")]
    parallel_trace: Option<parallel_snapshot::ParallelTrace>,
    retained_view: Option<RetainedGraphView>,
    interleave: bool,
    reclamation: super::TransactionGcReclamation,
    finalized: bool,
    closing: Option<RetainedClosing>,
    next_sequence: u64,
    next_txid: u32,
    cleanup: super::object_table::ObjectSlotCursor,
    obsolete_records: usize,
    resident_cursor: Option<ObjectId>,
    resident_done: bool,
    retirement: persist::GcObjectRetirementCursor,
    cleaner: durable_gc::cleaner::MixedChunkCleaner,
    // Raw cleaner tokens above must drop before this owned native exclusion.
    control: Option<control_capture::ControlCaptureCycle>,
    retirement_control: Option<persist::ControlRetirementCursor>,
    forget_barrier: Option<crate::runtime::vm::block_region::CaptureBarrier<'static>>,
    forget_control: Option<persist::AutomaticForgetControl>,
    anchor: Option<persist::GcManifestCandidate>,
    history: Option<persist::GcHistoryRetirementCursor>,
    cleanup_done: bool,
    postmark: PagedPostmark,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RetainedGcMetadataUsage {
    pub(crate) e: Option<super::retained_view::RetainedViewUsage>,
    pub(crate) closing_inventory_entries: usize,
    pub(crate) closing_keep_entries: usize,
    /// Inline occupied payload lower bound, excluding tree nodes, page builders,
    /// spare capacity, mappings and other GC/capture/runtime owners.
    pub(crate) closing_inline_bytes_lower_bound: usize,
}

/// No phase here publishes an object-location map or retires its dependencies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PagedPostmark {
    WholeDead,
    /// In-place object homes (Undo/Redo): one quiescent compaction of mixed
    /// chunks after the whole-dead pass, in a single step.
    InPlaceCompact,
    Mixed,
    Control,
    ControlRetire,
    ForgetControl,
    PgcHistory,
    Complete,
}

#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel",
    feature = "transaction-gc-reference"
))]
enum TraceStep {
    #[cfg(feature = "transaction-gc-parallel")]
    Waiting,
    #[cfg(feature = "transaction-gc-retained")]
    PreparedSource,
    Marked,
}

/// One marking step of a persistent collector over the shared paged cycle.
/// Extends `collector::PersistentCollector` here, in the module that owns
/// the cycle machinery (`RuntimePagedGc`, `TraceStep`); the algorithms live in
/// `state/reference.rs`, `state/retained_graph.rs` and
/// `state/parallel_snapshot.rs`. A collector compiled out of the build keeps
/// its impl and reports that it is unavailable.
#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel",
    feature = "transaction-gc-reference"
))]
trait CollectorTrace: collector::PersistentCollector {
    fn advance_trace(
        state: &mut TransactionState,
        cycle: &mut RuntimePagedGc,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep>;

    /// Called by the shared offset relocation step (`OFFSET_RELOCATION`)
    /// before it takes moving admission, for an unfinished cycle. Afterwards
    /// no marker state may read E's current physical backing, which the
    /// relocation copies and then retires. Marks must stay valid: a move
    /// keeps logical identities, versions and the logical E graph. A
    /// collector whose marking only runs inside GC calls has nothing to
    /// release.
    fn quiesce_for_relocation(_cycle: &mut RuntimePagedGc) -> Result<()> {
        Ok(())
    }
}

#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel",
    feature = "transaction-gc-reference"
))]
impl CollectorTrace for collector::Reference {
    fn advance_trace(
        state: &mut TransactionState,
        cycle: &mut RuntimePagedGc,
        _config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep> {
        #[cfg(feature = "transaction-gc-reference")]
        {
            state.advance_reference_trace(cycle, report)
        }
        #[cfg(not(feature = "transaction-gc-reference"))]
        {
            let _ = (state, cycle, report);
            bail!("reference collector is unavailable")
        }
    }
}

#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel",
    feature = "transaction-gc-reference"
))]
impl CollectorTrace for collector::RetainedGraph {
    fn advance_trace(
        state: &mut TransactionState,
        cycle: &mut RuntimePagedGc,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep> {
        #[cfg(feature = "transaction-gc-retained")]
        {
            state.advance_retained_trace(cycle, config, report)
        }
        #[cfg(not(feature = "transaction-gc-retained"))]
        {
            let _ = (state, cycle, config, report);
            bail!("retained graph collector is unavailable")
        }
    }
}

#[cfg(any(
    feature = "transaction-gc-retained",
    feature = "transaction-gc-parallel",
    feature = "transaction-gc-reference"
))]
impl CollectorTrace for collector::ParallelSnapshot {
    fn advance_trace(
        state: &mut TransactionState,
        cycle: &mut RuntimePagedGc,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep> {
        #[cfg(feature = "transaction-gc-parallel")]
        {
            state.advance_parallel_trace(cycle, config, report)
        }
        #[cfg(not(feature = "transaction-gc-parallel"))]
        {
            let _ = (state, cycle, config, report);
            bail!("parallel snapshot collector is unavailable")
        }
    }

    /// The marker's workers keep reading E between GC calls through views of
    /// its physical inventory. Join them and keep the completed mark set:
    /// marks are logical identities, so importing continues on the
    /// replacement backing without re-marking. A worker error fails the
    /// relocation before it writes anything.
    fn quiesce_for_relocation(cycle: &mut RuntimePagedGc) -> Result<()> {
        #[cfg(feature = "transaction-gc-parallel")]
        if let Some(trace) = cycle.parallel_trace.as_mut() {
            trace.join_for_relocation()?;
        }
        #[cfg(not(feature = "transaction-gc-parallel"))]
        let _ = cycle;
        Ok(())
    }
}

fn paged_gc_config(config: TransactionPersistentGcConfig) -> Result<PagedGcConfig> {
    match config.metadata_cache_bytes {
        Some(bytes) => {
            let core_bytes = bytes
                .checked_sub(16 * 1024)
                .context("GC cache cannot reserve runtime root page buffers")?;
            PagedGcConfig::from_cache_bytes(core_bytes, config.metadata_work)
        }
        None => Ok(PagedGcConfig {
            max_dirty_pages: None,
            max_batch_work: config.metadata_work,
        }),
    }
}

fn paged_runtime_context(
    roots: GcPageRef,
    count: u64,
    frontier: GcPageRef,
    view: GcPageRef,
) -> Vec<u8> {
    paged_runtime_context_for_mode(
        roots,
        count,
        frontier,
        view,
        false,
        super::TransactionGcReclamation::Compacting,
        TransactionPersistentCollector::RetainedGraph,
        None,
    )
}

fn paged_runtime_context_for_mode(
    roots: GcPageRef,
    count: u64,
    frontier: GcPageRef,
    view: GcPageRef,
    interleave: bool,
    reclamation: super::TransactionGcReclamation,
    algorithm: TransactionPersistentCollector,
    final_view: Option<GcPageRef>,
) -> Vec<u8> {
    let mut bytes = b"RGC6".to_vec();
    bytes.extend_from_slice(&count.to_le_bytes());
    bytes.extend_from_slice(&roots.encode());
    bytes.extend_from_slice(&frontier.encode());
    bytes.extend_from_slice(&view.encode());
    bytes.push(u8::from(interleave));
    bytes.push(u8::from(final_view.is_some()));
    bytes.push(algorithm.context_marker());
    bytes.push(reclamation.context_code());
    bytes.extend_from_slice(&[0; 4]);
    bytes.extend_from_slice(&final_view.map_or([0; 80], |reference| reference.encode()));
    bytes
}

fn decode_paged_runtime_context(bytes: &[u8]) -> Result<(GcPageRef, u64, GcPageRef)> {
    ensure!(
        bytes.len() == 340
            && bytes.starts_with(b"RGC6")
            && bytes[252] <= 1
            && bytes[253] <= 1
            && TransactionPersistentCollector::from_context_marker(bytes[254]).is_some()
            && super::TransactionGcReclamation::from_context_code(bytes[255]).is_some()
            && bytes[256..260] == [0; 4]
            && (bytes[253] == 1 || bytes[260..340] == [0; 80])
            && (bytes[253] == 0 || bytes[252] == 1),
        "invalid paged runtime context"
    );
    Ok((
        GcPageRef::decode(&bytes[12..92])?,
        u64::from_le_bytes(bytes[4..12].try_into().unwrap()),
        GcPageRef::decode(&bytes[92..172])?,
    ))
}

fn decode_retained_view_ref(bytes: &[u8]) -> Result<GcPageRef> {
    decode_paged_runtime_context(bytes)?;
    GcPageRef::decode(&bytes[172..252])
}

fn decode_final_view_ref(bytes: &[u8]) -> Result<Option<GcPageRef>> {
    decode_paged_runtime_context(bytes)?;
    (bytes[253] == 1)
        .then(|| GcPageRef::decode(&bytes[260..340]))
        .transpose()
}

fn interleaved_runtime_context(bytes: &[u8]) -> Result<bool> {
    decode_paged_runtime_context(bytes)?;
    Ok(bytes[252] == 1)
}

fn runtime_context_reclamation(bytes: &[u8]) -> Result<super::TransactionGcReclamation> {
    decode_paged_runtime_context(bytes)?;
    Ok(super::TransactionGcReclamation::from_context_code(bytes[255])
        .expect("validated reclamation code"))
}

fn runtime_context_collector(bytes: &[u8]) -> Result<TransactionPersistentCollector> {
    decode_paged_runtime_context(bytes)?;
    Ok(TransactionPersistentCollector::from_context_marker(bytes[254])
        .expect("validated collector marker"))
}

/// Recovery-only full traversal of a context blob. Unlike per-step lookups,
/// admission must reject missing deep dependencies even when old roots will
/// not be used to load bodies. Only one context leaf is buffered at a time.
fn visit_recovery_context(
    store: &mut impl durable_gc::page_store::GcPageStore,
    reference: GcPageRef,
    tag: ContextTag,
    mut visit: impl FnMut(u64, &[u8]) -> Result<()>,
) -> Result<u64> {
    let len = gc_blob_len(store, reference)?;
    // blob_len has validated the context header/checksum; bind its tag to the
    // runtime descriptor role as well (Roots and Frontier are not exchangeable).
    ensure!(
        store.read_page(reference)?.get(4) == Some(&(tag as u8)),
        "GC recovery context tag mismatch"
    );
    let mut offset = 0u64;
    while offset < len {
        let (page, at) = read_gc_blob_leaf(store, reference, offset)?;
        let part = page
            .get(at..)
            .context("GC recovery context leaf cursor invalid")?;
        let end = offset
            .checked_add(part.len() as u64)
            .context("GC recovery context offset overflow")?;
        ensure!(
            !part.is_empty() && end <= len,
            "GC recovery context coverage mismatch"
        );
        visit(offset, part)?;
        offset = end;
    }
    Ok(len)
}

#[derive(Debug)]
enum GcCapturePhase {
    DurableRoots,
    Handles,
    Bridges,
    Visit,
    RootsFinish,
    Frontier,
    FrontierFinish,
    View,
    ViewFinish,
    Publish,
}

struct PreparedCaptureCut {
    frontier: BTreeMap<u32, u64>,
    anonymous_frontier: u64,
    retained_view: RetainedGraphView,
    view_bytes: Vec<u8>,
    previous_manifest: Option<GcPageRef>,
}

impl PreparedCaptureCut {
    fn new(
        recovered: &crate::runtime::vm::RecoveredRegion,
        mapped: bool,
        reader: &persist::GcPageReader,
    ) -> Result<Self> {
        ensure!(mapped, "persistent GC requires mapped durable storage");
        recovered.total_application_commits()?;
        let (cut, retained_view) = RetainedGraphView::capture_current(recovered, reader)?;
        let view_bytes = cut.encode()?;
        Ok(Self {
            frontier: recovered.application_frontier.clone(),
            anonymous_frontier: recovered.forgotten_application_commits,
            retained_view,
            view_bytes,
            previous_manifest: recovered.gc_manifest,
        })
    }
}

pub(super) struct RuntimeGcCapture {
    epoch: u64,
    birth_frontier: u64,
    next_sequence: u64,
    next_txid: u32,
    visit: u64,
    phase: GcCapturePhase,
    roots: GcRootBuilder,
    root_cursor: Option<(PersistentRootKey, Option<ObjectId>)>,
    handles: alloc::vec::IntoIter<u32>,
    bridge: Option<u32>,
    candidate: Option<ObjectId>,
    current: Option<(ObjectId, u64)>,
    frontier: BTreeMap<u32, u64>,
    anonymous_frontier: u64,
    frontier_pages: GcRootBuilder,
    roots_ref: Option<GcPageRef>,
    frontier_ref: Option<GcPageRef>,
    retained_view: Option<RetainedGraphView>,
    view_bytes: Vec<u8>,
    view_cursor: usize,
    view_pages: GcRootBuilder,
    view_ref: Option<GcPageRef>,
    interleave: bool,
    reclamation: super::TransactionGcReclamation,
}

impl core::fmt::Debug for RuntimeGcCapture {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RuntimeGcCapture")
            .field("epoch", &self.epoch)
            .field("phase", &self.phase)
            .finish()
    }
}

fn gc_manifest_encode(
    roots: &[u64],
    application_frontier: &BTreeMap<u32, u64>,
    birth_frontier: u64,
    anonymous: u64,
) -> Result<Vec<u8>> {
    ensure!(roots.is_empty(), "GC roots require their addressed context");
    frontier::encode(application_frontier, birth_frontier, anonymous)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PendingTfuncTailEntry {
    Start,
    Owner,
}

/// A Redo commit whose redo chunks wait for the delayed install of its object
/// images (see `defer_redo_retirement`).
#[derive(Debug)]
pub(super) struct DeferredRedoRetirement {
    stream_id: u32,
    group: Arc<super::home_versions::InstallGroup>,
    chunks: BTreeSet<persist::LinearUndoChunkId>,
}

/// Transaction state for one persistent addressing mode.
#[derive(Debug)]
pub(crate) struct TransactionStateG<A: Addressing> {
    pub(super) addressing: core::marker::PhantomData<fn() -> A>,
    /// Per-Store mutator state of the addressing mode.
    pub(super) mutator: std::sync::Mutex<A::Mutator>,
    pub(super) active: Option<TransactionId>,
    /// A tfunc tail target must either start or own the transaction.
    pub(super) pending_tfunc_tail_entry: Option<PendingTfuncTailEntry>,
    pub(super) failed: bool,
    pub(super) failure_code: u32,
    pub(super) fail_next_commit_before_lp_for_test: bool,
    /// Tests: the next single-version commit waits at this gate after its
    /// in-place homes are written or registered and before its commit point.
    #[cfg(test)]
    pub(super) pause_next_commit_before_lp_for_test:
        Option<alloc::sync::Arc<super::region_runtime::TransactionTestGate>>,
    pub(super) persistent_gc_state: Option<PersistentGcState>,
    pub(super) paged_gc: Option<Box<RuntimePagedGc>>,
    pub(super) gc_capture: Option<RuntimeGcCapture>,
    pub(super) recovery_gc_reader: Option<persist::GcPageReader>,
    /// An uncertain post-mark operation must replay durable authority before
    /// any new copy, retirement, or release of mutation admission.
    pub(super) gc_maintenance_replay: bool,
    /// The current persistent-GC call holds a trace admission of the
    /// visibility, not its full barrier: each step checks its need
    /// (`gc_step_admits`, step 7). False outside GC calls.
    pub(super) gc_call_traced: bool,
    /// The visibility stamp of the open cycle's E cut (`gc_step.rs`): a
    /// reclaiming step waits for no snapshot before it. `None` when unknown
    /// (no cycle, or one adopted from storage), which reads as "now".
    pub(super) gc_snapshot_floor: Option<super::visibility::CommitTimestamp>,
    /// Next usable epoch from selected control authority. PGC replacement or
    /// reset must never discard this independently durable allocation floor.
    pub(super) gc_epoch_floor: u64,
    pub(super) durable_gc_recovery_retraced: bool,
    /// Unfinished in-place cycles abandoned by recovery, not yet added to the
    /// region's home store counters (recovery may run on a staged runtime).
    pub(super) gc_progress_lost_on_crash: u64,
    pub(super) persistent_gc_policy: Arc<dyn TransactionPersistentGc>,
    pub(super) persistent_roots: BTreeMap<PersistentRootKey, BTreeSet<ObjectId>>,
    pub(super) persistent_root_versions: BTreeMap<PersistentRootKey, u32>,
    pub(super) unbound_recovered_globals: BTreeSet<PersistentRootKey>,
    pub(crate) recovered_global_bindings: BTreeMap<PersistentRootKey, Option<ObjectId>>,
    pub(crate) checked_module_layouts: BTreeMap<VMSharedTypeIndex, TypeLayoutId>,
    pub(super) next_id: u64,
    pub(super) shared_region_runtime: Option<TransactionRegionRuntime>,
    /// Mode-specific state beyond the mutator (direct commit publication
    /// state in offset addressing).
    pub(super) ext: A::StateExt,
    pub(super) region_store_attachment: Vec<region_runtime::RegionStoreAttachment>,
    pub(super) terminal_commit_active: bool,
    pub(super) active_conflict_aborted: bool,
    pub(super) concurrency: ConcurrencyControlState,
    /// Stable visibility runtime for local transactions owned by this state.
    pub(super) visibility: SelectedVisibility,
    /// Visibility runtime paired with the active workspace snapshot.
    pub(super) selected_visibility: Option<SelectedVisibility>,
    pub(super) visibility_snapshot: Option<SelectedVisibilitySnapshot>,
    pub(super) suspended: BTreeMap<TransactionId, TransactionWorkspace>,
    pub(super) volatile_global_domain: u64,
    pub(super) nonpersistent_globals: BTreeSet<GranuleId>,
    pub(super) staged_globals: BTreeMap<GranuleId, GlobalSnapshot>,
    pub(super) staged_granules: BTreeMap<GranuleId, Vec<u8>>,
    pub(super) staged_memory_sizes: BTreeMap<GranuleId, u64>,
    pub(super) staged_table_sizes: BTreeMap<GranuleId, u64>,
    pub(super) staged_table_elements: BTreeMap<TableElementKey, TableElementSnapshot>,
    pub(super) staged_segment_drops: BTreeSet<GranuleId>,
    pub(super) committed_segment_drops: BTreeSet<GranuleId>,
    pub(super) staged_objects: BTreeMap<ObjectId, StagedObjectRecord>,
    pub(super) pending_persistent_root_versions: BTreeMap<PersistentRootKey, u32>,
    pub(super) promoted_objects: BTreeMap<ObjectId, ObjectId>,
    pub(super) escaped_objects: BTreeSet<ObjectId>,
    pub(super) promoted_gc_refs: BTreeMap<u32, ObjectId>,
    pub(super) durable_leaf_gc_refs: BTreeSet<u32>,
    pub(super) local_object_table: TransactionLocalObjectTable,
    pub(super) allocated_objects: Vec<ObjectId>,
    pub(super) pending_conflict_aborted_allocated_objects: Vec<ObjectId>,
    pub(super) granule_versions: BTreeMap<GranuleId, u64>,
    pub(super) read_granules: BTreeSet<GranuleId>,
    pub(super) write_granules: BTreeSet<GranuleId>,
    pub(super) active_publication: Option<ActivePublication>,
    /// A clean stream lease kept for this Store's next transaction, so its
    /// records continue the same stream and data chunk instead of starting a
    /// fresh 512 KiB chunk per transaction. The next publication rebinds it
    /// (Known, kept as born, or replaced by a fresh name); see
    /// `tests/transaction_gc_tla/worker_stream_lease`. Dropping it releases it.
    pub(super) held_log_segment: Option<DurableLogSegmentLease>,
    /// Wait-die / wound-wait: the priority timestamp of this state's last
    /// transaction that aborted on a concurrency-control conflict. The next
    /// `begin` restarts with it, so a killed transaction ages instead of
    /// starting over as the youngest.
    pub(super) conflict_restart_timestamp: Option<TransactionId>,
    /// While set, a conflict wait is not performed here but recorded in
    /// `deferred_conflict_wait` and reported as `DEFERRED_CONFLICT_WAIT`, so a
    /// caller holding a lock that the holder may need (the benchmark's shared
    /// TMemory mutex) can drop it, wait, and retry the access.
    pub(super) defer_conflict_waits: bool,
    pub(super) deferred_conflict_wait: Option<(TransactionId, u64)>,
    /// Process-local fail-closed state, including failures after active cleanup.
    pub(super) publication_recovery_required: bool,
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(super) direct_moving_publication: Option<control_capture::moving::MovingControlPublication>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(super) direct_moving_retirement: Option<persist::ControlRetirementCursor>,
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(super) direct_bootstrap: Option<control_capture::ControlCaptureCycle>,
    /// Scheduling hint only; every actual move still validates selected authority.
    #[cfg(feature = "transaction-gc-offset-moving")]
    pub(super) direct_bootstrap_checked: bool,
    #[cfg(test)]
    pub(super) single_version_post_lp_fault: u8,
    #[cfg(test)]
    pub(super) publication_runtime_for_test: Option<TransactionRegionRuntime>,
    pub(super) uncommitted_publication_streams: BTreeSet<u32>,
    pub(super) pending_linear_undo_chunks: BTreeMap<u32, BTreeSet<persist::LinearUndoChunkId>>,
    /// Redo after-image chunks of the active commit. Unlike undo chunks they
    /// stay needed past the commit point, until their homes are installed and
    /// flushed (`finish_tmemory_redo_install`).
    pub(super) pending_redo_chunks: BTreeMap<u32, BTreeSet<persist::LinearUndoChunkId>>,
    pub(super) post_commit_linear_undo_chunks: BTreeMap<u32, BTreeSet<persist::LinearUndoChunkId>>,
    /// Log block holding each committed stream's commit point, until its
    /// post-commit cleanup ran (see `retire_committed_image_logs`).
    pub(super) committed_image_log_blocks: BTreeMap<u32, u32>,
    /// Redo: commits whose redo chunks wait for their delayed installs (a GC
    /// pin held an image back). Store level, not part of the active workspace.
    /// See `defer_redo_retirement`.
    pub(super) deferred_redo_retirements: Vec<DeferredRedoRetirement>,
    /// Committed streams whose log block may be retired once a later stream
    /// of this state has committed (the newest stays durable, so reopen never
    /// issues an older stream name again). See `retire_committed_image_logs`.
    pub(super) retirable_image_logs: BTreeMap<u32, u32>,
    pub(super) scratch: Vec<u8>,
    pub(super) pending_memory_store: Option<PendingMemoryStore>,
    pub(super) durable_log: TxDurableLog,
    #[cfg(feature = "transaction-mvcc")]
    pub(super) mvcc_terminal_commit: Option<MvccTerminalCommitState<A>>,
    #[cfg(test)]
    pub(super) benchmark_cleanup_failed: bool,
    #[cfg(all(test, feature = "transaction-mvcc"))]
    pub(super) benchmark_committed_mvcc_versions_after_error: u64,
    #[cfg(all(test, feature = "transaction-mvcc"))]
    pub(super) benchmark_mvcc_terminal_commit: Option<BenchmarkMvccTerminalCommitState>,
}

/// The transaction state of the addressing mode selected for this build.
pub(crate) type TransactionState = TransactionStateG<SelectedAddressing>;

#[derive(Debug, Default)]
pub(super) struct TransactionWorkspace {
    read_backoff: bool,
    visibility: Option<SelectedVisibility>,
    visibility_snapshot: Option<SelectedVisibilitySnapshot>,
    staged_globals: BTreeMap<GranuleId, GlobalSnapshot>,
    staged_granules: BTreeMap<GranuleId, Vec<u8>>,
    staged_memory_sizes: BTreeMap<GranuleId, u64>,
    staged_table_sizes: BTreeMap<GranuleId, u64>,
    staged_table_elements: BTreeMap<TableElementKey, TableElementSnapshot>,
    staged_segment_drops: BTreeSet<GranuleId>,
    staged_objects: BTreeMap<ObjectId, StagedObjectRecord>,
    pending_persistent_root_versions: BTreeMap<PersistentRootKey, u32>,
    promoted_objects: BTreeMap<ObjectId, ObjectId>,
    escaped_objects: BTreeSet<ObjectId>,
    promoted_gc_refs: BTreeMap<u32, ObjectId>,
    durable_leaf_gc_refs: BTreeSet<u32>,
    local_object_table: TransactionLocalObjectTable,
    allocated_objects: Vec<ObjectId>,
    conflict_aborted: bool,
    read_granules: BTreeSet<GranuleId>,
    write_granules: BTreeSet<GranuleId>,
    active_publication: Option<ActivePublication>,
    uncommitted_publication_streams: BTreeSet<u32>,
    pending_linear_undo_chunks: BTreeMap<u32, BTreeSet<persist::LinearUndoChunkId>>,
    pending_redo_chunks: BTreeMap<u32, BTreeSet<persist::LinearUndoChunkId>>,
    scratch: Vec<u8>,
    pending_memory_store: Option<PendingMemoryStore>,
    #[cfg(feature = "transaction-mvcc")]
    mvcc_terminal_commit: Option<SelectedMvccTerminalCommitState>,
    #[cfg(all(test, feature = "transaction-mvcc"))]
    benchmark_mvcc_terminal_commit: Option<BenchmarkMvccTerminalCommitState>,
}

#[derive(Debug)]
pub(super) struct DurableLogSegmentLease {
    runtime: TransactionRegionRuntime,
    segment: Option<region_runtime::DurableLogSegment>,
    release: DurableLogSegmentRelease,
}

/// One immutable publication route, retained with its transaction workspace.
/// Numeric IDs alone never authorize durable publication.
#[derive(Debug)]
pub(super) struct ActivePublication {
    transaction: Option<TransactionId>,
    lease: Option<DurableLogSegmentLease>,
    binding: Arc<persist::BoundPublication>,
    phase: PublicationPhase,
    /// Whether this publication logged an undo or redo image, and whether it
    /// published object, root or size records. An image-only commit block is
    /// retired once a later stream commits (`retire_committed_image_logs`),
    /// so its lease is not kept; any other block stays until persistent GC.
    image_logged: bool,
    records_published: bool,
}

/// Reported by an access run under `with_deferred_conflict_waits` when it
/// must wait. Deliberately not a conflict marker: the transaction continues.
pub(crate) const DEFERRED_CONFLICT_WAIT: &str = "transaction lock wait deferred to the caller";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GranuleAcquireKind {
    Read,
    Write,
    #[cfg(feature = "transaction-mvcc")]
    MvccWrite,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PublicationPhase {
    Prepared,
    EffectsStarted,
    CommitAttempted,
    CommitAcknowledged,
    RecoveryRequired,
}

impl ActivePublication {
    fn stream_id(&self) -> u32 {
        self.binding.stream_id()
    }

    fn mark_uncommitted(&mut self) {
        self.phase = PublicationPhase::EffectsStarted;
        if let Some(lease) = &mut self.lease {
            lease.mark_uncommitted();
        }
    }

    fn mark_commit_lp(&mut self, has_pending_cleanup: bool) {
        self.phase = PublicationPhase::CommitAcknowledged;
        if let Some(lease) = &mut self.lease {
            lease.mark_commit_lp(has_pending_cleanup);
        }
    }

    fn release(self) -> Result<()> {
        if let Some(lease) = self.release_keeping_clean_lease()? {
            lease.release()?;
        }
        Ok(())
    }

    /// End the publication. A clean lease (a commit whose cleanup is done or
    /// was never needed, or no durable effect at all) is returned for the next
    /// transaction,
    /// unless the commit logged only images: its block is retirable, which
    /// needs the next transaction on a newer stream. Any other lease is
    /// released as before.
    fn release_keeping_clean_lease(mut self) -> Result<Option<DurableLogSegmentLease>> {
        if matches!(
            self.phase,
            PublicationPhase::CommitAttempted | PublicationPhase::RecoveryRequired
        ) {
            self.binding.mark_recovery_required()?;
            bail!("durable publication outcome requires recovery");
        }
        let Some(mut lease) = self.lease.take() else {
            return Ok(None);
        };
        // Undo cleanup (retiring this transaction's LinearUndo image chunks)
        // usually finishes synchronously right after the LP. If it has, the
        // commit is clean: its image chunks are retired, so the next append
        // opens a fresh undo chunk instead of sharing one a deferred cleanup
        // could still retire. If cleanup is still pending, release as before.
        if self.phase == PublicationPhase::CommitAcknowledged
            && lease.release == DurableLogSegmentRelease::PendingCleanup
        {
            if let Some(segment) = lease.segment {
                if lease.runtime.take_completed_cleanup(segment)? {
                    lease.release = DurableLogSegmentRelease::Reusable;
                }
            }
        }
        if matches!(
            self.phase,
            PublicationPhase::Prepared | PublicationPhase::CommitAcknowledged
        ) && lease.release == DurableLogSegmentRelease::Reusable
            && !(self.image_logged && !self.records_published)
        {
            return Ok(Some(lease));
        }
        lease.release()?;
        Ok(None)
    }
}

impl Drop for ActivePublication {
    fn drop(&mut self) {
        // Quarantine is coordinator-owned: releasing the last binding/permit
        // must never turn an uncertain final LP into an aborted transaction.
        if matches!(
            self.phase,
            PublicationPhase::CommitAttempted | PublicationPhase::RecoveryRequired
        ) {
            let _ = self.binding.mark_recovery_required();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DurableLogSegmentRelease {
    Reusable,
    PendingCleanup,
    Uncommitted,
}

impl DurableLogSegmentLease {
    fn new(runtime: TransactionRegionRuntime, segment: region_runtime::DurableLogSegment) -> Self {
        Self {
            runtime,
            segment: Some(segment),
            release: DurableLogSegmentRelease::Reusable,
        }
    }

    fn mark_uncommitted(&mut self) {
        self.release = DurableLogSegmentRelease::Uncommitted;
    }

    fn mark_commit_lp(&mut self, has_pending_cleanup: bool) {
        self.release = if has_pending_cleanup {
            DurableLogSegmentRelease::PendingCleanup
        } else {
            DurableLogSegmentRelease::Reusable
        };
    }

    fn release(mut self) -> Result<()> {
        self.release_inner()
    }

    fn release_inner(&mut self) -> Result<()> {
        let Some(segment) = self.segment.take() else {
            return Ok(());
        };
        match self.release {
            DurableLogSegmentRelease::Reusable => {
                self.runtime.release_log_segment_reusable(segment)
            }
            DurableLogSegmentRelease::PendingCleanup => {
                self.runtime.retire_log_segment_pending_cleanup(segment)
            }
            DurableLogSegmentRelease::Uncommitted => self.runtime.retire_log_segment(segment),
        }
    }
}

impl Drop for DurableLogSegmentLease {
    fn drop(&mut self) {
        let _ = self.release_inner();
    }
}

impl<A: Addressing> Default for TransactionStateG<A> {
    fn default() -> Self {
        Self {
            addressing: core::marker::PhantomData,
            mutator: Default::default(),
            active: None,
            pending_tfunc_tail_entry: None,
            failed: false,
            failure_code: 0,
            fail_next_commit_before_lp_for_test: false,
            #[cfg(test)]
            pause_next_commit_before_lp_for_test: None,
            persistent_gc_state: None,
            paged_gc: None,
            gc_capture: None,
            recovery_gc_reader: None,
            gc_maintenance_replay: false,
            gc_call_traced: false,
            gc_snapshot_floor: None,
            gc_epoch_floor: 0,
            durable_gc_recovery_retraced: false,
            gc_progress_lost_on_crash: 0,
            persistent_gc_policy: Arc::new(CurrentStatePersistentGc),
            persistent_roots: BTreeMap::new(),
            persistent_root_versions: BTreeMap::new(),
            unbound_recovered_globals: BTreeSet::new(),
            recovered_global_bindings: BTreeMap::new(),
            checked_module_layouts: BTreeMap::new(),
            next_id: 10_001,
            shared_region_runtime: None,
            ext: Default::default(),
            region_store_attachment: Vec::new(),
            terminal_commit_active: false,
            active_conflict_aborted: false,
            concurrency: ConcurrencyControlState::default(),
            visibility: SelectedVisibility::default(),
            selected_visibility: None,
            visibility_snapshot: None,
            suspended: BTreeMap::new(),
            volatile_global_domain: NEXT_VOLATILE_GLOBAL_DOMAIN.fetch_add(1, Ordering::Relaxed),
            nonpersistent_globals: BTreeSet::new(),
            staged_globals: BTreeMap::new(),
            staged_granules: BTreeMap::new(),
            staged_memory_sizes: BTreeMap::new(),
            staged_table_sizes: BTreeMap::new(),
            staged_table_elements: BTreeMap::new(),
            staged_segment_drops: BTreeSet::new(),
            committed_segment_drops: BTreeSet::new(),
            staged_objects: BTreeMap::new(),
            pending_persistent_root_versions: BTreeMap::new(),
            promoted_objects: BTreeMap::new(),
            escaped_objects: BTreeSet::new(),
            promoted_gc_refs: BTreeMap::new(),
            durable_leaf_gc_refs: BTreeSet::new(),
            local_object_table: TransactionLocalObjectTable::default(),
            allocated_objects: Vec::new(),
            pending_conflict_aborted_allocated_objects: Vec::new(),
            granule_versions: BTreeMap::new(),
            read_granules: BTreeSet::new(),
            write_granules: BTreeSet::new(),
            active_publication: None,
            held_log_segment: None,
            conflict_restart_timestamp: None,
            defer_conflict_waits: false,
            deferred_conflict_wait: None,
            publication_recovery_required: false,
            #[cfg(feature = "transaction-gc-offset-moving")]
            direct_moving_publication: None,
            #[cfg(feature = "transaction-gc-offset-moving")]
            direct_moving_retirement: None,
            #[cfg(feature = "transaction-gc-offset-moving")]
            direct_bootstrap: None,
            #[cfg(feature = "transaction-gc-offset-moving")]
            direct_bootstrap_checked: false,
            #[cfg(test)]
            single_version_post_lp_fault: 0,
            #[cfg(test)]
            publication_runtime_for_test: None,
            uncommitted_publication_streams: BTreeSet::new(),
            pending_linear_undo_chunks: BTreeMap::new(),
            pending_redo_chunks: BTreeMap::new(),
            post_commit_linear_undo_chunks: BTreeMap::new(),
            committed_image_log_blocks: BTreeMap::new(),
            deferred_redo_retirements: Vec::new(),
            retirable_image_logs: BTreeMap::new(),
            scratch: Vec::new(),
            pending_memory_store: None,
            durable_log: TxDurableLog::default(),
            #[cfg(feature = "transaction-mvcc")]
            mvcc_terminal_commit: None,
            #[cfg(test)]
            benchmark_cleanup_failed: false,
            #[cfg(all(test, feature = "transaction-mvcc"))]
            benchmark_committed_mvcc_versions_after_error: 0,
            #[cfg(all(test, feature = "transaction-mvcc"))]
            benchmark_mvcc_terminal_commit: None,
        }
    }
}

#[cfg(feature = "transaction-mvcc")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MvccTerminalDecision {
    Abortable,
    Rollback,
    ForceCommit,
}

/// The terminal commit state of the addressing mode selected for this build.
#[cfg(feature = "transaction-mvcc")]
pub(crate) type SelectedMvccTerminalCommitState = MvccTerminalCommitState<SelectedAddressing>;

#[cfg(feature = "transaction-mvcc")]
#[derive(Debug)]
pub(crate) struct MvccTerminalCommitState<A: Addressing> {
    pub(crate) prepared_commit: A::PreparedCommit,
    // Retain authority across uncertain LP/errors until all root fixups finish.
    pub(crate) commit_admission: Option<A::CommitAdmission>,
    pub(crate) instance: InstanceId,
    pub(crate) stream_id: u32,
    pub(crate) txid: u32,
    pub(crate) commit: Arc<mvcc::CommitRecord>,
    pub(crate) pending: Option<mvcc::PendingCommitRegistration>,
    pub(crate) certification: Option<concurrency::MvccCertificationPermit>,
    pub(crate) user_region_permit: Option<region_runtime::UserTransactionRegionPermit>,
    pub(crate) prepared: PreparedDomainValues,
    pub(crate) installed: InstalledDomainKeys,
    /// Granules whose logging-scheme image is durable in the log: an undo
    /// before-image (Zero, Undo) or a redo after-image (Redo).
    pub(crate) image_logged: BTreeSet<GranuleId>,
    pub(crate) durable_publications: Vec<persist::PendingPublication>,
    pub(crate) durable_publication_markers: Vec<PendingCommitLogEntry>,
    pub(crate) durable_publications_installed: BTreeSet<usize>,
    pub(crate) root_delta: PersistentRootDelta,
    pub(crate) persistent_gc_delta: PersistentGcCommitDelta,
    pub(crate) volatile_objects: Vec<(ObjectId, ObjectPayload)>,
    /// The objects this commit registers in the home version store (written
    /// in place, or published out of place over a store chain).
    pub(crate) homes: MvccTerminalHomes,
    pub(crate) final_marker: Option<PendingCommitLogEntry>,
    pub(crate) lp_published: bool,
    pub(crate) decision: MvccTerminalDecision,
    pub(crate) root_applied: bool,
    pub(crate) version_bumps_applied: bool,
    pub(crate) completion_error: Option<String>,
    #[cfg(test)]
    pub(crate) inside_install_hook_ran: bool,
    #[cfg(test)]
    pub(crate) before_publish_hook_ran: bool,
    #[cfg(test)]
    pub(crate) after_publish_hook_ran: bool,
}

#[cfg(all(test, feature = "transaction-mvcc"))]
#[derive(Debug)]
pub(super) struct BenchmarkMvccTerminalCommitState {
    visibility: Arc<mvcc::MvccRuntime>,
    commit: Arc<mvcc::CommitRecord>,
    pending: Option<mvcc::PendingCommitRegistration>,
    certification: Option<concurrency::MvccCertificationPermit>,
    user_region_permit: Option<region_runtime::UserTransactionRegionPermit>,
    prepared: PreparedDomainValues,
    /// Granules whose home holds the prepared value. Written before the
    /// commit point unless `homes_after_commit`; a rollback restores exactly
    /// these.
    installed: BTreeSet<GranuleId>,
    /// Granules whose logging-scheme image is durable in the log: an undo
    /// before-image (Zero, Undo) or a redo after-image (Redo).
    image_logged: BTreeSet<GranuleId>,
    /// The homes are written after the commit point
    /// (`LoggingScheme::HOMES_AFTER_COMMIT` on a logged memory). Fixed by the
    /// first pre-commit step, so a retry resumes the same sequence.
    homes_after_commit: bool,
    /// `homes_after_commit`: every home is installed and the commit's image
    /// chunks were handed to retirement (`finish_tmemory_redo_install`).
    images_retired: bool,
    stream_id: u32,
    txid: u32,
    final_marker: Option<PendingCommitLogEntry>,
    lp_published: bool,
    version_bumps_applied: bool,
    wrote: bool,
    decision: MvccTerminalDecision,
    completion_error: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct TransactionLocalObjectSlot {
    pub(super) kind: ObjectKind,
    pub(super) type_layout_id: u32,
    pub(super) runtime_type_index: Option<VMSharedTypeIndex>,
    pub(super) payload: ObjectPayload,
}

#[derive(Clone, Debug)]
pub(crate) struct TransactionLocalObjectTable {
    slots: BTreeMap<ObjectId, TransactionLocalObjectSlot>,
    transaction_ref_handles_to_objects: BTreeMap<u32, ObjectId>,
    objects_to_transaction_ref_handles: BTreeMap<ObjectId, u32>,
    read_permissions: BTreeSet<ObjectId>,
    write_permissions: BTreeSet<ObjectId>,
    next_object_index: u64,
}

impl Default for TransactionLocalObjectTable {
    fn default() -> Self {
        Self {
            slots: BTreeMap::new(),
            transaction_ref_handles_to_objects: BTreeMap::new(),
            objects_to_transaction_ref_handles: BTreeMap::new(),
            read_permissions: BTreeSet::new(),
            write_permissions: BTreeSet::new(),
            next_object_index: TRANSACTION_LOCAL_OBJECT_ID_BASE,
        }
    }
}

impl VisibilityReadContext {
    pub(crate) fn read_memory(
        &self,
        granule: GranuleId,
        current: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        self.visibility.read_memory(self.snapshot, granule, current)
    }

    pub(crate) fn read_memory_size(
        &self,
        granule: GranuleId,
        current: impl FnOnce() -> Result<u64>,
    ) -> Result<u64> {
        self.visibility
            .read_memory_size(self.snapshot, granule, current)
    }

    pub(crate) fn read_global(
        &self,
        granule: GranuleId,
        current: impl FnOnce() -> Result<GlobalSnapshot>,
    ) -> Result<GlobalSnapshot> {
        self.visibility.read_global(self.snapshot, granule, current)
    }

    pub(crate) fn read_table(
        &self,
        granule: GranuleId,
        current: impl FnOnce() -> Result<TableGranuleSnapshot>,
    ) -> Result<TableGranuleSnapshot> {
        self.visibility.read_table(self.snapshot, granule, current)
    }

    pub(crate) fn read_table_size(
        &self,
        granule: GranuleId,
        current: impl FnOnce() -> Result<u64>,
    ) -> Result<u64> {
        self.visibility
            .read_table_size(self.snapshot, granule, current)
    }

    pub(crate) fn read_object(
        &self,
        object_id: ObjectId,
        current: impl FnOnce() -> Result<Option<ObjectPayload>>,
    ) -> Result<Option<ObjectPayload>> {
        self.visibility
            .read_object(self.snapshot, object_id, current)
    }

    fn read_object_request(
        &self,
        object_id: ObjectId,
        request: ObjectRead,
        current: impl FnOnce() -> Result<Option<ObjectReadResult>>,
    ) -> Result<Option<ObjectReadResult>> {
        self.visibility
            .read_object_request(self.snapshot, object_id, request, current)
    }
}

impl TransactionLocalObjectTable {
    fn is_local_object_id(object_id: ObjectId) -> bool {
        object_id.object_index >= TRANSACTION_LOCAL_OBJECT_ID_BASE
    }

    fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    fn len(&self) -> usize {
        self.slots.len()
    }

    fn allocate_payload(
        &mut self,
        payload: ObjectPayload,
        runtime_type_index: Option<VMSharedTypeIndex>,
    ) -> Result<ObjectId> {
        let object_id = ObjectId {
            object_index: self.next_object_index,
        };
        self.next_object_index = self
            .next_object_index
            .checked_add(1)
            .context("transaction-local object id overflow")?;
        ensure!(
            Self::is_local_object_id(object_id),
            "transaction-local object id namespace overflow"
        );
        let kind = payload.kind();
        let type_layout_id = default_type_layout_id_for_kind(kind).get();
        let previous = self.slots.insert(
            object_id,
            TransactionLocalObjectSlot {
                kind,
                type_layout_id,
                runtime_type_index,
                payload,
            },
        );
        ensure!(
            previous.is_none(),
            "transaction-local object id was allocated twice"
        );
        Ok(object_id)
    }

    fn allocate_struct(
        &mut self,
        fields: Vec<ObjectValue>,
        runtime_type_index: Option<VMSharedTypeIndex>,
    ) -> Result<ObjectId> {
        self.allocate_payload(ObjectPayload::Struct(fields), runtime_type_index)
    }

    fn allocate_array(
        &mut self,
        elements: Vec<ObjectValue>,
        runtime_type_index: Option<VMSharedTypeIndex>,
    ) -> Result<ObjectId> {
        self.allocate_payload(ObjectPayload::Array(elements), runtime_type_index)
    }

    pub(super) fn slot(&self, object_id: ObjectId) -> Option<&TransactionLocalObjectSlot> {
        self.slots.get(&object_id)
    }

    pub(super) fn contains(&self, object_id: ObjectId) -> bool {
        self.slots.contains_key(&object_id)
    }

    fn kind(&self, object_id: ObjectId) -> Result<ObjectKind> {
        self.slot(object_id).map(|slot| slot.kind).with_context(|| {
            format!("transaction-local object table slot is not live: {object_id:?}")
        })
    }

    fn payload(&self, object_id: ObjectId) -> Result<ObjectPayload> {
        self.slot(object_id)
            .map(|slot| slot.payload.clone())
            .with_context(|| {
                format!("transaction-local object table slot is not live: {object_id:?}")
            })
    }

    fn runtime_type_index(&self, object_id: ObjectId) -> Result<Option<VMSharedTypeIndex>> {
        self.slot(object_id)
            .map(|slot| slot.runtime_type_index)
            .with_context(|| {
                format!("transaction-local object table slot is not live: {object_id:?}")
            })
    }

    fn known_transaction_ref_handle_for_object_id(
        &self,
        object_id: ObjectId,
    ) -> Result<Option<u32>> {
        self.kind(object_id)?;
        Ok(self
            .objects_to_transaction_ref_handles
            .get(&object_id)
            .copied())
    }

    fn associate_transaction_ref_handle_for_object_id(
        &mut self,
        handle: u32,
        object_id: ObjectId,
    ) -> Result<()> {
        let handle = TransactionObjectRefRaw::from_handle(handle)?.as_raw();
        self.kind(object_id)?;
        if let Some(existing) = self
            .transaction_ref_handles_to_objects
            .get(&handle)
            .copied()
        {
            ensure!(
                existing == object_id,
                "transaction object ref handle is already associated"
            );
        }
        if let Some(existing) = self
            .objects_to_transaction_ref_handles
            .get(&object_id)
            .copied()
        {
            ensure!(
                existing == handle,
                "transaction object id is already associated with another ref handle"
            );
        }
        self.transaction_ref_handles_to_objects
            .insert(handle, object_id);
        self.objects_to_transaction_ref_handles
            .insert(object_id, handle);
        Ok(())
    }

    fn known_object_id_for_transaction_ref_handle(&self, handle: u32) -> Option<ObjectId> {
        let handle = TransactionObjectRefRaw::from_raw(handle).decode()?;
        let object_id = self
            .transaction_ref_handles_to_objects
            .get(&handle)
            .copied()?;
        self.contains(object_id).then_some(object_id)
    }

    fn record_read_permission(&mut self, object_id: ObjectId) -> Result<bool> {
        self.kind(object_id)?;
        if self.write_permissions.contains(&object_id) {
            return Ok(false);
        }
        Ok(self.read_permissions.insert(object_id))
    }

    fn record_write_permission(&mut self, object_id: ObjectId) -> Result<bool> {
        self.kind(object_id)?;
        self.read_permissions.remove(&object_id);
        Ok(self.write_permissions.insert(object_id))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StagedObjectRecord {
    payload: ObjectPayload,
}

impl StagedObjectRecord {
    pub(crate) fn new(payload: ObjectPayload) -> Self {
        Self { payload }
    }

    pub(crate) fn payload(&self) -> &ObjectPayload {
        &self.payload
    }

    pub(crate) fn into_payload(self) -> ObjectPayload {
        self.payload
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum StagedRecord {
    Global {
        owner_instance: Option<InstanceId>,
        global_index: u32,
        value: GlobalSnapshot,
    },
    MemoryGranule {
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        granule_index: u64,
        bytes: Vec<u8>,
    },
    MemorySize {
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        new_pages: u64,
    },
    TableSize {
        owner_instance: Option<InstanceId>,
        table_index: u32,
        new_elements: u64,
    },
    TableElement {
        owner_instance: Option<InstanceId>,
        table_index: u32,
        element_index: u64,
        value: TableElementSnapshot,
    },
}

/// Store-qualified locator into the existing owned native extern root registry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NativeExternRoot {
    pub(crate) owner: crate::store::StoreId,
    pub(crate) bridge: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GlobalSnapshot {
    RootedExtern {
        wrapper: NativeExternRoot,
        inner: Option<TransactionRefBits>,
    },
    #[cfg(feature = "transaction-mvcc")]
    ExternalizedObjectRoot {
        wrapper: NativeExternRoot,
        inner: ObjectId,
    },
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    V128([u8; 16]),
    GcRef(u32),
    TxnRef(TransactionRefBits),
    /// Stable explicit durable binding for a moving native extern in MVCC history.
    #[cfg(feature = "transaction-mvcc")]
    NativeExternRef(super::DurableExternIdentity),
    #[cfg(feature = "transaction-mvcc")]
    SelectedExternRef(super::DurableExternIdentity),
    /// An MVCC object identity, independent of its current live address.
    #[cfg(feature = "transaction-mvcc")]
    PersistentObjectRef(ObjectId),
    /// The native wrapper and semantic identity of its transactional referent.
    #[cfg(feature = "transaction-mvcc")]
    ExternalizedObjectRef {
        wrapper: u32,
        inner: ObjectId,
    },
    /// A GC-managed exact `textern` wrapper and the native transactional
    /// identity it externalizes. The wrapper is stored in the live global;
    /// the inner identity supplies durable object-root reachability.
    ExternalizedRef {
        wrapper: u32,
        inner: TransactionRefBits,
    },
    FuncRef(usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TableElementSnapshot {
    RootedExtern {
        wrapper: NativeExternRoot,
        inner: Option<TransactionRefBits>,
    },
    #[cfg(feature = "transaction-mvcc")]
    ExternalizedObjectRoot {
        wrapper: NativeExternRoot,
        inner: ObjectId,
    },
    /// Raw `VMFuncRef` pointer address, with `0` representing null.
    FuncRef(usize),
    /// Raw nullable `VMGcRef` word used at live table helper boundaries.
    /// Durable roots use `ObjectId`; final live `tref` lowering must remove
    /// this bridge.
    GcRef(u32),
    TxnRef(TransactionRefBits),
    /// Materialized to a native 32-bit slot only at the physical boundary.
    #[cfg(feature = "transaction-mvcc")]
    NativeExternRef(super::DurableExternIdentity),
    #[cfg(feature = "transaction-mvcc")]
    SelectedExternRef(super::DurableExternIdentity),
    /// Stable object identity in MVCC histories and prepared terminal values.
    #[cfg(feature = "transaction-mvcc")]
    PersistentObjectRef(ObjectId),
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum PersistentRootKey {
    Global {
        instance: Option<u32>,
        global_index: u32,
    },
    TableElement(TableElementKey),
    Recovered,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PersistentRootDelta {
    pub(super) roots: BTreeMap<PersistentRootKey, BTreeSet<ObjectId>>,
}

impl PersistentRootDelta {
    pub(super) fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }
}

impl TransactionState {
    pub(crate) fn begin(&mut self) -> Result<TransactionId> {
        self.prepare_to_begin_transaction()?;
        let visibility = self.visibility.clone();
        let snapshot = visibility.begin_snapshot()?;
        let id = match self.allocate_local_transaction_id() {
            Ok(id) => id,
            Err(error) => {
                return Self::finish_snapshot_after_error(&visibility, snapshot, error);
            }
        };
        if concurrency::SELECTED_POLICY_WAITS {
            let timestamp = self.conflict_restart_timestamp.take().unwrap_or(id);
            self.concurrency.timestamps().register(id, timestamp);
        }
        self.selected_visibility = Some(visibility);
        self.visibility_snapshot = Some(snapshot);
        self.activate_transaction(id);
        Ok(id)
    }

    pub(crate) fn begin_with_region_runtime(
        &mut self,
        region: &TransactionRegionRuntime,
    ) -> Result<TransactionId> {
        self.prepare_to_begin_transaction()?;
        self.set_shared_region_runtime(Some(region.clone()));
        let visibility = region.visibility();
        let snapshot = visibility.begin_snapshot()?;
        let id = match region.allocate_transaction_id() {
            Ok(id) => id,
            Err(error) => {
                return Self::finish_snapshot_after_error(&visibility, snapshot, error);
            }
        };
        if concurrency::SELECTED_POLICY_WAITS {
            let timestamp = self.conflict_restart_timestamp.take().unwrap_or(id);
            region.register_transaction_timestamp(id, timestamp);
        }
        self.selected_visibility = Some(visibility);
        self.visibility_snapshot = Some(snapshot);
        self.activate_transaction(id);
        Ok(id)
    }

    fn finish_snapshot_after_error<T>(
        visibility: &SelectedVisibility,
        snapshot: SelectedVisibilitySnapshot,
        error: crate::Error,
    ) -> Result<T> {
        Self::combine_results(
            Err(error),
            visibility.finish_snapshot(snapshot),
            "failed to finish transaction visibility snapshot",
        )
    }

    fn combine_results<T>(
        primary: Result<T>,
        cleanup: Result<()>,
        cleanup_context: &str,
    ) -> Result<T> {
        combine_operation_and_cleanup_results(primary, cleanup, cleanup_context)
    }

    fn prepare_to_begin_transaction(&mut self) -> Result<()> {
        self.ensure_publication_outcome_known()?;
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.ensure_durable_gc_mutation_allowed()?;
        }
        self.retry_post_commit_linear_undo_retirement();
        ensure!(
            !self.failed,
            "cannot begin transaction while structured ttry failure is pending"
        );
        ensure!(
            self.active.is_none(),
            "transaction is already active in this store"
        );
        Ok(())
    }

    fn allocate_local_transaction_id(&mut self) -> Result<TransactionId> {
        let id = TransactionId::from_raw(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .context("transaction id overflow")?;
        Ok(id)
    }

    fn activate_transaction(&mut self, id: TransactionId) {
        self.reset_mutator_workspace();
        self.active = Some(id);
        self.pending_tfunc_tail_entry = None;
        replace_current_thread_transaction(Some(id));
    }

    pub(crate) fn enter_transaction(
        &mut self,
        transaction: TransactionId,
    ) -> Result<Option<TransactionId>> {
        self.ensure_publication_outcome_known()?;
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.ensure_durable_gc_mutation_allowed()?;
        }
        self.retry_post_commit_linear_undo_retirement();
        ensure!(
            !self.failed,
            "cannot enter transaction while structured ttry failure is pending"
        );
        ensure!(
            self.active != Some(transaction),
            "transaction id is already current"
        );
        let previous = self.suspend_active_workspace()?;
        let workspace = match self.suspended.remove(&transaction) {
            Some(workspace) => workspace,
            None => {
                if concurrency::SELECTED_POLICY_WAITS {
                    // A new attempt entered by id: register it so a waiter
                    // can tell it runs on this thread.
                    if let Some(runtime) = &self.shared_region_runtime {
                        runtime.register_transaction_timestamp(transaction, transaction);
                    } else {
                        self.concurrency
                            .timestamps()
                            .register(transaction, transaction);
                    }
                }
                let visibility = self.visibility_for_new_workspace();
                let snapshot = match visibility.begin_snapshot() {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        self.restore_after_failed_enter(previous)?;
                        return Err(error);
                    }
                };
                TransactionWorkspace {
                    visibility: Some(visibility),
                    visibility_snapshot: Some(snapshot),
                    ..TransactionWorkspace::default()
                }
            }
        };
        self.install_workspace(workspace);
        self.active = Some(transaction);
        replace_current_thread_transaction(Some(transaction));
        Ok(previous)
    }

    fn restore_after_failed_enter(&mut self, previous: Option<TransactionId>) -> Result<()> {
        match previous {
            Some(transaction) => {
                let workspace = self
                    .suspended
                    .remove(&transaction)
                    .expect("just-suspended transaction workspace must remain installed");
                self.install_workspace(workspace);
                self.active = Some(transaction);
            }
            None => {
                self.install_workspace(TransactionWorkspace::default());
                self.active = None;
            }
        }
        replace_current_thread_transaction(previous);
        Ok(())
    }

    pub(crate) fn restore_transaction(&mut self, previous: Option<TransactionId>) -> Result<()> {
        self.ensure_publication_outcome_known()?;
        self.retry_post_commit_linear_undo_retirement();
        self.suspend_active_workspace()?;
        match previous {
            Some(transaction) => {
                let workspace = self
                    .suspended
                    .remove(&transaction)
                    .with_context(|| format!("transaction is not suspended: {transaction:?}"))?;
                self.install_workspace(workspace);
                self.active = Some(transaction);
            }
            None => {
                self.install_workspace(TransactionWorkspace::default());
                self.active = None;
            }
        }
        replace_current_thread_transaction(previous);
        Ok(())
    }

    pub(crate) fn transaction_is_open(&self, transaction: TransactionId) -> bool {
        self.active == Some(transaction) || self.suspended.contains_key(&transaction)
    }

    pub(crate) fn abort_transaction(&mut self, transaction: TransactionId) -> Result<bool> {
        self.ensure_no_pending_conflict_aborted_allocated_objects()?;
        if self.active == Some(transaction) {
            self.abort()?;
            return Ok(true);
        }
        ensure!(
            !self
                .suspended
                .get(&transaction)
                .and_then(|workspace| workspace.active_publication.as_ref())
                .is_some_and(|publication| matches!(
                    publication.phase,
                    PublicationPhase::CommitAttempted | PublicationPhase::RecoveryRequired
                )),
            "suspended durable publication outcome requires recovery"
        );
        self.retry_post_commit_linear_undo_retirement();
        if let Some(workspace) = self.suspended.get(&transaction) {
            ensure!(
                workspace.allocated_objects.is_empty(),
                "generic transaction abort requires object-aware cleanup for allocated objects"
            );
        }
        if let Some(workspace) = self.suspended.remove(&transaction) {
            let mut workspace = workspace;
            let mut result = self.bump_versioned_granules(workspace.write_granules.iter().copied());
            result = Self::combine_results(
                result,
                self.release_transaction_authority(transaction),
                "failed to release suspended transaction authority",
            );
            result = Self::combine_results(
                result,
                self.release_log_segment_after_last_suspended_abort(&mut workspace),
                "failed to release transaction log segment after suspended abort",
            );
            return Self::finish_workspace_snapshot(&mut workspace, result).map(|()| true);
        }
        Ok(false)
    }

    pub(crate) fn abort_transaction_allocated_objects(
        &mut self,
        object_table: &mut ObjectTable,
        transaction: TransactionId,
    ) -> Result<bool> {
        if self.active == Some(transaction) {
            return self.abort_allocated_objects(object_table).map(|()| true);
        }
        ensure!(
            !self
                .suspended
                .get(&transaction)
                .and_then(|workspace| workspace.active_publication.as_ref())
                .is_some_and(|publication| matches!(
                    publication.phase,
                    PublicationPhase::CommitAttempted | PublicationPhase::RecoveryRequired
                )),
            "suspended durable publication outcome requires recovery"
        );
        self.retry_post_commit_linear_undo_retirement();
        let mut result = self
            .drain_conflict_aborted_allocated_objects(object_table)
            .map(|_| ());
        let Some(mut workspace) = self.suspended.remove(&transaction) else {
            return result.map(|()| false);
        };
        let allocated = workspace
            .allocated_objects
            .iter()
            .rev()
            .copied()
            .collect::<Vec<_>>();
        for (index, object_id) in allocated.iter().copied().enumerate() {
            if let Err(error) = object_table.free(object_id) {
                self.pending_conflict_aborted_allocated_objects
                    .extend(allocated[index..].iter().copied());
                result = Self::combine_results(
                    result,
                    Err(error),
                    "failed to free a suspended transaction object",
                );
                break;
            }
        }
        result = Self::combine_results(
            result,
            self.bump_versioned_granules(workspace.write_granules.iter().copied()),
            "failed to bump suspended transaction granule versions",
        );
        result = Self::combine_results(
            result,
            self.release_transaction_authority(transaction),
            "failed to release suspended transaction authority",
        );
        result = Self::combine_results(
            result,
            self.release_log_segment_after_last_suspended_abort(&mut workspace),
            "failed to release transaction log segment after suspended abort",
        );
        Self::finish_workspace_snapshot(&mut workspace, result).map(|()| true)
    }

    fn release_log_segment_after_last_suspended_abort(
        &self,
        workspace: &mut TransactionWorkspace,
    ) -> Result<()> {
        if !workspace.uncommitted_publication_streams.is_empty() {
            self.block_image_log_retirement();
        }
        let Some(lease) = workspace.active_publication.take() else {
            return Ok(());
        };
        lease.release()
    }

    pub(crate) fn active_visibility_read_context(&self) -> Result<VisibilityReadContext> {
        self.ensure_active()?;
        let snapshot = self
            .visibility_snapshot
            .as_ref()
            .context("active transaction is missing a visibility snapshot")?;
        let visibility = self
            .selected_visibility
            .as_ref()
            .context("active transaction is missing its selected visibility runtime")?;
        Ok(VisibilityReadContext {
            visibility: visibility.clone(),
            snapshot: SelectedVisibility::snapshot_timestamp(snapshot),
        })
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn active_mvcc_commit_context(
        &self,
    ) -> Result<(
        Arc<mvcc::MvccRuntime>,
        CommitTimestamp,
        TransactionId,
        BTreeSet<GranuleId>,
        BTreeSet<GranuleId>,
    )> {
        let transaction = self.active_transaction_required()?;
        let context = self.active_visibility_read_context()?;
        Ok((
            context.visibility.runtime().clone(),
            context.snapshot,
            transaction,
            self.read_granules.clone(),
            self.write_granules.clone(),
        ))
    }

    /// The certification permit of a single-version commit, or `None` when
    /// this build's commits do not take one (`SINGLE_VERSION_CERTIFICATION`).
    /// Held from version revalidation through publish.
    pub(crate) fn acquire_single_version_certification(
        &self,
    ) -> Result<Option<concurrency::OptimisticCertificationPermit>> {
        if !concurrency::SINGLE_VERSION_CERTIFICATION {
            return Ok(None);
        }
        self.acquire_active_optimistic_certification().map(Some)
    }

    pub(crate) fn acquire_active_optimistic_certification(
        &self,
    ) -> Result<concurrency::OptimisticCertificationPermit> {
        let transaction = self.active_transaction_required()?;
        let reads = self.read_granules.clone();
        let writes = self.write_granules.clone();
        if let Some(region) = &self.shared_region_runtime {
            return region.acquire_optimistic_certification(transaction, &reads, &writes);
        }
        self.concurrency
            .acquire_optimistic_certification(transaction, &reads, &writes)
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn acquire_active_mvcc_certification(
        &self,
        runtime: &Arc<mvcc::MvccRuntime>,
        snapshot: CommitTimestamp,
        transaction: TransactionId,
        reads: &BTreeSet<GranuleId>,
        writes: &BTreeSet<GranuleId>,
    ) -> Result<concurrency::MvccCertificationPermit> {
        if let Some(region) = &self.shared_region_runtime {
            return region.acquire_mvcc_certification(
                transaction,
                reads,
                writes,
                snapshot,
                runtime,
            );
        }
        let permit = self
            .concurrency
            .acquire_mvcc_certification(transaction, reads, writes)?;
        for granule in reads.union(writes).copied() {
            ensure!(
                runtime.latest_committed_timestamp(granule)? <= snapshot,
                "transaction MVCC certification conflict on {granule:?}"
            );
        }
        Ok(permit)
    }

    fn visibility_for_new_workspace(&self) -> SelectedVisibility {
        self.shared_region_runtime
            .as_ref()
            .map(TransactionRegionRuntime::visibility)
            .unwrap_or_else(|| self.visibility.clone())
    }

    fn finish_workspace_snapshot(
        workspace: &mut TransactionWorkspace,
        result: Result<()>,
    ) -> Result<()> {
        let visibility = workspace.visibility.take();
        let snapshot = workspace.visibility_snapshot.take();
        let finish = match (visibility, snapshot) {
            (Some(visibility), Some(snapshot)) => visibility.finish_snapshot(snapshot),
            (None, None) => Ok(()),
            (Some(_), None) => Err(crate::format_err!(
                "transaction workspace visibility runtime is missing its snapshot"
            )),
            (None, Some(_)) => Err(crate::format_err!(
                "transaction workspace snapshot is missing its visibility runtime"
            )),
        };
        Self::combine_results(
            result,
            finish,
            "failed to finish transaction visibility snapshot",
        )
    }

    pub(crate) fn active_transaction(&self) -> Option<TransactionId> {
        self.active
    }

    pub(crate) fn transfer_active_tfunc_ownership(&mut self) -> Result<()> {
        self.ensure_active()?;
        ensure!(
            self.pending_tfunc_tail_entry.is_none(),
            "transactional tail-call ownership handoff is already pending"
        );
        self.pending_tfunc_tail_entry = Some(PendingTfuncTailEntry::Owner);
        Ok(())
    }

    pub(crate) fn request_tfunc_tail_start(&mut self) -> Result<()> {
        ensure!(
            self.pending_tfunc_tail_entry.is_none(),
            "transactional tail-call transition is already pending"
        );
        if self.active.is_none() {
            self.pending_tfunc_tail_entry = Some(PendingTfuncTailEntry::Start);
        }
        Ok(())
    }

    pub(crate) fn take_active_tfunc_ownership(&mut self) -> bool {
        if self.active.is_some()
            && self.pending_tfunc_tail_entry == Some(PendingTfuncTailEntry::Owner)
        {
            self.pending_tfunc_tail_entry = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn claim_tfunc_tail_for_host(
        &mut self,
        region: &TransactionRegionRuntime,
    ) -> Result<bool> {
        match self.pending_tfunc_tail_entry.take() {
            Some(PendingTfuncTailEntry::Owner) => {
                self.ensure_active()?;
                Ok(true)
            }
            Some(PendingTfuncTailEntry::Start) => {
                self.begin_with_region_runtime(region)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub(crate) fn fail_next_commit_before_lp_for_test(&mut self) {
        self.fail_next_commit_before_lp_for_test = true;
    }

    pub(crate) fn take_fail_next_commit_before_lp_for_test(&mut self) -> bool {
        mem::take(&mut self.fail_next_commit_before_lp_for_test)
    }

    #[cfg(test)]
    pub(crate) fn pause_next_commit_before_lp_for_test(
        &mut self,
        gate: alloc::sync::Arc<super::region_runtime::TransactionTestGate>,
    ) {
        self.pause_next_commit_before_lp_for_test = Some(gate);
    }

    #[cfg(test)]
    pub(crate) fn take_pause_next_commit_before_lp_for_test(
        &mut self,
    ) -> Option<alloc::sync::Arc<super::region_runtime::TransactionTestGate>> {
        self.pause_next_commit_before_lp_for_test.take()
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn install_mvcc_terminal_commit(
        &mut self,
        terminal: SelectedMvccTerminalCommitState,
    ) -> Result<()> {
        // Retaining an uncertain terminal is bookkeeping, not permission to
        // mutate. `ensure_active` intentionally blocks such mutations, so check
        // ownership directly while preserving every permit and pending record.
        let thread_transaction = current_thread_transaction();
        // Quarantine clears TLS. Only this bound publication's explicit recovery
        // phase proves ownership then; a runtime-wide recovery flag does not.
        let quarantined_owner = SelectedAddressing::quarantined_owner(
            self,
            thread_transaction,
            terminal.stream_id,
            terminal.txid,
        );
        ensure!(
            self.active.is_some() && (thread_transaction == self.active || quarantined_owner),
            "terminal commit state requires its active transaction"
        );
        ensure!(
            self.mvcc_terminal_commit.is_none(),
            "MVCC terminal commit state is already installed"
        );
        self.mvcc_terminal_commit = Some(terminal);
        Ok(())
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn take_mvcc_terminal_commit(&mut self) -> Option<SelectedMvccTerminalCommitState> {
        self.mvcc_terminal_commit.take()
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn has_mvcc_terminal_commit(&self) -> bool {
        self.mvcc_terminal_commit.is_some()
    }

    pub(crate) fn active_transaction_required_raw(&self) -> Result<u64> {
        Ok(self.active_transaction_required()?.as_raw())
    }

    /// Prepare once, before layout/data/undo writes, and keep the binding until
    /// terminal completion or a completed abort. Repeated calls never rebind a
    /// dirty lease or reselect a thread-local destination.
    pub(crate) fn prepare_active_publication(&mut self) -> Result<()> {
        let transaction = self.active_transaction_required()?;
        if let Some(publication) = &self.active_publication {
            ensure!(
                publication.transaction == Some(transaction),
                "publication belongs to a different transaction"
            );
            ensure!(
                !matches!(
                    publication.phase,
                    PublicationPhase::CommitAttempted | PublicationPhase::RecoveryRequired
                ),
                "durable publication outcome requires recovery"
            );
            return Ok(());
        }
        let txid = u32::try_from(transaction.as_raw())
            .context("transaction id does not fit durable transaction id")?;
        let (lease, binding) =
            if let Some(runtime) = self.shared_region_runtime_for_publication().cloned() {
                // Target preparation acquires actual admission and freezes the
                // destination/revision before even attempting lease binding.
                let target = self.durable_log.prepare_publication_target(&runtime)?;
                let mut lease = self.held_or_fresh_log_segment(&runtime, target.permit())?;
                let segment = lease.segment.context("held stream lease has no segment")?;
                let (segment, binding) = target.bind(&runtime, segment, txid)?;
                // No fallible operation may intervene after successful rebinding:
                // otherwise dropping the old lease could orphan the replacement.
                lease.segment = Some(segment);
                (Some(lease), binding)
            } else {
                // This API rejects every durable backend. Transaction IDs are
                // never accepted as a substitute for durable birth authority.
                (
                    None,
                    self.durable_log.prepare_volatile_publication(txid, txid)?,
                )
            };
        self.active_publication = Some(ActivePublication {
            transaction: Some(transaction),
            lease,
            binding,
            phase: PublicationPhase::Prepared,
            image_logged: false,
            records_published: false,
        });
        Ok(())
    }

    /// This Store's held clean lease on `runtime`, or a fresh one. The caller
    /// binds it before any durable effect, which applies the stream-birth
    /// rules to a held name exactly as to a fresh one.
    fn held_or_fresh_log_segment(
        &mut self,
        runtime: &TransactionRegionRuntime,
        permit: &region_runtime::UserTransactionRegionPermit,
    ) -> Result<DurableLogSegmentLease> {
        if let Some(mut held) = self.held_log_segment.take() {
            if held.segment.is_some() && held.runtime.is_shared_with(runtime) {
                held.release = DurableLogSegmentRelease::Reusable;
                return Ok(held);
            }
            // Another runtime's lease: dropping it releases it there.
        }
        let segment = runtime.acquire_log_segment_for_permit(permit)?;
        Ok(DurableLogSegmentLease::new(runtime.clone(), segment))
    }

    pub(crate) fn durable_publication_ids(&mut self) -> Result<(u32, u32)> {
        self.prepare_active_publication()?;
        let publication = self.active_publication.as_ref().unwrap();
        Ok((publication.binding.stream_id(), publication.binding.txid()))
    }

    fn publication_binding(
        &self,
        stream_id: u32,
        txid: u32,
    ) -> Result<Arc<persist::BoundPublication>> {
        let publication = self
            .active_publication
            .as_ref()
            .context("publication requires an explicitly prepared binding")?;
        ensure!(
            publication.transaction == self.active
                && self.active.is_some()
                && current_thread_transaction() == self.active,
            "publication binding is not owned by the current transaction"
        );
        ensure!(
            publication.binding.stream_id() == stream_id && publication.binding.txid() == txid,
            "publication IDs differ from the prepared binding"
        );
        ensure!(
            !matches!(
                publication.phase,
                PublicationPhase::CommitAttempted | PublicationPhase::RecoveryRequired
            ),
            "durable publication outcome requires recovery"
        );
        Ok(publication.binding.clone())
    }

    pub(crate) fn publication_requires_recovery(&self) -> bool {
        self.publication_recovery_required
            || self.active_publication.as_ref().is_some_and(|publication| {
                matches!(
                    publication.phase,
                    PublicationPhase::CommitAttempted | PublicationPhase::RecoveryRequired
                )
            })
    }

    pub(crate) fn publication_commit_acknowledged(&self) -> bool {
        self.active_publication
            .as_ref()
            .is_some_and(|publication| publication.phase == PublicationPhase::CommitAcknowledged)
    }

    /// Retain the active workspace/allocations and close its publication owner
    /// when current-state installation cannot safely be rolled back or resumed.
    pub(crate) fn quarantine_active_publication_for_recovery(&mut self) -> Result<()> {
        self.publication_recovery_required = true;
        self.block_image_log_retirement();
        let publication = self
            .active_publication
            .as_mut()
            .context("active publication missing")?;
        publication.phase = PublicationPhase::RecoveryRequired;
        let result = publication.binding.mark_recovery_required();
        if current_thread_transaction() == self.active {
            replace_current_thread_transaction(None);
        }
        result
    }

    fn ensure_publication_outcome_known(&self) -> Result<()> {
        ensure!(
            !self.publication_requires_recovery(),
            "durable publication outcome requires recovery"
        );
        Ok(())
    }

    /// Explicit fixture preparation through the production target and allocator
    /// APIs. The fallback runtime survives successive transactions; no bare IDs
    /// are installed. Offset fixtures attach it before target preparation so
    /// bootstrap claims the execution owner before constructing mapped readers.
    /// Release the stream lease this state keeps between transactions, so the
    /// next transaction binds a fresh stream, as a different worker would.
    /// Tests that need objects in separate data chunks call this.
    #[cfg(test)]
    pub(super) fn release_held_log_segment_for_test(&mut self) -> Result<()> {
        match self.held_log_segment.take() {
            Some(lease) => lease.release(),
            None => Ok(()),
        }
    }

    #[cfg(test)]
    pub(super) fn prepare_publication_for_test(&mut self) -> Result<(u32, u32)> {
        let transaction = self.active_transaction_required()?;
        if self.active_publication.is_some() {
            return self.durable_publication_ids();
        }
        let runtime = match self.shared_region_runtime.as_ref() {
            Some(runtime) => runtime.clone(),
            None => self
                .publication_runtime_for_test
                .get_or_insert_with(TransactionRegionRuntime::default)
                .clone(),
        };
        let txid = u32::try_from(transaction.as_raw())
            .context("transaction id does not fit durable transaction id")?;
        #[cfg(feature = "transaction-address-offset")]
        {
            // Also attach fixtures that assigned shared_region_runtime directly.
            // Bootstrap uses Store attachment to claim and bind the physical
            // backing before it captures a reader. Keep the selected fixture
            // visibility/snapshot unchanged.
            self.set_shared_region_runtime(Some(runtime.clone()));
        }
        let target = self.durable_log.prepare_publication_target(&runtime)?;
        let mut lease = self.held_or_fresh_log_segment(&runtime, target.permit())?;
        let segment = lease.segment.context("held stream lease has no segment")?;
        let (segment, binding) = target.bind(&runtime, segment, txid)?;
        lease.segment = Some(segment);
        let ids = (binding.stream_id(), binding.txid());
        self.active_publication = Some(ActivePublication {
            transaction: Some(transaction),
            lease: Some(lease),
            binding,
            phase: PublicationPhase::Prepared,
            image_logged: false,
            records_published: false,
        });
        Ok(ids)
    }

    #[cfg(test)]
    pub(super) fn fixture_publication_runtime_for_test(&self) -> Option<&TransactionRegionRuntime> {
        self.publication_runtime_for_test.as_ref()
    }

    /// Run before the outer commit permit too, not only before target binding.
    /// A cached initialization never substitutes for current cohort/revision
    /// validation. Explicit volatile backends require no durable issuer.
    pub(crate) fn ensure_publication_allocator_initialized(&self) -> Result<()> {
        if let Some(runtime) = &self.shared_region_runtime {
            self.durable_log.bootstrap_publication_allocator(runtime)?;
        }
        Ok(())
    }

    pub(crate) fn shared_region_runtime_for_publication(
        &self,
    ) -> Option<&TransactionRegionRuntime> {
        self.shared_region_runtime.as_ref()
    }

    pub(crate) fn set_shared_region_runtime(&mut self, runtime: Option<TransactionRegionRuntime>) {
        self.invalidate_mutator();
        if !matches!((&runtime, &self.shared_region_runtime), (Some(new), Some(old)) if new.is_shared_with(old))
        {
            self.held_log_segment = None;
        }
        if let Some(runtime) = &runtime {
            if !self
                .region_store_attachment
                .iter()
                .any(|attachment| attachment.is_for(runtime))
            {
                self.region_store_attachment.push(runtime.attach_store());
            }
        }
        self.shared_region_runtime = runtime;
    }

    pub(crate) fn create_file_backed_durable_log(
        &mut self,
        path: &Path,
        num_blocks: u32,
    ) -> Result<()> {
        if let Some(runtime) = self.shared_region_runtime.clone() {
            return runtime.with_no_deferred_cleanup_during_storage_creation(|| {
                self.durable_log = TxDurableLog::create_file_backed_for_execution(
                    path,
                    num_blocks,
                    None,
                    runtime.storage_execution_owner()?,
                )?;
                self.ensure_publication_allocator_initialized()
            });
        }
        let durable_log = TxDurableLog::create_file_backed(path, num_blocks)?;
        self.install_durable_log(durable_log)
    }

    pub(crate) fn create_shared_file_backed_durable_log(
        &mut self,
        shared: &crate::runtime::transaction::region_runtime::SharedFileBackedStorageConfig,
    ) -> Result<()> {
        if let Some(runtime) = self.shared_region_runtime.clone() {
            return runtime.with_no_deferred_cleanup_during_storage_creation(|| {
                self.durable_log = TxDurableLog::create_persistent_for_execution(
                    shared.storage_backend(),
                    shared.tx_log_path(),
                    shared.tx_log_blocks(),
                    Some(shared.durable_log_allocator_lock()),
                    runtime.storage_execution_owner()?,
                )?;
                self.ensure_publication_allocator_initialized()
            });
        }
        ensure!(
            shared.storage_backend() == super::storage::PersistentStorageBackend::FileBacked,
            "native persistent storage requires an execution runtime"
        );
        let durable_log = TxDurableLog::create_file_backed_with_allocator_lock(
            shared.tx_log_path(),
            shared.tx_log_blocks(),
            shared.durable_log_allocator_lock(),
        )?;
        self.install_durable_log(durable_log)
    }

    pub(crate) fn create_shared_file_backed_durable_log_during_storage_transition(
        &mut self,
        shared: &crate::runtime::transaction::region_runtime::SharedFileBackedStorageConfig,
    ) -> Result<()> {
        let owner = self
            .shared_region_runtime
            .as_ref()
            .context("storage transition requires its execution runtime")?
            .storage_execution_owner()?;
        self.durable_log = TxDurableLog::create_persistent_for_execution(
            shared.storage_backend(),
            shared.tx_log_path(),
            shared.tx_log_blocks(),
            Some(shared.durable_log_allocator_lock()),
            owner,
        )?;
        self.ensure_publication_allocator_initialized()
    }

    pub(crate) fn open_file_backed_durable_log(&mut self, path: &Path) -> Result<()> {
        let durable_log = if let Some(runtime) = &self.shared_region_runtime {
            TxDurableLog::open_file_backed_for_execution(path, runtime.storage_execution_owner()?)?
        } else {
            TxDurableLog::open_file_backed(path)?
        };
        self.install_durable_log(durable_log)
    }

    pub(crate) fn open_shared_file_backed_durable_log(
        &mut self,
        shared: &crate::runtime::transaction::region_runtime::SharedFileBackedStorageConfig,
    ) -> Result<()> {
        let durable_log = if let Some(runtime) = &self.shared_region_runtime {
            TxDurableLog::open_persistent_for_execution(
                shared.storage_backend(),
                shared.tx_log_path(),
                Some(shared.durable_log_allocator_lock()),
                runtime.storage_execution_owner()?,
            )?
        } else {
            ensure!(
                shared.storage_backend() == super::storage::PersistentStorageBackend::FileBacked,
                "native persistent storage requires an execution runtime"
            );
            TxDurableLog::open_file_backed_with_allocator_lock(
                shared.tx_log_path(),
                shared.durable_log_allocator_lock(),
            )?
        };
        self.install_durable_log(durable_log)
    }

    pub(crate) fn open_shared_file_backed_durable_log_and_recover_during_storage_transition<T>(
        &mut self,
        shared: &crate::runtime::transaction::region_runtime::SharedFileBackedStorageConfig,
        adopted: Option<TxDurableLog>,
        permit: &region_runtime::PersistentGcRegionPermit,
        transition: impl FnOnce(
            &mut Self,
            &crate::runtime::vm::RecoveredRegion,
            Arc<dyn crate::runtime::vm::block_region::MappedRegionSource>,
            u32,
        ) -> Result<T>,
    ) -> Result<(T, PreparedRecoveredState)> {
        ensure!(
            self.can_collect_volatile_objects(),
            "storage recovery requires inactive transaction state"
        );
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("storage transition requires its execution runtime")?
            .clone();
        let mut staged = TransactionState::default();
        staged.checked_module_layouts = self.checked_module_layouts.clone();
        staged.gc_epoch_floor = self.gc_epoch_floor;
        let prepare = |durable_log,
                       recovered: &crate::runtime::vm::RecoveredRegion,
                       mapped_source,
                       mapped_blocks,
                       reader| {
            // Recovery's paged liveness predicate reads through this opened
            // backend. Installing it afterwards would read the default
            // in-memory log and lose the mapped storage identity.
            staged.durable_log = durable_log;
            staged.recovery_gc_reader = Some(reader);
            if let Some(selected) = recovered.selected_control() {
                staged.gc_epoch_floor = staged.gc_epoch_floor.max(
                    selected
                        .floors()
                        .map(|f| f.next_gc_epoch)
                        .max()
                        .unwrap_or(0),
                );
            }
            let output = transition(&mut staged, recovered, mapped_source, mapped_blocks);
            staged.recovery_gc_reader = None;
            output
        };
        let output = if let Some(log) = adopted {
            log.recover_owned_transition_for_runtime(&runtime, permit, prepare)?
        } else {
            TxDurableLog::open_persistent_transition_for_runtime(
                shared.storage_backend(),
                shared.tx_log_path(),
                shared.durable_log_allocator_lock(),
                &runtime,
                prepare,
            )?
        };
        Ok((output, PreparedRecoveredState::new(staged)))
    }

    pub(crate) fn install_durable_log(&mut self, durable_log: TxDurableLog) -> Result<()> {
        self.invalidate_mutator();
        if let Some(runtime) = self.shared_region_runtime.as_ref() {
            runtime.ensure_deferred_cleanup_matches_durable_log(durable_log.cleanup_identity())?;
        }
        self.durable_log = durable_log;
        self.ensure_publication_allocator_initialized()
    }

    pub(crate) fn publish_tmemory_undo_before_in_place_write(
        &mut self,
        stream_id: u32,
        txid: u32,
        undo: &PendingGranuleUndo,
    ) -> Result<PendingCommitLogEntry> {
        let binding = self.publication_binding(stream_id, txid)?;
        if let Some(lease) = self.active_publication.as_mut() {
            ensure!(
                lease.stream_id() == stream_id,
                "tmemory undo stream does not match the active durable log segment lease"
            );
            lease.mark_uncommitted();
            lease.image_logged = true;
        }
        self.uncommitted_publication_streams.insert(stream_id);
        let mut sink = self.durable_log.bound_stream_sink(&binding)?;
        let mut publisher = StreamPublisher::new(&mut sink, stream_id, txid);
        let marker = publisher.publish_tmemory_undo_before_in_place_write(undo)?;
        self.pending_linear_undo_chunks
            .entry(stream_id)
            .or_default()
            .insert(persist::LinearUndoChunkId::from_marker(marker));
        Ok(marker)
    }

    /// Redo: log one granule's after-image before the commit point. Its chunk
    /// stays pending until `finish_tmemory_redo_install`.
    pub(crate) fn publish_tmemory_redo_before_commit(
        &mut self,
        stream_id: u32,
        txid: u32,
        redo: &persist::PendingGranuleRedo,
    ) -> Result<PendingCommitLogEntry> {
        let binding = self.publication_binding(stream_id, txid)?;
        if let Some(lease) = self.active_publication.as_mut() {
            ensure!(
                lease.stream_id() == stream_id,
                "tmemory redo stream does not match the active durable log segment lease"
            );
            lease.mark_uncommitted();
            lease.image_logged = true;
        }
        self.uncommitted_publication_streams.insert(stream_id);
        let mut sink = self.durable_log.bound_stream_sink(&binding)?;
        let mut publisher = StreamPublisher::new(&mut sink, stream_id, txid);
        let marker = publisher.publish_tmemory_redo_before_commit(redo)?;
        self.pending_redo_chunks
            .entry(stream_id)
            .or_default()
            .insert(persist::LinearUndoChunkId::from_marker(marker));
        Ok(marker)
    }

    /// Undo/Redo logging: log one object's image before the commit point.
    /// Undo logs the bytes the home holds now; Redo logs the bytes it will
    /// hold. The image version comes from the runtime's object image clock.
    pub(crate) fn publish_object_image_before_commit(
        &mut self,
        stream_id: u32,
        txid: u32,
        update: &super::object_table::ObjectHomeUpdate,
    ) -> Result<PendingCommitLogEntry> {
        let version = self
            .shared_region_runtime
            .as_ref()
            .context("in-place object homes require a shared region runtime")?
            .next_object_image_version()?;
        <super::SelectedLoggingScheme as super::LoggingScheme>::publish_object_image(
            self, stream_id, txid, update, version,
        )
    }

    /// Undo/Redo logging: overwrite an object's home with its new record and
    /// make it durable. Undo calls this before the commit point, after the
    /// undo image is durable; Redo calls it after the commit point.
    pub(crate) fn write_object_home(
        &mut self,
        stream_id: u32,
        txid: u32,
        update: &super::object_table::ObjectHomeUpdate,
    ) -> Result<()> {
        self.overwrite_home_record(
            stream_id,
            txid,
            update.data_record_offset,
            update.logical_id,
            update.home_version,
            &update.after,
        )?;
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.count_in_place(|counters| {
                counters
                    .homes_written_in_place
                    .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            });
        }
        Ok(())
    }

    /// Undo: put an object's pre-commit record back into its home before the
    /// commit point. This is the same durable overwrite recovery performs from
    /// the undo image, so the two restores are interchangeable.
    pub(crate) fn restore_object_home(
        &mut self,
        stream_id: u32,
        txid: u32,
        home: &super::home_versions::HomeLoc,
        before: &[u8],
    ) -> Result<()> {
        self.overwrite_home_record(
            stream_id,
            txid,
            home.data_record_offset,
            home.logical_id,
            home.home_version,
            before,
        )
    }

    fn overwrite_home_record(
        &mut self,
        stream_id: u32,
        txid: u32,
        data_record_offset: u64,
        logical_id: u64,
        home_version: u32,
        record: &[u8],
    ) -> Result<()> {
        let binding = self.publication_binding(stream_id, txid)?;
        let mut sink = self.durable_log.bound_stream_sink(&binding)?;
        persist::DurableSink::overwrite_object_home(
            &mut sink,
            &persist::ObjectHomeWrite {
                data_record_offset,
                logical_id,
                home_version,
                record,
            },
        )
    }

    /// Give the region's home store a reader over this Store's mapped region,
    /// once per storage configuration.
    pub(crate) fn attach_home_store_source(&self) {
        let Some(io) = self
            .shared_region_runtime
            .as_ref()
            .and_then(|runtime| runtime.home_io())
        else {
            return;
        };
        if !io.has_reader() {
            if let Some(source) = self.durable_log.cloned_mapped_region_source() {
                io.attach_reader(source);
            }
        }
    }

    /// Redo: every after-image of `stream_id` has been installed in its home
    /// and flushed, so its chunks may be retired. Until then recovery replays
    /// them; retirement is the same deferred path undo chunks take.
    pub(crate) fn finish_tmemory_redo_install(&mut self, stream_id: u32) {
        if let Some(chunks) = self.pending_redo_chunks.remove(&stream_id) {
            self.retire_redo_chunks(stream_id, chunks);
        }
    }

    fn retire_redo_chunks(&mut self, stream_id: u32, chunks: BTreeSet<persist::LinearUndoChunkId>) {
        self.pending_linear_undo_chunks
            .entry(stream_id)
            .or_default()
            .extend(chunks);
        self.finish_commit_lp_cleanup(stream_id);
    }

    /// Redo, after the commit point: park the commit's redo chunks until the
    /// last of its object images has been installed or superseded.
    ///
    /// The images are installed by whichever Store call finds the pins
    /// released (this commit, or a later GC drain, possibly another Store's),
    /// so the last installer may not own this state. Retirement needs the
    /// owner's stream, lease and sink, so the last installer only completes
    /// the shared [`InstallGroup`] and the owner retires on its next
    /// `poll_redo_retirements` (every redo commit, every GC call, every
    /// `service_home_installs`). A Store that never polls again leaves the
    /// chunks to recovery, which replays only the newest committed image per
    /// object and so stays correct.
    pub(crate) fn defer_redo_retirement(
        &mut self,
        stream_id: u32,
        group: Arc<super::home_versions::InstallGroup>,
    ) {
        let chunks = self.pending_redo_chunks.remove(&stream_id).unwrap_or_default();
        self.deferred_redo_retirements.push(DeferredRedoRetirement {
            stream_id,
            group,
            chunks,
        });
        if let Some(store) = self
            .shared_region_runtime
            .as_ref()
            .and_then(|runtime| runtime.home_versions())
        {
            let counters = store.counters();
            let now = counters
                .redo_groups_retained
                .fetch_add(1, core::sync::atomic::Ordering::AcqRel)
                + 1;
            counters
                .redo_groups_retained_peak
                .fetch_max(now, core::sync::atomic::Ordering::Relaxed);
            // The committed image-log blocks this Store keeps (this commit's
            // block always, older ones while a retirement is outstanding, see
            // `retire_committed_image_logs`) are what the wait holds back.
            counters.redo_log_blocks_retained_peak.fetch_max(
                self.retirable_image_logs.len() as u64,
                core::sync::atomic::Ordering::Relaxed,
            );
        }
    }

    /// Retire the chunks of every deferred commit whose images are all
    /// installed or superseded. Returns how many commits retired.
    pub(crate) fn poll_redo_retirements(&mut self) -> usize {
        if self.deferred_redo_retirements.is_empty() {
            return 0;
        }
        let mut retired = 0;
        let mut at = 0;
        while at < self.deferred_redo_retirements.len() {
            if self.deferred_redo_retirements[at].group.remaining() != 0 {
                at += 1;
                continue;
            }
            let done = self.deferred_redo_retirements.remove(at);
            self.retire_redo_chunks(done.stream_id, done.chunks);
            if let Some(store) = self
                .shared_region_runtime
                .as_ref()
                .and_then(|runtime| runtime.home_versions())
            {
                store
                    .counters()
                    .redo_groups_retained
                    .fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
            }
            retired += 1;
        }
        retired
    }

    /// Redo: overwrite one object home with a committed image through this
    /// Store's own sink and make it durable. The install writer handed to the
    /// home version store.
    pub(crate) fn install_home_image(
        &mut self,
        home: &super::home_versions::HomeLoc,
        record: &[u8],
    ) -> Result<()> {
        self.durable_log.overwrite_object_home(&persist::ObjectHomeWrite {
            data_record_offset: home.data_record_offset,
            logical_id: home.logical_id,
            home_version: home.home_version,
            record,
        })
    }

    /// Redo: install what an ended GC pin released, then retire the chunks of
    /// the commits that became fully installed. Runs in Store calls that own
    /// a sink: the end of each GC call, the compaction step, and a Store's
    /// own redo commits. Without a pin and without a request it does nothing
    /// but poll this Store's deferred retirements.
    pub(crate) fn service_home_installs(&mut self) -> Result<()> {
        if !super::version_store::DEFERRED_INSTALLS {
            return Ok(());
        }
        let Some(runtime) = self.shared_region_runtime.clone() else {
            return Ok(());
        };
        let Some(store) = runtime.home_versions().cloned() else {
            return Ok(());
        };
        let mut result = Ok(());
        if runtime.take_install_service_request() {
            self.attach_home_store_source();
            let drained = store.drain_installs_with(&mut |home, record| {
                self.install_home_image(home, record)
            });
            if drained.is_ok() {
                // The visibility's release rule: under MVCC a collapsed
                // chain stays while certification or the domains need it.
                runtime.visibility().release_collapsed_home_chains(&store);
            }
            if let Err(error) = drained {
                // Entries stay (they are only memory plus the durable log):
                // try again at the next service point.
                runtime.request_install_service();
                result = Err(crate::format_err!("redo install drain failed: {error}"));
            }
        }
        self.poll_redo_retirements();
        result
    }

    pub(crate) fn publish_object_publications_before_commit(
        &mut self,
        stream_id: u32,
        txid: u32,
        object_table: &ObjectTable,
        publications: &[persist::PendingPublication],
    ) -> Result<Option<PendingCommitLogEntry>> {
        Ok(self
            .publish_object_publications_before_commit_with_markers(
                stream_id,
                txid,
                object_table,
                publications,
            )?
            .last()
            .copied())
    }

    pub(crate) fn publish_object_publications_before_commit_with_markers(
        &mut self,
        stream_id: u32,
        txid: u32,
        object_table: &ObjectTable,
        publications: &[persist::PendingPublication],
    ) -> Result<Vec<PendingCommitLogEntry>> {
        if publications.is_empty() {
            return Ok(Vec::new());
        }
        let binding = self.publication_binding(stream_id, txid)?;
        if let Some(lease) = self.active_publication.as_mut() {
            ensure!(
                lease.stream_id() == stream_id,
                "object publication stream does not match the active durable log segment lease"
            );
            lease.mark_uncommitted();
            lease.records_published = true;
        }
        self.uncommitted_publication_streams.insert(stream_id);
        let mut required_layout_ids = BTreeSet::new();
        let mut required_layouts = Vec::new();
        for publication in publications {
            let Some(type_layout_id) = publication.persistent_object_type_layout_id()? else {
                continue;
            };
            if required_layout_ids.insert(type_layout_id) {
                required_layouts.push(object_table.require_type_layout(type_layout_id)?);
            }
        }
        for layout in required_layouts {
            self.durable_log.ensure_type_layout_for(&binding, layout)?;
        }

        let plan = SelectedAddressing::prepare_publication_plan(
            self,
            object_table,
            stream_id,
            txid,
            publications,
        )?;
        let result = {
            let mut sink = self.durable_log.bound_stream_sink(&binding)?;
            SelectedAddressing::publish_object_publications(
                &mut sink,
                stream_id,
                txid,
                plan,
                publications,
            )
        };
        SelectedAddressing::settle_publication(self, publications, &result)?;
        result
    }

    pub(crate) fn install_committed_mapped_object_publications(
        &self,
        object_table: &mut ObjectTable,
        publications: &[persist::PendingPublication],
        markers: &[PendingCommitLogEntry],
    ) -> Result<Vec<ObjectId>> {
        ensure!(
            publications.len() == markers.len(),
            "committed publication marker count does not match publication count"
        );
        let mut has_object_publication = false;
        for publication in publications {
            if publication.persistent_object_type_layout_id()?.is_some() {
                has_object_publication = true;
                break;
            }
        }
        if !has_object_publication {
            return Ok(Vec::new());
        }
        #[cfg(feature = "transaction-address-offset")]
        if self.durable_log.is_volatile() {
            // Resident payloads keep their existing Volatile handle namespace.
            // In-memory marker indices grant no mapped/physical source authority.
            return object_table.install_committed_serialized_persistent_publications(publications);
        }
        let Some(mapped_source) = self.durable_log.cloned_mapped_region_source() else {
            return object_table.install_committed_serialized_persistent_publications(publications);
        };
        let Some(runtime) = &self.shared_region_runtime else {
            return object_table.install_committed_mapped_persistent_publications(
                publications,
                markers,
                mapped_source,
            );
        };
        let candidates = object_table.committed_mapped_persistent_publication_entries(
            publications,
            markers,
            mapped_source,
        )?;
        for candidate in &candidates {
            object_table
                .validate_persistent_object_directory_entry_source(&candidate.directory_entry)?;
        }
        let installed = runtime.install_committed_transaction_object_directory_entries(
            candidates.into_iter().map(|candidate| {
                debug_assert_eq!(candidate.object_id, candidate.directory_entry.object_id);
                candidate.directory_entry
            }),
        )?;
        let mut installed_ids = Vec::with_capacity(installed.len());
        for entry in installed {
            ensure!(
                entry.record_source.is_some(),
                "shared persistent object directory entry has no mapped record source"
            );
            installed_ids.push(entry.object_id);
            object_table.install_persistent_object_directory_entry(entry)?;
        }
        Ok(installed_ids)
    }

    pub(crate) fn publish_commit_lp(
        &mut self,
        stream_id: u32,
        txid: u32,
        marker: PendingCommitLogEntry,
    ) -> Result<()> {
        self.publish_commit_lp_authority(stream_id, txid, marker)?;
        self.finish_commit_lp_cleanup(stream_id);
        Ok(())
    }

    /// The durable authority boundary. After acknowledgement this performs
    /// only infallible scalar/bookkeeping updates. Offset callers must install
    /// every prepared reference fixup before invoking deferred cleanup.
    pub(crate) fn publish_commit_lp_authority(
        &mut self,
        stream_id: u32,
        txid: u32,
        marker: PendingCommitLogEntry,
    ) -> Result<()> {
        let binding = self.publication_binding(stream_id, txid)?;
        let lp_block = marker.receipt.native_receipt().ok().map(|receipt| receipt.block());
        let has_pending_cleanup = self
            .pending_linear_undo_chunks
            .get(&stream_id)
            .is_some_and(|chunks| !chunks.is_empty());
        if let Some(lease) = self.active_publication.as_ref() {
            ensure!(
                lease.stream_id() == stream_id,
                "commit LP stream does not match the active durable log segment lease"
            );
        }
        // Sink construction validates routing/revision without attempting an LP.
        // Quarantine begins only once the durable commit operation is entered.
        let result = {
            let mut sink = self.durable_log.bound_stream_sink(&binding)?;
            self.active_publication.as_mut().unwrap().phase = PublicationPhase::CommitAttempted;
            let mut publisher = StreamPublisher::new(&mut sink, stream_id, txid);
            publisher.publish_commit_lp_deferred_retirement(marker)
        };
        if let Err(error) = result {
            self.active_publication.as_mut().unwrap().phase = PublicationPhase::RecoveryRequired;
            self.block_image_log_retirement();
            return Self::combine_results(
                Err(error),
                binding.mark_recovery_required(),
                "failed to quarantine an uncertain durable publication",
            );
        }
        if let Some(lease) = self.active_publication.as_mut() {
            lease.mark_commit_lp(has_pending_cleanup);
        }
        self.uncommitted_publication_streams.remove(&stream_id);
        if let Some(block) = lp_block {
            self.committed_image_log_blocks.insert(stream_id, block);
        }
        SelectedAddressing::after_commit_lp(self)?;
        Ok(())
    }

    pub(crate) fn finish_commit_lp_cleanup(&mut self, stream_id: u32) {
        if let Some(chunk_starts) = self.pending_linear_undo_chunks.remove(&stream_id) {
            let shared = self.shared_region_runtime.as_ref().is_some_and(|runtime| {
                runtime
                    .defer_claimed_linear_undo_cleanup(
                        stream_id,
                        self.durable_log.cleanup_identity().clone(),
                        chunk_starts.clone(),
                    )
                    .is_ok()
            });
            if !shared {
                self.post_commit_linear_undo_chunks
                    .entry(stream_id)
                    .or_default()
                    .extend(chunk_starts);
            }
        }
        self.retry_post_commit_linear_undo_retirement_for_stream(stream_id);
        // Whatever this state could not retire, any state may retry later.
        if let Some(runtime) = &self.shared_region_runtime {
            let _ = runtime.release_linear_undo_cleanup_claim(stream_id);
        }
        self.retire_committed_image_logs(stream_id);
    }

    /// Retire committed image-only log blocks at commit, in every logging
    /// scheme (under Zero, persistent GC still reclaims everything else). A
    /// block is retired only once a later stream of this state has committed,
    /// so the newest committed stream name stays durable and the issuer floor
    /// survives reopen. The region checks that the block holds only committed
    /// images whose chunks are retired. Guards, each required by the model in
    /// `docs/shisoft/logging-retirement-model`:
    /// - undo-based schemes (Zero, Undo): nothing once the region may hold an
    ///   uncommitted undo image, since committed versions keep recovery from
    ///   applying its rollback;
    /// - Redo: nothing while an image-chunk retirement is outstanding or one
    ///   was left by a crash, since recovery would then replay that older
    ///   image once the newer one's log is gone (applied to every scheme);
    /// - Zero: never a stream a selected control seal captured (persistent
    ///   GC retires those), and nothing while a capture is in progress.
    fn retire_committed_image_logs(&mut self, stream_id: u32) {
        let Some(block) = self.committed_image_log_blocks.remove(&stream_id) else {
            return;
        };
        let Some(runtime) = self.shared_region_runtime.clone() else {
            self.retirable_image_logs.clear();
            return;
        };
        let floors_matter = <super::SelectedLoggingScheme as super::LoggingScheme>::IMAGE_RETIREMENT_NEEDS_FLOORS;
        if !self.durable_log.supports_in_place_object_homes()
            || (floors_matter && runtime.image_log_retirement_blocked())
        {
            self.retirable_image_logs.clear();
            return;
        }
        self.retirable_image_logs.insert(stream_id, block);
        let outstanding = !self.post_commit_linear_undo_chunks.is_empty()
            || !self.pending_linear_undo_chunks.is_empty()
            || runtime.image_chunks_outstanding().unwrap_or(true);
        let Ok(Some(seal_floor)) = runtime.image_log_retirement_window() else {
            return; // a capture is in progress: try again at the next commit
        };
        if outstanding {
            return;
        }
        let newest = *self
            .retirable_image_logs
            .keys()
            .next_back()
            .expect("just inserted");
        let older = self
            .retirable_image_logs
            .range(..newest)
            .map(|(&stream, &block)| (stream, block))
            .collect::<Vec<_>>();
        for (stream, block) in older {
            self.retirable_image_logs.remove(&stream);
            if stream < seal_floor {
                continue; // captured by the selected seal: persistent GC's
            }
            // Best effort, like undo chunk retirement: a block that does not
            // qualify, or fails to retire, stays in the log.
            let _ = self
                .durable_log
                .retire_committed_image_log_block(block, stream);
        }
    }

    /// See `retire_committed_image_logs`.
    fn block_image_log_retirement(&self) {
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.block_image_log_retirement();
        }
    }

    #[cfg(test)]
    pub(crate) fn live_log_blocks_for_test(&self) -> usize {
        self.durable_log.live_log_blocks_for_test()
    }

    #[cfg(test)]
    pub(crate) fn durable_log_entries_for_test(
        &self,
        stream_id: u32,
    ) -> Vec<crate::vm::TxLogEntry> {
        self.durable_log.log_entries_for_test(stream_id)
    }

    pub(crate) fn structured_failure_pending(&self) -> bool {
        self.failed
    }

    pub(crate) fn structured_failure_code(&self) -> u32 {
        self.failure_code
    }

    pub(crate) fn clear_structured_failure(&mut self) {
        self.failed = false;
        self.failure_code = 0;
    }

    pub(crate) fn acquire_granule_read(
        &mut self,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<bool> {
        #[cfg(feature = "transaction-mvcc")]
        if !matches!(
            granule,
            GranuleId::VolatileObject { .. } | GranuleId::TData { .. } | GranuleId::TElem { .. }
        ) {
            self.ensure_active()?;
            return Ok(self.read_granules.insert(granule));
        }
        self.acquire_single_version_granule_read(granule, current_version)
    }

    fn acquire_single_version_granule_read(
        &mut self,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<bool> {
        self.ensure_active()?;
        let transaction = self.active_transaction_required()?;
        let action = self.acquire_granule_authority_waiting(
            transaction,
            granule,
            current_version,
            GranuleAcquireKind::Read,
        )?;
        let refresh_after_abort = action.aborted_transaction().is_some();
        self.handle_conflict_action(action)?;
        if refresh_after_abort {
            let current_version = self.current_version_for_granule(granule, current_version)?;
            self.refresh_read_version_authority(transaction, granule, current_version)?;
        }
        Ok(self.read_granules.insert(granule))
    }

    pub(crate) fn acquire_granule_write(
        &mut self,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<bool> {
        #[cfg(feature = "transaction-mvcc")]
        {
            self.ensure_active()?;
            if self.write_granules.contains(&granule) {
                return Ok(false);
            }
            let transaction = self.active_transaction_required()?;
            let action = self.acquire_granule_authority_waiting(
                transaction,
                granule,
                current_version,
                GranuleAcquireKind::MvccWrite,
            )?;
            let refresh_after_abort = action.aborted_transaction().is_some();
            self.handle_conflict_action(action)?;
            if refresh_after_abort {
                let current_version = self.current_version_for_granule(granule, current_version)?;
                self.refresh_read_version_authority(transaction, granule, current_version)?;
            }
            self.read_granules.insert(granule);
            let inserted = self.write_granules.insert(granule);
            debug_assert!(inserted);
            return Ok(true);
        }
        #[cfg(not(feature = "transaction-mvcc"))]
        {
            self.ensure_active()?;
            let transaction = self.active_transaction_required()?;
            let action = self.acquire_granule_authority_waiting(
                transaction,
                granule,
                current_version,
                GranuleAcquireKind::Write,
            )?;
            let refresh_after_abort = action.aborted_transaction().is_some();
            self.handle_conflict_action(action)?;
            if refresh_after_abort {
                let current_version = self.current_version_for_granule(granule, current_version)?;
                self.refresh_read_version_authority(transaction, granule, current_version)?;
            }
            self.read_granules.insert(granule);
            Ok(self.write_granules.insert(granule))
        }
    }

    pub(crate) fn owns_granule_read(&self, granule: GranuleId) -> bool {
        crate::runtime::transaction::read_cost_event!(ReadPermissionCheck);
        self.read_granules.contains(&granule)
    }

    pub(crate) fn owns_granule_write(&self, granule: GranuleId) -> bool {
        self.write_granules.contains(&granule)
    }

    pub(crate) fn commit(&mut self) -> Result<()> {
        self.commit_with(|_| Ok(()))
    }

    pub(crate) fn commit_with<F>(&mut self, mut apply: F) -> Result<()>
    where
        F: FnMut(&StagedRecord) -> Result<()>,
    {
        self.commit_with_read_validation(|_| Ok(0), |record| apply(record))
    }

    pub(crate) fn commit_with_read_validation<V, F>(
        &mut self,
        current_version_fn: V,
        mut apply: F,
    ) -> Result<()>
    where
        V: FnMut(GranuleId) -> Result<u64>,
        F: FnMut(&StagedRecord) -> Result<()>,
    {
        self.ensure_active()?;
        #[cfg(not(feature = "transaction-mvcc"))]
        let mut current_version_fn = current_version_fn;
        let _certification = self.acquire_single_version_certification()?;
        let result = (|| {
            #[cfg(feature = "transaction-mvcc")]
            self.validate_active_reads_with(current_version_fn)?;
            #[cfg(not(feature = "transaction-mvcc"))]
            self.validate_active_read_granules_with(&mut current_version_fn)?;
            #[cfg(not(feature = "transaction-mvcc"))]
            self.validate_active_writes_with(&mut current_version_fn)?;
            let records = self.staged_records()?;
            self.begin_terminal_commit()?;
            for record in records {
                apply(&record)?;
            }
            self.complete_commit()
        })();
        let shared_single_version_certification =
            concurrency::SINGLE_VERSION_CERTIFICATION && self.shared_region_runtime.is_some();
        if result.is_err()
            && self.active_transaction().is_some()
            && (self.terminal_commit_active || shared_single_version_certification)
        {
            return Self::combine_results(
                result,
                self.abort(),
                "failed to abort transaction after terminal commit failure",
            );
        }
        result
    }

    pub(crate) fn validate_active_reads_with<F>(&self, current_version_fn: F) -> Result<()>
    where
        F: FnMut(GranuleId) -> Result<u64>,
    {
        #[cfg(feature = "transaction-mvcc")]
        {
            self.ensure_active()?;
            let mut current_version_fn = current_version_fn;
            for granule in self.active_read_granules()? {
                if matches!(
                    granule,
                    GranuleId::VolatileObject { .. }
                        | GranuleId::TData { .. }
                        | GranuleId::TElem { .. }
                ) {
                    self.validate_active_read(granule, current_version_fn(granule)?)?;
                }
            }
            return Ok(());
        }
        #[cfg(not(feature = "transaction-mvcc"))]
        {
            let mut current_version_fn = current_version_fn;
            self.validate_active_read_granules_with(&mut current_version_fn)
        }
    }

    pub(crate) fn active_read_granules(&self) -> Result<Vec<GranuleId>> {
        let transaction = self.active_transaction_required()?;
        #[cfg(feature = "transaction-mvcc")]
        {
            let _ = transaction;
            return Ok(self.read_granules.iter().copied().collect());
        }
        #[cfg(not(feature = "transaction-mvcc"))]
        {
            if self.shared_region_runtime.is_some() {
                return Ok(self.read_granules.iter().copied().collect());
            }
            Ok(self.concurrency.read_granules_for_transaction(transaction))
        }
    }

    pub(crate) fn active_write_granules(&self) -> Result<Vec<GranuleId>> {
        self.active_transaction_required()?;
        Ok(self.write_granules.iter().copied().collect())
    }

    pub(crate) fn validate_active_read(
        &self,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        #[cfg(feature = "transaction-mvcc")]
        if !matches!(
            granule,
            GranuleId::VolatileObject { .. } | GranuleId::TData { .. } | GranuleId::TElem { .. }
        ) {
            self.ensure_active()?;
            return Ok(());
        }
        {
            let transaction = self.active_transaction_required()?;
            let current_version = self.current_version_for_granule(granule, current_version)?;
            self.validate_granule_read_authority(transaction, granule, current_version)
        }
    }

    pub(crate) fn validate_active_write(
        &self,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        let transaction = self.active_transaction_required()?;
        let current_version = self.current_version_for_granule(granule, current_version)?;
        self.validate_granule_write_authority(transaction, granule, current_version)
    }

    pub(crate) fn versioned_granule_version(&self, granule: GranuleId) -> u64 {
        self.granule_versions.get(&granule).copied().unwrap_or(0)
    }

    pub(super) fn current_version_for_granule(
        &self,
        granule: GranuleId,
        backend_version: u64,
    ) -> Result<u64> {
        if concurrency::SINGLE_VERSION_CERTIFICATION
            && let Some(runtime) = &self.shared_region_runtime
        {
            let use_shared_version = !matches!(granule, GranuleId::TMemory { .. })
                || concurrency::SELECTED_POLICY_VALIDATES_READ_VERSIONS
                || runtime.has_shared_file_backed_storage();
            if use_shared_version {
                return runtime.versioned_granule_version(granule);
            }
        }
        if granule_uses_transaction_state_version(granule) {
            if let Some(runtime) = &self.shared_region_runtime {
                runtime.versioned_granule_version(granule)
            } else {
                Ok(self.versioned_granule_version(granule))
            }
        } else {
            Ok(backend_version)
        }
    }

    pub(crate) fn current_object_version_for_granule(
        &self,
        granule: GranuleId,
        object_table: &ObjectTable,
    ) -> Result<u64> {
        let Some(object_id) = object_granule_object_id(granule) else {
            return Ok(0);
        };
        if let Some(runtime) = &self.shared_region_runtime {
            // Directory revisions also advance on first-time promotion and do
            // not identify payload mutations. All single-version policies,
            // including strict 2PL, validate the shared semantic write version.
            #[cfg(not(feature = "transaction-mvcc"))]
            return runtime.versioned_granule_version(granule);
            #[cfg(feature = "transaction-mvcc")]
            {
                if !object_table.is_persistent(object_id)? {
                    return runtime.versioned_granule_version(granule);
                }
                return runtime.persistent_object_directory_version(object_id);
            }
        }
        object_table.version(object_id)
    }

    fn acquire_granule_read_authority(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.acquire_granule_read(transaction, granule, current_version)
        } else {
            self.concurrency
                .acquire_granule_read(transaction, granule, current_version)
        }
    }

    fn acquire_granule_write_authority(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.acquire_granule_write(transaction, granule, current_version)
        } else {
            self.concurrency
                .acquire_granule_write(transaction, granule, current_version)
        }
    }

    #[cfg(feature = "transaction-mvcc")]
    fn acquire_mvcc_granule_write_authority(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<TransactionConflictAction> {
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.acquire_mvcc_granule_write(transaction, granule, current_version)
        } else {
            self.concurrency
                .acquire_mvcc_granule_write(transaction, granule, current_version)
        }
    }

    fn refresh_read_version_authority(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.refresh_read_version(transaction, granule, current_version)
        } else {
            self.concurrency
                .refresh_read_version(transaction, granule, current_version);
            Ok(())
        }
    }

    fn validate_granule_read_authority(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.validate_granule_read(transaction, granule, current_version)
        } else {
            self.concurrency
                .validate_read(transaction, granule, current_version)
        }
    }

    fn validate_granule_write_authority(
        &self,
        transaction: TransactionId,
        granule: GranuleId,
        current_version: u64,
    ) -> Result<()> {
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.validate_granule_write(transaction, granule, current_version)
        } else {
            self.concurrency
                .validate_write(transaction, granule, current_version)
        }
    }

    fn release_transaction_authority(&mut self, transaction: TransactionId) -> Result<()> {
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.release_transaction(transaction)
        } else {
            self.concurrency.timestamps().unregister(transaction);
            self.concurrency.release_transaction_result(transaction)
        }
    }

    /// The priority timestamp of an attempt (wait-die, wound-wait).
    fn concurrency_timestamp(&self, transaction: TransactionId) -> TransactionId {
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.transaction_timestamp(transaction)
        } else {
            self.concurrency.timestamps().timestamp(transaction)
        }
    }

    /// Run `access` with conflict waits deferred to the caller (see
    /// `defer_conflict_waits`). After it returns, `take_deferred_conflict_wait`
    /// reports a wait the caller must complete with
    /// `complete_deferred_conflict_wait` before retrying the access; the
    /// transaction keeps every lock it already holds.
    pub(crate) fn with_deferred_conflict_waits<T>(
        &mut self,
        access: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = core::mem::replace(&mut self.defer_conflict_waits, true);
        let result = access(self);
        self.defer_conflict_waits = previous;
        result
    }

    pub(crate) fn take_deferred_conflict_wait(&mut self) -> Option<(TransactionId, u64)> {
        self.deferred_conflict_wait.take()
    }

    pub(crate) fn complete_deferred_conflict_wait(
        &mut self,
        (holder, epoch): (TransactionId, u64),
    ) -> Result<()> {
        let transaction = self.active_transaction_required()?;
        let runtime = self
            .shared_region_runtime
            .clone()
            .context("a deferred conflict wait requires a shared region runtime")?;
        runtime.wait_for_conflict_holder(transaction, holder, epoch)
    }

    /// Record that the active transaction is about to abort on a
    /// concurrency-control conflict: the next `begin` on this state restarts
    /// with its timestamp. Called by the abort paths that see the error.
    pub(crate) fn note_conflict_restart(&mut self) {
        if !concurrency::SELECTED_POLICY_WAITS || self.conflict_restart_timestamp.is_some() {
            return;
        }
        if let Some(transaction) = self.active {
            self.conflict_restart_timestamp = Some(self.concurrency_timestamp(transaction));
        }
    }

    /// Acquire through the selected policy, blocking on `WouldWait` and
    /// retrying after each wound (wait-die, wound-wait). Other policies make
    /// one attempt, as before. A `WouldWait` on a local (unshared) authority
    /// is returned: its holder can only be on this thread.
    fn acquire_granule_authority_waiting(
        &mut self,
        transaction: TransactionId,
        granule: GranuleId,
        hint_version: u64,
        kind: GranuleAcquireKind,
    ) -> Result<TransactionConflictAction> {
        loop {
            let epoch = self
                .shared_region_runtime
                .as_ref()
                .map(|runtime| runtime.conflict_wait_epoch());
            let current_version = self.current_version_for_granule(granule, hint_version)?;
            let action = match kind {
                GranuleAcquireKind::Read => {
                    self.acquire_granule_read_authority(transaction, granule, current_version)?
                }
                GranuleAcquireKind::Write => {
                    self.acquire_granule_write_authority(transaction, granule, current_version)?
                }
                #[cfg(feature = "transaction-mvcc")]
                GranuleAcquireKind::MvccWrite => self
                    .acquire_mvcc_granule_write_authority(transaction, granule, current_version)?,
            };
            if !concurrency::SELECTED_POLICY_WAITS {
                return Ok(action);
            }
            match action {
                TransactionConflictAction::WouldWait(holder) => {
                    let (Some(runtime), Some(epoch)) = (self.shared_region_runtime.clone(), epoch)
                    else {
                        return Ok(action);
                    };
                    if self.defer_conflict_waits {
                        self.deferred_conflict_wait = Some((holder, epoch));
                        bail!(DEFERRED_CONFLICT_WAIT);
                    }
                    runtime.wait_for_conflict_holder(transaction, holder, epoch)?;
                }
                TransactionConflictAction::AbortOther(victim) => {
                    // A wound: settle the victim (a suspended workspace of this
                    // state, if it is one), refresh what this transaction read,
                    // and retry until no conflicting holder remains.
                    self.discard_conflict_aborted_transaction(Some(victim))?;
                    let current_version =
                        self.current_version_for_granule(granule, hint_version)?;
                    self.refresh_read_version_authority(transaction, granule, current_version)?;
                }
                TransactionConflictAction::Continue => return Ok(action),
            }
        }
    }

    pub(crate) fn commit_transaction_authority(
        &mut self,
        transaction: TransactionId,
    ) -> Result<()> {
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.commit_transaction_result(transaction)
        } else {
            self.concurrency.commit_transaction_result(transaction)
        }
    }

    fn validate_active_read_granules_with<F>(&self, current_version_fn: &mut F) -> Result<()>
    where
        F: FnMut(GranuleId) -> Result<u64>,
    {
        for granule in self.active_read_granules()? {
            let current_version = current_version_fn(granule)?;
            self.validate_active_read(granule, current_version)?;
        }
        Ok(())
    }

    fn validate_active_writes_with<F>(&self, current_version_fn: &mut F) -> Result<()>
    where
        F: FnMut(GranuleId) -> Result<u64>,
    {
        let transaction = self.active_transaction_required()?;
        for granule in self.active_write_granules()? {
            let current_version = current_version_fn(granule)?;
            let current_version = if concurrency::SINGLE_VERSION_CERTIFICATION
                && self.shared_region_runtime.is_some()
            {
                self.current_version_for_granule(granule, current_version)?
            } else {
                current_version
            };
            self.validate_granule_write_authority(transaction, granule, current_version)?;
        }
        Ok(())
    }

    fn take_shared_conflict_aborted_transaction(&self, transaction: TransactionId) -> Result<bool> {
        let Some(runtime) = &self.shared_region_runtime else {
            return Ok(false);
        };
        runtime.take_conflict_aborted_transaction(transaction)
    }

    pub(crate) fn begin_terminal_commit(&mut self) -> Result<()> {
        self.ensure_active()?;
        if self.terminal_commit_active {
            return Ok(());
        }
        match self.try_begin_terminal_commit() {
            Ok(()) => Ok(()),
            Err(error) if Self::is_conflict_aborted_error(&error) => {
                self.active_conflict_aborted = true;
                self.fail_active_conflict_aborted_without_object_cleanup()
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn begin_terminal_commit_with_object_cleanup(
        &mut self,
        object_table: &mut ObjectTable,
    ) -> Result<()> {
        self.ensure_active()?;
        if self.terminal_commit_active {
            return Ok(());
        }
        match self.try_begin_terminal_commit() {
            Ok(()) => Ok(()),
            Err(error) if Self::is_conflict_aborted_error(&error) => {
                self.active_conflict_aborted = true;
                self.fail_active_conflict_aborted_with_object_cleanup(object_table)
            }
            Err(error) => Err(error),
        }
    }

    fn try_begin_terminal_commit(&mut self) -> Result<()> {
        self.suppress_mutator();
        let transaction = self.active_transaction_required()?;
        if self.active_conflict_aborted {
            bail!("transaction was conflict-aborted by another transaction");
        }
        let Some(runtime) = &self.shared_region_runtime else {
            self.terminal_commit_active = true;
            return Ok(());
        };
        runtime.begin_terminal_commit(transaction)?;
        self.terminal_commit_active = true;
        Ok(())
    }

    fn fail_active_conflict_aborted_without_object_cleanup(&mut self) -> Result<()> {
        if self.allocated_objects.is_empty()
            && self.pending_conflict_aborted_allocated_objects.is_empty()
        {
            return Self::combine_results(
                Err(crate::format_err!(
                    "transaction was conflict-aborted by another transaction"
                )),
                self.finish_active_conflict_aborted_without_object_cleanup(),
                "failed to clean up conflict-aborted transaction",
            );
        }
        bail!(
            "transaction was conflict-aborted by another transaction and requires object-aware cleanup for allocated objects"
        )
    }

    fn fail_active_conflict_aborted_with_object_cleanup(
        &mut self,
        object_table: &mut ObjectTable,
    ) -> Result<()> {
        Self::combine_results(
            Err(crate::format_err!(
                "transaction was conflict-aborted by another transaction"
            )),
            self.abort_allocated_objects(object_table),
            "failed to clean up conflict-aborted transaction",
        )
    }

    fn finish_active_conflict_aborted_without_object_cleanup(&mut self) -> Result<()> {
        SelectedAddressing::abort_outcome(self)?;
        self.retry_post_commit_linear_undo_retirement();
        let result = self.bump_active_versioned_write_granules();
        Self::combine_results(
            result,
            self.clear_active(),
            "failed to clear conflict-aborted transaction",
        )
    }

    fn is_conflict_aborted_error(error: &impl core::fmt::Display) -> bool {
        error
            .to_string()
            .contains("transaction was conflict-aborted by another transaction")
    }

    fn handle_conflict_action(&mut self, action: TransactionConflictAction) -> Result<()> {
        if let Some(owner) = action.would_wait_owner() {
            bail!(
                "transaction conflict would wait for transaction {}",
                owner.as_raw()
            );
        }
        self.discard_conflict_aborted_transaction(action.aborted_transaction())
    }

    pub(super) fn discard_conflict_aborted_transaction(
        &mut self,
        transaction: Option<TransactionId>,
    ) -> Result<()> {
        let Some(transaction) = transaction else {
            return Ok(());
        };
        if let Some(mut workspace) = self.suspended.remove(&transaction) {
            let mut result = self
                .take_shared_conflict_aborted_transaction(transaction)
                .map(|_| ());
            self.pending_conflict_aborted_allocated_objects
                .extend(workspace.allocated_objects.iter().rev().copied());
            result = Self::combine_results(
                result,
                self.bump_versioned_granules(workspace.write_granules.iter().copied()),
                "failed to bump conflict-aborted transaction granule versions",
            );
            Self::finish_workspace_snapshot(&mut workspace, result)?;
        }
        Ok(())
    }

    pub(crate) fn drain_conflict_aborted_allocated_objects(
        &mut self,
        object_table: &mut ObjectTable,
    ) -> Result<bool> {
        let pending = mem::take(&mut self.pending_conflict_aborted_allocated_objects);
        let mut freed = false;
        for (index, object_id) in pending.iter().copied().enumerate() {
            if let Err(error) = object_table.free(object_id) {
                self.pending_conflict_aborted_allocated_objects
                    .extend(pending[index..].iter().copied());
                return Err(error);
            }
            freed = true;
        }
        Ok(freed)
    }

    pub(super) fn ensure_no_pending_conflict_aborted_allocated_objects(&self) -> Result<()> {
        ensure!(
            self.pending_conflict_aborted_allocated_objects.is_empty(),
            "generic transaction terminal path requires object-aware cleanup for conflict-aborted allocated objects"
        );
        Ok(())
    }

    pub(super) fn ensure_no_active_allocated_objects_for_generic_abort(&self) -> Result<()> {
        ensure!(
            self.allocated_objects.is_empty(),
            "generic transaction abort requires object-aware cleanup for allocated objects"
        );
        Ok(())
    }

    pub(super) fn bump_active_versioned_write_granules(&mut self) -> Result<()> {
        let granules = self.write_granules.iter().copied().collect::<Vec<_>>();
        self.bump_versioned_granules(granules)
    }

    pub(super) fn bump_versioned_granules<I>(&mut self, granules: I) -> Result<()>
    where
        I: IntoIterator<Item = GranuleId>,
    {
        if let Some(runtime) = &self.shared_region_runtime {
            return runtime.bump_versioned_granules(granules);
        }
        let updates = granules
            .into_iter()
            .filter(|granule| granule_uses_transaction_state_version(*granule))
            .map(|granule| {
                let version = self
                    .granule_versions
                    .get(&granule)
                    .copied()
                    .unwrap_or(0)
                    .checked_add(1)
                    .context("transaction granule version overflow")?;
                Ok((granule, version))
            })
            .collect::<Result<Vec<_>>>()?;
        for (granule, version) in updates {
            self.granule_versions.insert(granule, version);
        }
        Ok(())
    }

    pub(crate) fn complete_commit(&mut self) -> Result<()> {
        let transaction = self.active_transaction_required()?;
        self.begin_terminal_commit()?;
        self.ensure_no_pending_conflict_aborted_allocated_objects()?;
        self.retry_post_commit_linear_undo_retirement();
        self.bump_active_versioned_write_granules()?;
        self.finish_commit_after_policy_hook(transaction)
    }

    pub(crate) fn complete_commit_with_persistent_root_delta(
        &mut self,
        delta: PersistentRootDelta,
    ) -> Result<()> {
        // Cleanup can release the active publication before reporting an error.
        // Retain its binding until the complete installation outcome is known.
        let acknowledged = self
            .active_publication
            .as_ref()
            .filter(|p| p.phase == PublicationPhase::CommitAcknowledged)
            .map(|p| p.binding.clone());
        #[allow(unused_mut)]
        let mut result = self.complete_commit_with_persistent_root_delta_impl(delta);
        #[cfg(test)]
        if result.is_ok()
            && acknowledged.is_some()
            && self.take_single_version_post_lp_fault_for_test(true)
        {
            result = Err(crate::format_err!(
                "injected single-version post-LP cleanup failure"
            ));
        }
        if result.is_err()
            && let Some(binding) = acknowledged
        {
            self.publication_recovery_required = true;
            replace_current_thread_transaction(None);
            return Self::combine_results(
                result,
                binding.mark_recovery_required(),
                "failed to quarantine committed cleanup; recovery required",
            );
        }
        result
    }

    #[cfg(test)]
    pub(crate) fn fail_single_version_post_lp_for_test(&mut self, after_cleanup: bool) {
        self.single_version_post_lp_fault = if after_cleanup { 2 } else { 1 };
    }

    #[cfg(test)]
    pub(crate) fn take_single_version_post_lp_fault_for_test(
        &mut self,
        after_cleanup: bool,
    ) -> bool {
        if self.single_version_post_lp_fault == if after_cleanup { 2 } else { 1 } {
            self.single_version_post_lp_fault = 0;
            true
        } else {
            false
        }
    }

    fn complete_commit_with_persistent_root_delta_impl(
        &mut self,
        delta: PersistentRootDelta,
    ) -> Result<()> {
        let transaction = self.active_transaction_required()?;
        self.begin_terminal_commit()?;
        self.ensure_no_pending_conflict_aborted_allocated_objects()?;
        self.retry_post_commit_linear_undo_retirement();
        if self.shared_region_runtime.is_some() {
            self.commit_shared_persistent_root_delta_before_complete_commit(delta)?;
            self.bump_active_versioned_write_granules()?;
            self.finish_commit_after_policy_hook(transaction)?;
            return Ok(());
        }
        self.bump_active_versioned_write_granules()?;
        self.finish_commit_after_policy_hook(transaction)?;
        self.apply_committed_persistent_root_delta(delta)?;
        Ok(())
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn prepare_mvcc_root_commit_completion(
        &mut self,
        delta: PersistentRootDelta,
    ) -> Result<()> {
        self.begin_terminal_commit()?;
        self.ensure_no_pending_conflict_aborted_allocated_objects()?;
        self.retry_post_commit_linear_undo_retirement();
        if self.shared_region_runtime.is_some() {
            self.commit_shared_persistent_root_delta_before_complete_commit(delta)?;
        } else {
            self.apply_committed_persistent_root_delta(delta)?;
        }
        Ok(())
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn prepare_mvcc_version_commit_completion(&mut self) -> Result<()> {
        self.begin_terminal_commit()?;
        self.ensure_no_pending_conflict_aborted_allocated_objects()?;
        self.bump_active_versioned_write_granules()
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn finish_mvcc_commit_cleanup(&mut self) -> Result<()> {
        let transaction = self.active_transaction_required()?;
        self.finish_commit_after_policy_hook(transaction)
    }

    fn finish_commit_after_policy_hook(&mut self, transaction: TransactionId) -> Result<()> {
        self.ensure_publication_outcome_known()?;
        let result = self.commit_transaction_authority(transaction);
        if result.is_ok() {
            self.committed_segment_drops
                .extend(self.staged_segment_drops.iter().copied());
        }
        Self::combine_results(
            result,
            self.clear_active(),
            "failed to clear committed transaction",
        )
    }

    pub(crate) fn staged_persistent_table_snapshots(
        &self,
    ) -> impl Iterator<Item = (TableElementKey, TableElementSnapshot)> + '_ {
        self.staged_table_elements
            .iter()
            .map(|(key, value)| (*key, *value))
    }

    pub(crate) fn staged_persistent_globals(
        &self,
    ) -> impl Iterator<Item = (GranuleId, GlobalSnapshot)> + '_ {
        self.staged_globals
            .iter()
            .filter(|(key, _)| Self::global_is_persistent(**key))
            .map(|(key, value)| (*key, *value))
    }

    pub(crate) fn staged_extern_object_root(
        &self,
        objects: &ObjectTable,
        value: GlobalSnapshot,
    ) -> Result<Option<ObjectId>> {
        match value {
            GlobalSnapshot::ExternalizedRef { inner, .. } => {
                self.persistent_object_id_for_transaction_snapshot_after_promotion(objects, inner)
            }
            GlobalSnapshot::RootedExtern {
                inner: Some(inner), ..
            } => self.persistent_object_id_for_transaction_snapshot_after_promotion(objects, inner),
            #[cfg(feature = "transaction-mvcc")]
            GlobalSnapshot::ExternalizedObjectRoot { inner, .. } => Ok(Some(inner)),
            #[cfg(feature = "transaction-mvcc")]
            GlobalSnapshot::ExternalizedObjectRef { inner, .. } => Ok(Some(inner)),
            _ => Ok(None),
        }
    }

    pub(crate) fn ensure_persistent_extern_leaf_supported(&self) -> Result<()> {
        ensure!(
            self.durable_log.is_volatile(),
            "native persistent extern leaf roots are unsupported"
        );
        Ok(())
    }
    pub(crate) fn staged_records(&self) -> Result<Vec<StagedRecord>> {
        self.ensure_active()?;
        let mut records = Vec::new();
        for (key, &value) in &self.staged_globals {
            let GranuleId::TGlobal {
                instance,
                global_index,
                ..
            } = *key
            else {
                bail!("staged global map contains non-global key");
            };
            records.push(StagedRecord::Global {
                owner_instance: granule_owner_instance(instance),
                global_index,
                value,
            });
        }
        for (key, bytes) in &self.staged_granules {
            let GranuleId::TMemory {
                instance,
                memory_index,
                granule_index,
            } = *key
            else {
                bail!("staged granule map contains non-memory key");
            };
            records.push(StagedRecord::MemoryGranule {
                owner_instance: granule_owner_instance(instance),
                memory_index,
                granule_index,
                bytes: bytes.clone(),
            });
        }
        for (key, &new_pages) in &self.staged_memory_sizes {
            let GranuleId::TMemorySize {
                instance,
                memory_index,
            } = *key
            else {
                bail!("staged memory size map contains non-size key");
            };
            records.push(StagedRecord::MemorySize {
                owner_instance: granule_owner_instance(instance),
                memory_index,
                new_pages,
            });
        }
        for (key, &new_elements) in &self.staged_table_sizes {
            let GranuleId::TTableSize {
                instance,
                table_index,
            } = *key
            else {
                bail!("staged table size map contains non-table-size key");
            };
            records.push(StagedRecord::TableSize {
                owner_instance: granule_owner_instance(instance),
                table_index,
                new_elements,
            });
        }
        for (key, &value) in &self.staged_table_elements {
            records.push(StagedRecord::TableElement {
                owner_instance: granule_owner_instance(key.instance),
                table_index: key.table_index,
                element_index: key.element_index,
                value,
            });
        }
        Ok(records)
    }

    pub(crate) fn abort(&mut self) -> Result<()> {
        self.ensure_active()?;
        SelectedAddressing::abort_outcome(self)?;
        self.ensure_no_pending_conflict_aborted_allocated_objects()?;
        self.ensure_no_active_allocated_objects_for_generic_abort()?;
        self.active_conflict_aborted = false;
        let transaction = self.active_transaction_required()?;
        self.retry_post_commit_linear_undo_retirement();
        let mut result = self
            .take_shared_conflict_aborted_transaction(transaction)
            .map(|_| ());
        result = Self::combine_results(
            result,
            self.bump_active_versioned_write_granules(),
            "failed to bump aborted transaction granule versions",
        );
        Self::combine_results(
            result,
            self.clear_active(),
            "failed to clear aborted transaction",
        )
    }

    pub(crate) fn record_allocated_object(&mut self, object_id: ObjectId) -> Result<bool> {
        self.ensure_active()?;
        if self.allocated_objects.contains(&object_id) {
            return Ok(false);
        }
        self.allocated_objects.push(object_id);
        Ok(true)
    }

    pub(crate) fn allocate_transaction_local_struct(
        &mut self,
        fields: Vec<ObjectValue>,
        runtime_type_index: Option<VMSharedTypeIndex>,
    ) -> Result<ObjectId> {
        self.ensure_active()?;
        let object = self
            .local_object_table
            .allocate_struct(fields, runtime_type_index)?;
        self.assign_checked_local_type_layout(object, runtime_type_index)?;
        Ok(object)
    }

    pub(crate) fn allocate_transaction_local_array(
        &mut self,
        elements: Vec<ObjectValue>,
        runtime_type_index: Option<VMSharedTypeIndex>,
    ) -> Result<ObjectId> {
        self.ensure_active()?;
        let object = self
            .local_object_table
            .allocate_array(elements, runtime_type_index)?;
        self.assign_checked_local_type_layout(object, runtime_type_index)?;
        Ok(object)
    }

    fn assign_checked_local_type_layout(
        &mut self,
        object: ObjectId,
        runtime_type_index: Option<VMSharedTypeIndex>,
    ) -> Result<()> {
        if self.checked_module_layouts.is_empty() {
            return Ok(());
        }
        let runtime =
            runtime_type_index.context("checked persistent object has no runtime type")?;
        let layout = self
            .checked_module_layouts
            .get(&runtime)
            .context("persistent object type is outside the checked module")?;
        self.local_object_table
            .slots
            .get_mut(&object)
            .context("new transaction-local object is missing")?
            .type_layout_id = layout.get();
        Ok(())
    }

    pub(crate) fn transaction_ref_handle_for_object_id_avoiding<F>(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        is_reserved_live_ref_raw: F,
    ) -> Result<TransactionRefBits>
    where
        F: Fn(u32) -> bool,
    {
        if let Some(raw) =
            SelectedAddressing::persistent_reference_for_object(self, object_table, object_id)?
        {
            return Ok(raw);
        }
        let handle = self.volatile_handle_for_object_id_avoiding(
            object_table,
            object_id,
            is_reserved_live_ref_raw,
        )?;
        SelectedAddressing::encode_volatile(handle)
    }

    pub(crate) fn known_object_id_for_transaction_ref_handle(
        &self,
        object_table: &ObjectTable,
        handle: TransactionRefBits,
    ) -> Option<ObjectId> {
        self.object_id_for_transaction_ref_handle(object_table, handle)
            .ok()
    }

    pub(crate) fn object_id_for_transaction_ref_handle(
        &self,
        object_table: &ObjectTable,
        handle: TransactionRefBits,
    ) -> Result<ObjectId> {
        SelectedAddressing::object_id_for_ref(self, object_table, handle)
    }

    fn volatile_handle_for_object_id_avoiding<F>(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        is_reserved_live_ref_raw: F,
    ) -> Result<u32>
    where
        F: Fn(u32) -> bool,
    {
        if self.local_object_table.contains(object_id) {
            if let Some(handle) = self
                .local_object_table
                .known_transaction_ref_handle_for_object_id(object_id)?
            {
                ensure!(
                    !is_reserved_live_ref_raw(handle),
                    "transaction object ref handle collides with registered live ref"
                );
                ensure!(
                    object_table
                        .known_object_id_for_transaction_ref_handle(handle)
                        .is_none(),
                    "transaction object ref handle collides with registered live ref"
                );
                ensure!(
                    object_table
                        .known_object_id_for_live_gc_ref_bridge(handle)
                        .is_none(),
                    "transaction object ref handle collides with registered live ref"
                );
                return Ok(handle);
            }

            let handle = object_table.reserve_transaction_ref_handle_avoiding(|raw| {
                is_reserved_live_ref_raw(raw)
                    || self
                        .local_object_table
                        .known_object_id_for_transaction_ref_handle(raw)
                        .is_some()
            })?;
            self.local_object_table
                .associate_transaction_ref_handle_for_object_id(handle, object_id)?;
            return Ok(handle);
        }
        object_table
            .transaction_ref_handle_for_object_id_avoiding(object_id, is_reserved_live_ref_raw)
    }

    pub(crate) fn known_object_id_for_volatile_handle(
        &self,
        object_table: &ObjectTable,
        handle: u32,
    ) -> Option<ObjectId> {
        self.local_object_table
            .known_object_id_for_transaction_ref_handle(handle)
            .or_else(|| object_table.known_object_id_for_transaction_ref_handle(handle))
    }

    pub(crate) fn object_id_for_live_bridge_transaction_ref_raw(
        &self,
        object_table: &ObjectTable,
        raw_ref: u32,
    ) -> Result<ObjectId> {
        ensure!(raw_ref != 0, "transactional object cannot use null ref");
        if let Some(object_id) = self.known_object_id_for_volatile_handle(object_table, raw_ref) {
            return Ok(object_id);
        }
        object_table.object_id_for_live_bridge_transaction_ref_raw(raw_ref)
    }

    pub(crate) fn known_persistent_object_id_for_transaction_ref_handle(
        &self,
        object_table: &ObjectTable,
        handle: TransactionRefBits,
    ) -> Result<Option<ObjectId>> {
        let object = self.object_id_for_transaction_ref_handle(object_table, handle)?;
        if self.local_object_table.contains(object) {
            return Ok(None);
        }
        Ok(object_table.is_persistent(object)?.then_some(object))
    }

    pub(crate) fn object_kind(
        &self,
        object_table: &ObjectTable,
        object_id: ObjectId,
    ) -> Result<ObjectKind> {
        if self.local_object_table.contains(object_id) {
            return self.local_object_table.kind(object_id);
        }
        object_table.kind(object_id)
    }

    pub(crate) fn runtime_type_index(
        &self,
        object_table: &ObjectTable,
        object_id: ObjectId,
    ) -> Result<Option<VMSharedTypeIndex>> {
        if self.local_object_table.contains(object_id) {
            return self.local_object_table.runtime_type_index(object_id);
        }
        object_table.runtime_type_index(object_id)
    }

    /// Whether this transaction owns any transaction-local object. Without
    /// one, escape preservation cannot retain anything: finalization only
    /// materializes local objects reachable from escaped roots.
    pub(crate) fn has_transaction_local_objects(&self) -> bool {
        !self.local_object_table.slots.is_empty()
            || !self
                .local_object_table
                .transaction_ref_handles_to_objects
                .is_empty()
    }

    pub(crate) fn preserve_transaction_object(&mut self, object: ObjectId) -> Result<()> {
        self.ensure_active()?;
        self.escaped_objects.insert(object);
        Ok(())
    }

    /// Mark the transaction-local object a transaction ref handle names as
    /// escaping, so the commit retains it: finalization installs it as a
    /// shared object and re-associates the handle. A word that names no local
    /// object (a shared or persistent object, i31, an extern bridge, a stale
    /// handle) is left alone: a local object reachable from a shared one is
    /// reached through a staged write, which finalization traverses anyway.
    pub(crate) fn preserve_local_object_for_handle(&mut self, handle: u32) {
        if self.active.is_none() {
            return;
        }
        if let Some(object) = self
            .local_object_table
            .known_object_id_for_transaction_ref_handle(handle)
        {
            self.escaped_objects.insert(object);
        }
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn has_staged_object_payloads(&self) -> bool {
        !self.staged_objects.is_empty()
    }

    #[cfg(not(feature = "transaction-mvcc"))]
    pub(crate) fn can_commit_without_publication(&self) -> Result<bool> {
        self.ensure_active()?;
        Ok(self.write_granules.is_empty()
            && self.staged_objects.is_empty()
            && self.allocated_objects.is_empty()
            && self.active_publication.is_none()
            && self.staged_records()?.is_empty())
    }

    pub(crate) fn finalize_transaction_local_objects_after_promotion(
        &mut self,
        object_table: &mut ObjectTable,
    ) -> Result<()> {
        self.ensure_active()?;

        let mut pending = self.escaped_objects.iter().copied().collect::<Vec<_>>();
        for &object in self.staged_objects.keys() {
            if !self.local_object_table.contains(object) && !object_table.is_persistent(object)? {
                pending.push(object);
            }
        }
        let mut visited = BTreeSet::new();
        let mut retained = BTreeMap::new();
        while let Some(object) = pending.pop() {
            if !visited.insert(object) || self.promoted_objects.contains_key(&object) {
                continue;
            }
            let payload = if let Some(slot) = self.local_object_table.slot(object).cloned() {
                let payload = self
                    .staged_objects
                    .get(&object)
                    .map(|record| record.payload().clone())
                    .unwrap_or_else(|| slot.payload.clone());
                let shared = object_table.allocate_workspace_shared_payload_with_type_layout_id(
                    ObjectPayload::default_for_kind(slot.kind)?,
                    TypeLayoutId::new(slot.type_layout_id)
                        .context("escaped object source layout id cannot be zero")?,
                )?;
                self.record_allocated_object(shared)?;
                if let Some(runtime_type_index) = slot.runtime_type_index {
                    object_table.set_runtime_type_index(shared, runtime_type_index)?;
                }
                retained.insert(object, (shared, payload.clone()));
                payload
            } else {
                if object_table.is_persistent(object)? {
                    continue;
                }
                self.staged_objects
                    .get(&object)
                    .map(|record| record.payload().clone())
                    .map(Ok)
                    .unwrap_or_else(|| object_table.payload(object))?
            };
            let values = match payload {
                ObjectPayload::Struct(values) | ObjectPayload::Array(values) => values,
            };
            pending.extend(values.into_iter().filter_map(|value| match value {
                ObjectValue::Ref(Some(object)) => Some(object),
                _ => None,
            }));
        }
        let mut remap = self.promoted_objects.clone();
        remap.extend(
            retained
                .iter()
                .map(|(&source, (shared, _))| (source, *shared)),
        );
        for (shared, mut payload) in retained.values().cloned() {
            remap_object_payload_refs(&mut payload, &remap);
            self.staged_objects
                .insert(shared, StagedObjectRecord::new(payload));
        }
        for record in self.staged_objects.values_mut() {
            remap_object_payload_refs(&mut record.payload, &remap);
        }

        let local_handles = self
            .local_object_table
            .transaction_ref_handles_to_objects
            .clone();
        let local_object_ids = self
            .local_object_table
            .slots
            .keys()
            .copied()
            .collect::<Vec<_>>();

        for (handle, local_id) in local_handles {
            let Some(target) = remap.get(&local_id).copied() else {
                continue;
            };
            ensure!(
                self.allocated_objects.contains(&target),
                "escaped transaction-local handle target was not recorded as allocated"
            );
            object_table.associate_transaction_ref_handle_for_object_id(handle, target)?;
        }

        for local_id in local_object_ids {
            self.staged_objects.remove(&local_id);
        }
        self.local_object_table = TransactionLocalObjectTable::default();
        self.escaped_objects.clear();

        Ok(())
    }

    /// Materializes transaction-local aggregates before changing the active
    /// transaction workspace.
    ///
    /// The reference interpreter allocates transactional aggregates in the
    /// shared runtime heap and changes only their granule ownership when a
    /// spectest scheduler switches transaction IDs. Wasmtime normally keeps
    /// newly allocated aggregates workspace-local until they need persistent
    /// publication. A workspace switch is another escape boundary: install
    /// the graph as volatile shared objects, retain its raw handles and runtime
    /// types, and leave durable publication to the ordinary reachability path.
    pub(crate) fn materialize_transaction_local_objects_for_workspace_switch(
        &mut self,
        object_table: &mut ObjectTable,
    ) -> Result<bool> {
        if self.active.is_none() {
            return Ok(false);
        }
        self.ensure_active()?;
        if self.local_object_table.is_empty() {
            return Ok(false);
        }

        let local_slots = self
            .local_object_table
            .slots
            .iter()
            .map(|(&object_id, slot)| (object_id, slot.clone()))
            .collect::<Vec<_>>();
        let local_handles = self
            .local_object_table
            .transaction_ref_handles_to_objects
            .clone();
        let local_read_permissions = self.local_object_table.read_permissions.clone();
        let local_write_permissions = self.local_object_table.write_permissions.clone();
        let mut remap = BTreeMap::new();
        let mut allocated = Vec::with_capacity(local_slots.len());
        let mut staged_objects = BTreeMap::new();

        let materialize = (|| {
            for (local_id, slot) in &local_slots {
                let type_layout_id = TypeLayoutId::new(slot.type_layout_id)
                    .context("transaction-local object type layout id cannot be zero")?;
                let shared = object_table.allocate_workspace_shared_payload_with_type_layout_id(
                    ObjectPayload::default_for_kind(slot.kind)?,
                    type_layout_id,
                )?;
                allocated.push(shared);
                if let Some(runtime_type_index) = slot.runtime_type_index {
                    object_table.set_runtime_type_index(shared, runtime_type_index)?;
                }
                remap.insert(*local_id, shared);
            }

            for (&handle, &local_id) in &local_handles {
                let shared = remap
                    .get(&local_id)
                    .copied()
                    .context("transaction-local handle referred to missing local object")?;
                object_table.associate_transaction_ref_handle_for_object_id(handle, shared)?;
            }

            for (local_id, slot) in &local_slots {
                let shared = remap
                    .get(local_id)
                    .copied()
                    .context("transaction-local object was not materialized")?;
                let mut payload = slot.payload.clone();
                remap_object_payload_refs(&mut payload, &remap);
                object_table.update_payload(shared, payload)?;
            }

            for (&object_id, record) in &self.staged_objects {
                let object_id = remap.get(&object_id).copied().unwrap_or(object_id);
                let mut payload = record.payload().clone();
                remap_object_payload_refs(&mut payload, &remap);
                ensure!(
                    staged_objects
                        .insert(object_id, StagedObjectRecord::new(payload))
                        .is_none(),
                    "workspace object materialization produced duplicate staged object ids"
                );
            }

            let write_materialized = self
                .staged_objects
                .keys()
                .filter_map(|object_id| remap.get(object_id).copied())
                .chain(
                    local_write_permissions
                        .iter()
                        .filter_map(|object_id| remap.get(object_id).copied()),
                )
                .collect::<BTreeSet<_>>();
            let read_materialized = local_read_permissions
                .iter()
                .filter_map(|object_id| remap.get(object_id).copied())
                .filter(|object_id| !write_materialized.contains(object_id))
                .collect::<Vec<_>>();
            for object_id in read_materialized {
                self.acquire_object_read(object_table, object_id)?;
            }
            for object_id in write_materialized {
                self.acquire_object_write(object_table, object_id)?;
            }

            Ok(())
        })();
        if let Err(error) = materialize {
            let mut cleanup = Ok(());
            for object_id in allocated.into_iter().rev() {
                cleanup = Self::combine_results(
                    cleanup,
                    object_table.free(object_id).map(|_| ()),
                    "failed to free volatile object after workspace materialization failure",
                );
            }
            return Self::combine_results(
                Err(error),
                cleanup,
                "failed to roll back workspace object materialization",
            );
        }

        self.staged_objects = staged_objects;
        self.escaped_objects = self
            .escaped_objects
            .iter()
            .map(|object| remap.get(object).copied().unwrap_or(*object))
            .collect();
        self.promoted_objects = self
            .promoted_objects
            .iter()
            .map(|(&source, &promoted)| (remap.get(&source).copied().unwrap_or(source), promoted))
            .collect();
        self.local_object_table = TransactionLocalObjectTable::default();
        Ok(true)
    }

    pub(crate) fn abort_allocated_objects(&mut self, object_table: &mut ObjectTable) -> Result<()> {
        self.ensure_active()?;
        SelectedAddressing::abort_outcome(self)?;
        self.active_conflict_aborted = false;
        let transaction = self.active_transaction_required()?;
        self.retry_post_commit_linear_undo_retirement();
        let mut result = self
            .take_shared_conflict_aborted_transaction(transaction)
            .map(|_| ());
        result = Self::combine_results(
            result,
            self.drain_conflict_aborted_allocated_objects(object_table)
                .map(|_| ()),
            "failed to drain conflict-aborted transaction objects",
        );
        let allocated = self
            .allocated_objects
            .iter()
            .rev()
            .copied()
            .collect::<Vec<_>>();
        for (index, object_id) in allocated.iter().copied().enumerate() {
            if let Err(error) = object_table.free(object_id) {
                self.pending_conflict_aborted_allocated_objects
                    .extend(allocated[index..].iter().copied());
                result = Self::combine_results(
                    result,
                    Err(error),
                    "failed to free an aborted transaction object",
                );
                break;
            }
        }
        result = Self::combine_results(
            result,
            self.bump_active_versioned_write_granules(),
            "failed to bump aborted transaction granule versions",
        );
        Self::combine_results(
            result,
            self.clear_active(),
            "failed to clear aborted transaction",
        )
    }

    pub(crate) fn fail_allocated_objects(&mut self, object_table: &mut ObjectTable) -> Result<()> {
        self.fail_allocated_objects_with_code(object_table, 0)
    }

    pub(crate) fn fail_allocated_objects_with_code(
        &mut self,
        object_table: &mut ObjectTable,
        code: u32,
    ) -> Result<()> {
        self.abort_allocated_objects(object_table)?;
        self.failed = true;
        self.failure_code = code;
        Ok(())
    }

    pub(crate) fn fail(&mut self) -> Result<()> {
        self.abort()
    }

    pub(crate) fn fail_structured(&mut self) -> Result<()> {
        self.fail_structured_with_code(0)
    }

    pub(crate) fn fail_structured_with_code(&mut self, code: u32) -> Result<()> {
        self.abort()?;
        self.failed = true;
        self.failure_code = code;
        Ok(())
    }

    pub(crate) fn stage_memory_size(&mut self, memory_index: u32, new_pages: u64) -> Result<bool> {
        self.stage_memory_size_owned(None, memory_index, new_pages)
    }

    pub(crate) fn stage_memory_size_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        new_pages: u64,
    ) -> Result<bool> {
        self.ensure_active()?;
        self.acquire_granule_write(memory_size_granule_id(owner_instance, memory_index), 0)?;
        Ok(self
            .staged_memory_sizes
            .insert(
                memory_size_granule_id(owner_instance, memory_index),
                new_pages,
            )
            .is_none())
    }

    pub(crate) fn staged_memory_size_owned(
        &self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
    ) -> Option<u64> {
        self.staged_memory_sizes
            .get(&memory_size_granule_id(owner_instance, memory_index))
            .copied()
    }

    pub(crate) fn stage_global(
        &mut self,
        global_index: u32,
        value: GlobalSnapshot,
    ) -> Result<bool> {
        self.stage_global_owned(None, global_index, value)
    }

    pub(crate) fn stage_global_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        global_index: u32,
        value: GlobalSnapshot,
    ) -> Result<bool> {
        self.ensure_active()?;
        let key = self.global_granule_id(owner_instance, global_index);
        self.acquire_granule_write(key, 0)?;
        Ok(self.staged_globals.insert(key, value).is_none())
    }

    pub(crate) fn staged_global_owned(
        &self,
        owner_instance: Option<InstanceId>,
        global_index: u32,
    ) -> Option<GlobalSnapshot> {
        self.staged_globals
            .get(&self.global_granule_id(owner_instance, global_index))
            .copied()
    }

    pub(crate) fn acquire_tdata_read_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        data_index: u32,
    ) -> Result<bool> {
        let granule = tdata_granule_id(owner_instance, data_index);
        self.acquire_granule_read(granule, 0)?;
        Ok(self.staged_segment_drops.contains(&granule)
            || self.committed_segment_drops.contains(&granule))
    }

    pub(crate) fn stage_tdata_drop_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        data_index: u32,
    ) -> Result<bool> {
        let granule = tdata_granule_id(owner_instance, data_index);
        self.acquire_granule_write(granule, 0)?;
        Ok(self.staged_segment_drops.insert(granule))
    }

    pub(crate) fn acquire_tdata_write_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        data_index: u32,
    ) -> Result<bool> {
        let granule = tdata_granule_id(owner_instance, data_index);
        self.acquire_granule_write(granule, 0)
    }

    pub(crate) fn acquire_telem_read_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        elem_index: u32,
    ) -> Result<bool> {
        let granule = telem_granule_id(owner_instance, elem_index);
        self.acquire_granule_read(granule, 0)?;
        Ok(self.staged_segment_drops.contains(&granule)
            || self.committed_segment_drops.contains(&granule))
    }

    pub(crate) fn stage_telem_drop_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        elem_index: u32,
    ) -> Result<bool> {
        let granule = telem_granule_id(owner_instance, elem_index);
        self.acquire_granule_write(granule, 0)?;
        Ok(self.staged_segment_drops.insert(granule))
    }

    pub(crate) fn stage_table_element_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        element_index: u64,
        value: TableElementSnapshot,
    ) -> Result<bool> {
        self.ensure_active()?;
        self.acquire_table_granule_write_owned(owner_instance, table_index, element_index, 0)?;
        Ok(self
            .staged_table_elements
            .insert(
                table_element_key(owner_instance, table_index, element_index),
                value,
            )
            .is_none())
    }

    pub(crate) fn staged_table_element_owned(
        &self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        element_index: u64,
    ) -> Option<TableElementSnapshot> {
        self.staged_table_elements
            .get(&table_element_key(
                owner_instance,
                table_index,
                element_index,
            ))
            .copied()
    }

    pub(crate) fn stage_table_size_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        new_elements: u64,
    ) -> Result<bool> {
        self.ensure_active()?;
        self.acquire_table_size_write_owned(owner_instance, table_index, 0)?;
        Ok(self
            .staged_table_sizes
            .insert(
                table_size_granule_id(owner_instance, table_index),
                new_elements,
            )
            .is_none())
    }

    pub(crate) fn staged_table_size_owned(
        &self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
    ) -> Option<u64> {
        self.staged_table_sizes
            .get(&table_size_granule_id(owner_instance, table_index))
            .copied()
    }

    pub(crate) fn stage_memory_granule(
        &mut self,
        memory_index: u32,
        granule_index: u64,
        bytes: Vec<u8>,
    ) -> Result<bool> {
        self.ensure_active()?;
        let key = memory_granule_id_from_u64(None, memory_index, granule_index);
        self.acquire_granule_write(key, 0)?;
        Ok(self.staged_granules.insert(key, bytes).is_none())
    }

    pub(crate) fn stage_memory_write(
        &mut self,
        memory_index: u32,
        addr: u64,
        bytes: &[u8],
        backing: &[u8],
    ) -> Result<()> {
        self.stage_memory_write_owned(None, memory_index, addr, bytes, backing)
    }

    pub(crate) fn stage_memory_write_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        bytes: &[u8],
        backing: &[u8],
    ) -> Result<()> {
        self.stage_memory_write_owned_from_backing(
            owner_instance,
            memory_index,
            addr,
            bytes,
            0,
            backing,
            backing.len(),
        )
    }

    pub(crate) fn stage_memory_write_owned_from_backing(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        bytes: &[u8],
        backing_base: u64,
        backing: &[u8],
        memory_len: usize,
    ) -> Result<()> {
        self.ensure_active()?;
        let range = checked_tmemory_range(addr, bytes.len(), memory_len)?;
        let backing_base = usize::try_from(backing_base)
            .context("tmemory backing base does not fit host usize")?;
        let backing_end = backing_base
            .checked_add(backing.len())
            .context("tmemory backing window overflow")?;
        let mut offset: usize = 0;
        let mut current = range.start;

        while current < range.end {
            let granule_index = current / TMEMORY_GRANULE_SIZE;
            let granule_range = tmemory_granule_backing_range(granule_index, memory_len)?;
            ensure!(
                granule_range.start >= backing_base && granule_range.end <= backing_end,
                "tmemory backing window does not cover touched granule"
            );
            let local_granule_range =
                (granule_range.start - backing_base)..(granule_range.end - backing_base);
            let key = memory_granule_key(owner_instance, memory_index, granule_index)?;
            let granule_offset = current - granule_range.start;
            let chunk_len = (range.end - current).min(granule_range.end - current);
            let granule_chunk_end = granule_offset
                .checked_add(chunk_len)
                .context("tmemory granule write offset overflow")?;
            let write_chunk_end = offset
                .checked_add(chunk_len)
                .context("tmemory write offset overflow")?;

            self.acquire_granule_write(key, 0)?;
            {
                let staged = self
                    .staged_granules
                    .entry(key)
                    .or_insert_with(|| backing[local_granule_range.clone()].to_vec());
                ensure!(
                    granule_chunk_end <= staged.len(),
                    "staged tmemory granule length mismatch"
                );
                staged[granule_offset..granule_chunk_end]
                    .copy_from_slice(&bytes[offset..write_chunk_end]);
            }

            current += chunk_len;
            offset = write_chunk_end;
        }

        Ok(())
    }

    pub(crate) fn stage_tmemory_write_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        bytes: &[u8],
        tmemory: &TMemory,
    ) -> Result<()> {
        let snapshot = collect_tmemory_access_snapshot(tmemory, addr, bytes.len())?;
        self.stage_tmemory_write_owned_from_snapshot(
            owner_instance,
            memory_index,
            addr,
            bytes,
            &snapshot,
        )
    }

    pub(crate) fn stage_tmemory_write_owned_from_snapshot(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        bytes: &[u8],
        snapshot: &TMemoryAccessSnapshot,
    ) -> Result<()> {
        self.ensure_active()?;
        let range = checked_tmemory_range(addr, bytes.len(), snapshot.byte_len)?;
        let mut offset: usize = 0;
        let mut current = range.start;

        for granule in &snapshot.granules {
            if current >= range.end {
                break;
            }

            let key = memory_granule_key(owner_instance, memory_index, granule.granule_index)?;
            let granule_offset = current - granule.range.start;
            let chunk_len = (range.end - current).min(granule.range.end - current);
            let granule_chunk_end = granule_offset
                .checked_add(chunk_len)
                .context("tmemory granule write offset overflow")?;
            let write_chunk_end = offset
                .checked_add(chunk_len)
                .context("tmemory write offset overflow")?;

            self.acquire_granule_write(key, granule.version)?;
            {
                let staged = self
                    .staged_granules
                    .entry(key)
                    .or_insert_with(|| granule.bytes.clone());
                ensure!(
                    granule_chunk_end <= staged.len(),
                    "staged tmemory granule length mismatch"
                );
                staged[granule_offset..granule_chunk_end]
                    .copy_from_slice(&bytes[offset..write_chunk_end]);
            }

            current += chunk_len;
            offset = write_chunk_end;
        }

        Ok(())
    }

    pub(crate) fn read_memory_overlay(
        &mut self,
        memory_index: u32,
        addr: u64,
        len: usize,
        backing: &[u8],
    ) -> Result<Vec<u8>> {
        self.read_memory_overlay_owned(None, memory_index, addr, len, backing)
    }

    pub(crate) fn read_memory_overlay_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        len: usize,
        backing: &[u8],
    ) -> Result<Vec<u8>> {
        self.read_memory_overlay_owned_from_backing(
            owner_instance,
            memory_index,
            addr,
            len,
            0,
            backing,
            backing.len(),
        )
    }

    pub(crate) fn read_memory_overlay_owned_from_backing(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        len: usize,
        backing_base: u64,
        backing: &[u8],
        memory_len: usize,
    ) -> Result<Vec<u8>> {
        self.ensure_active()?;
        let range = checked_tmemory_range(addr, len, memory_len)?;
        let bytes = self.merge_staged_tmemory_range(
            granule_instance(owner_instance),
            memory_index,
            addr,
            len,
            backing_base,
            backing,
            memory_len,
        )?;
        let mut current = range.start;

        while current < range.end {
            let granule_index = current / TMEMORY_GRANULE_SIZE;
            let granule_range = tmemory_granule_backing_range(granule_index, memory_len)?;
            let key = memory_granule_key(owner_instance, memory_index, granule_index)?;
            let chunk_len = (range.end - current).min(granule_range.end - current);

            self.acquire_granule_read(key, 0)?;
            current += chunk_len;
        }

        Ok(bytes)
    }

    pub(crate) fn read_tmemory_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        len: usize,
        tmemory: &TMemory,
    ) -> Result<Vec<u8>> {
        let snapshot = collect_tmemory_access_snapshot(tmemory, addr, len)?;
        let bytes =
            self.read_tmemory_owned_from_snapshot(owner_instance, memory_index, addr, len, &snapshot)?;
        if !self.rereads_tmemory_after_registration() {
            return Ok(bytes);
        }
        let fresh = collect_tmemory_access_snapshot(tmemory, addr, len)?;
        self.tmemory_bytes_from_snapshot(owner_instance, memory_index, addr, len, &fresh)
    }

    /// Whether other TMemory instances (other workers or Stores over the same
    /// shared storage) can write these bytes. Then a read copies them only
    /// after registering: a writer that committed between an earlier copy and
    /// the registration would otherwise leave stale bytes paired with its new
    /// version. Under lock-based concurrency control a registered granule
    /// cannot change; under the optimistic schemes a later writer fails the
    /// reader's validation.
    pub(crate) fn rereads_tmemory_after_registration(&self) -> bool {
        self.shared_region_runtime.is_some()
    }

    /// The bytes of `addr..addr + len` from `snapshot`, merged with this
    /// transaction's own staged writes, without registering a read.
    pub(crate) fn tmemory_bytes_from_snapshot(
        &self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        len: usize,
        snapshot: &TMemoryAccessSnapshot,
    ) -> Result<Vec<u8>> {
        checked_tmemory_range(addr, len, snapshot.byte_len)?;
        self.merge_staged_tmemory_range(
            granule_instance(owner_instance),
            memory_index,
            addr,
            len,
            snapshot.base,
            &snapshot.bytes,
            snapshot.byte_len,
        )
    }

    #[cfg(not(feature = "transaction-mvcc"))]
    pub(crate) fn register_tmemory_access_versions(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        versions: &[(usize, u64)],
    ) -> Result<()> {
        self.ensure_active()?;
        for &(granule_index, version) in versions {
            let key = memory_granule_key(owner_instance, memory_index, granule_index)?;
            self.acquire_granule_read(key, version)?;
        }
        Ok(())
    }

    pub(crate) fn read_tmemory_owned_from_snapshot(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        len: usize,
        snapshot: &TMemoryAccessSnapshot,
    ) -> Result<Vec<u8>> {
        self.ensure_active()?;
        let range = checked_tmemory_range(addr, len, snapshot.byte_len)?;
        let bytes = self.merge_staged_tmemory_range(
            granule_instance(owner_instance),
            memory_index,
            addr,
            len,
            snapshot.base,
            &snapshot.bytes,
            snapshot.byte_len,
        )?;
        let mut current = range.start;

        for granule in &snapshot.granules {
            if current >= range.end {
                break;
            }

            let key = memory_granule_key(owner_instance, memory_index, granule.granule_index)?;
            let chunk_len = (range.end - current).min(granule.range.end - current);

            self.acquire_granule_read(key, granule.version)?;
            current += chunk_len;
        }

        Ok(bytes)
    }

    pub(crate) fn set_scratch(&mut self, bytes: Vec<u8>) -> *mut u8 {
        debug_assert!(self.pending_memory_store.is_none());
        self.scratch = bytes;
        self.scratch.as_mut_ptr()
    }

    /// Scalar results reuse the Store-owned ABI buffer. The returned pointer has
    /// the same lifetime as set_scratch: until the next scratch operation.
    pub(crate) fn set_scratch_slice(&mut self, bytes: &[u8]) -> *mut u8 {
        debug_assert!(self.pending_memory_store.is_none());
        self.scratch.clear();
        self.scratch.extend_from_slice(bytes);
        self.scratch.as_mut_ptr()
    }

    pub(crate) fn set_memory_store_scratch(
        &mut self,
        instance: InstanceId,
        memory_index: u32,
        addr: u64,
        bytes: Vec<u8>,
    ) -> Result<*mut u8> {
        self.ensure_active()?;
        let len = bytes.len();
        self.acquire_memory_write_ownership_range_owned(Some(instance), memory_index, addr, len)?;
        self.scratch = bytes;
        self.pending_memory_store = Some(PendingMemoryStore {
            instance,
            owner_instance_key: Some(instance),
            memory_index,
            addr,
            len,
        });
        Ok(self.scratch.as_mut_ptr())
    }

    pub(crate) fn set_tmemory_store_scratch(
        &mut self,
        instance: InstanceId,
        owner_instance_key: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        bytes: Vec<u8>,
    ) -> Result<*mut u8> {
        self.ensure_active()?;
        debug_assert!(self.pending_memory_store.is_none());
        self.scratch = bytes;
        self.pending_memory_store = Some(PendingMemoryStore {
            instance,
            owner_instance_key,
            memory_index,
            addr,
            len: self.scratch.len(),
        });
        Ok(self.scratch.as_mut_ptr())
    }

    pub(crate) fn pending_memory_store(
        &self,
    ) -> Option<(InstanceId, Option<InstanceId>, u32, u64, usize)> {
        self.pending_memory_store.map(|pending| {
            (
                pending.instance,
                pending.owner_instance_key,
                pending.memory_index,
                pending.addr,
                pending.len,
            )
        })
    }

    pub(crate) fn flush_memory_store_scratch(&mut self, backing: &[u8]) -> Result<bool> {
        self.flush_memory_store_scratch_from_backing(0, backing, backing.len())
    }

    pub(crate) fn flush_memory_store_scratch_from_backing(
        &mut self,
        backing_base: u64,
        backing: &[u8],
        memory_len: usize,
    ) -> Result<bool> {
        self.ensure_active()?;
        let Some(pending) = self.pending_memory_store.take() else {
            return Ok(false);
        };
        ensure!(
            self.scratch.len() == pending.len,
            "pending tmemory store scratch length mismatch"
        );
        let bytes = self.scratch[..pending.len].to_vec();
        self.stage_memory_write_owned_from_backing(
            pending.owner_instance_key,
            pending.memory_index,
            pending.addr,
            &bytes,
            backing_base,
            backing,
            memory_len,
        )?;
        Ok(true)
    }

    pub(crate) fn flush_tmemory_store_scratch_from_snapshot(
        &mut self,
        snapshot: &TMemoryAccessSnapshot,
    ) -> Result<bool> {
        self.ensure_active()?;
        let Some(pending) = self.pending_memory_store.take() else {
            return Ok(false);
        };
        ensure!(
            self.scratch.len() == pending.len,
            "pending tmemory store scratch length mismatch"
        );
        let bytes = self.scratch[..pending.len].to_vec();
        self.stage_tmemory_write_owned_from_snapshot(
            pending.owner_instance_key,
            pending.memory_index,
            pending.addr,
            &bytes,
            snapshot,
        )?;
        Ok(true)
    }

    pub(crate) fn commit_tmemory_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        tmemory: &mut TMemory,
    ) -> Result<bool> {
        let region = self.shared_region_runtime_for_publication().cloned();
        if let Some(region) = region {
            return region.with_shared_file_backed_tmemory_commit_read_lock(|| {
                self.commit_tmemory_owned_inner(owner_instance, memory_index, tmemory)
            });
        }
        self.commit_tmemory_owned_inner(owner_instance, memory_index, tmemory)
    }

    fn commit_tmemory_owned_inner(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        tmemory: &mut TMemory,
    ) -> Result<bool> {
        self.ensure_active()?;
        let staged = self.staged_tmemory_granules_owned(owner_instance, memory_index)?;
        if staged.is_empty() {
            return Ok(false);
        }

        let ids_started = commit_phase_timer::start();
        let (stream_id, txid) = self.durable_publication_ids()?;
        commit_phase_timer::stop("publication_ids", ids_started);
        let staged = staged
            .iter()
            .map(|(_, granule_index, bytes)| {
                Ok((
                    u64::try_from(*granule_index)
                        .context("tmemory granule index does not fit durable log")?,
                    bytes.clone(),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        if tmemory.backend() == TMemoryBackend::VMemory {
            tmemory.commit_staged_tmemory_granules_direct(&staged)?;
        } else if <super::SelectedLoggingScheme as super::LoggingScheme>::HOMES_AFTER_COMMIT {
            // Redo: after-images, then the commit point, then install, then
            // retire. Homes are untouched until the transaction is committed.
            let mut final_marker = None;
            for (granule_index, bytes) in &staged {
                let image =
                    <super::SelectedLoggingScheme as super::LoggingScheme>::prepare_tmemory_image(
                        tmemory,
                        owner_instance.map(InstanceId::as_u32),
                        memory_index,
                        *granule_index,
                        bytes,
                    )?;
                final_marker = Some(
                    <super::SelectedLoggingScheme as super::LoggingScheme>::publish_tmemory_image(
                        self, stream_id, txid, &image,
                    )?,
                );
            }
            if let Some(marker) = final_marker {
                self.publish_commit_lp(stream_id, txid, marker)?;
            }
            for (granule_index, bytes) in &staged {
                tmemory.commit_staged_tmemory_granule(*granule_index, bytes)?;
            }
            self.finish_tmemory_redo_install(stream_id);
        } else {
            let log_started = commit_phase_timer::start();
            let mut final_marker = None;
            for (granule_index, bytes) in &staged {
                let image =
                    <super::SelectedLoggingScheme as super::LoggingScheme>::prepare_tmemory_image(
                        tmemory,
                        owner_instance.map(InstanceId::as_u32),
                        memory_index,
                        *granule_index,
                        bytes,
                    )?;
                final_marker = Some(
                    <super::SelectedLoggingScheme as super::LoggingScheme>::publish_tmemory_image(
                        self, stream_id, txid, &image,
                    )?,
                );
            }
            commit_phase_timer::stop("log_images", log_started);
            let home_started = commit_phase_timer::start();
            for (granule_index, bytes) in &staged {
                tmemory.commit_staged_tmemory_granule(*granule_index, bytes)?;
            }
            commit_phase_timer::stop("write_homes", home_started);
            let lp_started = commit_phase_timer::start();
            if let Some(marker) = final_marker {
                self.publish_commit_lp(stream_id, txid, marker)?;
            }
            commit_phase_timer::stop("commit_point", lp_started);
        }

        self.remove_staged_tmemory_granules_owned(owner_instance, memory_index)?;
        Ok(true)
    }

    pub(crate) fn staged_memory_granule(
        &self,
        memory_index: u32,
        granule_index: u64,
    ) -> Option<&[u8]> {
        self.staged_granules
            .get(&memory_granule_id_from_u64(
                None,
                memory_index,
                granule_index,
            ))
            .map(Vec::as_slice)
    }

    pub(crate) fn staged_memory_granule_mut(
        &mut self,
        memory_index: u32,
        granule_index: u64,
    ) -> Option<&mut [u8]> {
        self.staged_granules
            .get_mut(&memory_granule_id_from_u64(
                None,
                memory_index,
                granule_index,
            ))
            .map(Vec::as_mut_slice)
    }

    pub(crate) fn acquire_memory_granule_read(
        &mut self,
        memory_index: u32,
        granule_index: u64,
    ) -> Result<bool> {
        self.acquire_memory_granule_read_owned(None, memory_index, granule_index)
    }

    pub(crate) fn acquire_memory_granule_read_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        granule_index: u64,
    ) -> Result<bool> {
        self.acquire_granule_read(
            memory_granule_id_from_u64(owner_instance, memory_index, granule_index),
            0,
        )
    }

    pub(crate) fn acquire_memory_size_read_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
    ) -> Result<bool> {
        self.acquire_granule_read(memory_size_granule_id(owner_instance, memory_index), 0)
    }

    pub(crate) fn acquire_memory_size_write_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
    ) -> Result<bool> {
        self.acquire_granule_write(memory_size_granule_id(owner_instance, memory_index), 0)
    }

    pub(crate) fn acquire_global_read_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        global_index: u32,
    ) -> Result<bool> {
        self.acquire_granule_read(self.global_granule_id(owner_instance, global_index), 0)
    }

    pub(crate) fn acquire_global_write_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        global_index: u32,
    ) -> Result<bool> {
        self.acquire_granule_write(self.global_granule_id(owner_instance, global_index), 0)
    }

    pub(crate) fn acquire_object_read(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
    ) -> Result<bool> {
        object_table.refresh_persistent_object_from_shared_directory(object_id)?;
        let granule = object_table.granule_id(object_id)?;
        let version = self.current_object_version_for_granule(granule, object_table)?;
        #[cfg(feature = "transaction-mvcc")]
        let acquired = if !object_table.is_persistent(object_id)? {
            self.acquire_single_version_granule_read(granule, version)?
        } else {
            self.acquire_granule_read(granule, version)?
        };
        #[cfg(not(feature = "transaction-mvcc"))]
        let acquired = self.acquire_granule_read(granule, version)?;
        self.drain_conflict_aborted_allocated_objects(object_table)?;
        Ok(acquired)
    }

    pub(crate) fn acquire_object_write(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
    ) -> Result<bool> {
        object_table.refresh_persistent_object_from_shared_directory(object_id)?;
        let granule = object_table.granule_id(object_id)?;
        let version = self.current_object_version_for_granule(granule, object_table)?;
        let acquired = self.acquire_granule_write(granule, version)?;
        self.drain_conflict_aborted_allocated_objects(object_table)?;
        Ok(acquired)
    }

    pub(crate) fn acquire_tref_read_for_transaction_ref_handle(
        &mut self,
        object_table: &mut ObjectTable,
        handle: TransactionRefBits,
    ) -> Result<bool> {
        let cached = SelectedAddressing::cached_identity(self, handle)?;
        let Some(object_id) = cached
            .or_else(|| self.known_object_id_for_transaction_ref_handle(object_table, handle))
        else {
            return Ok(false);
        };
        if self.local_object_table.contains(object_id) {
            return self.local_object_table.record_read_permission(object_id);
        }
        self.acquire_object_read(object_table, object_id)
    }

    pub(crate) fn acquire_tref_write_for_transaction_ref_handle(
        &mut self,
        object_table: &mut ObjectTable,
        handle: TransactionRefBits,
    ) -> Result<bool> {
        let cached = SelectedAddressing::cached_identity(self, handle)?;
        let Some(object_id) = cached
            .or_else(|| self.known_object_id_for_transaction_ref_handle(object_table, handle))
        else {
            return Ok(false);
        };
        if self.local_object_table.contains(object_id) {
            return self.local_object_table.record_write_permission(object_id);
        }
        self.acquire_object_write(object_table, object_id)
    }

    pub(crate) fn read_object_payload(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
    ) -> Result<ObjectPayload> {
        self.read_object_request(object_table, object_id, ObjectRead::Payload)?
            .into_payload()
    }

    // One source-priority and authority path for full payloads and projections.
    // Never route a projection around refresh, permissions, or snapshot selection.
    fn read_object_request(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        request: ObjectRead,
    ) -> Result<ObjectReadResult> {
        if let Some(record) = self.staged_objects.get(&object_id) {
            return request.project(record.payload());
        }
        if self.local_object_table.contains(object_id) {
            return request.project(
                &self
                    .local_object_table
                    .slot(object_id)
                    .context("transaction-local object is not live")?
                    .payload,
            );
        }
        #[cfg(not(feature = "transaction-address-offset"))]
        if let Some(value) =
            self.read_table_object_request(object_table, object_id, request, false)?
        {
            return value.into_result();
        }
        self.read_canonical_object_request(object_table, object_id, request)
    }

    /// Scalar field/element read for the table builtins. Staged and
    /// transaction-local values keep priority; only the bounded table cache's
    /// selected record or historical payload may answer with a validated
    /// numeric ABI, and every other outcome is the ordinary value read.
    #[cfg(not(feature = "transaction-address-offset"))]
    pub(crate) fn read_object_scalar_abi_or_value(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        request: ObjectRead,
    ) -> Result<crate::runtime::transaction::object_heap::TableObjectRead> {
        use crate::runtime::transaction::object_heap::TableObjectRead;
        if let Some(record) = self.staged_objects.get(&object_id) {
            return Ok(TableObjectRead::Result(request.project(record.payload())?));
        }
        if self.local_object_table.contains(object_id) {
            return Ok(TableObjectRead::Result(
                request.project(
                    &self
                        .local_object_table
                        .slot(object_id)
                        .context("transaction-local object is not live")?
                        .payload,
                )?,
            ));
        }
        if let Some(value) = self.read_table_object_request(object_table, object_id, request, true)?
        {
            return Ok(value);
        }
        Ok(TableObjectRead::Result(self.read_canonical_object_request(
            object_table,
            object_id,
            request,
        )?))
    }

    /// Strict refresh, permission and visibility path after staged, local and
    /// bounded table-cache priority.
    #[inline]
    fn read_canonical_object_request(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        request: ObjectRead,
    ) -> Result<ObjectReadResult> {
        object_table.refresh_persistent_object_from_shared_directory(object_id)?;
        let granule = GranuleId::Object { object_id };
        let persistent = object_table
            .live_slot(object_id)
            .ok()
            .map(|slot| slot.persistent);
        if persistent == Some(false) {
            #[cfg(feature = "transaction-mvcc")]
            {
                let granule = object_table.granule_id(object_id)?;
                if self.owns_granule_read(granule) {
                    let transaction = self.active_transaction_required()?;
                    let version = self.current_object_version_for_granule(granule, object_table)?;
                    self.validate_granule_read_authority(transaction, granule, version)?;
                }
            }
            return object_table.read(object_id, request);
        }
        if persistent == Some(true) {
            ensure!(
                self.owns_granule_read(granule),
                "transactional object read permission was not acquired"
            );
            let version = self.current_object_version_for_granule(granule, object_table)?;
            self.validate_active_read(granule, version)?;
        }
        self.active_visibility_read_context()?
            .read_object_request(object_id, request, || {
                object_table.current_read_snapshot(object_id, request)
            })?
            .with_context(|| {
                format!("object is not visible at transaction snapshot: {object_id:?}")
            })
    }

    pub(crate) fn stage_object_payload(
        &mut self,
        object_table: &ObjectTable,
        object_id: ObjectId,
        payload: ObjectPayload,
    ) -> Result<bool> {
        self.bump_mutator_workspace();
        if self.local_object_table.contains(object_id) {
            ensure!(
                self.local_object_table.kind(object_id)? == payload.kind(),
                "object payload kind does not match transaction-local object slot kind"
            );
            return Ok(self
                .staged_objects
                .insert(object_id, StagedObjectRecord::new(payload))
                .is_none());
        }
        ensure!(
            object_table.kind(object_id)? == payload.kind(),
            "object payload kind does not match object table slot kind"
        );
        if object_table.is_persistent(object_id)? {
            let granule = object_table.granule_id(object_id)?;
            ensure!(
                self.owns_granule_write(granule),
                "transactional object write permission was not acquired"
            );
        }
        Ok(self
            .staged_objects
            .insert(object_id, StagedObjectRecord::new(payload))
            .is_none())
    }

    pub(crate) fn read_struct_field(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        field_index: usize,
    ) -> Result<ObjectValue> {
        self.read_object_request(
            object_table,
            object_id,
            ObjectRead::StructField(field_index),
        )?
        .into_value()
    }

    pub(crate) fn stage_struct_field(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        field_index: usize,
        value: ObjectValue,
    ) -> Result<()> {
        let payload = self.read_object_payload(object_table, object_id)?;
        let ObjectPayload::Struct(mut fields) = payload else {
            bail!("object is not a struct");
        };
        let field = fields
            .get_mut(field_index)
            .context("out of bounds struct access")?;
        *field = value;
        self.stage_object_payload(object_table, object_id, ObjectPayload::Struct(fields))?;
        Ok(())
    }

    pub(crate) fn read_array_len(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
    ) -> Result<usize> {
        self.read_object_request(object_table, object_id, ObjectRead::ArrayLen)?
            .into_len()
    }

    pub(crate) fn read_array_element(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        element_index: usize,
    ) -> Result<ObjectValue> {
        self.read_object_request(
            object_table,
            object_id,
            ObjectRead::ArrayElement(element_index),
        )?
        .into_value()
    }

    pub(crate) fn stage_array_element(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        element_index: usize,
        value: ObjectValue,
    ) -> Result<()> {
        let payload = self.read_object_payload(object_table, object_id)?;
        let ObjectPayload::Array(mut elements) = payload else {
            bail!("object is not an array");
        };
        let element = elements
            .get_mut(element_index)
            .context("out of bounds array access")?;
        *element = value;
        self.stage_object_payload(object_table, object_id, ObjectPayload::Array(elements))?;
        Ok(())
    }

    pub(crate) fn fill_array_range(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        start: usize,
        len: usize,
        value: ObjectValue,
    ) -> Result<()> {
        let payload = self.read_object_payload(object_table, object_id)?;
        let ObjectPayload::Array(mut elements) = payload else {
            bail!("object is not an array");
        };
        let end = checked_array_range_end(start, len)?;
        ensure!(end <= elements.len(), "out of bounds array access");
        elements[start..end].fill(value);
        self.stage_object_payload(object_table, object_id, ObjectPayload::Array(elements))?;
        Ok(())
    }

    pub(crate) fn write_array_range(
        &mut self,
        object_table: &mut ObjectTable,
        object_id: ObjectId,
        start: usize,
        values: Vec<ObjectValue>,
    ) -> Result<()> {
        let payload = self.read_object_payload(object_table, object_id)?;
        let ObjectPayload::Array(mut elements) = payload else {
            bail!("object is not an array");
        };
        let end = checked_array_range_end(start, values.len())?;
        ensure!(end <= elements.len(), "out of bounds array access");
        elements[start..end].clone_from_slice(&values);
        self.stage_object_payload(object_table, object_id, ObjectPayload::Array(elements))?;
        Ok(())
    }

    pub(crate) fn copy_array_range(
        &mut self,
        object_table: &mut ObjectTable,
        dst_object_id: ObjectId,
        dst_start: usize,
        src_object_id: ObjectId,
        src_start: usize,
        len: usize,
    ) -> Result<()> {
        let src_payload = self.read_object_payload(object_table, src_object_id)?;
        let ObjectPayload::Array(src_elements) = src_payload else {
            bail!("source object is not an array");
        };
        let src_end = checked_array_range_end(src_start, len)?;
        ensure!(src_end <= src_elements.len(), "out of bounds array access");
        let copied = src_elements[src_start..src_end].to_vec();

        let dst_payload = self.read_object_payload(object_table, dst_object_id)?;
        let ObjectPayload::Array(mut dst_elements) = dst_payload else {
            bail!("destination object is not an array");
        };
        let dst_end = checked_array_range_end(dst_start, len)?;
        ensure!(dst_end <= dst_elements.len(), "out of bounds array access");
        dst_elements[dst_start..dst_end].clone_from_slice(&copied);
        self.stage_object_payload(
            object_table,
            dst_object_id,
            ObjectPayload::Array(dst_elements),
        )?;
        Ok(())
    }

    pub(crate) fn create_i31(&self, value: i32) -> Result<I31Value> {
        self.ensure_active()?;
        Ok(I31Value::new(value))
    }

    pub(crate) fn commit_object_payloads(
        &mut self,
        object_table: &mut ObjectTable,
    ) -> Result<bool> {
        let mut publications = Vec::new();
        let committed = self.commit_object_payloads_into(object_table, &mut publications)?;
        object_table.install_committed_serialized_persistent_publications(&publications)?;
        Ok(committed)
    }

    pub(crate) fn commit_object_payloads_into(
        &mut self,
        object_table: &mut ObjectTable,
        pending_publications: &mut Vec<persist::PendingPublication>,
    ) -> Result<bool> {
        self.commit_object_payloads_with(object_table, None, |publication| {
            pending_publications.push(publication);
            Ok(())
        })
    }

    /// As `commit_object_payloads_into`, but committed persistent objects with
    /// a durable home become in-place `home_updates` instead of new versions
    /// (Undo/Redo logging). New objects are still published: their first
    /// committed record becomes their home.
    pub(crate) fn commit_object_payloads_into_with_homes(
        &mut self,
        object_table: &mut ObjectTable,
        pending_publications: &mut Vec<persist::PendingPublication>,
        home_updates: &mut Vec<super::object_table::ObjectHomeUpdate>,
    ) -> Result<bool> {
        // Logs that cannot overwrite in place (multi-region, volatile) keep
        // publishing new versions; the choice is fixed for the store. Where
        // an out-of-place version of an existing object would become a
        // version-chain record (offsets), a durable log must support homes:
        // in-place homes never create chain successors (design D1).
        let supports = self.durable_log.supports_in_place_object_homes();
        ensure!(
            supports
                || !super::derived::HOMES_NEED_IN_PLACE_LOG
                || self.durable_log.is_volatile(),
            "in-place object homes on this addressing need a log that overwrites homes in place"
        );
        let homes = supports.then_some(home_updates);
        self.commit_object_payloads_with(object_table, homes, |publication| {
            pending_publications.push(publication);
            Ok(())
        })
    }

    #[cfg(not(feature = "transaction-mvcc"))]
    pub(crate) fn staged_volatile_object_predecessors(
        &self,
        objects: &mut ObjectTable,
    ) -> Result<Vec<(ObjectId, ObjectPayload)>> {
        let pending = self.pending_in_place_promotions();
        let mut predecessors = Vec::new();
        for &object in self.staged_objects.keys() {
            if !self.allocated_objects.contains(&object)
                && !pending.contains(&object)
                && !objects.is_persistent(object)?
            {
                predecessors.push((
                    object,
                    objects
                        .current_payload_snapshot(object)?
                        .context("staged volatile object is missing")?,
                ));
            }
        }
        Ok(predecessors)
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn staged_object_payloads_for_commit(
        &self,
        object_table: &ObjectTable,
    ) -> Result<Vec<(ObjectId, ObjectPayload)>> {
        self.ensure_active()?;
        let pending_in_place = self.pending_in_place_promotions();
        self.staged_objects
            .iter()
            .filter_map(
                |(&object, record)| match object_table.is_persistent(object) {
                    Ok(true) => Some(Ok((object, record.payload().clone()))),
                    Ok(false) if pending_in_place.contains(&object) => {
                        Some(Ok((object, record.payload().clone())))
                    }
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                },
            )
            .collect()
    }

    /// The durable side of an MVCC commit's objects: out-of-place
    /// publications (new objects, and every object under Zero), the volatile
    /// objects, and, under Undo, the in-place home updates of committed
    /// persistent objects (chosen exactly as the single-version commit does).
    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn prepare_mvcc_object_payload_publications(
        &mut self,
        object_table: &mut ObjectTable,
    ) -> Result<(
        Vec<persist::PendingPublication>,
        Vec<(ObjectId, ObjectPayload)>,
        MvccTerminalHomes,
    )> {
        self.ensure_active()?;
        let pending_in_place = self.pending_in_place_promotions();
        let updates = self
            .staged_objects
            .iter()
            .map(|(&object_id, record)| {
                let payload = record.payload().clone();
                ensure!(
                    object_table.kind(object_id)? == payload.kind(),
                    "object payload kind does not match object table slot kind"
                );
                Ok((
                    object_id,
                    payload,
                    object_table.is_persistent(object_id)?,
                    pending_in_place.contains(&object_id),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let reserved_object_versions = if let Some(runtime) = &self.shared_region_runtime {
            runtime.reserve_persistent_object_record_versions(updates.iter().filter_map(
                |(object_id, _, persistent, pending)| {
                    (*persistent || *pending).then_some(*object_id)
                },
            ))?
        } else {
            BTreeMap::new()
        };
        let in_place = self.mvcc_in_place_home_store().is_some();
        let mut home_updates = Vec::new();
        let mut published_existing = Vec::new();
        let mut publications = Vec::new();
        let mut volatile = Vec::new();
        for (object_id, payload, persistent, pending) in updates {
            if !persistent && !pending {
                volatile.push((object_id, payload));
                continue;
            }
            if in_place
                && persistent
                && !pending
                && <SelectedAddressing as addressing::HomeAddressing>::writes_home_in_place(
                    !pending_in_place.is_empty(),
                )
            {
                if let Some(update) = object_table.object_home_update(object_id, &payload, &pending_in_place)? {
                    home_updates.push(update);
                    continue;
                }
            }
            if persistent && !pending {
                published_existing.push(object_id);
            }
            let version = reserved_object_versions.get(&object_id).copied();
            let mut publication = if pending || !pending_in_place.is_empty() {
                if let Some(version) = version {
                    object_table.workspace_shared_object_pending_publication_from_payload_with_record_version(
                            object_id,
                            &payload,
                            version,
                            &pending_in_place,
                        )?
                } else {
                    object_table.workspace_shared_object_pending_publication_from_payload(
                        object_id,
                        &payload,
                        &pending_in_place,
                    )?
                }
            } else if let Some(version) = version {
                object_table
                    .persistent_object_pending_publication_from_payload_with_record_version(
                        object_id, &payload, version,
                    )?
            } else {
                object_table
                    .persistent_object_pending_publication_from_payload(object_id, &payload)?
            };
            if pending {
                publication.bumps_object_granule_version = self.owns_object_write(object_id);
            }
            publications.push(publication);
        }
        let homes = self.mvcc_terminal_homes(object_table, home_updates, &published_existing)?;
        Ok((publications, volatile, homes))
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn object_is_newly_allocated_for_commit(&self, object: ObjectId) -> Result<bool> {
        self.ensure_active()?;
        Ok(self.allocated_objects.contains(&object)
            || self.promoted_objects.get(&object) == Some(&object))
    }

    pub(crate) fn global_granule_id(
        &self,
        owner_instance: Option<InstanceId>,
        global_index: u32,
    ) -> GranuleId {
        let mut key = global_granule_id(owner_instance, global_index);
        if self.nonpersistent_globals.contains(&key) {
            if let GranuleId::TGlobal { volatile_owner, .. } = &mut key {
                *volatile_owner = Some(self.volatile_global_domain);
            }
        }
        key
    }

    pub(crate) fn global_is_persistent(key: GranuleId) -> bool {
        matches!(
            key,
            GranuleId::TGlobal {
                volatile_owner: None,
                ..
            }
        )
    }

    pub(crate) fn register_global_persistence(
        &mut self,
        instance: InstanceId,
        global_index: u32,
        persistent: bool,
    ) {
        let key = GranuleId::TGlobal {
            volatile_owner: None,
            instance: Some(instance.as_u32()),
            global_index,
        };
        if persistent {
            self.nonpersistent_globals.remove(&key);
        } else {
            self.nonpersistent_globals.insert(key);
        }
    }

    pub(crate) fn global_has_persistent_binding(
        &self,
        instance: InstanceId,
        global_index: u32,
    ) -> bool {
        self.persistent_roots
            .contains_key(&PersistentRootKey::Global {
                instance: Some(instance.as_u32()),
                global_index,
            })
    }

    pub(crate) fn staged_persistent_root_delta(
        &self,
        object_table: &ObjectTable,
    ) -> Result<PersistentRootDelta> {
        self.ensure_active()?;
        let mut delta = PersistentRootDelta::default();

        for (&key, &value) in &self.staged_globals {
            if !Self::global_is_persistent(key) {
                continue;
            }
            let GranuleId::TGlobal {
                instance,
                global_index,
                ..
            } = key
            else {
                bail!("staged global map contains non-global key");
            };
            let root_key = PersistentRootKey::Global {
                instance,
                global_index,
            };
            let roots = delta.roots.entry(root_key).or_default();
            let root = match value {
                GlobalSnapshot::RootedExtern {
                    inner: Some(raw), ..
                } => self.persistent_object_id_for_transaction_snapshot_after_promotion(
                    object_table,
                    raw,
                )?,
                #[cfg(feature = "transaction-mvcc")]
                GlobalSnapshot::ExternalizedObjectRoot { inner, .. } => Some(inner),
                GlobalSnapshot::TxnRef(raw)
                | GlobalSnapshot::ExternalizedRef { inner: raw, .. } => self
                    .persistent_object_id_for_transaction_snapshot_after_promotion(
                        object_table,
                        raw,
                    )?,
                #[cfg(feature = "transaction-mvcc")]
                GlobalSnapshot::PersistentObjectRef(object)
                | GlobalSnapshot::ExternalizedObjectRef { inner: object, .. } => Some(object),
                GlobalSnapshot::GcRef(gc_ref) => self
                    .persistent_object_id_for_live_bridge_after_completed_promotion(
                        object_table,
                        gc_ref,
                    )?,
                _ => None,
            };
            if let Some(root) = root {
                roots.insert(root);
            }
        }

        for (&key, &value) in &self.staged_table_elements {
            let root_key = PersistentRootKey::TableElement(key);
            let roots = delta.roots.entry(root_key).or_default();
            let root = match value {
                TableElementSnapshot::RootedExtern { inner, .. } => inner
                    .map(|raw| {
                        self.persistent_object_id_for_transaction_snapshot_after_promotion(
                            object_table,
                            raw,
                        )
                    })
                    .transpose()?
                    .flatten(),
                #[cfg(feature = "transaction-mvcc")]
                TableElementSnapshot::ExternalizedObjectRoot { inner, .. } => Some(inner),
                TableElementSnapshot::GcRef(gc_ref) => self
                    .persistent_object_id_for_live_bridge_after_completed_promotion(
                        object_table,
                        gc_ref,
                    )?,
                TableElementSnapshot::TxnRef(raw) => self
                    .persistent_object_id_for_transaction_snapshot_after_promotion(
                        object_table,
                        raw,
                    )?,
                #[cfg(feature = "transaction-mvcc")]
                TableElementSnapshot::PersistentObjectRef(object) => Some(object),
                #[cfg(feature = "transaction-mvcc")]
                TableElementSnapshot::NativeExternRef(_)
                | TableElementSnapshot::SelectedExternRef(_) => None,
                TableElementSnapshot::FuncRef(_) => None,
            };
            if let Some(root) = root {
                roots.insert(root);
            }
        }

        Ok(delta)
    }

    pub(crate) fn persistent_root_publications(
        &mut self,
        delta: &PersistentRootDelta,
    ) -> Result<Vec<persist::PendingPublication>> {
        self.ensure_active()?;
        if let Some(runtime) = &self.shared_region_runtime {
            let newly_reserved = runtime.reserve_persistent_root_versions(
                delta
                    .roots
                    .keys()
                    .filter(|key| !self.pending_persistent_root_versions.contains_key(key))
                    .copied(),
            )?;
            for (key, version) in newly_reserved {
                self.pending_persistent_root_versions.insert(key, version);
            }
        }
        let mut publications = Vec::new();
        for (&key, roots) in &delta.roots {
            let version = if self.shared_region_runtime.is_some() {
                self.pending_persistent_root_versions
                    .get(&key)
                    .copied()
                    .context("shared persistent root publication version was not reserved")?
            } else {
                self.persistent_root_versions
                    .get(&key)
                    .copied()
                    .unwrap_or(0)
                    .checked_add(1)
                    .context("persistent root publication version overflow")?
            };
            match key {
                PersistentRootKey::Global {
                    instance,
                    global_index,
                } => {
                    let roots = roots
                        .iter()
                        .map(|root| Some(root.object_index))
                        .chain(roots.is_empty().then_some(None));
                    publications.push(persist::PendingPublication::persistent_global_root(
                        pack_persistent_global_root_index(instance, global_index)?,
                        version,
                        roots,
                    )?);
                }
                PersistentRootKey::TableElement(key) => {
                    publications.push(persist::PendingPublication::persistent_table_root(
                        pack_persistent_table_root_index(key)?,
                        version,
                        roots.iter().map(|root| Some(root.object_index)),
                    )?);
                }
                PersistentRootKey::Recovered => {}
            }
        }
        Ok(publications)
    }

    pub(crate) fn tmemory_size_publications(&self) -> Result<Vec<persist::PendingPublication>> {
        self.ensure_active()?;
        let mut publications = Vec::new();
        for (&granule, &new_pages) in &self.staged_memory_sizes {
            let GranuleId::TMemorySize {
                instance,
                memory_index,
            } = granule
            else {
                bail!("staged memory size map contains non-size key");
            };
            let version = self
                .current_version_for_granule(granule, 0)?
                .checked_add(1)
                .context("tmemory size publication version overflow")?;
            publications.push(persist::PendingPublication::tmemory_size(
                granule_owner_instance(instance).map(InstanceId::as_u32),
                memory_index,
                u32::try_from(version)
                    .context("tmemory size publication version does not fit durable log")?,
                new_pages,
            )?);
        }
        Ok(publications)
    }

    pub(crate) fn persistent_gc_commit_delta(
        &self,
        object_table: &ObjectTable,
        publications: &[persist::PendingPublication],
    ) -> Result<object_gc::PersistentGcCommitDelta> {
        self.ensure_active()?;
        let mut delta = object_gc::PersistentGcCommitDelta::default();
        delta.invalidates_reachable_cache = !self.staged_globals.is_empty()
            || !self.staged_table_elements.is_empty()
            || !publications.is_empty();
        for (key, &value) in &self.staged_globals {
            if !Self::global_is_persistent(*key) {
                continue;
            }
            let root = match value {
                GlobalSnapshot::RootedExtern {
                    inner: Some(raw), ..
                } => self.persistent_object_id_for_transaction_snapshot_after_promotion(
                    object_table,
                    raw,
                )?,
                #[cfg(feature = "transaction-mvcc")]
                GlobalSnapshot::ExternalizedObjectRoot { inner, .. } => Some(inner),
                GlobalSnapshot::TxnRef(raw)
                | GlobalSnapshot::ExternalizedRef { inner: raw, .. } => self
                    .persistent_object_id_for_transaction_snapshot_after_promotion(
                        object_table,
                        raw,
                    )?,
                #[cfg(feature = "transaction-mvcc")]
                GlobalSnapshot::PersistentObjectRef(object)
                | GlobalSnapshot::ExternalizedObjectRef { inner: object, .. } => Some(object),
                GlobalSnapshot::GcRef(gc_ref) => self
                    .persistent_object_id_for_live_bridge_after_completed_promotion(
                        object_table,
                        gc_ref,
                    )?,
                _ => None,
            };
            if let Some(root) = root {
                delta.new_roots.insert(root);
            }
        }
        for &value in self.staged_table_elements.values() {
            let root = match value {
                TableElementSnapshot::RootedExtern { inner, .. } => inner
                    .map(|raw| {
                        self.persistent_object_id_for_transaction_snapshot_after_promotion(
                            object_table,
                            raw,
                        )
                    })
                    .transpose()?
                    .flatten(),
                #[cfg(feature = "transaction-mvcc")]
                TableElementSnapshot::ExternalizedObjectRoot { inner, .. } => Some(inner),
                TableElementSnapshot::GcRef(gc_ref) => self
                    .persistent_object_id_for_live_bridge_after_completed_promotion(
                        object_table,
                        gc_ref,
                    )?,
                TableElementSnapshot::TxnRef(raw) => self
                    .persistent_object_id_for_transaction_snapshot_after_promotion(
                        object_table,
                        raw,
                    )?,
                #[cfg(feature = "transaction-mvcc")]
                TableElementSnapshot::PersistentObjectRef(object) => Some(object),
                #[cfg(feature = "transaction-mvcc")]
                TableElementSnapshot::NativeExternRef(_)
                | TableElementSnapshot::SelectedExternRef(_) => None,
                TableElementSnapshot::FuncRef(_) => None,
            };
            if let Some(root) = root {
                delta.new_roots.insert(root);
            }
        }
        for publication in publications {
            let (_, object_index) =
                crate::runtime::vm::unpack_object_granule_id(publication.logical_id)?;
            let from = ObjectId { object_index };
            for to in object_table.trace_persistent_publication_object_ids(publication)? {
                if let Ok(slot) = object_table.live_slot(to)
                    && slot.persistent
                {
                    delta
                        .edges
                        .insert(object_gc::PersistentObjectEdge { from, to });
                }
            }
        }
        Ok(delta)
    }

    pub(crate) fn observe_persistent_gc_commit_delta_after_commit(
        &mut self,
        object_table: &mut ObjectTable,
        delta: &PersistentGcCommitDelta,
    ) -> Result<PersistentGcStepReport> {
        ensure!(
            self.active.is_none() && current_thread_transaction().is_none(),
            "persistent object marker cannot run while a transaction is active"
        );
        let shared_epoch = self.current_shared_persistent_gc_epoch()?;
        if delta.invalidates_reachable_cache {
            self.persistent_gc_state = None;
        }
        self.reset_stale_shared_persistent_gc_state(shared_epoch);
        let committed_roots = if self.persistent_gc_state.is_none() {
            Some(self.persistent_root_ids()?)
        } else {
            None
        };
        if self.persistent_gc_state.is_none()
            && delta.new_roots.is_empty()
            && delta.edges.is_empty()
            && committed_roots.as_ref().is_none_or(BTreeSet::is_empty)
        {
            return Ok(PersistentGcStepReport::default());
        }
        let state = match self.persistent_gc_state.as_mut() {
            Some(state) => state,
            None => self
                .persistent_gc_state
                .insert(Self::new_persistent_gc_state_for_epoch(
                    object_table,
                    committed_roots.unwrap_or_default(),
                    shared_epoch,
                )?),
        };
        if shared_epoch.is_some() {
            state.set_shared_epoch(shared_epoch);
        }
        state.observe_commit_delta(object_table, delta, PersistentGcBudget::objects(1))
    }

    pub(crate) fn observe_persistent_gc_commit_delta_after_commit_best_effort(
        &mut self,
        object_table: &mut ObjectTable,
        delta: &PersistentGcCommitDelta,
    ) -> PersistentGcStepReport {
        match self.observe_persistent_gc_commit_delta_after_commit(object_table, delta) {
            Ok(report) => report,
            Err(_) => {
                self.persistent_gc_state = None;
                PersistentGcStepReport::default()
            }
        }
    }

    pub(crate) fn apply_committed_persistent_root_delta(
        &mut self,
        delta: PersistentRootDelta,
    ) -> Result<()> {
        let applying_during_shared_terminal_commit = self.shared_region_runtime.is_some()
            && self.active.is_some()
            && current_thread_transaction() == self.active
            && self.terminal_commit_active;
        ensure!(
            applying_during_shared_terminal_commit
                || (self.active.is_none() && current_thread_transaction().is_none()),
            "committed persistent root delta can only be applied after complete_commit"
        );
        if delta.is_empty() {
            return Ok(());
        }

        if let Some(runtime) = &self.shared_region_runtime {
            let root_keys = delta.roots.keys().copied().collect::<Vec<_>>();
            let reserved_versions = delta
                .roots
                .keys()
                .copied()
                .map(|key| {
                    let version = self
                        .pending_persistent_root_versions
                        .get(&key)
                        .copied()
                        .context("shared persistent root publication version was not reserved")?;
                    Ok((key, version))
                })
                .collect::<Result<BTreeMap<_, _>>>()?;
            runtime.apply_committed_persistent_root_delta(delta, reserved_versions)?;
            for key in root_keys {
                self.pending_persistent_root_versions.remove(&key);
            }
            return Ok(());
        }

        let next_versions = delta
            .roots
            .keys()
            .copied()
            .map(|key| {
                let next_version = self
                    .persistent_root_versions
                    .get(&key)
                    .copied()
                    .unwrap_or(0)
                    .checked_add(1)
                    .context("persistent root version overflow")?;
                Ok((key, next_version))
            })
            .collect::<Result<Vec<_>>>()?;

        for (key, roots) in delta.roots {
            if roots.is_empty() {
                self.persistent_roots.remove(&key);
            } else {
                self.persistent_roots.insert(key, roots);
            }
        }
        for (key, version) in next_versions {
            self.persistent_root_versions.insert(key, version);
        }
        Ok(())
    }

    pub(crate) fn commit_shared_persistent_root_delta_before_complete_commit(
        &mut self,
        delta: PersistentRootDelta,
    ) -> Result<()> {
        self.ensure_active()?;
        ensure!(
            self.shared_region_runtime.is_some(),
            "shared persistent root commit requires a shared region runtime"
        );
        ensure!(
            self.terminal_commit_active,
            "shared persistent root commit requires an active terminal commit"
        );
        self.apply_committed_persistent_root_delta(delta)
    }

    pub(crate) fn finish_committed_cleanup_after_durable_commit_error(&mut self) -> Result<()> {
        self.ensure_active()?;
        ensure!(
            self.terminal_commit_active,
            "durable commit cleanup requires an active terminal commit"
        );
        self.ensure_no_pending_conflict_aborted_allocated_objects()?;
        self.retry_post_commit_linear_undo_retirement();
        let result = self.bump_active_versioned_write_granules();
        Self::combine_results(
            result,
            self.clear_active(),
            "failed to clear transaction after durable commit error",
        )
    }

    pub(crate) fn persistent_root_ids(&self) -> Result<BTreeSet<ObjectId>> {
        if let Some(runtime) = &self.shared_region_runtime {
            return runtime.persistent_root_ids();
        }
        Ok(self
            .persistent_roots
            .values()
            .flat_map(|roots| roots.iter().copied())
            .collect())
    }

    fn ensure_persistent_gc_inactive(&self, message: &'static str) -> Result<()> {
        ensure!(
            self.active.is_none()
                && self.suspended.is_empty()
                && current_thread_transaction().is_none(),
            message
        );
        Ok(())
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn direct_extern_history_is_quiescent(&self) -> Result<bool> {
        self.visibility_for_new_workspace()
            .extern_bridge_history_is_quiescent()
    }

    pub(crate) fn can_collect_volatile_objects(&self) -> bool {
        !self.publication_requires_recovery() && self.application_is_quiescent()
    }

    /// Persistent maintenance can resume an already installed moving cursor
    /// while its recovery latch keeps all application/volatile-GC paths closed.
    pub(crate) fn can_service_persistent_gc(&self) -> bool {
        if self.can_collect_volatile_objects() {
            return true;
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        {
            return self.can_resume_installed_direct_move();
        }
        #[cfg(not(feature = "transaction-gc-offset-moving"))]
        {
            false
        }
    }

    fn application_is_quiescent(&self) -> bool {
        self.active.is_none()
            && self.suspended.is_empty()
            && current_thread_transaction().is_none()
            && !self.terminal_commit_active
            && self.pending_conflict_aborted_allocated_objects.is_empty()
    }

    /// Select current PGC evidence before installing the scan-rebuilt RAM table.
    /// A region with no PGC publication needs a fresh reachability trace.
    pub(crate) fn prepare_durable_gc_recovery(
        &mut self,
        recovered: &crate::runtime::vm::RecoveredRegion,
        algorithm: TransactionPersistentCollector,
    ) -> Result<bool> {
        ensure!(
            !recovered
                .gc_records
                .iter()
                .any(|record| record.stream_id == 0x1fff_fffe),
            "unsupported retired durable GC format"
        );
        if let Some(reference) = recovered.gc_manifest {
            return self.recover_paged_gc_from(
                reference,
                &recovered.application_frontier,
                recovered.forgotten_application_commits,
                Some(recovered),
                algorithm,
            );
        }
        self.durable_gc_recovery_retraced = true;
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.set_durable_gc_pending(false)?;
        }
        Ok(false)
    }

    #[cfg(test)]
    fn recover_paged_gc(
        &mut self,
        reference: GcPageRef,
        application_frontier: &BTreeMap<u32, u64>,
        anonymous: u64,
    ) -> Result<bool> {
        self.recover_paged_gc_from(
            reference,
            application_frontier,
            anonymous,
            None,
            TransactionPersistentCollector::RetainedGraph,
        )
    }

    fn recover_paged_gc_from(
        &mut self,
        reference: GcPageRef,
        application_frontier: &BTreeMap<u32, u64>,
        anonymous: u64,
        recovered: Option<&crate::runtime::vm::RecoveredRegion>,
        algorithm: TransactionPersistentCollector,
    ) -> Result<bool> {
        let mut store = match &self.recovery_gc_reader {
            Some(reader) => reader.clone(),
            None => self.durable_log.gc_page_reader()?,
        };
        let collector = PagedDurableGc::recover_ref(
            &mut store,
            reference,
            paged_gc_config(TransactionPersistentGcConfig::default())?,
        )?;
        ensure!(
            runtime_context_collector(collector.context())? == algorithm,
            "durable GC mark format differs from the selected collector"
        );
        if !collector::dispatch_collector!(algorithm, C => C::RECOVERS_RETAINED_CURSOR)
            && !collector.complete()
        {
            let report = collector.report();
            ensure!(
                report.phase == durable_gc::GcPhase::Roots
                    && report.root_cursor == 0
                    && report.pending == 0,
                "unfinished completed-import GC manifest contains a retained scan cursor"
            );
        }
        #[cfg(feature = "transaction-gc-offset-moving")]
        if let Some(selected) =
            crate::runtime::vm::block_region::ValidatedControlBundle::read_selected(&store, 0)?
        {
            if let Some(rebound) = selected.trace_rebind() {
                rebound.payload().validate_collector(&collector)?;
            }
        }
        let (roots, root_count, frontier) = decode_paged_runtime_context(collector.context())?;
        ensure!(
            gc_blob_len(&mut store, roots)?
                == root_count
                    .checked_mul(8)
                    .context("GC root manifest length overflow")?,
            "GC root manifest coverage mismatch"
        );
        ensure!(
            collector.report().root_cursor <= root_count,
            "GC recovery root cursor exceeds captured roots"
        );
        visit_recovery_context(&mut store, roots, ContextTag::Roots, |_, part| {
            ensure!(
                part.len() % 8 == 0,
                "GC recovery root leaf is not ID aligned"
            );
            Ok(())
        })?;
        let expected = gc_manifest_encode(
            &[],
            application_frontier,
            collector.view().birth_frontier,
            anonymous,
        )?;
        let frontier_len = gc_blob_len(&mut store, frontier)?;
        let mut same = frontier_len == expected.len() as u64;
        let mut record = [0u8; 12];
        let mut filled = 0;
        let mut previous_stream = None;
        visit_recovery_context(
            &mut store,
            frontier,
            ContextTag::Frontier,
            |offset, part| {
                if same {
                    let at = usize::try_from(offset).context("GC frontier offset overflow")?;
                    same = at
                        .checked_add(part.len())
                        .and_then(|end| expected.get(at..end))
                        == Some(part);
                }
                let records = if offset == 0 {
                    frontier::validate_header(part, frontier_len, collector.view().birth_frontier)?;
                    &part[frontier::HEADER_LEN..]
                } else {
                    part
                };
                for &byte in records {
                    record[filled] = byte;
                    filled += 1;
                    if filled == record.len() {
                        let stream = u32::from_le_bytes(record[..4].try_into().unwrap());
                        ensure!(
                            crate::runtime::vm::block_region::is_application_log_stream(stream)
                                && previous_stream.is_none_or(|previous| previous < stream),
                            "invalid GC runtime frontier stream ordering"
                        );
                        previous_stream = Some(stream);
                        filled = 0;
                    }
                }
                Ok(())
            },
        )?;
        ensure!(
            frontier_len >= frontier::HEADER_LEN as u64 && filled == 0,
            "GC runtime frontier record truncated"
        );
        let complete = collector.complete();
        let interleave = interleaved_runtime_context(collector.context())?;
        let reclamation = runtime_context_reclamation(collector.context())?;
        let final_view = decode_final_view_ref(collector.context())?;
        ensure!(
            final_view.is_none() || complete,
            "final GC authority has unfinished tracing"
        );
        if let Some(reference) = final_view {
            let mut bytes = Vec::new();
            visit_recovery_context(&mut store, reference, ContextTag::View, |_, part| {
                bytes.extend_from_slice(part);
                Ok(())
            })?;
            RetainedObjectCut::decode(&bytes)?;
        }
        ensure!(
            !collector::dispatch_collector!(algorithm, C => C::SYNCHRONOUS) || !interleave,
            "reference GC cannot recover an interleaved cycle"
        );
        let finalized = !interleave || final_view.is_some();
        // In-place homes: the marker's E versions lived in this process's RAM
        // home version store, which the crash discarded, and the homes have
        // since been overwritten. Marking cannot resume. The cycle is
        // abandoned and recaptured: nothing was reclaimed before the F seal, so
        // this loses time, not data. A complete mark (before the F seal) needs
        // no further body reads, only the durable marks and record versions,
        // so it resumes as before.
        if <super::SelectedLoggingScheme as super::LoggingScheme>::IN_PLACE_OBJECTS
            && interleave
            && !complete
        {
            self.gc_progress_lost_on_crash += 1;
            if let Some(runtime) = &self.shared_region_runtime {
                runtime.set_durable_gc_pending(false)?;
            }
            self.durable_gc_recovery_retraced = true;
            return Ok(false);
        }
        let completed_authority = complete && finalized;
        let view_ref = decode_retained_view_ref(collector.context())?;
        let mut view_bytes = Vec::new();
        visit_recovery_context(&mut store, view_ref, ContextTag::View, |_, part| {
            view_bytes.extend_from_slice(part);
            Ok(())
        })?;
        let cut = RetainedObjectCut::decode(&view_bytes)?;
        let retained_view = if completed_authority {
            None
        } else if let Some(recovered) = recovered {
            Some(RetainedGraphView::new(recovered, &cut, &store)?)
        } else {
            let mut retained = None;
            self.durable_log
                .with_recovered_region_snapshot(&mut |recovered, _| {
                    retained = Some(RetainedGraphView::new(recovered, &cut, &store)?);
                    Ok(())
                })?;
            retained
        };
        ensure!(
            !self.gc_maintenance_replay || (completed_authority && same),
            "maintenance recovery changed its completed application view"
        );
        ensure!(
            interleave || complete || same,
            "application changed during unfinished quiescent GC"
        );
        if complete {
            // Validate every mark dependency without requiring bodies that were
            // reachable only through a former process's host handles. These IDs
            // are structural evidence, not additional roots for a fresh trace.
            let mut cursor = durable_gc::paged::LiveCursor::default();
            let mut count = 0u64;
            while collector.next_live(&mut store, &mut cursor)?.is_some() {
                count = count
                    .checked_add(1)
                    .context("GC recovered mark count overflow")?;
            }
            ensure!(
                count == collector.report().discovered,
                "GC recovered mark coverage mismatch"
            );
        }
        if let Some(runtime) = &self.shared_region_runtime {
            runtime
                .observe_persistent_object_allocation_frontier(collector.view().birth_frontier)?;
            runtime.set_durable_gc_pending(!completed_authority || self.gc_maintenance_replay)?;
        }
        self.paged_gc = Some(Box::new(RuntimePagedGc {
            collector,
            #[cfg(feature = "transaction-gc-parallel")]
            parallel_trace: None,
            retained_view,
            interleave,
            reclamation,
            finalized,
            closing: None,
            next_sequence: reference.sequence + 1,
            next_txid: reference.txid + 1,
            cleanup: Default::default(),
            obsolete_records: 0,
            resident_cursor: None,
            resident_done: false,
            retirement: Default::default(),
            cleaner: durable_gc::cleaner::MixedChunkCleaner::for_reclamation(
                reference.epoch,
                reclamation,
            ),
            control: None,
            retirement_control: None,
            forget_barrier: None,
            forget_control: None,
            anchor: None,
            history: None,
            // A reopened completed mark can start a fresh cycle. No completed
            // postmark intent is inferred from it, and no physical retirement
            // resumes without a new acknowledged manifest and exact anchor.
            cleanup_done: completed_authority,
            postmark: PagedPostmark::WholeDead,
        }));
        self.durable_gc_recovery_retraced = completed_authority && !same;
        Ok(!completed_authority || same)
    }

    /// Call after prepare_durable_gc_recovery and before tracing object bodies.
    /// An unfinished fixed-view mark still needs ALL captured roots, including
    /// host/bridge roots whose slots have already been scanned. Their transitive
    /// closure supplies pending and already marked dependencies on resume. An
    /// uncertain post-mark relocation also needs these roots until source
    /// reconciliation completes, even though its mark is already complete.
    pub(crate) fn durable_gc_recovery_required_roots(&mut self) -> Result<Vec<u64>> {
        let Some(cycle) = &self.paged_gc else {
            return Ok(Vec::new());
        };
        if cycle.collector.complete() && cycle.finalized && !self.gc_maintenance_replay {
            return Ok(Vec::new());
        }
        let (roots, count, _) = decode_paged_runtime_context(cycle.collector.context())?;
        let mut store = match &self.recovery_gc_reader {
            Some(reader) => reader.clone(),
            None => self.durable_log.gc_page_reader()?,
        };
        let mut required = Vec::new();
        if cycle.interleave && cycle.finalized && self.gc_maintenance_replay {
            let mut cursor = durable_gc::paged::LiveCursor::default();
            while let Some(id) = cycle.collector.next_live(&mut store, &mut cursor)? {
                required.push(id);
            }
            return Ok(required);
        }
        let len = visit_recovery_context(&mut store, roots, ContextTag::Roots, |_, part| {
            ensure!(part.len() % 8 == 0, "GC recovery roots are not ID aligned");
            required.extend(
                part.chunks_exact(8)
                    .map(|bytes| u64::from_le_bytes(bytes.try_into().unwrap())),
            );
            Ok(())
        })?;
        ensure!(
            count.checked_mul(8) == Some(len) && u64::try_from(required.len()).ok() == Some(count),
            "GC recovery root count mismatch"
        );
        Ok(required)
    }

    pub(crate) fn durable_gc_recovery_contains(&mut self, object: ObjectId) -> Result<bool> {
        if let Some(cycle) = &mut self.paged_gc {
            if !cycle.collector.complete() || !cycle.finalized {
                return Ok(true);
            }
            let mut store = match &self.recovery_gc_reader {
                Some(reader) => reader.clone(),
                None => self.durable_log.gc_page_reader()?,
            };
            return Ok(object.object_index >= cycle.collector.view().birth_frontier
                || cycle
                    .collector
                    .contains_live(&mut store, object.object_index)?);
        }
        bail!("GC recovery selection missing")
    }

    pub(crate) fn durable_gc_allocation_frontier(&self) -> Option<u64> {
        self.paged_gc
            .as_ref()
            .map(|cycle| cycle.collector.view().birth_frontier)
    }

    pub(crate) fn validate_durable_gc_recovery_winners(
        &mut self,
        winners: &[crate::runtime::vm::RecoveredObjectWinner],
    ) -> Result<()> {
        self.validate_durable_gc_recovery_lookup(|id| {
            Ok(winners
                .binary_search_by_key(&id, |winner| winner.object_id)
                .is_ok())
        })
    }

    /// Check the completed proof against scan-rebuilt resident winners.
    /// Lookup errors are never interpreted as
    /// absence, and an unfinished mark does not authorize omission.
    pub(crate) fn validate_durable_gc_recovery_lookup(
        &mut self,
        mut contains: impl FnMut(u64) -> Result<bool>,
    ) -> Result<()> {
        if let Some(cycle) = &self.paged_gc {
            if !cycle.collector.complete() || !cycle.finalized {
                return Ok(());
            }
            let mut store = match &self.recovery_gc_reader {
                Some(reader) => reader.clone(),
                None => self.durable_log.gc_page_reader()?,
            };
            let mut cursor = durable_gc::paged::LiveCursor::default();
            while let Some(id) = cycle.collector.next_live(&mut store, &mut cursor)? {
                ensure!(
                    contains(id)?,
                    "completed GC live object is missing from durable storage"
                );
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn retained_gc_final_flush_pending_for_test(&self) -> bool {
        self.paged_gc.as_ref().is_some_and(|cycle| {
            cycle.interleave
                && !cycle.finalized
                && cycle.collector.needs_flush()
                && decode_final_view_ref(cycle.collector.context()).is_ok_and(|view| view.is_some())
        })
    }

    #[cfg(test)]
    pub(super) fn retained_gc_closing_for_test(&self) -> (bool, bool) {
        self.paged_gc.as_ref().map_or((false, false), |cycle| {
            (
                cycle.collector.complete() && !cycle.finalized && cycle.closing.is_some(),
                cycle.finalized,
            )
        })
    }

    pub(crate) fn durable_gc_page_reader(&self) -> Result<persist::GcPageReader> {
        self.durable_log.gc_page_reader()
    }
    #[cfg(test)]
    pub(crate) fn committed_gc_progress_for_test(&self) -> Option<(durable_gc::GcPhase, u64, u64)> {
        self.paged_gc
            .as_ref()
            .map(|cycle| cycle.collector.committed_progress_for_test())
    }

    #[cfg(test)]
    pub(crate) fn durable_gc_log_for_test(&self) -> &TxDurableLog {
        &self.durable_log
    }

    pub(crate) fn retained_gc_metadata_usage(&self) -> RetainedGcMetadataUsage {
        let e = self
            .gc_capture
            .as_ref()
            .and_then(|capture| capture.retained_view.as_ref())
            .or_else(|| {
                self.paged_gc
                    .as_ref()
                    .and_then(|cycle| cycle.retained_view.as_ref())
            })
            .map(|view| view.metadata_usage());
        let (closing_inventory_entries, closing_keep_entries, closing_inline_bytes_lower_bound) =
            self.paged_gc
                .as_ref()
                .and_then(|cycle| cycle.closing.as_ref())
                .map_or((0, 0, 0), |closing| closing.metadata_usage());
        RetainedGcMetadataUsage {
            e,
            closing_inventory_entries,
            closing_keep_entries,
            closing_inline_bytes_lower_bound,
        }
    }

    pub(crate) fn durable_gc_phase(&self) -> &'static str {
        #[cfg(feature = "transaction-gc-offset-moving")]
        if self.direct_moving_retirement.is_some() && !self.gc_maintenance_replay {
            return "reclaim";
        }
        if self.gc_maintenance_replay {
            "recovery"
        } else if self.gc_capture.is_some() {
            "capture"
        } else if let Some(cycle) = self.paged_gc.as_ref().filter(|c| !c.cleanup_done) {
            if !cycle.collector.complete() {
                "mark"
            } else if !cycle.finalized {
                "seal"
            } else {
                "reclaim"
            }
        } else if self
            .shared_region_runtime
            .as_ref()
            .is_some_and(|runtime| runtime.ensure_durable_gc_mutation_allowed().is_err())
        {
            "recovery"
        } else {
            "idle"
        }
    }

    /// Test only: the open cycle's postmark step, by name.
    #[cfg(test)]
    pub(crate) fn gc_postmark_for_test(&self) -> Option<String> {
        self.paged_gc
            .as_ref()
            .map(|cycle| format!("{:?}", cycle.postmark))
    }

    fn owns_retained_trace(&self) -> bool {
        self.gc_capture.is_none()
            && !self.gc_maintenance_replay
            && self.paged_gc.as_ref().is_some_and(|cycle| {
                cycle.retained_view.is_some()
                    && !cycle.collector.complete()
                    && !cycle.finalized
                    && !cycle.cleanup_done
                    && cycle.closing.is_none()
            })
    }

    pub(crate) fn owns_retained_preparation(&self, config: TransactionPersistentGcConfig) -> bool {
        config.max_slices == Some(1)
            && self.gc_capture.is_none()
            && !self.gc_maintenance_replay
            && self.paged_gc.as_ref().is_some_and(|cycle| {
                cycle.interleave
                    && cycle.collector.complete()
                    && !cycle.finalized
                    && !cycle.cleanup_done
                    && cycle
                        .closing
                        .as_ref()
                        .is_some_and(RetainedClosing::is_private_preparation)
            })
    }

    pub(crate) fn durable_gc_needs_root_handles(
        &self,
        config: TransactionPersistentGcConfig,
    ) -> bool {
        if self.gc_capture.is_some() || (config.max_slices.is_some() && self.owns_retained_trace())
        {
            return false;
        }
        self.paged_gc.as_ref().is_none_or(|cycle| {
            cycle.cleanup_done
                || (cycle.interleave
                    && !cycle.finalized
                    && cycle
                        .closing
                        .as_ref()
                        .is_none_or(|closing| closing.needs_root_handles(config)))
        })
    }

    #[cfg(all(test, feature = "transaction"))]
    pub(crate) fn durable_persistent_gc(
        &mut self,
        objects: &mut ObjectTable,
        handles: Vec<TransactionRefBits>,
        config: TransactionPersistentGcConfig,
        storage_config: &TransactionConfig,
    ) -> Result<TransactionPersistentGcReport> {
        self.durable_persistent_gc_with_collector(
            objects,
            handles,
            config,
            storage_config,
            TransactionPersistentCollector::default(),
        )
    }

    #[cfg(feature = "transaction")]
    pub(crate) fn durable_persistent_gc_with_collector(
        &mut self,
        objects: &mut ObjectTable,
        handles: Vec<TransactionRefBits>,
        config: TransactionPersistentGcConfig,
        storage_config: &TransactionConfig,
        algorithm: TransactionPersistentCollector,
    ) -> Result<TransactionPersistentGcReport> {
        let state_started = std::time::Instant::now();
        super::compatibility::validate_gc(algorithm, config)?;
        ensure!(
            self.can_collect_volatile_objects(),
            "persistent collection requires quiescent transaction state"
        );
        let admission = if config.max_slices.is_some() && self.owns_retained_trace() {
            GcAdmissionMode::RetainedTrace
        } else if self.owns_retained_preparation(config) {
            GcAdmissionMode::RetainedPreparation
        } else {
            GcAdmissionMode::Durable
        };
        let mut measurements = [0u64; 12];
        let mut result = self.with_persistent_gc_admission(
            objects,
            admission,
            |_, _, permit, state, objects| {
                let operation_started = std::time::Instant::now();
                let operation_result = (|| {
                    // Step 7: under a trace admission an E cut (a new capture,
                    // a capture in progress, or a cycle recovered from its
                    // manifest) needs no pending commit, and maintenance
                    // replay the full barrier. Checked before the retained
                    // admission latch, so a refusal leaves it as it was.
                    let cutting = state.gc_capture.is_some()
                        || state.paged_gc.as_ref().is_none_or(|cycle| {
                            cycle.collector.complete() && cycle.cleanup_done
                        });
                    if cutting && !state.gc_step_admits(super::gc_step::GcStep::Capture)? {
                        bail!("MVCC commits are pending");
                    }
                    if state.gc_maintenance_replay
                        && !state.gc_step_admits(super::gc_step::GcStep::Quiescent)?
                    {
                        bail!("MVCC snapshots are active");
                    }
                    if let Some(runtime) = &state.shared_region_runtime {
                        runtime.close_retained_gc_admission()?;
                    }
                    // Resolve typed root words under the actual GC permit. A physical
                    // root that cannot be authenticated must stop collection, including
                    // at closed F handoff where ordinary user admission is unavailable.
                    let root_auth_started = std::time::Instant::now();
                    let mut collector_handles = Vec::with_capacity(handles.len());
                    let mut successfully_normalized = BTreeSet::<TransactionRefBits>::new();
                    for handle in handles {
                        if successfully_normalized.contains(&handle) {
                            continue;
                        }
                        #[cfg(feature = "transaction-address-offset")]
                        let object = match super::direct_address::DirectRef::decode(handle) {
                            Ok(super::direct_address::DirectRef::Persistent(reference)) => {
                                let runtime = state
                                    .shared_region_runtime
                                    .as_ref()
                                    .context("persistent GC root requires shared runtime")?;
                                let permit =
                                    permit.context("persistent GC root requires GC admission")?;
                                let space =
                                    state.durable_log.direct_address_space(runtime.clone())?;
                                Some(
                            space
                                .resolve(
                                    reference,
                                    super::persist::direct_address::DirectSourceAdmission::Gc(
                                        permit,
                                    ),
                                )
                                .with_context(|| {
                                    format!("cannot authenticate persistent GC root {handle:#x}")
                                })?
                                .identity(),
                        )
                            }
                            _ => state.known_object_id_for_transaction_ref_handle(objects, handle),
                        };
                        #[cfg(not(feature = "transaction-address-offset"))]
                        let object =
                            state.known_object_id_for_transaction_ref_handle(objects, handle);
                        if let Some(object) = object {
                            collector_handles
                                .push(objects.transaction_ref_handle_for_object_id(object)?);
                            // Keep full bits and input order. Unknown nonobjects remain
                            // retryable; canonical conversion errors propagate above.
                            successfully_normalized.insert(handle);
                        }
                    }
                    measurements[0] = gc_measurement_nanos(root_auth_started);
                    let handles = collector_handles;
                    let mut report = TransactionPersistentGcReport {
                        recovery_retraced: state.durable_gc_recovery_retraced,
                        ..Default::default()
                    };
                    let mut prepared_capture = None;
                    if state.paged_gc.is_none() && state.gc_capture.is_none() {
                        let probe_started = std::time::Instant::now();
                        let stabilize_started = std::time::Instant::now();
                        state.durable_log.stabilize_gc_log_history()?;
                        measurements[2] = gc_measurement_nanos(stabilize_started);
                        let mut reference = None;
                        let mut frontier = BTreeMap::new();
                        let mut anonymous = 0;

                        let snapshot_started = std::time::Instant::now();
                        state.durable_log.with_recovered_region_snapshot(
                            &mut |recovered, mapped| {
                                let callback_started = std::time::Instant::now();
                                let callback_result = {
                                    // Preserve callback argument destruction before the caller
                                    // sees its result, and include that drop in this timer.
                                    let mapped = mapped;
                                    (|| {
                                        ensure!(
                                            !recovered
                                                .gc_records
                                                .iter()
                                                .any(|r| r.stream_id == 0x1fff_fffe),
                                            "unsupported retired durable GC format"
                                        );
                                        reference = recovered.gc_manifest;
                                        if reference.is_some() {
                                            frontier = recovered.application_frontier.clone();
                                            anonymous = recovered.forgotten_application_commits;
                                        } else if !state.gc_maintenance_replay {
                                            // Use the same recovered authority under this permit. Defer
                                            // capture errors until the no-manifest pending reset below.
                                            prepared_capture =
                                                Some(state.durable_log.gc_page_reader().and_then(
                                                    |reader| {
                                                        let cut_started = std::time::Instant::now();
                                                        let cut_result = PreparedCaptureCut::new(
                                                            recovered,
                                                            mapped.is_some(),
                                                            &reader,
                                                        );
                                                        measurements[9] = measurements[9]
                                                            .saturating_add(gc_measurement_nanos(
                                                                cut_started,
                                                            ));
                                                        cut_result
                                                    },
                                                ));
                                        }
                                        Ok(())
                                    })()
                                };
                                measurements[8] = measurements[8]
                                    .saturating_add(gc_measurement_nanos(callback_started));
                                callback_result
                            },
                        )?;
                        measurements[3] = gc_measurement_nanos(snapshot_started);
                        if let Some(reference) = reference {
                            let recovery_started = std::time::Instant::now();
                            state.note_gc_cut()?;
                            state.recover_paged_gc_from(
                                reference, &frontier, anonymous, None, algorithm,
                            )?;
                            state.flush_gc_progress_lost();
                            measurements[4] = gc_measurement_nanos(recovery_started);
                        } else {
                            ensure!(
                                !state.gc_maintenance_replay,
                                "maintenance recovery lost its completed GC proof"
                            );
                            if let Some(runtime) = &state.shared_region_runtime {
                                runtime.set_durable_gc_pending(false)?;
                            }
                        }
                        measurements[1] = gc_measurement_nanos(probe_started);
                    }
                    report.recovery_retraced = state.durable_gc_recovery_retraced;
                    if state.gc_maintenance_replay {
                        state.recover_gc_maintenance_objects(objects)?;
                    }
                    if state.gc_capture.is_none()
                        && state
                            .paged_gc
                            .as_ref()
                            .is_none_or(|cycle| cycle.collector.complete() && cycle.cleanup_done)
                    {
                        let capture_started = std::time::Instant::now();
                        state.note_gc_cut()?;
                        state.start_paged_gc_capture(
                            objects,
                            handles.clone(),
                            config.interleave_transactions,
                            config.reclamation,
                            prepared_capture.transpose()?,
                        )?;
                        measurements[5] = gc_measurement_nanos(capture_started);
                    }
                    if state.gc_capture.is_some() {
                        let capture_started = std::time::Instant::now();
                        state.advance_gc_capture(objects, config, &mut report, algorithm)?;
                        measurements[6] = gc_measurement_nanos(capture_started);
                        if state.paged_gc.is_none() {
                            return Ok(report);
                        }
                    }
                    let cycle_started = std::time::Instant::now();
                    let mut cycle = state.paged_gc.take().context("paged GC cycle missing")?;
                    measurements[10] = gc_measurement_nanos(cycle_started);
                    if cycle.interleave {
                        state
                            .shared_region_runtime
                            .as_ref()
                            .context("retained GC requires shared runtime")?
                            .set_retained_gc_admission(if cycle.finalized {
                                region_runtime::RetainedGcAdmission::Finalized
                            } else {
                                region_runtime::RetainedGcAdmission::ExclusiveTrace
                            })?;
                    }
                    report.epoch = cycle.collector.epoch();
                    report.reclamation = cycle.reclamation;
                    while let Err(error) = cycle.collector.set_config(paged_gc_config(config)?) {
                        let progress = cycle.collector.report();
                        if !progress.checkpoint_active
                            && progress.dirty_pages == 0
                            && progress.buffered_work == 0
                        {
                            let cycle_started = std::time::Instant::now();
                            state.paged_gc = Some(cycle);
                            measurements[11] = measurements[11]
                                .saturating_add(gc_measurement_nanos(cycle_started));
                            return Err(error);
                        }
                        if config
                            .max_slices
                            .is_some_and(|maximum| report.slices >= maximum)
                        {
                            report.marked_objects = progress.discovered;
                            let cycle_started = std::time::Instant::now();
                            state.paged_gc = Some(cycle);
                            measurements[11] = measurements[11]
                                .saturating_add(gc_measurement_nanos(cycle_started));
                            return Ok(report);
                        }
                        Self::flush_paged_gc(&mut state.durable_log, &mut cycle, &mut report)?;
                    }
                    let result = state.advance_paged_gc_cycle(
                        objects,
                        config,
                        storage_config,
                        &mut cycle,
                        &mut report,
                        permit,
                        &handles,
                        algorithm,
                        admission == GcAdmissionMode::RetainedTrace,
                    );
                    // Any uncertain operation must rediscover the durable publication.
                    if result.is_err() && cycle.collector.complete() && cycle.finalized {
                        if cycle
                            .control
                            .as_ref()
                            .is_some_and(|capture| capture.is_finalizing())
                            || matches!(
                                cycle.postmark,
                                PagedPostmark::ControlRetire
                                    | PagedPostmark::ForgetControl
                                    | PagedPostmark::Complete
                            )
                        {
                            let cycle_started = std::time::Instant::now();
                            state.paged_gc = Some(cycle);
                            measurements[11] = measurements[11]
                                .saturating_add(gc_measurement_nanos(cycle_started));
                            return result.map(|_| report);
                        }
                        state.gc_maintenance_replay = true;
                    }
                    result?;
                    if !report.complete
                        && cycle.interleave
                        && (!cycle.collector.complete()
                            || cycle
                                .closing
                                .as_ref()
                                .is_some_and(RetainedClosing::can_interleave))
                    {
                        state
                            .shared_region_runtime
                            .as_ref()
                            .context("retained GC requires shared runtime")?
                            .set_retained_gc_admission(
                                region_runtime::RetainedGcAdmission::OpenTrace,
                            )?;
                        report.transactions_allowed = true;
                    }
                    report.transactions_allowed |= report.complete;
                    let cycle_started = std::time::Instant::now();
                    state.paged_gc = if report.complete { None } else { Some(cycle) };
                    if report.complete {
                        state.gc_snapshot_floor = None;
                    }
                    measurements[11] =
                        measurements[11].saturating_add(gc_measurement_nanos(cycle_started));
                    Ok(report)
                })();
                measurements[7] = gc_measurement_nanos(operation_started);
                if state.gc_call_traced {
                    if let Ok(report) = &operation_result {
                        state
                            .visibility_for_new_workspace()
                            .note_gc_trace_slices(report.slices);
                    }
                }
                operation_result
            },
        );
        let state_nanos = gc_measurement_nanos(state_started);
        if let Ok(report) = &mut result {
            report.measurement_state_nanos = state_nanos;
            report.measurement_operation_nanos = measurements[7];
            report.measurement_root_auth_nanos = measurements[0];
            report.measurement_entry_probe_nanos = measurements[1];
            report.measurement_stabilize_nanos = measurements[2];
            report.measurement_snapshot_nanos = measurements[3];
            report.measurement_manifest_recovery_nanos = measurements[4];
            report.measurement_capture_begin_nanos = measurements[5];
            report.measurement_capture_step_nanos = measurements[6];
            report.measurement_snapshot_callback_nanos = measurements[8];
            report.measurement_prepared_cut_nanos = measurements[9];
            report.measurement_cycle_take_nanos = measurements[10];
            report.measurement_cycle_restore_nanos = measurements[11];
            report.measurement_cycle_size_bytes = core::mem::size_of::<RuntimePagedGc>() as u64;
            report.measurement_control_finalize_in_operation_nanos = report.control_finalize_nanos;
        }
        result
    }

    /// Add abandoned-cycle counts to the region's home store counters. Call
    /// once the state belongs to its final runtime.
    pub(crate) fn flush_gc_progress_lost(&mut self) {
        let lost = core::mem::take(&mut self.gc_progress_lost_on_crash);
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.note_gc_progress_lost_on_crash(lost);
        }
    }

    fn recover_gc_maintenance_objects(&mut self, objects: &mut ObjectTable) -> Result<()> {
        // The failed cycle was dropped before replay. Rebuild allocator state
        // before starting another copy, releasing only abandoned reservations.
        self.durable_log.refresh_after_gc_failure()?;
        // Lost acknowledgment may have moved a detached live host/bridge
        // object. Keep its captured root closure until physical sources have
        // been reconciled, rather than tracing only current durable roots.
        let required_roots = self.durable_gc_recovery_required_roots()?;
        let cycle = self
            .paged_gc
            .as_ref()
            .context("relocation replay has no GC manifest")?;
        ensure!(
            cycle.collector.complete(),
            "relocation replay requires completed liveness"
        );
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("relocation replay requires shared runtime")?;
        let mut reader = self.durable_log.gc_page_reader()?;
        self.durable_log
            .with_recovered_region_snapshot(&mut |recovered, mapped| {
                let mapped = mapped.context("relocation replay requires mapped storage")?;
                // Recovery has already validated committed redirect chains before
                // decoding application publications. Preserve handle-to-ID aliases
                // while reconciling their physical source locations in place.
                for winner in recovered.materialize_reachable_objects_with_roots(&required_roots)? {
                    if winner.object_id < cycle.collector.view().birth_frontier
                        && !cycle
                            .collector
                            .contains_live(&mut reader, winner.object_id)?
                    {
                        continue;
                    }
                    if let Some(entry) = runtime
                        .reconcile_recovered_persistent_object_winner(&winner, mapped.clone())?
                    {
                        objects.install_persistent_object_directory_entry(entry)?;
                    }
                }
                Ok(())
            })?;
        self.gc_maintenance_replay = false;
        Ok(())
    }

    fn start_paged_gc_capture(
        &mut self,
        objects: &mut ObjectTable,
        handles: Vec<u32>,
        interleave: bool,
        reclamation: super::TransactionGcReclamation,
        prepared_capture: Option<PreparedCaptureCut>,
    ) -> Result<()> {
        let mut previous_epoch = self
            .paged_gc
            .as_ref()
            .map_or(0, |cycle| cycle.collector.epoch());
        let mut next_txid = self.paged_gc.as_ref().map_or(1, |cycle| cycle.next_txid);
        let capture = if let Some(capture) = prepared_capture {
            capture
        } else {
            let reader = self.durable_log.gc_page_reader()?;
            let mut capture = None;
            self.durable_log
                .with_recovered_region_snapshot(&mut |recovered, mapped| {
                    capture = Some(PreparedCaptureCut::new(
                        recovered,
                        mapped.is_some(),
                        &reader,
                    )?);
                    ensure!(
                        !recovered
                            .gc_records
                            .iter()
                            .any(|r| r.stream_id == 0x1fff_fffe),
                        "unsupported retired durable GC format"
                    );
                    Ok(())
                })?;
            capture.context("persistent GC requires mapped durable storage")?
        };
        if let Some(reference) = capture.previous_manifest {
            previous_epoch = previous_epoch.max(reference.epoch);
            next_txid = next_txid.max(reference.txid + 1);
        }
        previous_epoch = previous_epoch.max(
            self.durable_log
                .gc_page_reader()?
                .max_observed_pgc_epoch()?,
        );
        let epoch = fresh_gc_epoch(previous_epoch, self.gc_epoch_floor)?;
        // Burn this process's chosen epoch even if preparation later aborts.
        // The next selected control authority persists the resulting floor.
        self.gc_epoch_floor = epoch.checked_add(1).context("GC epoch exhausted")?;
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("GC requires shared runtime")?;
        let birth_frontier = runtime.persistent_object_allocation_frontier()?;
        let visit = objects.begin_gc_visit_epoch()?;
        let mut capture = capture;
        // Over in-place homes the marker reads E through the home version
        // store, so E is cut here, under the exclusive admission the inventory
        // was captured in, with no commit pending. The pin is released at
        // `Finalized`, when the cycle ends, and by recovery.
        self.attach_home_store_source();
        let pinned = if interleave {
            runtime.pin_gc_e_view_into(epoch, &mut capture.retained_view)?
        } else {
            false
        };
        // This is process-local exclusion, not a durable cycle intent. A crash
        // before publication has made no liveness decision and captures afresh.
        let latch = (|| {
            runtime.set_durable_gc_pending(true)?;
            if interleave {
                runtime.set_retained_gc_admission(
                    region_runtime::RetainedGcAdmission::ExclusiveTrace,
                )?;
            }
            Ok::<(), crate::Error>(())
        })();
        if let Err(error) = latch {
            if pinned {
                let _ = runtime.release_gc_e_pin();
            }
            return Err(error);
        }
        self.gc_capture = Some(RuntimeGcCapture {
            epoch,
            birth_frontier,
            next_sequence: 0,
            next_txid,
            visit,
            phase: GcCapturePhase::DurableRoots,
            roots: GcRootBuilder::new(ContextTag::Roots),
            root_cursor: None,
            handles: handles.into_iter(),
            bridge: None,
            candidate: None,
            current: None,
            frontier: capture.frontier,
            anonymous_frontier: capture.anonymous_frontier,
            frontier_pages: GcRootBuilder::new(ContextTag::Frontier),
            roots_ref: None,
            frontier_ref: None,
            retained_view: Some(capture.retained_view),
            view_bytes: capture.view_bytes,
            view_cursor: 0,
            view_pages: GcRootBuilder::new(ContextTag::View),
            view_ref: None,
            interleave,
            reclamation,
        });
        self.paged_gc = None;
        Ok(())
    }

    fn advance_gc_capture(
        &mut self,
        objects: &mut ObjectTable,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
        algorithm: TransactionPersistentCollector,
    ) -> Result<()> {
        let mut capture = self.gc_capture.take().context("GC capture missing")?;
        report.epoch = capture.epoch;
        report.reclamation = capture.reclamation;
        while config
            .max_slices
            .is_none_or(|maximum| report.slices < maximum)
        {
            if matches!(capture.phase, GcCapturePhase::Publish) {
                let context = paged_runtime_context_for_mode(
                    capture.roots_ref.context("GC roots not sealed")?,
                    capture.roots.count,
                    capture.frontier_ref.context("GC frontier not sealed")?,
                    capture.view_ref.context("GC retained view not sealed")?,
                    capture.interleave,
                    capture.reclamation,
                    algorithm,
                    None,
                );
                let collector = PagedDurableGc::begin(
                    capture.epoch,
                    durable_gc::GcView {
                        generation: 1,
                        publication_cut: capture.epoch,
                        birth_frontier: capture.birth_frontier,
                    },
                    0,
                    &context,
                    paged_gc_config(config)?,
                )?;
                let mut cycle = Box::new(RuntimePagedGc {
                    collector,
                    #[cfg(feature = "transaction-gc-parallel")]
                    parallel_trace: None,
                    retained_view: capture.retained_view.take(),
                    interleave: capture.interleave,
                    reclamation: capture.reclamation,
                    finalized: !capture.interleave,
                    closing: None,
                    next_sequence: capture.next_sequence,
                    next_txid: capture.next_txid,
                    cleanup: Default::default(),
                    obsolete_records: 0,
                    resident_cursor: None,
                    resident_done: false,
                    retirement: Default::default(),
                    cleaner: durable_gc::cleaner::MixedChunkCleaner::for_reclamation(
                        capture.epoch,
                        capture.reclamation,
                    ),
                    control: None,
                    retirement_control: None,
                    forget_barrier: None,
                    forget_control: None,
                    anchor: None,
                    history: None,
                    cleanup_done: false,
                    postmark: PagedPostmark::WholeDead,
                });
                // An uncertain publication keeps exclusion and is resolved by
                // rediscovering the committed manifest on the next invocation.
                Self::flush_paged_gc(&mut self.durable_log, &mut cycle, report)?;
                self.paged_gc = Some(cycle);
                return Ok(());
            }
            let result = self.gc_capture_slice(objects, config, &mut capture, report);
            if let Err(error) = result {
                // No manifest was attempted by a preparation slice. Immutable
                // leftovers carry no authority and can be abandoned safely.
                if let Some(runtime) = &self.shared_region_runtime {
                    runtime.set_durable_gc_pending(false)?;
                }
                return Err(error);
            }
            report.slices += 1;
        }
        self.gc_capture = Some(capture);
        Ok(())
    }

    fn gc_capture_slice(
        &mut self,
        objects: &mut ObjectTable,
        config: TransactionPersistentGcConfig,
        capture: &mut RuntimeGcCapture,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<()> {
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("GC requires shared runtime")?;
        let mut store = persist::TxGcPageStore::new(
            &mut self.durable_log,
            persist::PAGED_GC_STREAM,
            capture.epoch,
            capture.next_sequence,
            capture.next_txid,
        )?;
        let before = capture.roots.bytes_written
            + capture.frontier_pages.bytes_written
            + capture.view_pages.bytes_written;
        let sequence_before = store.next_sequence();
        let mut bytes_read = 0;
        for _ in 0..config.slice_work {
            match capture.phase {
                GcCapturePhase::DurableRoots => {
                    if let Some((key, object)) =
                        runtime.next_persistent_root_step(capture.root_cursor)?
                    {
                        capture.root_cursor = Some((key, object));
                        if let Some(object) = object {
                            objects.refresh_persistent_object_from_shared_directory(object)?;
                            capture.roots.push(&mut store, object.object_index)?;
                        }
                    } else {
                        capture.phase = GcCapturePhase::Handles;
                    }
                }
                GcCapturePhase::Handles => {
                    if let Some(handle) = capture.handles.next() {
                        if let Some(object) =
                            objects.known_object_id_for_transaction_ref_handle(handle)
                        {
                            objects.refresh_persistent_object_from_shared_directory(object)?;
                            objects.mark_gc_visited(object, capture.visit)?;
                        }
                    } else {
                        capture.phase = GcCapturePhase::Bridges;
                    }
                }
                GcCapturePhase::Bridges => {
                    if let Some((handle, object)) = objects.next_live_bridge_object(capture.bridge)
                    {
                        objects.refresh_persistent_object_from_shared_directory(object)?;
                        objects.mark_gc_visited(object, capture.visit)?;
                        capture.bridge = Some(handle);
                    } else {
                        capture.phase = GcCapturePhase::Visit;
                    }
                }
                GcCapturePhase::Visit => {
                    if let Some((object, cursor)) = capture.current {
                        if objects.is_persistent(object)? {
                            capture.roots.push(&mut store, object.object_index)?;
                            objects.mark_gc_scanned(object, capture.visit)?;
                            capture.current = None;
                        } else {
                            let remaining = config.slice_bytes - bytes_read;
                            if remaining < 20 {
                                break;
                            }
                            let slot = objects.trace_runtime_slot(object, cursor, remaining)?;
                            bytes_read += slot.bytes_read;
                            if slot.inspected_slots == 0 && !slot.done {
                                break;
                            }
                            if let Some(child) = slot.child {
                                objects.refresh_persistent_object_from_shared_directory(child)?;
                                objects.mark_gc_visited(child, capture.visit)?;
                            }
                            if slot.done {
                                objects.mark_gc_scanned(object, capture.visit)?;
                                capture.current = None;
                            } else {
                                ensure!(
                                    slot.next_cursor > cursor,
                                    "volatile bridge scan made no progress"
                                );
                                capture.current = Some((object, slot.next_cursor));
                            }
                        }
                    } else if !objects.has_pending_gc_visits(capture.visit)? {
                        capture.phase = GcCapturePhase::RootsFinish;
                    } else if let Some((object, pending)) =
                        objects.next_gc_visit_candidate(capture.visit, capture.candidate)?
                    {
                        capture.candidate = Some(object);
                        if pending {
                            capture.current = Some((object, 0));
                        }
                    } else {
                        capture.candidate = None;
                    }
                }
                GcCapturePhase::RootsFinish => {
                    capture.roots_ref = Some(capture.roots.finish(&mut store)?);
                    // The sealed tree is durable through its addressed root;
                    // release builder paths before constructing the frontier.
                    capture.roots.release_buffers()?;
                    let header = gc_manifest_encode(
                        &[],
                        &BTreeMap::new(),
                        capture.birth_frontier,
                        capture.anonymous_frontier,
                    )?;
                    let mut header = header;
                    header[12..20].copy_from_slice(&(capture.frontier.len() as u64).to_le_bytes());
                    capture.frontier_pages.write(&mut store, &header)?;
                    capture.phase = GcCapturePhase::Frontier;
                }
                GcCapturePhase::Frontier => {
                    if let Some((stream, count)) = capture.frontier.pop_first() {
                        let mut bytes = [0; 12];
                        bytes[..4].copy_from_slice(&stream.to_le_bytes());
                        bytes[4..].copy_from_slice(&count.to_le_bytes());
                        capture.frontier_pages.write(&mut store, &bytes)?;
                    } else {
                        capture.phase = GcCapturePhase::FrontierFinish;
                    }
                }
                GcCapturePhase::FrontierFinish => {
                    capture.frontier_ref = Some(capture.frontier_pages.finish(&mut store)?);
                    capture.frontier_pages.release_buffers()?;
                    capture.phase = GcCapturePhase::View;
                }
                GcCapturePhase::View => {
                    let end = capture
                        .view_cursor
                        .saturating_add(4096)
                        .min(capture.view_bytes.len());
                    if end > capture.view_cursor {
                        capture
                            .view_pages
                            .write(&mut store, &capture.view_bytes[capture.view_cursor..end])?;
                        capture.view_cursor = end;
                    } else {
                        capture.phase = GcCapturePhase::ViewFinish;
                    }
                }
                GcCapturePhase::ViewFinish => {
                    capture.view_ref = Some(capture.view_pages.finish(&mut store)?);
                    capture.view_pages.release_buffers()?;
                    capture.view_bytes = Vec::new();
                    capture.phase = GcCapturePhase::Publish;
                }
                GcCapturePhase::Publish => break,
            }
            // One leaf plus its bounded ancestor cascade per preparation slice.
            // Finish uses at most ten 64-way index pages, below 64 KiB total.
            if capture.roots.bytes_written
                + capture.frontier_pages.bytes_written
                + capture.view_pages.bytes_written
                > before
            {
                break;
            }
        }
        capture.next_sequence = store.next_sequence();
        capture.next_txid = store.next_txid();
        report.durable_metadata_bytes += capture.roots.bytes_written
            + capture.frontier_pages.bytes_written
            + capture.view_pages.bytes_written
            - before
            - (store.next_sequence() - sequence_before) * 44;
        Ok(())
    }

    fn flush_paged_gc(
        log: &mut TxDurableLog,
        cycle: &mut RuntimePagedGc,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<()> {
        let mut store = persist::TxGcPageStore::new(
            log,
            persist::PAGED_GC_STREAM,
            cycle.collector.epoch(),
            cycle.next_sequence,
            cycle.next_txid,
        )?;
        #[cfg(feature = "transaction-gc-parallel")]
        let was_complete = cycle.collector.complete();
        let flush = cycle.collector.flush_step(&mut store, 64 * 1024)?;
        cycle.next_sequence = store.next_sequence();
        cycle.next_txid = store.next_txid();
        let framed_records = flush.pages_written + usize::from(flush.published.is_some());
        report.durable_metadata_bytes += (flush.bytes_written - framed_records * 44) as u64;
        if let Some(reference) = flush.published {
            cycle.anchor = Some(persist::GcManifestCandidate {
                reference,
                position: store
                    .last_commit_position()
                    .context("GC publication position missing")?,
            });
            #[cfg(feature = "transaction-gc-parallel")]
            if !was_complete
                && cycle.collector.complete()
                && let Some(trace) = cycle.parallel_trace.as_mut()
            {
                trace.acknowledge_completed_e(reference);
            }
        }
        report.durable_batches += u64::from(flush.published.is_some());
        report.slices += 1;
        Ok(())
    }

    /// Completed PGC evidence authorizes resident cleanup and conservative
    /// object maintenance, never application/relocation dependency trimming.
    fn advance_paged_postmark(
        &mut self,
        objects: &mut ObjectTable,
        config: TransactionPersistentGcConfig,
        storage_config: &TransactionConfig,
        cycle: &mut RuntimePagedGc,
        report: &mut TransactionPersistentGcReport,
        permit: Option<&region_runtime::PersistentGcRegionPermit>,
    ) -> Result<bool> {
        // Delayed install: the control seal becomes the recovery authority,
        // and recovery replays no image logged before its cut, so every
        // committed image is installed before a control slice (no commit runs
        // during the slice). The cycle's E pin ended at `Finalized`; nothing
        // else holds an install back in a single-version build, so an image
        // left is an error. Under an MVCC trace admission an open snapshot
        // may still hold one: the slice waits (blocked) and a later call
        // retries.
        if super::version_store::DEFERRED_INSTALLS
            && matches!(cycle.postmark, PagedPostmark::Control)
        {
            if self.gc_call_traced {
                if !self.prepare_gc_reclaim()? || self.has_uninstalled_home_images() {
                    return Ok(true);
                }
            } else {
                self.service_installs_after_finalized()?;
                self.ensure_no_uninstalled_home_images()?;
            }
        }
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("GC maintenance requires shared runtime")?;
        runtime.ensure_quiescent_cleaner_admission()?;
        ensure!(
            cycle.collector.complete() && cycle.cleanup.done && cycle.resident_done,
            "GC maintenance requires completed liveness and resident cleanup"
        );
        let work = config.slice_work.min(config.metadata_work).min(64) as usize;
        let mut reader = self.durable_log.gc_page_reader()?;
        let mut blocked = false;
        // In-place object homes (Undo/Redo logging) must never be copied:
        // a copy certificate checksums the bytes later in-place writes change.
        // Object-table stores with in-place homes reclaim whole dead chunks
        // only, so control capture, which copies survivors there, never
        // starts (`CONTROL_CAPTURE_RUNS`: it does run where the seal carries
        // chain members, offsets, whose survivors are only witnessed).
        let in_place = !<super::SelectedLoggingScheme as super::LoggingScheme>::CERTIFIED_COPY_ALLOWED;
        if cycle.control.is_none()
            && components::derived::CONTROL_CAPTURE_RUNS
            && !matches!(
                cycle.postmark,
                PagedPostmark::ControlRetire
                    | PagedPostmark::ForgetControl
                    | PagedPostmark::Complete
            )
        {
            ensure!(
                cycle.collector.epoch() > 0,
                "control copy preparation needs a GC epoch"
            );
            let initialization_started = std::time::Instant::now();
            cycle.control = Some(control_capture::ControlCaptureCycle::Initializing(
                persist::ControlInitializationCursor::begin(
                    &mut self.durable_log,
                    runtime,
                    permit.context("control preparation requires GC permit")?,
                )?,
            ));
            report.measurement_control_init_begin_nanos = report
                .measurement_control_init_begin_nanos
                .saturating_add(gc_measurement_nanos(initialization_started));
            report.slices += 1;
            return Ok(false);
        }
        if let Some(control_capture::ControlCaptureCycle::Initializing(initializing)) =
            cycle.control.as_mut()
        {
            let permit = permit.context("control initialization requires GC permit")?;
            let initialization_started = std::time::Instant::now();
            let result = initializing.step(
                permit,
                durable_gc::ReadBudget {
                    bytes: config.slice_bytes,
                    work: config.slice_work.min(config.metadata_work),
                },
            );
            report.measurement_control_init_step_nanos = report
                .measurement_control_init_step_nanos
                .saturating_add(gc_measurement_nanos(initialization_started));
            let (calls, nanos) = initializing.take_unbounded_selection_progress();
            report.control_prepare_unbounded_calls =
                report.control_prepare_unbounded_calls.saturating_add(calls);
            report.control_prepare_unbounded_nanos =
                report.control_prepare_unbounded_nanos.saturating_add(nanos);
            let progress = result?;
            if progress.done {
                let Some(control_capture::ControlCaptureCycle::Initializing(initializing)) =
                    cycle.control.take()
                else {
                    unreachable!("initializing control changed while borrowed");
                };
                let initialization_started = std::time::Instant::now();
                let initialized = initializing.finish(&mut self.durable_log, permit)?;
                cycle.control = Some(control_capture::ControlCaptureCycle::Preparing(
                    control_capture::PreparedControlCapture::for_reclamation(
                        initialized,
                        cycle.collector.epoch(),
                        cycle.reclamation,
                    ),
                ));
                report.measurement_control_init_finish_nanos = report
                    .measurement_control_init_finish_nanos
                    .saturating_add(gc_measurement_nanos(initialization_started));
            }
            // Neither WholeDead/Mixed nor copy allocation can see partial
            // bootstrap or provenance, even when this call completed the core.
            report.slices += 1;
            return Ok(false);
        }
        match cycle.postmark {
            PagedPostmark::WholeDead => {
                #[cfg(feature = "transaction-address-offset")]
                {
                    // Native chain recovery still needs dead bodies to bind
                    // the old LP/control inventory during capture. Reclaim
                    // them only through ControlRetire after the replacement
                    // ChainMember/topology seal has been selected and installed.
                    cycle.postmark = PagedPostmark::Control;
                }
                #[cfg(not(feature = "transaction-address-offset"))]
                {
                    let mut marks = cycle.collector.completed_mark_reads(&mut reader)?;
                    let authority = runtime.source_retirement_authority(
                        permit.context("whole-dead retirement requires GC permit")?,
                    )?;
                    let retired = self.durable_log.retire_dead_object_chunks_step(
                        &mut cycle.retirement,
                        work,
                        &mut |id| {
                            Ok(id >= cycle.collector.view().birth_frontier
                                || marks.contains_live(id)?)
                        },
                        &authority,
                    )?;
                    blocked = retired.blocked;
                    report.reclaimed_chunks.extend(retired.retired_data_chunks);
                    if retired.done {
                        drop((marks, authority));
                        cycle.postmark = if !in_place {
                            // A witnessing (NonMoving) cycle copies nothing:
                            // its cleaner starts done, and mixed chunks stay
                            // (counted when control retirement keeps them).
                            if cycle.cleaner.complete() {
                                PagedPostmark::Control
                            } else {
                                PagedPostmark::Mixed
                            }
                        } else if components::derived::IN_PLACE_COMPACTION
                            && cycle.reclamation.moves_survivors()
                        {
                            PagedPostmark::InPlaceCompact
                        } else {
                            // NonMoving: no object moves, so the cycle ends
                            // here. Mixed chunks stay; count what they hold.
                            // Under a trace admission (step 7) the installs
                            // the pins allow already ran in
                            // `prepare_gc_reclaim`; open snapshots may still
                            // pin the rest.
                            if !self.gc_call_traced {
                                self.service_installs_after_finalized()?;
                            }
                            let (reachable, unreachable) =
                                self.in_place_liveness(cycle, &mut reader)?;
                            self.count_unreclaimed_mixed_chunks(
                                &reachable,
                                &unreachable,
                                report,
                            )?;
                            PagedPostmark::Complete
                        };
                    }
                }
            }
            PagedPostmark::InPlaceCompact => {
                // The sliced mixed cleaner copies under certificates that later
                // in-place writes would invalidate. This step instead runs the
                // whole compaction inside one call: the admission checked above
                // (`ensure_quiescent_cleaner_admission`) holds exclusive GC with
                // one attached Store and no user commit, and this Store has no
                // active transaction, so no write lock predates the move.
                ensure!(in_place, "in-place compaction outside an in-place build");
                let (reachable, unreachable) = self.in_place_liveness(cycle, &mut reader)?;
                // Step 7: moving homes needs the full barrier of the visibility
                // (below); with nothing to move the step needs nothing.
                if !unreachable.is_empty()
                    && !self.gc_step_admits(super::gc_step::GcStep::Quiescent)?
                {
                    return Ok(true);
                }
                // Compaction moves homes: the version store must be empty and
                // hold no GC pin. This step follows `Finalized`, which ended
                // the cycle's pin and drained the store. A trace admission
                // that moves nothing skips both: open snapshots may still hold
                // versions in the store (its installs ran in
                // `prepare_gc_reclaim`).
                if !unreachable.is_empty() || !self.gc_call_traced {
                    self.service_installs_after_finalized()?;
                    self.shared_region_runtime
                        .as_ref()
                        .context("GC maintenance requires shared runtime")?
                        .ensure_home_versions_drained()?;
                }
                if !unreachable.is_empty() {
                    let compacted = self.compact_persistent_object_chunks_with_liveness(
                        objects,
                        &reachable,
                        &unreachable,
                        permit,
                    )?;
                    report.copied_objects += compacted.copied_objects.len() as u64;
                    report.reclaimed_chunks.extend(compacted.retired_chunks);
                }
                cycle.postmark = PagedPostmark::Complete;
            }
            PagedPostmark::Mixed => {
                let mut marks = cycle.collector.completed_mark_reads(&mut reader)?;
                let cleaned = cycle.cleaner.step(
                    &mut self.durable_log,
                    objects,
                    runtime,
                    cycle
                        .control
                        .as_mut()
                        .context("GC control preparation missing")?
                        .preparing_mut()?
                        .context_mut(),
                    1,
                    usize::try_from(config.slice_bytes).unwrap_or(usize::MAX),
                    &mut |_, id| {
                        Ok(id >= cycle.collector.view().birth_frontier
                            || marks.contains_live(id)?)
                    },
                )?;
                report.copied_objects += cleaned.copied_objects;
                report.copied_bytes += cleaned.copied_bytes;
                report.retained_oversize_chunks += cleaned.retained_oversize_chunks;
                report.reclaimed_chunks.extend(cleaned.reclaimed_chunks);
                if cycle.cleaner.complete() {
                    cycle.postmark = PagedPostmark::Control;
                }
            }
            PagedPostmark::Control => {
                let permit = permit.context("control publication requires GC permit")?;
                let capture = cycle.control.as_mut().context("control cycle missing")?;
                match capture {
                    control_capture::ControlCaptureCycle::Initializing(_) => {
                        bail!("control initialization gates are incomplete");
                    }
                    control_capture::ControlCaptureCycle::Preparing(prepared) => {
                        let progress = prepared.step(
                            &mut self.durable_log,
                            runtime,
                            objects,
                            usize::try_from(config.slice_bytes)
                                .unwrap_or(usize::MAX)
                                .max(56),
                        )?;
                        report.copied_objects += progress.copied_objects;
                        report.copied_bytes += progress.copied_bytes;
                        report.reused_copy_certificates += progress.reused_certificates;
                        report.witnessed_objects += progress.witnessed_objects;
                        if progress.ready {
                            let finalizing = control_capture::FinalControlCapture::from_prepared(
                                prepared, permit, &reader,
                            )?;
                            *capture = control_capture::ControlCaptureCycle::Finalizing(finalizing);
                        }
                    }
                    control_capture::ControlCaptureCycle::Finalizing(finalizing) => {
                        let progress = finalizing.step_budgeted(
                            &mut self.durable_log,
                            runtime,
                            permit,
                            storage_config,
                            runtime.persistent_object_allocation_frontier()?,
                            self.gc_epoch_floor,
                            durable_gc::ReadBudget {
                                bytes: config.slice_bytes,
                                work: config.slice_work.min(config.metadata_work),
                            },
                        )?;
                        report.control_capture_encoded_bytes += progress.encoded_bytes;
                        report.control_capture_encoded_records += progress.encoded_records;
                        report.control_capture_synchronous_nanos = report
                            .control_capture_synchronous_nanos
                            .saturating_add(progress.synchronous_nanos);
                        report.control_capture_rollback_bytes += progress.rollback_bytes;
                        if progress.install_ready {
                            let epoch_floor = finalizing
                                .verified
                                .as_ref()
                                .context("verified control missing")?
                                .selected()
                                .floors()
                                .map(|f| f.next_gc_epoch)
                                .max()
                                .context("verified control has no epoch floors")?;
                            let local_epoch = &mut self.gc_epoch_floor;
                            let local_state = &mut self.persistent_gc_state;
                            self.durable_log.install_control_publication(
                                runtime,
                                &mut finalizing.verified,
                                || {
                                    *local_epoch = (*local_epoch).max(epoch_floor);
                                    *local_state = None;
                                },
                            )?;
                            // Only authenticated installation may consume the
                            // final session and reopen application admission.
                            cycle.control = None;
                            cycle.postmark = PagedPostmark::ControlRetire;
                        }
                    }
                }
            }
            PagedPostmark::ControlRetire => {
                let permit = permit.context("control retirement requires GC permit")?;
                if cycle.retirement_control.is_none() {
                    // A NonMoving cycle counts the chunks retirement keeps
                    // only because they hold a live record (fragmentation).
                    let retirement = self.durable_log.prepare_control_retirement_counting(
                        runtime,
                        permit,
                        !cycle.reclamation.moves_survivors(),
                    )?;
                    let kept = retirement.kept_mixed_chunks();
                    report.unreclaimed_mixed_chunks += kept.chunks;
                    report.unreclaimed_mixed_live_bytes += kept.live_bytes;
                    report.unreclaimed_mixed_dead_bytes += kept.dead_bytes;
                    cycle.retirement_control = Some(retirement);
                } else {
                    let retired = self.durable_log.retire_control_history_step(
                        cycle.retirement_control.as_mut().unwrap(),
                        runtime,
                        permit,
                        work,
                    )?;
                    report.control_retired_bytes += retired.retired_bytes;
                    report.reclaimed_chunks.extend(retired.retired_data_chunks);
                    blocked = retired.blocked;
                    if retired.done {
                        // Move the same exclusion into the forget-only window
                        // before dropping the cursor: no native or runtime gap,
                        // and no new PGC append can race the A -> B witness.
                        let barrier = cycle
                            .retirement_control
                            .as_mut()
                            .unwrap()
                            .into_capture(permit)?;
                        cycle.forget_barrier = Some(barrier);
                        cycle.retirement_control = None;
                        cycle.postmark = PagedPostmark::ForgetControl;
                    }
                }
            }
            PagedPostmark::ForgetControl => {
                if let Some(forgetting) = &mut cycle.forget_control {
                    match forgetting.step(&mut self.durable_log)? {
                        persist::ForgetProgress::More => {}
                        persist::ForgetProgress::ReadyToInstall => {
                            forgetting.install(&mut self.durable_log, runtime)?;
                            cycle.forget_control = None;
                            report.control_forget_batches += 1;
                            cycle.postmark = PagedPostmark::Complete;
                        }
                    }
                } else {
                    match persist::AutomaticForgetControl::try_reserve(
                        &self.durable_log,
                        &mut cycle.forget_barrier,
                    )? {
                        persist::ForgetStart::Deferred(_) => {
                            // A remains the installed complete authority; this
                            // optional successor grants no new trim permission.
                            cycle.forget_barrier = None;
                            cycle.postmark = PagedPostmark::Complete;
                        }
                        persist::ForgetStart::Reserved(forgetting) => {
                            cycle.forget_control = Some(forgetting);
                        }
                    }
                }
            }
            PagedPostmark::PgcHistory => {
                // Only the exact acknowledged PGC publication can anchor this
                // retirement. Recovery does not fabricate a committed position.
                let anchor = cycle
                    .anchor
                    .context("GC history requires acknowledged manifest")?;
                let history = cycle
                    .history
                    .get_or_insert_with(|| persist::GcHistoryRetirementCursor::new(anchor));
                let (roots, _, frontier) = decode_paged_runtime_context(cycle.collector.context())?;
                let view = decode_retained_view_ref(cycle.collector.context())?;
                let final_view = decode_final_view_ref(cycle.collector.context())?;
                let retired =
                    self.durable_log
                        .retire_gc_history_step(history, work, &mut |reference| {
                            let payload = reader.read_page(reference)?;
                            if context::is_context_page(&payload) {
                                if payload.get(4) == Some(&(ContextTag::View as u8)) {
                                    let retained = context::contains_blob_page_ref(
                                        &mut reader,
                                        view,
                                        reference,
                                    )?;
                                    Ok(retained
                                        || match final_view {
                                            Some(root) => context::contains_blob_page_ref(
                                                &mut reader,
                                                root,
                                                reference,
                                            )?,
                                            None => false,
                                        })
                                } else {
                                    context::contains_page_ref(
                                        &mut reader,
                                        roots,
                                        frontier,
                                        reference,
                                    )
                                }
                            } else {
                                cycle.collector.contains_page_ref(&mut reader, reference)
                            }
                        })?;
                report.reclaimed_chunks.extend(retired.retired_data_chunks);
                if retired.done {
                    cycle.postmark = PagedPostmark::Complete;
                }
            }
            PagedPostmark::Complete => {
                let cleanup = objects.discard_obsolete_records_step(
                    &mut cycle.obsolete_records,
                    work,
                    &self.durable_log.gc_page_reader()?,
                )?;
                if !cleanup.done {
                    report.slices += 1;
                    return Ok(false);
                }
                self.persistent_gc_state = None;
                runtime.set_durable_gc_pending(false)?;
                cycle.cleanup_done = true;
                report.complete = true;
            }
        }
        report.slices += 1;
        Ok(blocked)
    }

    /// After `Finalized` (in-place homes): the pin's release asked for the
    /// delayed images to be installed; this Store owns a sink, so install them
    /// before the cycle's last step. Asked here as well: under MVCC the full
    /// rebase of this admission leaves the store's chains (its drain needs a
    /// sink too), and nothing pins them any more. Both in-place endings run
    /// it: compaction (which then requires the store drained) and NonMoving.
    fn service_installs_after_finalized(&mut self) -> Result<()> {
        if super::version_store::DEFERRED_INSTALLS {
            if let Some(runtime) = self.shared_region_runtime.as_ref() {
                runtime.request_install_service();
            }
        }
        self.service_home_installs()
    }

    /// The home version store holds a committed or pending image its home
    /// lacks.
    fn has_uninstalled_home_images(&self) -> bool {
        self.shared_region_runtime
            .as_ref()
            .and_then(|runtime| runtime.home_versions())
            .is_some_and(|store| store.uninstalled_entries() != 0)
    }

    /// The home version store holds no committed image its home lacks.
    fn ensure_no_uninstalled_home_images(&self) -> Result<()> {
        if let Some(store) = self
            .shared_region_runtime
            .as_ref()
            .and_then(|runtime| runtime.home_versions())
        {
            ensure!(
                store.uninstalled_entries() == 0,
                "a control seal requires every committed in-place image installed"
            );
        }
        Ok(())
    }

    /// The completed cycle's liveness over every identity with a selected
    /// committed record: marked or born after the cut is reachable, the rest
    /// is unreachable.
    fn in_place_liveness(
        &mut self,
        cycle: &RuntimePagedGc,
        reader: &mut persist::GcPageReader,
    ) -> Result<(BTreeSet<ObjectId>, BTreeSet<ObjectId>)> {
        let identities = self.selected_persistent_object_identities()?;
        let mut marks = cycle.collector.completed_mark_reads(reader)?;
        let frontier = cycle.collector.view().birth_frontier;
        let mut reachable = BTreeSet::new();
        let mut unreachable = BTreeSet::new();
        for id in identities {
            let object_id = ObjectId { object_index: id };
            if id >= frontier || marks.contains_live(id)? {
                reachable.insert(object_id);
            } else {
                unreachable.insert(object_id);
            }
        }
        Ok((reachable, unreachable))
    }

    /// NonMoving fragmentation: the object-data chunks that hold both a live
    /// and a dead selected record after the whole-dead pass, and the encoded
    /// bytes of each kind in them. Selected records only: a superseded record
    /// version is not counted (in-place homes overwrite their record).
    // Offsets end the whole-dead step in the control capture, never here.
    #[cfg_attr(feature = "transaction-address-offset", allow(dead_code))]
    fn count_unreclaimed_mixed_chunks(
        &mut self,
        reachable: &BTreeSet<ObjectId>,
        unreachable: &BTreeSet<ObjectId>,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<()> {
        if unreachable.is_empty() {
            return Ok(());
        }
        for chunk in self
            .persistent_object_chunk_inventory(reachable, unreachable)?
            .into_values()
        {
            if chunk.reachable_objects.is_empty() || !chunk.has_unreachable {
                continue;
            }
            report.unreclaimed_mixed_chunks += 1;
            report.unreclaimed_mixed_live_bytes += chunk.live_bytes;
            report.unreclaimed_mixed_dead_bytes += chunk.dead_bytes;
        }
        Ok(())
    }

    #[cfg(feature = "transaction")]
    fn advance_paged_gc_cycle(
        &mut self,
        objects: &mut ObjectTable,
        config: TransactionPersistentGcConfig,
        storage_config: &TransactionConfig,
        cycle: &mut RuntimePagedGc,
        report: &mut TransactionPersistentGcReport,
        permit: Option<&region_runtime::PersistentGcRegionPermit>,
        handles: &[u32],
        algorithm: TransactionPersistentCollector,
        trace_only: bool,
    ) -> Result<()> {
        report.epoch = cycle.collector.epoch();
        report.reclamation = cycle.reclamation;
        let mut batch_slices = 0;
        let mut reclaim_prepared = false;
        loop {
            if config
                .max_slices
                .is_some_and(|maximum| report.slices >= maximum)
            {
                break;
            }
            if cycle.collector.complete() {
                if trace_only {
                    // Current-state work re-enters with a full MVCC rebase.
                    break;
                }
                if cycle.interleave && !cycle.finalized {
                    let started = std::time::Instant::now();
                    let finalized =
                        self.advance_retained_closing(objects, handles, config, cycle, report)?;
                    report.retained_close_nanos = report.retained_close_nanos.saturating_add(
                        u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
                    );
                    if finalized {
                        self.shared_region_runtime
                            .as_ref()
                            .context("retained GC requires shared runtime")?
                            .set_retained_gc_admission(
                                region_runtime::RetainedGcAdmission::Finalized,
                            )?;
                    }
                    continue;
                }
                // Step 7: everything after marking and the F handoff makes
                // dead objects unreadable. Under a trace admission it waits
                // for no snapshot older than E; the call stops with the cycle
                // intact. (In-place compaction, which moves homes the version
                // store names, also needs the full barrier: checked in its
                // postmark step, which knows whether anything moves.)
                if !self.gc_step_admits(super::gc_step::GcStep::Reclaim)? {
                    break;
                }
                if !reclaim_prepared {
                    if !self.prepare_gc_reclaim()? {
                        break;
                    }
                    reclaim_prepared = true;
                }
                if cycle.cleanup.done && !cycle.resident_done {
                    let started = std::time::Instant::now();
                    let runtime = self
                        .shared_region_runtime
                        .as_ref()
                        .context("GC requires shared resident metadata")?;
                    let mut reader = self.durable_log.gc_page_reader()?;
                    let mut marks = cycle.collector.completed_mark_reads(&mut reader)?;
                    for _ in 0..config.slice_work {
                        let Some((object, entry)) =
                            runtime.next_persistent_directory_candidate(cycle.resident_cursor)?
                        else {
                            cycle.resident_done = true;
                            break;
                        };
                        if entry.is_some()
                            && object.object_index < cycle.collector.view().birth_frontier
                            && !marks.contains_live(object.object_index)?
                        {
                            runtime.forget_gc_collected_persistent_object(
                                permit.context("GC metadata cleanup requires a region permit")?,
                                object,
                                cycle.collector.view().birth_frontier,
                            )?;
                            runtime.visibility().forget_collected_object(object)?;
                        }
                        cycle.resident_cursor = Some(object);
                    }
                    report.resident_cleanup_nanos = report.resident_cleanup_nanos.saturating_add(
                        u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
                    );
                    report.slices += 1;
                    continue;
                }
                if cycle.cleanup.done {
                    let phase = cycle.postmark;
                    let initializing = matches!(
                        cycle.control,
                        Some(control_capture::ControlCaptureCycle::Initializing(_))
                    ) || (cycle.control.is_none()
                        && !matches!(
                            phase,
                            PagedPostmark::ControlRetire
                                | PagedPostmark::ForgetControl
                                | PagedPostmark::Complete
                        ));
                    let preparing = cycle.control.is_none()
                        || cycle.control.as_ref().is_some_and(|c| !c.is_finalizing());
                    let started = std::time::Instant::now();
                    let blocked = self
                        .advance_paged_postmark(
                            objects,
                            config,
                            storage_config,
                            cycle,
                            report,
                            permit,
                        )
                        .with_context(|| format!("persistent GC postmark {phase:?}"))?;
                    let elapsed = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    let counter = match phase {
                        _ if initializing => {
                            report.control_prepare_calls += 1;
                            &mut report.control_prepare_nanos
                        }
                        PagedPostmark::WholeDead => &mut report.whole_dead_nanos,
                        PagedPostmark::Mixed => &mut report.mixed_clean_nanos,
                        PagedPostmark::Control if preparing => {
                            report.control_prepare_calls += 1;
                            &mut report.control_prepare_nanos
                        }
                        PagedPostmark::Control => {
                            report.control_finalize_calls += 1;
                            &mut report.control_finalize_nanos
                        }
                        PagedPostmark::ControlRetire => &mut report.control_retire_nanos,
                        PagedPostmark::ForgetControl => &mut report.forget_control_nanos,
                        _ => &mut report.resident_cleanup_nanos,
                    };
                    *counter = counter.saturating_add(elapsed);
                    if blocked {
                        // A live source lease/capacity refusal is backpressure,
                        // not completion or an uncertain backend mutation.
                        return Ok(());
                    }
                    if cycle.cleanup_done {
                        break;
                    }
                    continue;
                }
                let started = std::time::Instant::now();
                let mut store = persist::TxGcPageStore::new(
                    &mut self.durable_log,
                    persist::PAGED_GC_STREAM,
                    cycle.collector.epoch(),
                    cycle.next_sequence,
                    cycle.next_txid,
                )?;
                let mut marks = cycle.collector.completed_mark_reads(&mut store)?;
                // Collected objects take their MVCC history with them (step 7):
                // a later full rebase expects a live slot for every chain.
                let visibility = self
                    .shared_region_runtime
                    .as_ref()
                    .map(TransactionRegionRuntime::visibility)
                    .unwrap_or_else(|| self.visibility.clone());
                let cleanup = objects.persistent_gc_cleanup_step(
                    &mut cycle.cleanup,
                    usize::try_from(config.slice_work).unwrap_or(usize::MAX),
                    |object| {
                        let live = object.object_index >= cycle.collector.view().birth_frontier
                            || marks.contains_live(object.object_index)?;
                        if !live {
                            if let Some(runtime) = &self.shared_region_runtime {
                                runtime.forget_gc_collected_persistent_object(
                                    permit
                                        .context("GC metadata cleanup requires a region permit")?,
                                    object,
                                    cycle.collector.view().birth_frontier,
                                )?;
                            }
                            visibility.forget_collected_object(object)?;
                        }
                        Ok(live)
                    },
                )?;
                report.resident_cleanup_nanos = report.resident_cleanup_nanos.saturating_add(
                    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
                );
                report.slices += 1;
                debug_assert_eq!(cleanup.done, cycle.cleanup.done);
                continue;
            }
            if cycle.collector.needs_flush() || batch_slices >= config.slices_per_batch {
                Self::flush_paged_gc(&mut self.durable_log, cycle, report)?;
                batch_slices = 0;
                continue;
            }
            #[cfg(any(
                feature = "transaction-gc-retained",
                feature = "transaction-gc-parallel",
                feature = "transaction-gc-reference"
            ))]
            {
                let progress = collector::dispatch_collector!(
                    algorithm,
                    C => <C as CollectorTrace>::advance_trace(self, cycle, config, report)
                )?;
                match progress {
                    #[cfg(feature = "transaction-gc-parallel")]
                    TraceStep::Waiting => break,
                    #[cfg(feature = "transaction-gc-retained")]
                    TraceStep::PreparedSource => {}
                    TraceStep::Marked => batch_slices += 1,
                }
            }
            #[cfg(not(any(
                feature = "transaction-gc-retained",
                feature = "transaction-gc-parallel",
                feature = "transaction-gc-reference"
            )))]
            {
                let _ = algorithm;
                bail!("no persistent collector is compiled into this build");
            }
        }
        report.marked_objects = cycle.collector.report().discovered;
        Ok(())
    }

    /// Whether `step` of the current persistent-GC call may run now (step 7,
    /// `gc_step.rs`). A call holding the visibility's full barrier runs every
    /// step; under a trace admission the visibility decides from the step's
    /// need. A `false` answer is a deferral (counted by the visibility), not
    /// an error: the caller stops the call with the cycle intact.
    pub(super) fn gc_step_admits(&mut self, step: super::gc_step::GcStep) -> Result<bool> {
        if !self.gc_call_traced {
            return Ok(true);
        }
        let visibility = self.visibility_for_new_workspace();
        let floor = match self.gc_snapshot_floor {
            Some(floor) => floor,
            // An E cut this Store did not take (a cycle adopted from storage):
            // the stamp now is at or after it, which only waits longer.
            None => {
                let floor = visibility.gc_cut_timestamp()?;
                self.gc_snapshot_floor = Some(floor);
                floor
            }
        };
        visibility.gc_need_met(step.need(floor))
    }

    /// The E cut of a cycle this call starts or recovers: record the
    /// visibility stamp reclamation must wait for.
    pub(super) fn note_gc_cut(&mut self) -> Result<()> {
        self.gc_snapshot_floor = Some(self.visibility_for_new_workspace().gc_cut_timestamp()?);
        Ok(())
    }

    /// Before the first reclaiming step of a call under a trace admission:
    /// under delayed install, install every image the pins allow. The images
    /// of the objects about to be collected all qualify (they are stamped at
    /// or before E, every open snapshot is at or after E, and the E pin ended
    /// at the handoff), so none is left to be installed into a reclaimed home
    /// (model `bad_reclaim_uninstalled_redo`). A failed install defers.
    fn prepare_gc_reclaim(&mut self) -> Result<bool> {
        if !self.gc_call_traced || !super::version_store::DEFERRED_INSTALLS {
            return Ok(true);
        }
        if let Some(runtime) = self.shared_region_runtime.as_ref() {
            runtime.request_install_service();
        }
        Ok(self.service_home_installs().is_ok())
    }

    pub(crate) fn collect_volatile_objects(
        &mut self,
        objects: &mut ObjectTable,
        handles: &[TransactionRefBits],
    ) -> Result<super::TransactionGcReport> {
        ensure!(
            self.can_collect_volatile_objects(),
            "transactional collection requires quiescent transaction state"
        );
        let handle_roots = handles
            .iter()
            .filter_map(|handle| self.known_object_id_for_transaction_ref_handle(objects, *handle))
            .collect::<Vec<_>>();
        self.with_persistent_gc_policy(objects, |policy, mvcc, state, objects| {
            let mut roots = state.persistent_root_ids()?;
            roots.extend(handle_roots);
            policy.collect_volatile_objects(mvcc, objects, roots)
        })
    }

    fn with_persistent_gc_policy<T>(
        &mut self,
        objects: &mut ObjectTable,
        operation: impl FnOnce(
            &dyn TransactionPersistentGc,
            Option<&dyn TransactionMvccGcView>,
            &mut Self,
            &mut ObjectTable,
        ) -> Result<T>,
    ) -> Result<T> {
        self.with_persistent_gc_admission(
            objects,
            GcAdmissionMode::Exclusive,
            |policy, mvcc, _, state, objects| operation(policy, mvcc, state, objects),
        )
    }

    pub(crate) fn persistent_mark_sweep_collect(
        &mut self,
        objects: &mut ObjectTable,
    ) -> Result<PersistentMarkSweepReport> {
        self.ensure_persistent_gc_inactive(
            "persistent object marker cannot run while a transaction is active or suspended",
        )?;
        self.with_persistent_gc_policy(objects, |policy, mvcc, state, objects| {
            policy.persistent_mark_sweep_collect(mvcc, state, objects)
        })
    }

    pub(super) fn persistent_mark_sweep_collect_uncoordinated(
        &mut self,
        objects: &mut ObjectTable,
    ) -> Result<PersistentMarkSweepReport> {
        let roots = self.persistent_root_ids()?;
        let report = objects.persistent_mark_sweep_from_roots_uncoordinated(roots)?;
        self.persistent_gc_state = None;
        Ok(report)
    }

    pub(crate) fn persistent_gc_maintenance_step(
        &mut self,
        object_table: &mut ObjectTable,
        budget: PersistentGcBudget,
    ) -> Result<PersistentGcStepReport> {
        let result = self
            .ensure_persistent_gc_inactive(
                "persistent object marker cannot run while a transaction is active or suspended",
            )
            .and_then(|()| {
                self.with_persistent_gc_policy(object_table, |policy, mvcc, state, object_table| {
                    policy.persistent_gc_maintenance_step(mvcc, state, object_table, budget)
                })
            });
        if result.is_err() {
            self.persistent_gc_state = None;
        }
        result
    }

    pub(super) fn persistent_gc_maintenance_step_uncoordinated(
        &mut self,
        object_table: &mut ObjectTable,
        budget: PersistentGcBudget,
    ) -> Result<PersistentGcStepReport> {
        let shared_epoch = self.current_shared_persistent_gc_epoch()?;
        self.reset_stale_shared_persistent_gc_state(shared_epoch);
        let roots = if self.persistent_gc_state.is_none() {
            Some(self.persistent_root_ids()?)
        } else {
            None
        };
        let state = match self.persistent_gc_state.as_mut() {
            Some(state) => state,
            None => self
                .persistent_gc_state
                .insert(Self::new_persistent_gc_state_for_epoch(
                    object_table,
                    roots.unwrap_or_default(),
                    shared_epoch,
                )?),
        };
        if shared_epoch.is_some() {
            state.set_shared_epoch(shared_epoch);
        }
        state.mark_step(object_table, budget)
    }

    pub(crate) fn finish_persistent_gc_cycle_and_sweep(
        &mut self,
        objects: &mut ObjectTable,
    ) -> Result<Option<PersistentMarkSweepReport>> {
        self.ensure_persistent_gc_inactive(
            "persistent object marker cannot run while a transaction is active or suspended",
        )?;
        self.with_persistent_gc_policy(objects, |policy, mvcc, state, objects| {
            policy.finish_persistent_gc_cycle_and_sweep(mvcc, state, objects)
        })
    }

    pub(super) fn finish_persistent_gc_cycle_and_sweep_uncoordinated(
        &mut self,
        objects: &mut ObjectTable,
    ) -> Result<Option<PersistentMarkSweepReport>> {
        let shared_epoch = self.current_shared_persistent_gc_epoch()?;
        let rebuild_stale_state = self.reset_stale_shared_persistent_gc_state(shared_epoch);
        let mut state = match self.persistent_gc_state.take() {
            Some(state) => state,
            None if rebuild_stale_state => Self::new_persistent_gc_state_for_epoch(
                objects,
                self.persistent_root_ids()?,
                shared_epoch,
            )?,
            None => {
                return Ok(None);
            }
        };
        if shared_epoch.is_some() {
            state.set_shared_epoch(shared_epoch);
        }
        while !state.is_complete() {
            let pending = state.pending_object_count();
            state.mark_step(objects, PersistentGcBudget::objects(pending.max(1)))?;
        }
        let mark = state.into_report(objects)?;
        mark.ensure_sweepable()?;
        let sweep = objects.apply_volatile_persistent_sweep_uncoordinated(&mark)?;
        Ok(Some(PersistentMarkSweepReport { mark, sweep }))
    }

    fn current_shared_persistent_gc_epoch(&self) -> Result<Option<u64>> {
        self.shared_region_runtime
            .as_ref()
            .map(TransactionRegionRuntime::persistent_gc_epoch)
            .transpose()
    }

    fn reset_stale_shared_persistent_gc_state(&mut self, shared_epoch: Option<u64>) -> bool {
        let Some(shared_epoch) = shared_epoch else {
            return false;
        };
        let stale = self
            .persistent_gc_state
            .as_ref()
            .is_some_and(|state| state.shared_epoch() != Some(shared_epoch));
        if stale {
            self.persistent_gc_state = None;
        }
        stale
    }

    fn new_persistent_gc_state_for_epoch(
        object_table: &mut ObjectTable,
        roots: BTreeSet<ObjectId>,
        shared_epoch: Option<u64>,
    ) -> Result<PersistentGcState> {
        let mut state = PersistentGcState::new(object_table, roots)?;
        if shared_epoch.is_some() {
            state.set_shared_epoch(shared_epoch);
        }
        Ok(state)
    }

    pub(crate) fn compact_persistent_object_chunks(
        &mut self,
        objects: &mut ObjectTable,
        recovery_report: &PersistentRecoveryGcReport,
    ) -> Result<PersistentObjectCompactionReport> {
        ensure!(
            !cfg!(feature = "transaction-address-offset"),
            "direct-offset persistent GC is nonmoving; explicit object-table compaction is unsupported"
        );
        self.ensure_persistent_gc_inactive(
            "persistent object compaction cannot run while a transaction is active or suspended",
        )?;
        self.with_persistent_gc_admission(
            objects,
            GcAdmissionMode::Exclusive,
            |policy, mvcc, permit, state, objects| {
                policy.compact_persistent_object_chunks(
                    mvcc,
                    state,
                    objects,
                    recovery_report,
                    permit,
                )
            },
        )
    }

    /// Every object identity with a selected committed record, rooted or not.
    fn selected_persistent_object_identities(&mut self) -> Result<Vec<u64>> {
        let mut identities = Vec::new();
        let consumed = self
            .durable_log
            .with_recovered_region_snapshot(&mut |recovered, _| {
                identities = recovered.selected_object_identities()?;
                Ok(())
            })?;
        ensure!(
            consumed,
            "persistent object compaction requires a durable block region backend"
        );
        Ok(identities)
    }

    pub(super) fn compact_persistent_object_chunks_uncoordinated(
        &mut self,
        objects: &mut ObjectTable,
        recovery_report: &PersistentRecoveryGcReport,
        permit: Option<&region_runtime::PersistentGcRegionPermit>,
    ) -> Result<PersistentObjectCompactionReport> {
        recovery_report.mark.ensure_sweepable()?;
        self.compact_persistent_object_chunks_with_liveness(
            objects,
            &recovery_report.mark.reachable,
            &recovery_report.mark.unreachable_persistent,
            permit,
        )
    }

    /// The object-data chunks that hold the selected records of `reachable`
    /// and `unreachable`, by chunk start. Every reachable record must be
    /// present; an unreachable one whose chunk is already retired is skipped.
    fn persistent_object_chunk_inventory(
        &mut self,
        reachable: &BTreeSet<ObjectId>,
        unreachable: &BTreeSet<ObjectId>,
    ) -> Result<BTreeMap<u32, PersistentObjectChunkCandidate>> {
        // This opt-in compactor needs exact extents for the report's explicit
        // live/dead candidates, including unrooted dead records. Root-only
        // recovery would hide those records and stall mixed-chunk reclamation.
        // Do not trace dead graphs or materialize unrelated selected bodies.
        let unreachable_ids = unreachable
            .iter()
            .map(|id| id.object_index)
            .collect::<Vec<_>>();
        let reachable_ids = reachable
            .iter()
            .map(|id| id.object_index)
            .collect::<Vec<_>>();
        let mut chunks = BTreeMap::<u32, PersistentObjectChunkCandidate>::new();
        let consumed =
            self.durable_log
                .with_recovered_region_snapshot(&mut |recovered, mapped_source| {
                    let _mapped_source = mapped_source
                        .context("persistent object compaction requires mapped durable region")?;
                    // Live records must all be present. A dead record whose body
                    // is gone (its chunk already retired) nominates nothing.
                    let mut winners = recovered.materialize_selected_object_records(&reachable_ids)?;
                    winners.extend(
                        recovered.materialize_present_selected_object_records(&unreachable_ids)?,
                    );
                    for winner in &winners {
                        let object_id = ObjectId {
                            object_index: winner.object_id,
                        };
                        let Some(chunk_start) = self
                            .durable_log
                            .object_data_chunk_start_for_block(winner.data_block)?
                        else {
                            continue;
                        };
                        let location = recovered_record_location_from_winner(winner);
                        let chunk = chunks.entry(chunk_start).or_default();
                        if reachable.contains(&object_id) {
                            chunk.reachable_objects.insert(object_id);
                            chunk.live_bytes += location.record_len;
                            chunk.old_locations.push(location);
                        } else if unreachable.contains(&object_id) {
                            chunk.has_unreachable = true;
                            chunk.dead_bytes += location.record_len;
                            chunk.old_locations.push(location);
                        }
                    }
                    Ok(())
                })?;
        ensure!(
            consumed,
            "persistent object compaction requires a durable block region backend"
        );
        Ok(chunks)
    }

    /// Copy the live objects out of chunks that also hold dead records, then
    /// retire those chunks. `reachable` must name EVERY live identity with a
    /// committed record: retirement refuses a chunk only for a listed live
    /// record or retained metadata, so an unlisted live record would be lost.
    /// `unreachable` only nominates chunks. Runs to completion under exclusive
    /// GC admission; no transaction may interleave (in-place homes would
    /// otherwise be written after their bytes were copied).
    fn compact_persistent_object_chunks_with_liveness(
        &mut self,
        objects: &mut ObjectTable,
        reachable: &BTreeSet<ObjectId>,
        unreachable: &BTreeSet<ObjectId>,
        permit: Option<&region_runtime::PersistentGcRegionPermit>,
    ) -> Result<PersistentObjectCompactionReport> {
        let reachable_ids = reachable
            .iter()
            .map(|id| id.object_index)
            .collect::<Vec<_>>();
        let chunks = self.persistent_object_chunk_inventory(reachable, unreachable)?;

        let mut selected_chunks = Vec::new();
        let mut copied_objects = BTreeSet::new();
        let mut old_locations = Vec::new();
        let mut skipped_chunks = Vec::new();
        for (chunk_start, chunk) in chunks {
            // A copy is built from the resident slot. A chunk whose survivors
            // are not all resident stays; its live records keep it unretired.
            if chunk.reachable_objects.is_empty()
                || !chunk.has_unreachable
                || chunk.reachable_objects.iter().any(|id| {
                    !objects
                        .live_slot(*id)
                        .is_ok_and(|slot| slot.persistent)
                })
            {
                skipped_chunks.push(chunk_start);
                continue;
            }
            selected_chunks.push(chunk_start);
            copied_objects.extend(chunk.reachable_objects);
            old_locations.extend(chunk.old_locations);
        }

        if copied_objects.is_empty() {
            return Ok(PersistentObjectCompactionReport {
                skipped_chunks,
                ..PersistentObjectCompactionReport::default()
            });
        }

        let mut publications = Vec::new();
        let reserved_object_versions = if let Some(runtime) = &self.shared_region_runtime {
            runtime.reserve_persistent_object_record_versions(copied_objects.iter().copied())?
        } else {
            BTreeMap::new()
        };
        for object_id in &copied_objects {
            let publication = if let Some(version) =
                reserved_object_versions.get(object_id).copied()
            {
                objects.persistent_gc_copy_publication_with_record_version(*object_id, version)?
            } else {
                objects.persistent_gc_copy_publication(*object_id)?
            };
            publications.push(publication);
        }

        let txid = u32::try_from(self.next_id).context("GC maintenance transaction id overflow")?;
        self.next_id = self
            .next_id
            .checked_add(1)
            .context("transaction id overflow")?;
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("persistent object compaction requires a shared runtime")?;
        let maintenance = self.durable_log.prepare_maintenance_publication(
            runtime,
            permit.context("persistent object compaction requires GC admission")?,
            txid,
        )?;
        let mut layout_ids = BTreeSet::new();
        for publication in &publications {
            if let Some(id) = publication.persistent_object_type_layout_id()? {
                if layout_ids.insert(id) {
                    maintenance.ensure_type_layout(
                        &mut self.durable_log,
                        objects.require_type_layout(id)?,
                    )?;
                }
            }
        }
        let markers = {
            let mut sink = maintenance.stream_sink(&mut self.durable_log)?;
            let mut publisher =
                StreamPublisher::new(&mut sink, maintenance.stream_id(), maintenance.txid());
            let markers =
                publisher.publish_object_publications_before_commit_with_markers(&publications)?;
            let marker = markers
                .last()
                .copied()
                .context("GC maintenance transaction did not publish copied object records")?;
            publisher.publish_commit_lp_deferred_retirement(marker)?;
            markers
        };
        self.install_committed_mapped_object_publications(objects, &publications, &markers)?;

        drop(maintenance);

        let mut reachable_after = Vec::new();
        let consumed =
            self.durable_log
                .with_recovered_region_snapshot(&mut |recovered, mapped_source| {
                    let _mapped_source = mapped_source
                        .context("persistent object compaction requires mapped durable region")?;
                    let winners_after =
                        recovered.materialize_selected_object_records(&reachable_ids)?;
                    reachable_after = winners_after
                        .iter()
                        .filter_map(|winner| {
                            let object_id = ObjectId {
                                object_index: winner.object_id,
                            };
                            reachable
                                .contains(&object_id)
                                .then(|| recovered_record_location_from_winner(winner))
                        })
                        .collect();
                    Ok(())
                })?;
        ensure!(
            consumed,
            "persistent object compaction requires a durable block region backend"
        );
        let retired_chunks = self
            .durable_log
            .retire_whole_dead_object_chunks(&reachable_after, &old_locations)?;
        let retired_set = retired_chunks.iter().copied().collect::<BTreeSet<_>>();
        skipped_chunks.extend(
            selected_chunks
                .into_iter()
                .filter(|chunk| !retired_set.contains(chunk)),
        );

        Ok(PersistentObjectCompactionReport {
            copied_objects: copied_objects.into_iter().collect(),
            retired_chunks,
            skipped_chunks,
        })
    }

    pub(crate) fn install_recovered_persistent_roots<I>(&mut self, roots: I) -> Result<()>
    where
        I: IntoIterator<Item = ObjectId>,
    {
        ensure!(
            self.active.is_none() && current_thread_transaction().is_none(),
            "recovered persistent roots can only be installed outside an active transaction"
        );
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.install_recovered_persistent_roots(roots)?;
            self.persistent_gc_state = None;
            return Ok(());
        }
        let roots = roots.into_iter().collect::<BTreeSet<_>>();
        if roots.is_empty() {
            self.persistent_roots.remove(&PersistentRootKey::Recovered);
        } else {
            self.persistent_roots
                .insert(PersistentRootKey::Recovered, roots);
        }
        self.persistent_gc_state = None;
        Ok(())
    }

    pub(crate) fn install_recovered_persistent_root_state<I, J>(
        &mut self,
        roots: I,
        versions: J,
    ) -> Result<()>
    where
        I: IntoIterator<Item = ObjectId>,
        J: IntoIterator<Item = (u64, u32)>,
    {
        ensure!(
            self.active.is_none() && current_thread_transaction().is_none(),
            "recovered persistent roots can only be installed outside an active transaction"
        );
        let versions = versions.into_iter().collect::<Vec<_>>();
        for (logical_id, _) in &versions {
            if let Some(key @ PersistentRootKey::Global { .. }) =
                persistent_root_key_from_logical_id(*logical_id)?
            {
                self.unbound_recovered_globals.insert(key);
            }
        }
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.install_recovered_persistent_root_state(roots, versions)?;
            self.persistent_gc_state = None;
            return Ok(());
        }
        self.install_recovered_persistent_roots(roots)?;
        for (logical_id, version) in versions {
            let Some(key) = persistent_root_key_from_logical_id(logical_id)? else {
                continue;
            };
            self.persistent_root_versions
                .entry(key)
                .and_modify(|current| *current = (*current).max(version))
                .or_insert(version);
        }
        Ok(())
    }

    pub(crate) fn ensure_global_recovery_bound(
        &self,
        instance: InstanceId,
        global_index: u32,
    ) -> Result<()> {
        let key = PersistentRootKey::Global {
            instance: Some(instance.as_u32()),
            global_index,
        };
        let shared_unbound = self
            .shared_region_runtime
            .as_ref()
            .map(|runtime| runtime.global_recovery_is_unbound(key))
            .transpose()?
            .unwrap_or(false);
        ensure!(
            !shared_unbound && !self.unbound_recovered_globals.contains(&key),
            "recovered transactional global requires rebinding before access or initialization"
        );
        Ok(())
    }

    pub(crate) fn install_recovered_global_bindings(
        &mut self,
        bindings: Vec<(u64, Option<ObjectId>)>,
    ) -> Result<()> {
        for (logical_id, root) in bindings {
            let key = persistent_root_key_from_logical_id(logical_id)?
                .context("recovered global has no persistent root key")?;
            self.recovered_global_bindings.insert(key, root);
        }
        Ok(())
    }

    pub(crate) fn install_shared_global_bindings_for_test(
        &mut self,
        instance: InstanceId,
        globals: impl IntoIterator<Item = u32>,
    ) -> Result<()> {
        ensure!(
            self.active.is_none() && current_thread_transaction().is_none(),
            "shared globals must be bound before starting transactions"
        );
        let runtime = self
            .shared_region_runtime
            .as_ref()
            .context("shared globals require a shared region runtime")?;
        let mut bindings = BTreeMap::new();
        for global_index in globals {
            let key = PersistentRootKey::Global {
                instance: Some(instance.as_u32()),
                global_index,
            };
            if let Some(roots) = runtime.persistent_root_set(key)? {
                ensure!(
                    roots.len() <= 1,
                    "shared global contains multiple root objects"
                );
                bindings.insert(key, roots.into_iter().next());
            }
        }
        self.recovered_global_bindings = bindings;
        Ok(())
    }

    pub(crate) fn complete_global_recovery_binding(
        &mut self,
        key: PersistentRootKey,
    ) -> Result<()> {
        let root = *self
            .recovered_global_bindings
            .get(&key)
            .context("recovered global binding is missing")?;
        if let Some(runtime) = &self.shared_region_runtime {
            runtime.complete_global_recovery_binding(key, root)?;
        }
        self.unbound_recovered_globals.remove(&key);
        self.persistent_roots
            .insert(key, root.into_iter().collect());
        if self.unbound_recovered_globals.is_empty() {
            self.persistent_roots.remove(&PersistentRootKey::Recovered);
        }
        self.persistent_gc_state = None;
        Ok(())
    }

    pub(super) fn commit_object_payloads_with<F>(
        &mut self,
        object_table: &mut ObjectTable,
        mut home_updates: Option<&mut Vec<super::object_table::ObjectHomeUpdate>>,
        mut publish: F,
    ) -> Result<bool>
    where
        F: FnMut(persist::PendingPublication) -> Result<()>,
    {
        self.ensure_active()?;
        self.drain_conflict_aborted_allocated_objects(object_table)?;
        self.validate_active_object_reads(object_table)?;
        self.finalize_transaction_local_objects_after_promotion(object_table)?;
        if self.staged_objects.is_empty() {
            return Ok(false);
        }
        let pending_in_place = self.pending_in_place_promotions();
        let updates = self
            .staged_objects
            .iter()
            .map(|(&object_id, record)| {
                let payload = record.payload();
                ensure!(
                    object_table.kind(object_id)? == payload.kind(),
                    "object payload kind does not match object table slot kind"
                );
                Ok((
                    object_id,
                    payload.clone(),
                    object_table.is_persistent(object_id)?,
                    pending_in_place.contains(&object_id),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let reserved_object_versions = if let Some(runtime) = &self.shared_region_runtime {
            runtime.reserve_persistent_object_record_versions(updates.iter().filter_map(
                |(object_id, _, persistent, pending)| {
                    (*persistent || *pending).then_some(*object_id)
                },
            ))?
        } else {
            BTreeMap::new()
        };
        for (object_id, payload, persistent, pending) in updates {
            if persistent
                && !pending
                && <SelectedAddressing as addressing::HomeAddressing>::writes_home_in_place(
                    !pending_in_place.is_empty(),
                )
            {
                if let Some(homes) = home_updates.as_deref_mut() {
                    if let Some(update) = object_table.object_home_update(object_id, &payload, &pending_in_place)? {
                        homes.push(update);
                        continue;
                    }
                }
            }
            if persistent || pending {
                let version = reserved_object_versions.get(&object_id).copied();
                let mut publication = if pending || !pending_in_place.is_empty() {
                    if let Some(version) = version {
                        object_table.workspace_shared_object_pending_publication_from_payload_with_record_version(
                            object_id,
                            &payload,
                            version,
                            &pending_in_place,
                        )?
                    } else {
                        object_table.workspace_shared_object_pending_publication_from_payload(
                            object_id,
                            &payload,
                            &pending_in_place,
                        )?
                    }
                } else if let Some(version) = version {
                    object_table
                        .persistent_object_pending_publication_from_payload_with_record_version(
                            object_id, &payload, version,
                        )?
                } else {
                    object_table
                        .persistent_object_pending_publication_from_payload(object_id, &payload)?
                };
                if pending {
                    publication.bumps_object_granule_version = self.owns_object_write(object_id);
                }
                publish(publication)?;
            } else {
                object_table.update_payload(object_id, payload)?;
            }
        }
        self.staged_objects.clear();
        Ok(true)
    }

    pub(crate) fn validate_active_object_reads(&self, object_table: &ObjectTable) -> Result<()> {
        for granule in self.active_read_granules()? {
            let Some(object_id) = object_granule_object_id(granule) else {
                continue;
            };
            let version = self.current_object_version_for_granule(granule, object_table)?;
            #[cfg(feature = "transaction-mvcc")]
            if !object_table.is_persistent(object_id)? {
                let transaction = self.active_transaction_required()?;
                self.validate_granule_read_authority(transaction, granule, version)?;
                continue;
            }
            #[cfg(not(feature = "transaction-mvcc"))]
            let _ = object_id;
            self.validate_active_read(granule, version)?;
        }
        Ok(())
    }

    pub(crate) fn owns_memory_size_read_owned(
        &self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
    ) -> bool {
        self.owns_granule_read(memory_size_granule_id(owner_instance, memory_index))
    }

    pub(crate) fn owns_memory_size_write_owned(
        &self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
    ) -> bool {
        self.owns_granule_write(memory_size_granule_id(owner_instance, memory_index))
    }

    pub(crate) fn owns_global_read_owned(
        &self,
        owner_instance: Option<InstanceId>,
        global_index: u32,
    ) -> bool {
        self.owns_granule_read(self.global_granule_id(owner_instance, global_index))
    }

    pub(crate) fn owns_global_write_owned(
        &self,
        owner_instance: Option<InstanceId>,
        global_index: u32,
    ) -> bool {
        self.owns_granule_write(self.global_granule_id(owner_instance, global_index))
    }

    pub(crate) fn owns_object_read(&self, object_id: ObjectId) -> bool {
        self.owns_granule_read(GranuleId::Object { object_id })
    }

    pub(crate) fn owns_object_write(&self, object_id: ObjectId) -> bool {
        self.owns_granule_write(GranuleId::Object { object_id })
    }

    pub(crate) fn acquire_memory_granule_write(
        &mut self,
        memory_index: u32,
        granule_index: u64,
        bytes: Vec<u8>,
    ) -> Result<bool> {
        self.acquire_memory_granule_write_owned(None, memory_index, granule_index, bytes)
    }

    pub(crate) fn acquire_memory_granule_write_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        granule_index: u64,
        bytes: Vec<u8>,
    ) -> Result<bool> {
        self.ensure_active()?;
        let key = memory_granule_id_from_u64(owner_instance, memory_index, granule_index);
        self.acquire_granule_write(key, 0)?;
        Ok(self.staged_granules.insert(key, bytes).is_none())
    }

    pub(super) fn acquire_memory_write_ownership_range_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        addr: u64,
        len: usize,
    ) -> Result<()> {
        let start = usize::try_from(addr).context("tmemory address does not fit host usize")?;
        let end = start
            .checked_add(len)
            .context("tmemory pending store range overflow")?;
        let mut current = start;

        while current < end {
            let granule_index = current / TMEMORY_GRANULE_SIZE;
            let granule_end = granule_index
                .checked_add(1)
                .and_then(|index| index.checked_mul(TMEMORY_GRANULE_SIZE))
                .context("tmemory pending store granule overflow")?;
            let key = memory_granule_key(owner_instance, memory_index, granule_index)?;
            self.acquire_granule_write(key, 0)?;
            current = end.min(granule_end);
        }

        Ok(())
    }

    pub(crate) fn owns_memory_granule_read(&self, memory_index: u32, granule_index: u64) -> bool {
        self.owns_memory_granule_read_owned(None, memory_index, granule_index)
    }

    pub(crate) fn owns_memory_granule_read_owned(
        &self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        granule_index: u64,
    ) -> bool {
        self.owns_granule_read(memory_granule_id_from_u64(
            owner_instance,
            memory_index,
            granule_index,
        ))
    }

    pub(crate) fn owns_memory_granule_write(&self, memory_index: u32, granule_index: u64) -> bool {
        self.owns_memory_granule_write_owned(None, memory_index, granule_index)
    }

    pub(crate) fn owns_memory_granule_write_owned(
        &self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
        granule_index: u64,
    ) -> bool {
        self.owns_granule_write(memory_granule_id_from_u64(
            owner_instance,
            memory_index,
            granule_index,
        ))
    }

    pub(crate) fn acquire_table_granule_read_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        element_index: u64,
        current_version: u64,
    ) -> Result<bool> {
        let key = table_granule_id(owner_instance, table_index, element_index);
        self.acquire_granule_read(key, current_version)
    }

    pub(crate) fn acquire_table_granule_write_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        element_index: u64,
        current_version: u64,
    ) -> Result<bool> {
        let key = table_granule_id(owner_instance, table_index, element_index);
        self.acquire_granule_write(key, current_version)
    }

    pub(crate) fn acquire_table_granule_read_range_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        start_element: u64,
        len: u64,
        current_version: u64,
    ) -> Result<bool> {
        self.ensure_active()?;
        if len == 0 {
            return Ok(false);
        }
        let last_element = start_element
            .checked_add(len - 1)
            .context("ttable read range overflow")?;
        let first_granule = start_element >> TTABLE_GRANULE_SHIFT;
        let last_granule = last_element >> TTABLE_GRANULE_SHIFT;
        let mut inserted = false;
        for granule_index in first_granule..=last_granule {
            let key = table_granule_id_from_u64(owner_instance, table_index, granule_index);
            inserted |= self.acquire_granule_read(key, current_version)?;
        }
        Ok(inserted)
    }

    pub(crate) fn acquire_table_granule_write_range_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        start_element: u64,
        len: u64,
        current_version: u64,
    ) -> Result<bool> {
        self.ensure_active()?;
        if len == 0 {
            return Ok(false);
        }
        let last_element = start_element
            .checked_add(len - 1)
            .context("ttable write range overflow")?;
        let first_granule = start_element >> TTABLE_GRANULE_SHIFT;
        let last_granule = last_element >> TTABLE_GRANULE_SHIFT;
        let mut inserted = false;
        for granule_index in first_granule..=last_granule {
            let key = table_granule_id_from_u64(owner_instance, table_index, granule_index);
            inserted |= self.acquire_granule_write(key, current_version)?;
        }
        Ok(inserted)
    }

    pub(crate) fn acquire_table_size_read_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        current_version: u64,
    ) -> Result<bool> {
        let key = table_size_granule_id(owner_instance, table_index);
        self.acquire_granule_read(key, current_version)
    }

    pub(crate) fn acquire_table_size_write_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        current_version: u64,
    ) -> Result<bool> {
        let key = table_size_granule_id(owner_instance, table_index);
        self.acquire_granule_write(key, current_version)
    }

    pub(crate) fn owns_table_granule_read_owned(
        &self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        granule_index: u64,
    ) -> bool {
        self.owns_granule_read(table_granule_id_from_u64(
            owner_instance,
            table_index,
            granule_index,
        ))
    }

    pub(crate) fn owns_table_granule_write_owned(
        &self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
        granule_index: u64,
    ) -> bool {
        self.owns_granule_write(table_granule_id_from_u64(
            owner_instance,
            table_index,
            granule_index,
        ))
    }

    pub(crate) fn owns_table_size_read_owned(
        &self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
    ) -> bool {
        self.owns_granule_read(table_size_granule_id(owner_instance, table_index))
    }

    pub(crate) fn owns_table_size_write_owned(
        &self,
        owner_instance: Option<InstanceId>,
        table_index: u32,
    ) -> bool {
        self.owns_granule_write(table_size_granule_id(owner_instance, table_index))
    }

    pub(super) fn merge_staged_tmemory_range(
        &self,
        instance: Option<u32>,
        memory_index: u32,
        addr: u64,
        len: usize,
        backing_base: u64,
        backing: &[u8],
        memory_len: usize,
    ) -> Result<Vec<u8>> {
        let range = checked_tmemory_range(addr, len, memory_len)?;
        let backing_base = usize::try_from(backing_base)
            .context("tmemory backing base does not fit host usize")?;
        let backing_end = backing_base
            .checked_add(backing.len())
            .context("tmemory backing window overflow")?;
        ensure!(
            range.start >= backing_base && range.end <= backing_end,
            "tmemory backing window does not cover read range"
        );

        let mut bytes = backing[range.start - backing_base..range.end - backing_base].to_vec();
        let mut current = range.start;

        while current < range.end {
            let granule_index = current / TMEMORY_GRANULE_SIZE;
            let granule_range = tmemory_granule_backing_range(granule_index, memory_len)?;
            let key = memory_granule_id_for_instance(instance, memory_index, granule_index)?;
            let granule_offset = current - granule_range.start;
            let chunk_len = (range.end - current).min(granule_range.end - current);
            let granule_chunk_end = granule_offset
                .checked_add(chunk_len)
                .context("tmemory granule read offset overflow")?;

            if let Some(staged) = self.staged_granules.get(&key) {
                ensure!(
                    granule_chunk_end <= staged.len(),
                    "staged tmemory granule length mismatch"
                );
                let read_offset = current - range.start;
                let read_chunk_end = read_offset
                    .checked_add(chunk_len)
                    .context("tmemory read offset overflow")?;
                bytes[read_offset..read_chunk_end]
                    .copy_from_slice(&staged[granule_offset..granule_chunk_end]);
            }

            current += chunk_len;
        }

        Ok(bytes)
    }

    pub(crate) fn staged_tmemory_granules_owned(
        &self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
    ) -> Result<Vec<(GranuleId, usize, Vec<u8>)>> {
        self.ensure_active()?;
        let owner = granule_instance(owner_instance);
        let mut staged = Vec::new();
        for (key, bytes) in &self.staged_granules {
            let GranuleId::TMemory {
                instance,
                memory_index: staged_memory_index,
                granule_index,
            } = *key
            else {
                continue;
            };
            if instance != owner || staged_memory_index != memory_index {
                continue;
            }
            staged.push((
                key.to_owned(),
                usize::try_from(granule_index)
                    .context("tmemory granule index does not fit host usize")?,
                bytes.clone(),
            ));
        }
        Ok(staged)
    }

    pub(crate) fn remove_staged_tmemory_granules_owned(
        &mut self,
        owner_instance: Option<InstanceId>,
        memory_index: u32,
    ) -> Result<()> {
        self.ensure_active()?;
        let owner = granule_instance(owner_instance);
        let keys = self
            .staged_granules
            .keys()
            .filter_map(|key| match *key {
                GranuleId::TMemory {
                    instance,
                    memory_index: staged_memory_index,
                    ..
                } if instance == owner && staged_memory_index == memory_index => Some(*key),
                _ => None,
            })
            .collect::<Vec<_>>();
        for key in keys {
            self.staged_granules.remove(&key);
        }
        Ok(())
    }

    pub(super) fn active_transaction_required(&self) -> Result<TransactionId> {
        self.ensure_publication_outcome_known()?;
        ensure!(
            current_thread_transaction() == self.active,
            "thread transaction state does not match active transaction"
        );
        self.active_transaction()
            .context("transaction operation requires an active transaction")
    }

    pub(super) fn ensure_active(&self) -> Result<()> {
        crate::runtime::transaction::read_cost_event!(ActiveCheck);
        self.ensure_publication_outcome_known()?;
        ensure!(
            self.active.is_some(),
            "transaction operation requires an active transaction"
        );
        ensure!(
            current_thread_transaction() == self.active,
            "thread transaction state does not match active transaction"
        );
        #[cfg(feature = "transaction-mvcc")]
        ensure!(
            self.mvcc_terminal_commit.is_none(),
            "MVCC terminal commit retry is pending"
        );
        #[cfg(all(test, feature = "transaction-mvcc"))]
        ensure!(
            self.benchmark_mvcc_terminal_commit.is_none(),
            "benchmark MVCC terminal commit retry is pending"
        );
        Ok(())
    }

    pub(super) fn suspend_active_workspace(&mut self) -> Result<Option<TransactionId>> {
        let Some(transaction) = self.active.take() else {
            return Ok(None);
        };
        let workspace = self.take_workspace();
        ensure!(
            self.suspended.insert(transaction, workspace).is_none(),
            "transaction workspace is already suspended"
        );
        Ok(Some(transaction))
    }

    pub(super) fn take_workspace(&mut self) -> TransactionWorkspace {
        self.bump_mutator_workspace();
        TransactionWorkspace {
            read_backoff: SelectedAddressing::take_read_backoff(self),
            visibility: self.selected_visibility.take(),
            visibility_snapshot: self.visibility_snapshot.take(),
            staged_globals: mem::take(&mut self.staged_globals),
            staged_granules: mem::take(&mut self.staged_granules),
            staged_memory_sizes: mem::take(&mut self.staged_memory_sizes),
            staged_table_sizes: mem::take(&mut self.staged_table_sizes),
            staged_table_elements: mem::take(&mut self.staged_table_elements),
            staged_segment_drops: mem::take(&mut self.staged_segment_drops),
            staged_objects: mem::take(&mut self.staged_objects),
            pending_persistent_root_versions: mem::take(&mut self.pending_persistent_root_versions),
            promoted_objects: mem::take(&mut self.promoted_objects),
            escaped_objects: mem::take(&mut self.escaped_objects),
            promoted_gc_refs: mem::take(&mut self.promoted_gc_refs),
            durable_leaf_gc_refs: mem::take(&mut self.durable_leaf_gc_refs),
            local_object_table: mem::take(&mut self.local_object_table),
            allocated_objects: mem::take(&mut self.allocated_objects),
            conflict_aborted: mem::take(&mut self.active_conflict_aborted),
            read_granules: mem::take(&mut self.read_granules),
            write_granules: mem::take(&mut self.write_granules),
            active_publication: self.active_publication.take(),
            uncommitted_publication_streams: mem::take(&mut self.uncommitted_publication_streams),
            pending_linear_undo_chunks: mem::take(&mut self.pending_linear_undo_chunks),
            pending_redo_chunks: mem::take(&mut self.pending_redo_chunks),
            scratch: mem::take(&mut self.scratch),
            pending_memory_store: self.pending_memory_store.take(),
            #[cfg(feature = "transaction-mvcc")]
            mvcc_terminal_commit: self.mvcc_terminal_commit.take(),
            #[cfg(all(test, feature = "transaction-mvcc"))]
            benchmark_mvcc_terminal_commit: self.benchmark_mvcc_terminal_commit.take(),
        }
    }

    pub(super) fn install_workspace(&mut self, workspace: TransactionWorkspace) {
        self.bump_mutator_workspace();
        SelectedAddressing::restore_read_backoff(self, workspace.read_backoff);
        self.selected_visibility = workspace.visibility;
        self.visibility_snapshot = workspace.visibility_snapshot;
        self.staged_globals = workspace.staged_globals;
        self.staged_granules = workspace.staged_granules;
        self.staged_memory_sizes = workspace.staged_memory_sizes;
        self.staged_table_sizes = workspace.staged_table_sizes;
        self.staged_table_elements = workspace.staged_table_elements;
        self.staged_segment_drops = workspace.staged_segment_drops;
        self.staged_objects = workspace.staged_objects;
        self.pending_persistent_root_versions = workspace.pending_persistent_root_versions;
        self.promoted_objects = workspace.promoted_objects;
        self.escaped_objects = workspace.escaped_objects;
        self.promoted_gc_refs = workspace.promoted_gc_refs;
        self.durable_leaf_gc_refs = workspace.durable_leaf_gc_refs;
        self.local_object_table = workspace.local_object_table;
        self.allocated_objects = workspace.allocated_objects;
        self.active_conflict_aborted = workspace.conflict_aborted;
        self.read_granules = workspace.read_granules;
        self.write_granules = workspace.write_granules;
        self.active_publication = workspace.active_publication;
        self.uncommitted_publication_streams = workspace.uncommitted_publication_streams;
        self.pending_linear_undo_chunks = workspace.pending_linear_undo_chunks;
        self.pending_redo_chunks = workspace.pending_redo_chunks;
        self.scratch = workspace.scratch;
        self.pending_memory_store = workspace.pending_memory_store;
        #[cfg(feature = "transaction-mvcc")]
        {
            self.mvcc_terminal_commit = workspace.mvcc_terminal_commit;
        }
        #[cfg(all(test, feature = "transaction-mvcc"))]
        {
            self.benchmark_mvcc_terminal_commit = workspace.benchmark_mvcc_terminal_commit;
        }
    }

    pub(super) fn clear_active(&mut self) -> Result<()> {
        self.invalidate_mutator();
        ensure!(
            !self.publication_requires_recovery(),
            "cannot clear a transaction with an uncertain durable publication; recovery required"
        );
        SelectedAddressing::finish_outcome(self)?;
        // Streams still uncommitted here end without a commit point but may
        // have durable images (see `retire_committed_image_logs`).
        if !self.uncommitted_publication_streams.is_empty() {
            self.block_image_log_retirement();
        }
        let visibility = self.selected_visibility.take();
        let snapshot = self.visibility_snapshot.take();
        let log_segment = self.active_publication.take();
        let mut result = Ok(());
        if let Some(transaction) = self.active {
            if self.terminal_commit_active {
                if let Some(runtime) = &self.shared_region_runtime {
                    result = Self::combine_results(
                        result,
                        runtime.end_terminal_commit(transaction),
                        "failed to end terminal commit",
                    );
                }
            }
            result = Self::combine_results(
                result,
                self.release_transaction_authority(transaction),
                "failed to release transaction authority",
            );
            if let Some(publication) = log_segment {
                let ended = publication.release_keeping_clean_lease().map(|held| {
                    if let Some(held) = held {
                        self.held_log_segment = Some(held);
                    }
                });
                result = Self::combine_results(
                    result,
                    ended,
                    "failed to release transaction log segment",
                );
            }
        }
        self.active = None;
        self.pending_tfunc_tail_entry = None;
        self.terminal_commit_active = false;
        replace_current_thread_transaction(None);
        let finish_snapshot = match (visibility, snapshot) {
            (Some(visibility), Some(snapshot)) => visibility.finish_snapshot(snapshot),
            (None, None) => Ok(()),
            (Some(_), None) => Err(crate::format_err!(
                "active transaction visibility runtime is missing its snapshot"
            )),
            (None, Some(_)) => Err(crate::format_err!(
                "active transaction snapshot is missing its visibility runtime"
            )),
        };
        result = Self::combine_results(
            result,
            finish_snapshot,
            "failed to finish transaction visibility snapshot",
        );
        // Delayed install: the snapshot that just ended may have been the
        // last one holding committed images out of their homes (the MVCC
        // snapshot finish only requests the install, it has no sink). This
        // Store owns one. Best effort: the transaction is over, a failed
        // install keeps its request for the next service point.
        if super::version_store::DEFERRED_INSTALLS
            && result.is_ok()
            && self
                .shared_region_runtime
                .as_ref()
                .and_then(|runtime| runtime.home_versions())
                .is_some_and(|store| store.install_service_requested())
        {
            let _ = self.service_home_installs();
        }
        self.install_workspace(TransactionWorkspace::default());
        #[cfg(test)]
        if result.is_err() {
            self.benchmark_cleanup_failed = true;
        }
        result
    }

    pub(super) fn retry_post_commit_linear_undo_retirement(&mut self) {
        let streams = self
            .post_commit_linear_undo_chunks
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for stream_id in streams {
            self.retry_post_commit_linear_undo_retirement_for_stream(stream_id);
        }
        let shared_streams = self
            .shared_region_runtime
            .as_ref()
            .and_then(|runtime| {
                runtime
                    .deferred_linear_undo_cleanup_streams(self.durable_log.cleanup_identity())
                    .ok()
            })
            .unwrap_or_default();
        for stream_id in shared_streams {
            self.retry_shared_linear_undo_retirement_for_stream(stream_id);
        }
    }

    pub(super) fn retry_post_commit_linear_undo_retirement_for_stream(&mut self, stream_id: u32) {
        if let Some(chunk_starts) = self.post_commit_linear_undo_chunks.get(&stream_id).cloned() {
            for chunk in chunk_starts {
                if self
                    .durable_log
                    .retire_committed_linear_undo_chunk(chunk)
                    .is_ok()
                {
                    self.post_commit_linear_undo_chunks
                        .get_mut(&stream_id)
                        .expect("post-commit undo retirement stream disappeared")
                        .remove(&chunk);
                }
            }
            let all_chunks_retired = self
                .post_commit_linear_undo_chunks
                .get(&stream_id)
                .is_some_and(BTreeSet::is_empty);
            if all_chunks_retired {
                let reclaimed: Result<()> = (|| {
                    if let Some(runtime) = &self.shared_region_runtime {
                        runtime.reclaim_retired_log_segment(stream_id)?;
                    }
                    Ok(())
                })();
                if reclaimed.is_ok() {
                    self.post_commit_linear_undo_chunks.remove(&stream_id);
                }
            }
        }
        self.retry_shared_linear_undo_retirement_for_stream(stream_id);
    }

    fn retry_shared_linear_undo_retirement_for_stream(&mut self, stream_id: u32) {
        let Some(runtime) = self.shared_region_runtime.clone() else {
            return;
        };
        let durable_log_identity = self.durable_log.cleanup_identity().clone();
        let Ok(Some(chunks)) =
            runtime.deferred_linear_undo_cleanup_for_stream(stream_id, &durable_log_identity)
        else {
            return;
        };
        for chunk in chunks {
            if self
                .durable_log
                .retire_committed_linear_undo_chunk(chunk)
                .is_err()
            {
                continue;
            }
            let _ = runtime.acknowledge_linear_undo_cleanup_and_reclaim_stream(
                stream_id,
                &durable_log_identity,
                chunk,
            );
        }
    }
}

fn persistent_root_object_id_for_global_snapshot(
    state: &TransactionState,
    object_table: &ObjectTable,
    value: GlobalSnapshot,
) -> Result<Option<ObjectId>> {
    match value {
        GlobalSnapshot::RootedExtern { inner, .. } => inner
            .map(|raw| {
                state.persistent_object_id_for_transaction_snapshot_after_promotion(
                    object_table,
                    raw,
                )
            })
            .transpose()
            .map(Option::flatten),
        #[cfg(feature = "transaction-mvcc")]
        GlobalSnapshot::ExternalizedObjectRoot { inner, .. } => Ok(Some(inner)),
        GlobalSnapshot::GcRef(gc_ref) => {
            object_table.persistent_object_id_for_live_bridge_or_promotion_required(gc_ref)
        }
        GlobalSnapshot::TxnRef(raw) | GlobalSnapshot::ExternalizedRef { inner: raw, .. } => {
            state.persistent_object_id_for_transaction_snapshot_after_promotion(object_table, raw)
        }
        #[cfg(feature = "transaction-mvcc")]
        GlobalSnapshot::PersistentObjectRef(object)
        | GlobalSnapshot::ExternalizedObjectRef { inner: object, .. } => Ok(Some(object)),
        _ => Ok(None),
    }
}

fn persistent_root_object_id_for_table_element_snapshot(
    state: &TransactionState,
    object_table: &ObjectTable,
    value: TableElementSnapshot,
) -> Result<Option<ObjectId>> {
    match value {
        TableElementSnapshot::RootedExtern { inner, .. } => inner
            .map(|raw| {
                state.persistent_object_id_for_transaction_snapshot_after_promotion(
                    object_table,
                    raw,
                )
            })
            .transpose()
            .map(Option::flatten),
        #[cfg(feature = "transaction-mvcc")]
        TableElementSnapshot::ExternalizedObjectRoot { inner, .. } => Ok(Some(inner)),
        TableElementSnapshot::GcRef(gc_ref) => {
            object_table.persistent_object_id_for_live_bridge_or_promotion_required(gc_ref)
        }
        TableElementSnapshot::TxnRef(raw) => {
            state.persistent_object_id_for_transaction_snapshot_after_promotion(object_table, raw)
        }
        #[cfg(feature = "transaction-mvcc")]
        TableElementSnapshot::PersistentObjectRef(object) => Ok(Some(object)),
        #[cfg(feature = "transaction-mvcc")]
        TableElementSnapshot::NativeExternRef(_) | TableElementSnapshot::SelectedExternRef(_) => {
            Ok(None)
        }
        TableElementSnapshot::FuncRef(_) => Ok(None),
    }
}

fn remap_object_payload_refs(payload: &mut ObjectPayload, remap: &BTreeMap<ObjectId, ObjectId>) {
    let values = match payload {
        ObjectPayload::Struct(fields) => fields,
        ObjectPayload::Array(elements) => elements,
    };
    for value in values {
        let ObjectValue::Ref(Some(object_id)) = value else {
            continue;
        };
        if let Some(mapped) = remap.get(object_id).copied() {
            *object_id = mapped;
        }
    }
}

#[cfg(test)]
impl TransactionState {
    pub(super) fn persistent_gc_policy_identity_for_test(&self) -> usize {
        Arc::as_ptr(&self.persistent_gc_policy) as *const () as usize
    }

    pub(super) fn set_persistent_gc_policy_for_test(
        &mut self,
        policy: Arc<dyn TransactionPersistentGc>,
    ) {
        self.persistent_gc_policy = policy;
        self.persistent_gc_state = None;
    }

    pub(super) fn new_for_test(transaction: TransactionId) -> Self {
        replace_current_thread_transaction(Some(transaction));
        let mut state = Self::default();
        state.active = Some(transaction);
        state.next_id = transaction.as_raw().saturating_add(1);
        state.selected_visibility = Some(state.visibility.clone());
        state.visibility_snapshot = Some(state.visibility.begin_snapshot().unwrap());
        state
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(super) fn begin_visibility_gc_barrier_for_test(
        &self,
    ) -> Result<super::mvcc::MvccGcBarrierPermit> {
        self.visibility.begin_gc_barrier_for_test()
    }

    pub(super) fn new_for_test_with_durable_log(
        transaction: TransactionId,
        durable_log: TxDurableLog,
    ) -> Self {
        let mut state = Self::new_for_test(transaction);
        state.durable_log = durable_log;
        state
    }

    pub(super) fn stage_granule_for_test(&mut self, granule: GranuleId, bytes: Vec<u8>) {
        self.staged_granules.insert(granule, bytes);
    }

    pub(super) fn staged_persistent_root_delta_for_test(
        &self,
        objects: &ObjectTable,
    ) -> Result<PersistentRootDelta> {
        self.staged_persistent_root_delta(objects)
    }

    pub(super) fn apply_committed_persistent_root_delta_for_test(
        &mut self,
        delta: PersistentRootDelta,
    ) -> Result<()> {
        self.apply_committed_persistent_root_delta(delta)
    }

    pub(super) fn complete_commit_with_persistent_root_delta_for_test(
        &mut self,
        delta: PersistentRootDelta,
    ) -> Result<()> {
        self.complete_commit_with_persistent_root_delta(delta)
    }

    pub(super) fn finish_committed_cleanup_after_durable_commit_error_for_test(
        &mut self,
    ) -> Result<()> {
        self.finish_committed_cleanup_after_durable_commit_error()
    }

    /// The open cycle's E view (tests of the in-place E reads).
    pub(super) fn gc_retained_view_for_test(&self) -> Option<&RetainedGraphView> {
        self.paged_gc
            .as_ref()
            .and_then(|cycle| cycle.retained_view.as_ref())
    }

    /// `(E marking complete, F sealed)` of the open cycle.
    pub(super) fn gc_cycle_progress_for_test(&self) -> Option<(bool, bool)> {
        self.paged_gc
            .as_ref()
            .map(|cycle| (cycle.collector.complete(), cycle.finalized))
    }

    /// The open cycle has finished its reclamation steps and only its last
    /// (`Complete`) bookkeeping step remains.
    /// The step the open cycle is in: `mark` until marking, closing and
    /// resident cleanup are done, then the postmark step (`control-init`,
    /// `whole-dead`, `mixed`, `control-prepare`, `control-finalize`,
    /// `control-retire`, `forget-control`, `complete`, ...).
    pub(super) fn gc_postmark_phase_for_test(&self) -> Option<&'static str> {
        let cycle = self.paged_gc.as_ref()?;
        if cycle.cleanup_done {
            return None;
        }
        if !cycle.collector.complete()
            || !cycle.finalized
            || !cycle.cleanup.done
            || !cycle.resident_done
        {
            return Some("mark");
        }
        Some(match (&cycle.control, cycle.postmark) {
            (Some(control_capture::ControlCaptureCycle::Initializing(_)), _) => "control-init",
            (_, PagedPostmark::WholeDead) => "whole-dead",
            (_, PagedPostmark::InPlaceCompact) => "in-place-compact",
            (_, PagedPostmark::Mixed) => "mixed",
            (Some(control_capture::ControlCaptureCycle::Finalizing(_)), PagedPostmark::Control) => {
                "control-finalize"
            }
            (_, PagedPostmark::Control) => "control-prepare",
            (_, PagedPostmark::ControlRetire) => "control-retire",
            (_, PagedPostmark::ForgetControl) => "forget-control",
            (_, PagedPostmark::PgcHistory) => "pgc-history",
            (_, PagedPostmark::Complete) => "complete",
        })
    }

    /// The shared runtime holds a durable cycle pending.
    pub(super) fn durable_gc_pending_for_test(&self) -> bool {
        self.shared_region_runtime
            .as_ref()
            .is_some_and(|runtime| runtime.durable_gc_pending_for_test().unwrap_or(true))
    }

    pub(super) fn gc_postmark_complete_for_test(&self) -> bool {
        self.paged_gc
            .as_ref()
            .is_some_and(|cycle| cycle.postmark == PagedPostmark::Complete)
    }

    /// Drop the open cycle without any exit hook, as an error return does.
    pub(super) fn drop_gc_cycle_for_test(&mut self) -> bool {
        self.paged_gc.take().is_some()
    }

    pub(super) fn persistent_root_ids_for_test(&self) -> BTreeSet<ObjectId> {
        self.persistent_root_ids().unwrap()
    }

    pub(super) fn persistent_mark_sweep_collect_for_test(
        &mut self,
        objects: &mut ObjectTable,
    ) -> Result<PersistentMarkSweepReport> {
        self.persistent_mark_sweep_collect(objects)
    }

    pub(super) fn persistent_gc_maintenance_step_for_test(
        &mut self,
        object_table: &mut ObjectTable,
        budget: PersistentGcBudget,
    ) -> Result<PersistentGcStepReport> {
        self.persistent_gc_maintenance_step(object_table, budget)
    }

    pub(super) fn finish_persistent_gc_cycle_and_sweep_for_test(
        &mut self,
        objects: &mut ObjectTable,
    ) -> Result<Option<PersistentMarkSweepReport>> {
        self.finish_persistent_gc_cycle_and_sweep(objects)
    }

    pub(super) fn compact_persistent_object_chunks_for_test(
        &mut self,
        objects: &mut ObjectTable,
        recovery_report: &PersistentRecoveryGcReport,
    ) -> Result<PersistentObjectCompactionReport> {
        self.compact_persistent_object_chunks(objects, recovery_report)
    }

    pub(super) fn promote_transaction_object_graph_for_test(
        &mut self,
        object_table: &mut ObjectTable,
        source: ObjectId,
    ) -> Result<ObjectId> {
        self.promote_transaction_object_graph(object_table, source)
    }

    pub(super) fn promoted_object_for_test(&self, source: ObjectId) -> Option<ObjectId> {
        self.promoted_objects.get(&source).copied()
    }

    pub(super) fn promoted_gc_ref_for_test(&self, gc_ref: u32) -> Option<ObjectId> {
        self.promoted_gc_refs.get(&gc_ref).copied()
    }

    pub(super) fn staged_object_payload_for_test(
        &self,
        object_id: ObjectId,
    ) -> Option<&ObjectPayload> {
        self.staged_objects
            .get(&object_id)
            .map(StagedObjectRecord::payload)
    }

    pub(super) fn allocated_object_count_for_test(&self) -> usize {
        self.allocated_objects.len() + self.local_object_table.len()
    }

    pub(super) fn read_tmemory_range_for_test(
        &self,
        instance: Option<u32>,
        memory_index: u32,
        addr: u64,
        len: usize,
        committed: &[u8],
    ) -> Result<Vec<u8>> {
        self.merge_staged_tmemory_range(
            instance,
            memory_index,
            addr,
            len,
            0,
            committed,
            committed.len(),
        )
    }

    pub(super) fn stage_tmemory_write_for_test(
        &mut self,
        instance: u32,
        memory_index: u32,
        addr: u64,
        bytes: &[u8],
        tmemory: &TMemory,
    ) -> Result<()> {
        self.stage_tmemory_write_owned(
            Some(InstanceId::from_u32(instance)),
            memory_index,
            addr,
            bytes,
            tmemory,
        )
    }

    pub(super) fn commit_tmemory_for_test(&mut self, tmemory: &mut TMemory) -> Result<bool> {
        self.commit_tmemory_owned(Some(InstanceId::from_u32(0)), 0, tmemory)
    }

    pub(crate) fn commit_single_tmemory_for_benchmark(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
    ) -> Result<bool> {
        self.commit_single_tmemory_for_benchmark_inner(tmemory, || Ok(()))
    }

    #[cfg(test)]
    pub(crate) fn commit_single_tmemory_for_benchmark_with_validation_hook(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        after_validation: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        self.commit_single_tmemory_for_benchmark_inner(tmemory, after_validation)
    }

    fn commit_single_tmemory_for_benchmark_inner(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        after_validation: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        #[cfg(feature = "transaction-mvcc")]
        {
            let _ = after_validation;
            return self.commit_single_tmemory_for_benchmark_mvcc(tmemory);
        }

        #[cfg(not(feature = "transaction-mvcc"))]
        {
            let _certification = self.acquire_single_version_certification()?;
            let result = (|| {
                let granules = self
                    .active_read_granules()?
                    .into_iter()
                    .chain(self.active_write_granules()?)
                    .collect::<BTreeSet<_>>();
                let versions = {
                    let tmemory = tmemory
                        .lock()
                        .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
                    granules
                        .into_iter()
                        .map(|granule| {
                            let GranuleId::TMemory {
                                instance: None,
                                memory_index: 0,
                                granule_index,
                            } = granule
                            else {
                                bail!(
                                    "single-tmemory benchmark state contains a non-benchmark granule"
                                )
                            };
                            let granule_index = usize::try_from(granule_index)
                                .context("benchmark tmemory granule index does not fit usize")?;
                            Ok((granule, tmemory.granule_version(granule_index)?))
                        })
                        .collect::<Result<BTreeMap<_, _>>>()?
                };
                let current_version = |granule| {
                    versions
                        .get(&granule)
                        .copied()
                        .context("benchmark tmemory validation granule was not captured")
                };
                self.validate_active_reads_with(current_version)?;
                self.validate_active_writes_with(&mut |granule| {
                    versions
                        .get(&granule)
                        .copied()
                        .context("benchmark tmemory validation granule was not captured")
                })?;
                after_validation()?;
                self.begin_terminal_commit()?;
                let wrote = {
                    let mut tmemory = tmemory
                        .lock()
                        .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
                    self.commit_tmemory_owned(None, 0, &mut *tmemory)?
                };
                self.complete_commit()?;
                Ok(wrote)
            })();
            if result.is_err() && self.active_transaction().is_some() {
                let cleanup = self.abort();
                self.record_benchmark_cleanup_failure_for_test(&cleanup);
                return Self::combine_results(
                    result,
                    cleanup,
                    "failed to abort benchmark transaction after certified commit failure",
                );
            }
            result
        }
    }

    pub(crate) fn take_benchmark_cleanup_failure_for_test(&mut self) -> bool {
        mem::take(&mut self.benchmark_cleanup_failed)
    }

    fn record_benchmark_cleanup_failure_for_test(&mut self, result: &Result<()>) {
        self.benchmark_cleanup_failed |= result.is_err();
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn take_benchmark_committed_mvcc_versions_after_error(&mut self) -> u64 {
        mem::take(&mut self.benchmark_committed_mvcc_versions_after_error)
    }

    #[cfg(feature = "transaction-mvcc")]
    fn commit_single_tmemory_for_benchmark_mvcc(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
    ) -> Result<bool> {
        if self.benchmark_mvcc_terminal_commit.is_some() {
            return self.drive_benchmark_mvcc_terminal_commit(tmemory);
        }

        let (visibility, snapshot, transaction, reads, writes) =
            self.active_mvcc_commit_context()?;
        self.ensure_publication_allocator_initialized()?;
        let shared_runtime = self.shared_region_runtime_for_publication().cloned();
        let user_region_permit = shared_runtime
            .as_ref()
            .map(TransactionRegionRuntime::begin_user_transaction_region)
            .transpose()?;

        if writes.is_empty() {
            self.begin_terminal_commit()?;
            self.complete_commit()?;
            drop(user_region_permit);
            return Ok(false);
        }

        let write_versions = {
            let tmemory = tmemory
                .lock()
                .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
            writes
                .iter()
                .copied()
                .map(|granule| {
                    let GranuleId::TMemory {
                        instance: None,
                        memory_index: 0,
                        granule_index,
                    } = granule
                    else {
                        bail!("single-tmemory benchmark state contains a non-benchmark granule")
                    };
                    let granule_index = usize::try_from(granule_index)
                        .context("benchmark tmemory granule index does not fit usize")?;
                    Ok((granule, tmemory.granule_version(granule_index)?))
                })
                .collect::<Result<BTreeMap<_, _>>>()?
        };
        self.validate_active_writes_with(&mut |granule| {
            write_versions
                .get(&granule)
                .copied()
                .context("benchmark tmemory write-validation granule was not captured")
        })?;

        let certification = match self.acquire_active_mvcc_certification(
            &visibility,
            snapshot,
            transaction,
            &reads,
            &writes,
        ) {
            Ok(certification) => certification,
            Err(error) => {
                let cleanup = if self.active_transaction().is_some() {
                    self.abort()
                } else {
                    Ok(())
                };
                self.record_benchmark_cleanup_failure_for_test(&cleanup);
                return combine_operation_and_cleanup_results(
                    Err(error),
                    cleanup,
                    "failed to abort benchmark transaction after MVCC certification conflict",
                );
            }
        };
        let (commit, pending) = match visibility.begin_pending_commit() {
            Ok(pending) => pending,
            Err(error) => {
                let cleanup = if self.active_transaction().is_some() {
                    self.abort()
                } else {
                    Ok(())
                };
                self.record_benchmark_cleanup_failure_for_test(&cleanup);
                return combine_operation_and_cleanup_results(
                    Err(error),
                    cleanup,
                    "failed to abort benchmark transaction after pending-commit registration",
                );
            }
        };

        let publication_ids = self.durable_publication_ids();
        let (stream_id, txid) = match publication_ids {
            Ok(ids) => ids,
            Err(error) => {
                return self.finish_benchmark_mvcc_uninstalled_failure(
                    tmemory,
                    visibility,
                    commit,
                    pending,
                    certification,
                    user_region_permit,
                    PreparedDomainValues::default(),
                    0,
                    0,
                    error,
                );
            }
        };

        let preparation = (|| -> Result<PreparedDomainValues> {
            let staged = self.staged_tmemory_granules_owned(None, 0)?;
            let tmemory_guard = tmemory
                .lock()
                .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
            let mut physical_values = PreparedDomainValues::default();
            for (granule, granule_index, value) in staged {
                let addr = u64::try_from(granule_index)
                    .context("benchmark tmemory granule index does not fit u64")?
                    .checked_mul(u64::try_from(TMEMORY_GRANULE_SIZE).unwrap())
                    .context("benchmark tmemory granule address overflow")?;
                let predecessor =
                    collect_tmemory_access_snapshot(&tmemory_guard, addr, value.len())?.bytes;
                ensure!(
                    physical_values
                        .memories
                        .insert(granule, PreparedValue { predecessor, value })
                        .is_none(),
                    "benchmark tmemory granule was prepared more than once"
                );
            }
            drop(tmemory_guard);
            visibility.run_predecessor_collected_hook_for_test()?;
            let mut prepare = visibility.begin_prepare(commit.clone())?;
            prepare.append_prepared_values(physical_values)?;
            Ok(prepare.into_values())
        })();
        let prepared = match preparation {
            Ok(prepared) => prepared,
            Err(error) => {
                return self.finish_benchmark_mvcc_uninstalled_failure(
                    tmemory,
                    visibility,
                    commit,
                    pending,
                    certification,
                    user_region_permit,
                    PreparedDomainValues::default(),
                    stream_id,
                    txid,
                    error,
                );
            }
        };

        if let Err(error) = self.begin_terminal_commit() {
            return self.finish_benchmark_mvcc_uninstalled_failure(
                tmemory,
                visibility,
                commit,
                pending,
                certification,
                user_region_permit,
                prepared,
                stream_id,
                txid,
                error,
            );
        }

        self.benchmark_mvcc_terminal_commit = Some(BenchmarkMvccTerminalCommitState {
            visibility,
            commit,
            pending: Some(pending),
            certification: Some(certification),
            user_region_permit,
            wrote: !prepared.memories.is_empty(),
            prepared,
            installed: BTreeSet::new(),
            image_logged: BTreeSet::new(),
            homes_after_commit: false,
            images_retired: false,
            stream_id,
            txid,
            final_marker: None,
            lp_published: false,
            version_bumps_applied: false,
            decision: MvccTerminalDecision::Abortable,
            completion_error: None,
        });
        self.drive_benchmark_mvcc_terminal_commit(tmemory)
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn benchmark_mvcc_version_count_for_commit(&self) -> Result<u64> {
        let count = match &self.benchmark_mvcc_terminal_commit {
            Some(terminal) => terminal.prepared.memories.len(),
            None => self
                .staged_granules
                .keys()
                .filter(|granule| {
                    matches!(
                        granule,
                        GranuleId::TMemory {
                            instance: None,
                            memory_index: 0,
                            ..
                        }
                    )
                })
                .count(),
        };
        u64::try_from(count).context("benchmark MVCC created-version count does not fit u64")
    }

    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn has_benchmark_mvcc_terminal_for_test(&self) -> bool {
        self.benchmark_mvcc_terminal_commit.is_some()
    }

    /// The retained benchmark terminal commit's durable stream and txid.
    #[cfg(feature = "transaction-mvcc")]
    pub(crate) fn benchmark_mvcc_terminal_publication_for_test(&self) -> Option<(u32, u32)> {
        self.benchmark_mvcc_terminal_commit
            .as_ref()
            .map(|terminal| (terminal.stream_id, terminal.txid))
    }

    #[cfg(feature = "transaction-mvcc")]
    fn finish_benchmark_mvcc_uninstalled_failure(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        visibility: Arc<mvcc::MvccRuntime>,
        commit: Arc<mvcc::CommitRecord>,
        pending: mvcc::PendingCommitRegistration,
        certification: concurrency::MvccCertificationPermit,
        user_region_permit: Option<region_runtime::UserTransactionRegionPermit>,
        prepared: PreparedDomainValues,
        stream_id: u32,
        txid: u32,
        error: crate::Error,
    ) -> Result<bool> {
        let terminal = BenchmarkMvccTerminalCommitState {
            visibility,
            commit,
            pending: Some(pending),
            certification: Some(certification),
            user_region_permit,
            wrote: !prepared.memories.is_empty(),
            prepared,
            installed: BTreeSet::new(),
            image_logged: BTreeSet::new(),
            homes_after_commit: false,
            images_retired: false,
            stream_id,
            txid,
            final_marker: None,
            lp_published: false,
            version_bumps_applied: false,
            decision: MvccTerminalDecision::Abortable,
            completion_error: None,
        };
        self.finish_benchmark_mvcc_pre_decision_failure(tmemory, terminal, format!("{error:#}"))
    }

    #[cfg(feature = "transaction-mvcc")]
    fn drive_benchmark_mvcc_terminal_commit(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
    ) -> Result<bool> {
        self.ensure_publication_outcome_known()?;
        let mut terminal = self
            .benchmark_mvcc_terminal_commit
            .take()
            .context("benchmark MVCC terminal commit state is missing")?;
        if terminal.decision == MvccTerminalDecision::Rollback {
            let original = terminal
                .completion_error
                .clone()
                .unwrap_or_else(|| "benchmark MVCC rollback retry".to_string());
            return self.finish_benchmark_mvcc_pre_decision_failure(tmemory, terminal, original);
        }

        // The logging scheme orders the steps (`LoggingScheme::HOMES_AFTER_COMMIT`):
        // Zero and Undo log before-images, write the homes, then publish the
        // commit point; Redo logs after-images, publishes the commit point,
        // then installs the homes and retires the images
        // (`force_complete_benchmark_mvcc_commit`). A failure before the
        // commit point rolls back; after it, completion is only ever retried
        // forward, resuming from `installed`.
        let attempt = (|| -> Result<()> {
            if terminal.decision == MvccTerminalDecision::Abortable {
                terminal
                    .visibility
                    .inject_commit_fault_for_test(MvccCommitFaultPoint::AfterPreparation)?;
                self.write_benchmark_mvcc_before_commit(tmemory, &mut terminal)?;
                if let Some(marker) = terminal.final_marker {
                    self.publish_commit_lp(terminal.stream_id, terminal.txid, marker)?;
                    terminal.lp_published = true;
                    terminal.decision = MvccTerminalDecision::ForceCommit;
                    terminal
                        .visibility
                        .inject_commit_fault_for_test(MvccCommitFaultPoint::AfterDurableLp)?;
                }
            }
            self.force_complete_benchmark_mvcc_commit(tmemory, &mut terminal)
        })();

        match attempt {
            Ok(()) => Ok(terminal.wrote),
            Err(error) if terminal.decision == MvccTerminalDecision::Abortable => self
                .finish_benchmark_mvcc_pre_decision_failure(
                    tmemory,
                    terminal,
                    format!("{error:#}"),
                ),
            Err(error) => {
                let original = format!("{error:#}");
                terminal.completion_error = Some(original.clone());
                let outcome = if terminal.lp_published {
                    "committed durably"
                } else {
                    "committed irrevocably"
                };
                if self.active_transaction().is_none() {
                    self.record_benchmark_committed_mvcc_versions_after_error(&terminal)?;
                    return Err(crate::format_err!(
                        "benchmark transaction {outcome} but completion/cleanup failed: {original}"
                    ));
                }
                match self.force_complete_benchmark_mvcc_commit(tmemory, &mut terminal) {
                    Ok(()) => {
                        self.record_benchmark_committed_mvcc_versions_after_error(&terminal)?;
                        Err(crate::format_err!(
                            "benchmark transaction {outcome} but completion/cleanup failed: {original}"
                        ))
                    }
                    Err(completion_error) => {
                        if self.active_transaction().is_some() {
                            self.benchmark_mvcc_terminal_commit = Some(terminal);
                        } else {
                            self.record_benchmark_committed_mvcc_versions_after_error(&terminal)?;
                        }
                        Err(crate::format_err!(
                            "benchmark transaction {outcome} but completion/cleanup failed: {original}; force-completion also failed: {completion_error:#}"
                        ))
                    }
                }
            }
        }
    }

    #[cfg(feature = "transaction-mvcc")]
    fn record_benchmark_committed_mvcc_versions_after_error(
        &mut self,
        terminal: &BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        ensure!(
            terminal.pending.is_none(),
            "benchmark committed-error MVCC versions are not published"
        );
        let created = u64::try_from(terminal.prepared.memories.len())
            .context("benchmark MVCC created-version count does not fit u64")?;
        self.benchmark_committed_mvcc_versions_after_error = self
            .benchmark_committed_mvcc_versions_after_error
            .checked_add(created)
            .context("benchmark committed-error MVCC created-version overflow")?;
        Ok(())
    }

    /// Run `step` under the shared file-backed TMemory commit read lock, when
    /// the Store has one: the benchmark's home writes and image logging stay
    /// excluded from a writer of the shared file, as a Store's commit is.
    #[cfg(feature = "transaction-mvcc")]
    fn with_benchmark_tmemory_commit_read_lock(
        &mut self,
        step: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let region = self.shared_region_runtime_for_publication().cloned();
        match region {
            Some(region) => region.with_shared_file_backed_tmemory_commit_read_lock(|| step(self)),
            None => step(self),
        }
    }

    /// Before the commit point: log every prepared granule's image, the
    /// scheme's (`LoggingScheme::prepare_tmemory_image`, `publish_tmemory_image`:
    /// an undo before-image for Zero and Undo, a redo after-image for Redo),
    /// then, unless the homes follow the commit point, write the homes. Every
    /// image is durable before any home is written. A volatile memory has no
    /// log and writes its homes here under every scheme. Resumable: progress
    /// is kept per granule.
    #[cfg(feature = "transaction-mvcc")]
    fn write_benchmark_mvcc_before_commit(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        self.with_benchmark_tmemory_commit_read_lock(|state| {
            state.write_benchmark_mvcc_before_commit_inner(tmemory, terminal)
        })
    }

    #[cfg(feature = "transaction-mvcc")]
    fn write_benchmark_mvcc_before_commit_inner(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        type Scheme = super::SelectedLoggingScheme;
        let values = benchmark_mvcc_values(terminal)?;
        let mut tmemory = tmemory
            .lock()
            .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
        let logged = tmemory.backend() != TMemoryBackend::VMemory;
        terminal.homes_after_commit =
            logged && <Scheme as super::LoggingScheme>::HOMES_AFTER_COMMIT;

        if logged {
            for (granule, granule_index, value) in &values {
                if terminal.image_logged.contains(granule) {
                    continue;
                }
                let image = <Scheme as super::LoggingScheme>::prepare_tmemory_image(
                    &tmemory,
                    None,
                    0,
                    *granule_index,
                    value,
                )?;
                terminal.final_marker = Some(<Scheme as super::LoggingScheme>::publish_tmemory_image(
                    self,
                    terminal.stream_id,
                    terminal.txid,
                    &image,
                )?);
                terminal.image_logged.insert(*granule);
            }
        }

        for (granule, granule_index, value) in values {
            if terminal.installed.contains(&granule) {
                continue;
            }
            // Redo leaves the home untouched until the commit point: the
            // granule's step before it is its logged after-image.
            if !terminal.homes_after_commit {
                tmemory.commit_staged_tmemory_granule(granule_index, &value)?;
                terminal.installed.insert(granule);
            }
            terminal
                .visibility
                .inject_commit_fault_for_test(MvccCommitFaultPoint::AfterMemoryInstall)?;
        }
        if !terminal.homes_after_commit {
            terminal.visibility.run_inside_install_hook_for_test()?;
        }
        Ok(())
    }

    /// After the commit point, when the homes follow it (Redo): install every
    /// granule not yet installed, then hand the commit's after-image chunks
    /// to retirement, once. Until then recovery replays the images. A retry
    /// resumes from `installed`; nothing here is ever rolled back.
    #[cfg(feature = "transaction-mvcc")]
    fn install_benchmark_mvcc_homes_after_commit(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        if !terminal.homes_after_commit || terminal.images_retired {
            return Ok(());
        }
        ensure!(
            terminal.lp_published,
            "benchmark MVCC homes are installed after the commit point only"
        );
        self.with_benchmark_tmemory_commit_read_lock(|state| {
            let values = benchmark_mvcc_values(terminal)?;
            let mut tmemory = tmemory
                .lock()
                .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
            for (granule, granule_index, value) in values {
                if terminal.installed.contains(&granule) {
                    continue;
                }
                tmemory.commit_staged_tmemory_granule(granule_index, &value)?;
                terminal.installed.insert(granule);
                terminal.visibility.inject_commit_fault_for_test(
                    MvccCommitFaultPoint::AfterCommittedMemoryInstall,
                )?;
            }
            terminal.visibility.run_inside_install_hook_for_test()?;
            drop(tmemory);
            state.finish_tmemory_redo_install(terminal.stream_id);
            terminal.images_retired = true;
            Ok(())
        })
    }

    #[cfg(feature = "transaction-mvcc")]
    fn force_complete_benchmark_mvcc_commit(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        // Homes after the commit point: installed before the record is
        // stamped, so a reader of the stamped record sees them current.
        self.install_benchmark_mvcc_homes_after_commit(tmemory, terminal)?;
        if let Some(pending) = terminal.pending.as_mut() {
            terminal
                .visibility
                .inject_commit_fault_for_test(MvccCommitFaultPoint::BeforeRecordPublication)?;
            let _timestamp = pending.publish()?;
            terminal.pending = None;
            terminal.decision = MvccTerminalDecision::ForceCommit;
        }
        terminal
            .visibility
            .inject_commit_fault_for_test(MvccCommitFaultPoint::AfterRecordTransition)?;
        if !terminal.version_bumps_applied {
            self.prepare_mvcc_version_commit_completion()?;
            terminal.version_bumps_applied = true;
        }
        self.remove_staged_tmemory_granules_owned(None, 0)?;
        terminal
            .visibility
            .inject_commit_fault_for_test(MvccCommitFaultPoint::DuringCleanup)?;
        self.finish_mvcc_commit_cleanup()?;
        terminal.certification.take();
        terminal.user_region_permit.take();
        Ok(())
    }

    #[cfg(feature = "transaction-mvcc")]
    fn finish_benchmark_mvcc_pre_decision_failure(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        mut terminal: BenchmarkMvccTerminalCommitState,
        original: String,
    ) -> Result<bool> {
        if self.publication_requires_recovery() {
            terminal.completion_error = Some(original.clone());
            self.benchmark_mvcc_terminal_commit = Some(terminal);
            bail!(
                "{original}; durable publication outcome requires recovery, rollback not attempted"
            );
        }
        terminal.decision = MvccTerminalDecision::Rollback;
        terminal.completion_error = Some(original.clone());
        let abort_record = match terminal.pending.as_mut() {
            Some(pending) => pending.abort(),
            None => Ok(()),
        };
        if abort_record.is_ok() {
            terminal.pending = None;
        }
        let rollback = self.rollback_benchmark_mvcc_current_values(tmemory, &mut terminal);
        let remove_versions = if abort_record.is_ok() && rollback.is_ok() {
            terminal
                .visibility
                .remove_aborted_commit_versions(&terminal.commit)
        } else {
            Ok(())
        };
        let retry_required = abort_record.is_err() || rollback.is_err() || remove_versions.is_err();
        let abort = if retry_required {
            Ok(())
        } else if self.active_transaction().is_some() {
            self.abort()
        } else {
            Ok(())
        };

        let cleanup = combine_operation_and_cleanup_results(
            abort_record,
            rollback,
            "failed to restore benchmark MVCC current values",
        );
        let cleanup = combine_operation_and_cleanup_results(
            cleanup,
            remove_versions,
            "failed to remove aborted benchmark MVCC versions",
        );
        let cleanup = combine_operation_and_cleanup_results(
            cleanup,
            abort,
            "failed to abort benchmark MVCC transaction",
        );
        match cleanup {
            Ok(()) => Err(crate::format_err!("{original}")),
            Err(cleanup_error) => {
                self.benchmark_cleanup_failed = true;
                if retry_required && self.active_transaction().is_some() {
                    self.benchmark_mvcc_terminal_commit = Some(terminal);
                    Err(crate::format_err!(
                        "{original}; benchmark MVCC rollback requires an explicit retry: {cleanup_error:#}"
                    ))
                } else {
                    Err(crate::format_err!(
                        "{original}; benchmark MVCC rollback/cleanup also failed: {cleanup_error:#}"
                    ))
                }
            }
        }
    }

    #[cfg(feature = "transaction-mvcc")]
    fn rollback_benchmark_mvcc_current_values(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        let region = self.shared_region_runtime_for_publication().cloned();
        if let Some(region) = region {
            return region.with_shared_file_backed_tmemory_commit_read_lock(|| {
                self.rollback_benchmark_mvcc_current_values_inner(tmemory, terminal)
            });
        }
        self.rollback_benchmark_mvcc_current_values_inner(tmemory, terminal)
    }

    /// Before the commit point only: restore every home written so far from
    /// its predecessor, newest first. When the homes follow the commit point
    /// (Redo) none was written, so there is nothing to restore.
    #[cfg(feature = "transaction-mvcc")]
    fn rollback_benchmark_mvcc_current_values_inner(
        &mut self,
        tmemory: &std::sync::Mutex<TMemory>,
        terminal: &mut BenchmarkMvccTerminalCommitState,
    ) -> Result<()> {
        let installed = terminal.installed.iter().rev().copied().collect::<Vec<_>>();
        let mut tmemory = tmemory
            .lock()
            .map_err(|_| crate::format_err!("benchmark tmemory lock poisoned"))?;
        if !installed.is_empty() {
            terminal.visibility.run_benchmark_rollback_hook_for_test()?;
        }
        for granule in installed {
            let predecessor = terminal
                .prepared
                .memories
                .get(&granule)
                .context("installed benchmark MVCC granule has no predecessor")?
                .predecessor
                .clone();
            let GranuleId::TMemory { granule_index, .. } = granule else {
                bail!("benchmark MVCC rollback received a non-memory granule")
            };
            tmemory.commit_staged_tmemory_granule(granule_index, &predecessor)?;
            terminal.installed.remove(&granule);
            terminal
                .visibility
                .inject_commit_fault_for_test(MvccCommitFaultPoint::DuringRollback)?;
        }
        Ok(())
    }

    pub(super) fn begin_terminal_commit_with_cleanup_for_test(
        &mut self,
        object_table: &mut ObjectTable,
    ) -> Result<()> {
        self.begin_terminal_commit_with_object_cleanup(object_table)
    }
}

/// The benchmark commit's prepared linear-memory values, in granule order,
/// with each granule's index in the benchmark's one memory.
#[cfg(all(test, feature = "transaction-mvcc"))]
fn benchmark_mvcc_values(
    terminal: &BenchmarkMvccTerminalCommitState,
) -> Result<Vec<(GranuleId, u64, Vec<u8>)>> {
    terminal
        .prepared
        .memories
        .iter()
        .map(|(&granule, value)| {
            let GranuleId::TMemory {
                instance: None,
                memory_index: 0,
                granule_index,
            } = granule
            else {
                bail!("benchmark MVCC installer received a non-benchmark granule")
            };
            Ok((granule, granule_index, value.value.clone()))
        })
        .collect()
}

#[cfg(test)]
mod recovery_snapshot_tests {
    use super::*;
    use durable_gc::page_store::GcPageStore;

    struct RecordedPages<'a> {
        inner: persist::TxGcPageStore<'a>,
        leaves: Vec<GcPageRef>,
    }
    impl GcPageStore for RecordedPages<'_> {
        fn read_page(&mut self, r: GcPageRef) -> Result<Vec<u8>> {
            self.inner.read_page(r)
        }
        fn append_page(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
            let reference = self.inner.append_page(bytes)?;
            if bytes.starts_with(b"GPL1") {
                self.leaves.push(reference);
            }
            Ok(reference)
        }
        fn publish(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
            self.inner.publish(bytes)
        }
    }

    // These roots model the durable, host-handle, and volatile-bridge portions
    // of one captured cut. They occupy different mark leaves. There are NO
    // object-body publications: metadata-only recovery must not require them
    // when the old completed host/bridge roots are no longer current roots.
    const CAPTURED: [u64; 3] = [1, 257, 513];
    struct SnapshotGraph;
    impl durable_gc::GcGraph for SnapshotGraph {
        type Error = crate::Error;
        fn root_at(
            &mut self,
            _: durable_gc::GcView,
            cursor: u64,
            _: durable_gc::ReadBudget,
        ) -> Result<durable_gc::ScanRead> {
            Ok(match CAPTURED.get(cursor as usize) {
                Some(&id) => durable_gc::ScanRead::Item {
                    target: Some(id),
                    next_cursor: cursor + 1,
                    bytes: 8,
                    work: 1,
                },
                None => durable_gc::ScanRead::End { bytes: 0, work: 1 },
            })
        }
        fn edge_at(
            &mut self,
            _: durable_gc::GcView,
            _: u64,
            _: u64,
            _: durable_gc::ReadBudget,
        ) -> Result<durable_gc::ScanRead> {
            Ok(durable_gc::ScanRead::End { bytes: 0, work: 1 })
        }
    }

    fn published_snapshot(
        complete: bool,
    ) -> Result<(tempfile::TempDir, TransactionState, GcPageRef, GcPageRef)> {
        let directory = tempfile::tempdir()?;
        let mut log = TxDurableLog::create_file_backed(&directory.path().join("gc"), 64)?;
        let reader = log.gc_page_reader()?;
        let mut view_bytes = Vec::new();
        log.with_recovered_region_snapshot(&mut |recovered, _| {
            view_bytes = RetainedObjectCut::capture(recovered, &reader)?.encode()?;
            Ok(())
        })?;
        let mut pages = RecordedPages {
            inner: persist::TxGcPageStore::new(&mut log, persist::PAGED_GC_STREAM, 7, 0, 1)?,
            leaves: Vec::new(),
        };
        let mut roots = GcRootBuilder::new(ContextTag::Roots);
        for id in CAPTURED {
            roots.push(&mut pages, id)?;
        }
        let roots_ref = roots.finish(&mut pages)?;
        let mut frontier = GcRootBuilder::new(ContextTag::Frontier);
        frontier.write(
            &mut pages,
            &gc_manifest_encode(&[], &BTreeMap::new(), 1000, 0)?,
        )?;
        let frontier_ref = frontier.finish(&mut pages)?;
        let mut view = GcRootBuilder::new(ContextTag::View);
        for bytes in view_bytes.chunks(4096) {
            view.write(&mut pages, bytes)?;
        }
        let view_ref = view.finish(&mut pages)?;
        let mut collector = PagedDurableGc::begin(
            7,
            durable_gc::GcView {
                generation: 1,
                publication_cut: 7,
                birth_frontier: 1000,
            },
            0,
            &paged_runtime_context(roots_ref, CAPTURED.len() as u64, frontier_ref, view_ref),
            PagedGcConfig::default(),
        )?;
        collector.slice(
            &mut SnapshotGraph,
            &mut pages,
            durable_gc::SliceBudget {
                // Four reads pass every captured root and end the root stream.
                edges: if complete { 100 } else { 4 },
                bytes: 1024,
                work: 100,
            },
        )?;
        assert_eq!(collector.report().root_cursor, CAPTURED.len() as u64);
        let reference = loop {
            let report = collector.flush_step(&mut pages, 64 * 1024)?;
            if let Some(reference) = report.published {
                break reference;
            }
        };
        assert_eq!(collector.complete(), complete);
        let leaf = *pages.leaves.last().context("snapshot has no mark leaves")?;
        drop(pages);
        let mut state = TransactionState::default();
        state.durable_log = log;
        Ok((directory, state, reference, leaf))
    }

    #[test]
    fn unfinished_snapshot_keeps_host_and_bridge_roots_before_resume_cursor() -> Result<()> {
        let (_directory, mut state, manifest, _) = published_snapshot(false)?;
        assert!(state.recover_paged_gc(manifest, &BTreeMap::new(), 0)?);
        assert_eq!(
            state
                .paged_gc
                .as_ref()
                .unwrap()
                .collector
                .report()
                .root_cursor,
            3
        );
        assert_eq!(state.durable_gc_recovery_required_roots()?, CAPTURED);
        assert!(!state.durable_gc_needs_root_handles(TransactionPersistentGcConfig::default()));
        Ok(())
    }

    #[test]
    fn unfinished_snapshot_rejects_changed_anonymous_frontier() -> Result<()> {
        let (_directory, mut state, manifest, _) = published_snapshot(false)?;
        let error = state
            .recover_paged_gc(manifest, &BTreeMap::new(), 1)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("application changed during unfinished")
        );
        assert!(state.paged_gc.is_none());
        Ok(())
    }

    #[test]
    fn completed_snapshot_checks_metadata_without_requiring_old_host_bodies() -> Result<()> {
        let (_directory, mut state, manifest, _) = published_snapshot(true)?;
        assert!(state.recover_paged_gc(manifest, &BTreeMap::new(), 0)?);
        assert!(state.durable_gc_recovery_required_roots()?.is_empty());
        let cycle = state.paged_gc.as_ref().unwrap();
        assert!(cycle.cleanup_done);
        assert!(cycle.anchor.is_none());
        assert!(cycle.control.is_none());
        assert!(state.durable_gc_needs_root_handles(TransactionPersistentGcConfig::default()));
        Ok(())
    }

    #[test]
    fn completed_uncertain_maintenance_keeps_host_and_bridge_roots_until_reconciled() -> Result<()>
    {
        let (_directory, mut state, manifest, _) = published_snapshot(true)?;
        state.gc_maintenance_replay = true;
        state.recover_paged_gc(manifest, &BTreeMap::new(), 0)?;
        assert_eq!(state.durable_gc_recovery_required_roots()?, CAPTURED);
        // Only successful reconciliation clears this hold. Ordinary completed
        // recovery then goes back to tracing current durable roots alone.
        state.gc_maintenance_replay = false;
        assert!(state.durable_gc_recovery_required_roots()?.is_empty());
        Ok(())
    }

    #[test]
    fn corrupt_deep_completed_snapshot_is_rejected_before_fresh_body_trace() -> Result<()> {
        use crate::runtime::vm::block_region::{BLOCK_SIZE, FileBackedMemoryBlockRegion};
        let (directory, mut state, manifest, leaf) = published_snapshot(true)?;
        let mut region = FileBackedMemoryBlockRegion::open_for_test(&directory.path().join("gc"))?;
        // Corrupt a referenced mark leaf, not the manifest/root index. The
        // recovery root check alone succeeds; the full metadata scrub must fail.
        let offset = leaf.block as usize * BLOCK_SIZE + leaf.offset as usize + 40;
        region.write(offset, &[0xff])?;
        region.flush(offset, 1)?;
        region.fence()?;
        assert!(
            state
                .recover_paged_gc(manifest, &BTreeMap::new(), 0)
                .is_err()
        );
        assert!(state.paged_gc.is_none());
        Ok(())
    }
}

#[cfg(test)]
#[path = "state/projection_tests.rs"]
mod projection_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "state/publication_tests.rs"]
mod publication_tests;

/// Unit-test-only per-phase commit timing, accumulated per thread. Active
/// only while the wait timers are (`wait_timer::enable`), so test-build
/// commits do not read the clock otherwise.
pub(crate) mod commit_phase_timer {
    #[cfg(test)]
    std::thread_local! {
        static TOTALS: core::cell::RefCell<std::collections::BTreeMap<&'static str, (u64, u64)>> =
            Default::default();
    }
    pub(crate) fn start() -> Option<std::time::Instant> {
        crate::runtime::vm::block_region::wait_timer::start()
    }
    pub(crate) fn stop(_phase: &'static str, _started: Option<std::time::Instant>) {
        #[cfg(test)]
        if let Some(started) = _started {
            let nanos = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            TOTALS.with(|totals| {
                let mut totals = totals.borrow_mut();
                let entry = totals.entry(_phase).or_default();
                entry.0 += 1;
                entry.1 += nanos;
            });
        }
    }
    /// (phase, calls, total nanoseconds), then reset.
    #[cfg(test)]
    pub(crate) fn take() -> alloc::vec::Vec<(&'static str, u64, u64)> {
        TOTALS.with(|totals| {
            core::mem::take(&mut *totals.borrow_mut())
                .into_iter()
                .map(|(phase, (calls, nanos))| (phase, calls, nanos))
                .collect()
        })
    }
}
