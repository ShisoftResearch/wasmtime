//! Persistent collector selection and capability contract.

use super::state::{
    RuntimePagedGc, TraceStep, TransactionPersistentGcConfig, TransactionPersistentGcReport,
    TransactionState,
};
use super::{
    Addressing, GcRecordFormat, SelectedAddressing, SelectedGcFormat, TransactionAddressingMode,
};
use crate::prelude::*;

/// Map a stored [`TransactionPersistentCollector`] to its [`PersistentCollector`]
/// type and evaluate `$body` with that type bound to `$C`: one `match`, then
/// static dispatch. Usable in `const fn`.
macro_rules! dispatch_collector {
    ($kind:expr, $C:ident => $body:expr) => {
        match $kind {
            $crate::runtime::transaction::TransactionPersistentCollector::Reference => {
                #[allow(unused_imports)]
                use $crate::runtime::transaction::collector::PersistentCollector as _;
                type $C = $crate::runtime::transaction::collector::Reference;
                $body
            }
            $crate::runtime::transaction::TransactionPersistentCollector::RetainedGraph => {
                #[allow(unused_imports)]
                use $crate::runtime::transaction::collector::PersistentCollector as _;
                type $C = $crate::runtime::transaction::collector::RetainedGraph;
                $body
            }
            $crate::runtime::transaction::TransactionPersistentCollector::ParallelSnapshot => {
                #[allow(unused_imports)]
                use $crate::runtime::transaction::collector::PersistentCollector as _;
                type $C = $crate::runtime::transaction::collector::ParallelSnapshot;
                $body
            }
        }
    };
}
pub(crate) use dispatch_collector;

/// Persistent collector selected when creating or opening checked storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransactionPersistentCollector {
    /// Synchronous single-threaded full tracing with an in-memory worklist.
    /// Uses the common durable publication and reclamation coordinator.
    Reference,
    /// Durable retained-graph tracing, checkpointing and authorized reclamation.
    /// Interleaved marking retains the captured graph with either addressing policy.
    RetainedGraph,
    /// Concurrent parallel tracing of an immutable snapshot. Reuses the
    /// retained graph capture, durable liveness publication and reclamation.
    ParallelSnapshot,
}

/// How a persistent GC cycle reclaims storage once marking is complete.
///
/// A runtime option of [`TransactionPersistentGcConfig`](crate::TransactionPersistentGcConfig),
/// fixed for a cycle when the cycle starts (like `interleave_transactions`,
/// it is part of the cycle's durable context; a later call that passes
/// another value continues the cycle with the value it started with).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum TransactionGcReclamation {
    /// Today's reclamation: retire whole dead chunks, then move the survivors
    /// of mixed chunks out (in-place compaction under Undo/Redo; the mixed
    /// cleaner and the control capture under Zero) and retire those chunks.
    #[default]
    Compacting,
    /// Never move an object. The cycle retires whole dead chunks only; a
    /// chunk that holds a live object stays, with its dead records, until a
    /// later compacting cycle. The trade-off is fragmentation, which the GC
    /// report counts (`unreclaimed_mixed_*`). Admitted by the compatibility
    /// matrix (rule 5) only where no step that a cycle cannot skip moves
    /// survivors.
    NonMoving,
}

impl TransactionGcReclamation {
    /// The cycle may move survivors to reclaim mixed chunks.
    pub const fn moves_survivors(self) -> bool {
        matches!(self, Self::Compacting)
    }

    /// The code of this mode in a durable paged-GC runtime context. Contexts
    /// written before the option existed hold 0 there (Compacting).
    pub(crate) const fn context_code(self) -> u8 {
        match self {
            Self::Compacting => 0,
            Self::NonMoving => 1,
        }
    }

    /// The mode a durable context code names, if any.
    pub(crate) const fn from_context_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Compacting),
            1 => Some(Self::NonMoving),
            _ => None,
        }
    }
}

impl Default for TransactionPersistentCollector {
    fn default() -> Self {
        // The compatibility matrix may name the build's default (in-place
        // homes: the reference collector); otherwise the collector features
        // choose.
        let build = super::TransactionBuildComponents::compiled();
        if let Some(default) = super::compatibility::default_collector(build) {
            default
        } else if cfg!(feature = "transaction-gc-retained") {
            Self::RetainedGraph
        } else if cfg!(feature = "transaction-gc-parallel") {
            Self::ParallelSnapshot
        } else if cfg!(feature = "transaction-gc-reference") {
            Self::Reference
        } else {
            Self::RetainedGraph
        }
    }
}

impl TransactionPersistentCollector {
    /// Every collector, in declaration order (the order carries no meaning:
    /// the stored codes are `CONTEXT_MARKER` and `RECOVERY_FORMAT`).
    pub(crate) const ALL: [Self; 3] = [Self::Reference, Self::RetainedGraph, Self::ParallelSnapshot];

    /// Whether the collector is available in this build and addressing profile.
    pub const fn is_available(self) -> bool {
        dispatch_collector!(self, C => C::AVAILABLE)
    }

    pub(crate) fn validate(self) -> Result<()> {
        ensure!(
            self.is_available(),
            "persistent collector {self:?} is unavailable in this build"
        );
        Ok(())
    }

    // Checked storage binds this tag for its lifetime. Completed GC can leave
    // reclamation authority in the log, so the tag is also required when idle.
    pub(crate) const fn recovery_format(self) -> u8 {
        dispatch_collector!(self, C => C::RECOVERY_FORMAT)
    }

    /// The collector's own contract for one GC call. A GC entry point checks
    /// `compatibility::validate_gc`, which adds the cross-component
    /// rule for interleaving.
    pub(crate) fn validate_gc(
        self,
        config: super::state::TransactionPersistentGcConfig,
    ) -> Result<()> {
        dispatch_collector!(self, C => C::validate_gc(config))
    }

    /// Whether collection can yield an unfinished cycle between host calls.
    /// Reference collection instead completes synchronously or returns an error.
    pub const fn supports_incremental_collection(self) -> bool {
        dispatch_collector!(self, C => C::INCREMENTAL)
    }

    /// Whether this collector can admit application calls between marking
    /// increments in this build. This capability is independent of application
    /// MVCC. Storage must still provide protected, reconstructible E records,
    /// accepted publication history and the runtime's admission guarantees.
    pub const fn supports_interleaved_marking(self) -> bool {
        dispatch_collector!(self, C => C::INTERLEAVED_MARKING)
    }

    /// Whether the selected build includes moving persistent compaction.
    /// Offset movement is a separately selected exclusive strategy.
    /// A capability, not what a cycle does: a
    /// [`TransactionGcReclamation::NonMoving`] cycle never moves an object,
    /// even when this is true (its report shows `copied_objects == 0`).
    pub const fn supports_moving_objects(self) -> bool {
        dispatch_collector!(self, C => C::MOVING)
    }

    /// [`PersistentCollector::OFFSET_RELOCATION`] of this collector: a cycle
    /// over offsets whose addressing relocates (`GcRecordFormat::GC_MOVING_EPOCH`)
    /// ends with the exclusive moving epoch.
    pub(crate) const fn supports_offset_relocation(self) -> bool {
        dispatch_collector!(self, C => C::OFFSET_RELOCATION)
    }

    /// [`PersistentCollector::MOVING_EPOCH`] of this collector in this build.
    pub(crate) const fn runs_moving_epoch(self) -> bool {
        dispatch_collector!(self, C => C::MOVING_EPOCH)
    }

    /// The collector byte of a durable paged-GC runtime context.
    pub(crate) const fn context_marker(self) -> u8 {
        dispatch_collector!(self, C => C::CONTEXT_MARKER)
    }

    /// The collector a durable context marker names, if any.
    pub(crate) fn from_context_marker(marker: u8) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|collector| collector.context_marker() == marker)
    }
}

/// The selected addressing's identity and its GC record format's moving
/// epoch and survivor copying: the only addressing facts a collector reads.
/// (Offsets relocate objects exactly when their format has the epoch; the
/// object table's format has none, and its relocation does not change a
/// manifest code.)
const SELECTED_KIND: TransactionAddressingMode = <SelectedAddressing as Addressing>::KIND;
const SELECTED_GC_MOVING_EPOCH: bool = <SelectedGcFormat as GcRecordFormat>::GC_MOVING_EPOCH;
const SELECTED_GC_COPIES_SURVIVORS: bool =
    <SelectedGcFormat as GcRecordFormat>::GC_COPIES_SURVIVORS;

const fn is_object_table(kind: TransactionAddressingMode) -> bool {
    matches!(kind, TransactionAddressingMode::ObjectTable)
}

/// Manifest recovery-format code of a collector under an addressing, the one
/// table (codes 1-8 are durable and never change):
///
/// | collector | object table | offsets | offsets + moving epoch |
/// |---|---|---|---|
/// | retained graph | 1 | 2 | 3 |
/// | parallel snapshot | 4 | 5 | 8 |
/// | reference | 6 | 7 | 7 |
///
/// `moving_epoch` is the GC record format's `GC_MOVING_EPOCH` (offsets
/// relocate exactly then); it is ignored for the object table. A collector
/// that runs the offset moving epoch has its own code under moving offsets,
/// so a store that may hold moving controls never opens in a non-moving
/// offset build (codes 3 and 8). Reference never runs the epoch and keeps 7.
pub(crate) const fn manifest_code(
    collector: TransactionPersistentCollector,
    kind: TransactionAddressingMode,
    moving_epoch: bool,
) -> u8 {
    let offsets = !is_object_table(kind);
    match collector {
        TransactionPersistentCollector::RetainedGraph => {
            if offsets && moving_epoch {
                3
            } else if offsets {
                2
            } else {
                1
            }
        }
        TransactionPersistentCollector::ParallelSnapshot => {
            if offsets && moving_epoch {
                8
            } else if offsets {
                5
            } else {
                4
            }
        }
        TransactionPersistentCollector::Reference => {
            if offsets {
                7
            } else {
                6
            }
        }
    }
}

/// Static contract of one persistent collector.
///
/// The public [`TransactionPersistentCollector`] enum stays the stored and
/// configured identity: a build compiles in a set of collectors and each store
/// binds one at creation (manifest recovery format). [`dispatch_collector!`]
/// maps that enum to one of the unit types below, so every use is statically
/// dispatched. Its two members are the marking step (`advance_trace`) and
/// the release of marker state before offset relocation
/// (`quiesce_for_relocation`); the algorithms live in `state/reference.rs`,
/// `state/retained_graph.rs` and `state/parallel_snapshot.rs`, on the cycle
/// machinery (`state::RuntimePagedGc`, `state::TraceStep`). Everything else
/// a cycle does (admission, capture, the paged durable mark store, post-mark
/// reclamation, recovery) is shared code that reads these constants.
///
/// Implementors: the unit types [`Reference`], [`RetainedGraph`] and
/// [`ParallelSnapshot`]. There is no `Selected*` alias: the collector is a
/// runtime choice bound by the store, and every caller goes through
/// `dispatch_collector!` on the stored kind (the `TransactionPersistentCollector`
/// methods above, the paged cycle loop (`advance_trace`), recovery,
/// `quiesce_trace_for_relocation` (`quiesce_for_relocation`) and the Store's
/// GC entry points). Invariants: the structural facts (`SYNCHRONOUS`,
/// `OFFSET_RELOCATION`, `RECOVERS_RETAINED_CURSOR`) do not depend on
/// features; the durable codes (`CONTEXT_MARKER`, `RECOVERY_FORMAT`) are
/// unique per collector and never change; marks reach durable storage only
/// through the cycle's paged mark store (`cycle.collector`), so a crash at
/// any step leaves a trace that recovery resumes or repeats. Manual M03
/// 3.2.6 and 3.4.4.
///
/// # Implementing
///
/// Provide a unit type and a `TransactionPersistentCollector` variant (the
/// `KIND`), an arm in `dispatch_collector!` and an entry in `ALL`. Set
/// `AVAILABLE` from the collector's Cargo feature, and the structural facts
/// `SYNCHRONOUS`, `OFFSET_RELOCATION` and `RECOVERS_RETAINED_CURSOR`, which
/// must hold whether or not the collector is compiled in. `CONTEXT_MARKER` and
/// every `RECOVERY_FORMAT` code (one per addressing profile, from
/// `manifest_code`) are durable: pick values no other collector has used,
/// never reuse one, and extend the literal tables in this file's tests.
/// `INCREMENTAL`, `INTERLEAVED_MARKING`, `MOVING_EPOCH` and `MOVING` are
/// derived. Override `advance_trace` under the collector's feature, calling
/// its algorithm in its own `state/<name>.rs` module declared under that
/// feature; without the feature the provided default reports the collector
/// unavailable. Publish marks only through the cycle's paged durable mark
/// store (`cycle.collector`: retained slices, or `import_completed_mark` of a
/// completed trace), so recovery can resume or repeat the trace. Per-cycle
/// volatile state (worker threads, a completed mark set) goes in
/// `RuntimePagedGc` under the same feature. A collector with
/// `OFFSET_RELOCATION` whose marker reads E outside GC calls overrides
/// `quiesce_for_relocation`. Checklist: component manual M03 3.6.
pub(crate) trait PersistentCollector: 'static {
    /// The public identity this type stands for: what a store binds, what
    /// `dispatch_collector!` maps to this type, and what errors name.
    const KIND: TransactionPersistentCollector;
    /// Compiled into this build: each impl sets it from the collector's
    /// Cargo feature (`transaction-gc-reference`, `-retained`,
    /// `-parallel`). Read by `TransactionPersistentCollector::is_available`
    /// and `validate` (component and reopen validation refuse an unavailable
    /// collector), by [`Self::validate_gc`], and by the derived
    /// `INCREMENTAL`, `MOVING_EPOCH` and `MOVING`, which are all false when
    /// it is false.
    const AVAILABLE: bool;
    /// Completes a cycle within one call and never interleaves application
    /// calls (structural; independent of availability). `true` for
    /// `Reference` only. Read by the derived `INCREMENTAL` and by recovery,
    /// which refuses to resume an interleaved cycle under a synchronous
    /// collector.
    const SYNCHRONOUS: bool;
    /// Can yield an unfinished cycle between host calls. Read through
    /// `supports_incremental_collection`: [`Self::validate_gc`] requires
    /// `max_slices == None` when false, and the default automatic schedule
    /// sets `max_slices` and interleaving only when true (and then requires a
    /// positive `max_slices`).
    const INCREMENTAL: bool = Self::AVAILABLE && !Self::SYNCHRONOUS;
    /// Can admit application calls between marking increments. Read by
    /// [`Self::validate_gc`], which refuses `interleave_transactions` when
    /// false, and exposed as the public `supports_interleaved_marking`. No
    /// impl overrides the default.
    const INTERLEAVED_MARKING: bool = Self::INCREMENTAL;
    /// Supports exclusive offset relocation: the moving epoch after a
    /// completed cycle and the unfinished-trace rebind
    /// (`transaction_persistent_gc_relocate`). Structural; whether a cycle
    /// runs the epoch is [`Self::MOVING_EPOCH`]. A collector whose marker
    /// keeps volatile state that reads E's physical backing releases it in
    /// [`Self::quiesce_for_relocation`]. `true` for
    /// `RetainedGraph` and `ParallelSnapshot`. Read by the Store's
    /// `transaction_persistent_gc_relocate` (refuses when false), by trace
    /// rebind validation (`persist/direct_trace_rebind.rs`: the context's
    /// collector marker must name a relocating collector) and by matrix
    /// rule 5 (`compatibility.rs`: no `NonMoving` reclamation for a
    /// relocating collector over an addressing with the moving epoch).
    const OFFSET_RELOCATION: bool;
    /// Completed cycles end with the exclusive offset moving epoch, and its
    /// control authority is bootstrapped before marking: the collector
    /// relocates and the addressing has the epoch
    /// (`GcRecordFormat::GC_MOVING_EPOCH`). Selects the Store's moving entry:
    /// read through `runs_moving_epoch` by the Store's persistent GC call
    /// (`store/gc.rs`), which runs `collect_with_moving_epoch` when true and
    /// the plain paged cycle otherwise. No impl overrides the default.
    const MOVING_EPOCH: bool =
        Self::AVAILABLE && Self::OFFSET_RELOCATION && SELECTED_GC_MOVING_EPOCH;
    /// Includes moving persistent compaction in this build: a capability.
    /// A format that copies survivors (`GcRecordFormat::GC_COPIES_SURVIVORS`:
    /// the object table, which relocates through identities in the shared
    /// mixed cleaner and control copies) moves in every cycle that may;
    /// offsets move only in the moving epoch.
    /// A `TransactionGcReclamation::NonMoving` cycle never moves an object,
    /// even when this is true; the compatibility matrix (rule 5) admits that
    /// mode only where every survivor-moving step of a cycle is skippable.
    /// Read only through the public `supports_moving_objects`; no runtime
    /// decision reads it. No impl overrides the default.
    const MOVING: bool = Self::AVAILABLE
        && (SELECTED_GC_COPIES_SURVIVORS || (Self::OFFSET_RELOCATION && SELECTED_GC_MOVING_EPOCH));
    /// Recovery may resume a retained root-scan cursor; the others import a
    /// completed mark and must find an unstarted cursor (structural).
    /// `true` for `RetainedGraph` only. Read by paged-GC recovery
    /// (`state.rs`): when false, an unfinished recovered cycle must be at
    /// the `Roots` phase with cursor 0 and nothing pending, or recovery
    /// fails.
    const RECOVERS_RETAINED_CURSOR: bool;
    /// Collector byte in a durable paged-GC runtime context (byte 254),
    /// written when a cycle's context is built and read back by
    /// `from_context_marker`: recovery checks that the stored marker names
    /// the bound collector, and trace rebind validation that it names a
    /// relocating one. Durable: 0 `RetainedGraph`, 1 `ParallelSnapshot`, 2
    /// `Reference`; never reuse a value.
    const CONTEXT_MARKER: u8;
    /// Manifest recovery-format code, addressing-dependent: each impl takes
    /// it from `manifest_code` for the selected addressing and its
    /// `GC_MOVING_EPOCH`. Read through `recovery_format` by checked-module
    /// reopen (`reopen.rs`): the manifest byte carries it in bits 0-3 (the
    /// logging scheme in bits 4-5), and opening a store written under
    /// another code fails with "persistent GC recovery format mismatch".
    const RECOVERY_FORMAT: u8;

    /// This collector's own contract for one GC call with `config`: the
    /// collector is compiled in, the config is valid, interleaving is asked
    /// for only if `INTERLEAVED_MARKING`, and a synchronous collector gets no
    /// slice limit. Called through `compatibility::validate_gc` by every GC
    /// entry point and automatic schedule, before any GC state is touched;
    /// the cross-component rules (matrix rules 4 and 5) follow it there, not
    /// here. Override only to add a rule that involves this collector alone,
    /// and keep the default's checks; no impl overrides it today. `Err`
    /// fails the call before it starts.
    fn validate_gc(config: TransactionPersistentGcConfig) -> Result<()> {
        ensure!(
            Self::AVAILABLE,
            "persistent collector {:?} is unavailable in this build",
            Self::KIND
        );
        config.validate()?;
        ensure!(
            !config.interleave_transactions || Self::INTERLEAVED_MARKING,
            "selected persistent collector does not support interleaved marking"
        );
        ensure!(
            Self::INCREMENTAL || config.max_slices.is_none(),
            "reference collection is synchronous and requires max_slices = None"
        );
        Ok(())
    }

    /// Run one marking step of the cycle `cycle` over its E graph.
    ///
    /// Called repeatedly by the paged cycle loop of a persistent GC call
    /// (`TransactionState::advance_paged_gc_cycle`) while marking is
    /// unfinished, between flushes of the mark store; the loop flushes when
    /// `cycle.collector.needs_flush()` and after `config.slices_per_batch`
    /// marked steps. Return `TraceStep::Marked` after a step that published
    /// marking work (it counts as a slice), `TraceStep::PreparedSource` after
    /// a step that only prepared the trace source (retained graph), or
    /// `TraceStep::Waiting` when marking continues outside the call (parallel
    /// workers): the call then returns with the cycle intact. Marking is
    /// complete when `cycle.collector` says so, not by a return value.
    /// Bounded by `config.slice_work` where the collector is incremental; a
    /// synchronous collector traces everything in one step. Add the step's
    /// measurements to `report`, and increment `report.slices` once for each
    /// step that did work: the loop's `max_slices` bound reads only that
    /// counter. An `Err` fails the GC call; whatever the
    /// step made durable must be safe to repeat or resume.
    ///
    /// The default is the body of a collector compiled out of the build: it
    /// fails with "persistent collector … is unavailable in this build"
    /// (`validate_gc` refuses such a collector first). Each impl overrides it
    /// under its feature.
    fn advance_trace(
        state: &mut TransactionState,
        cycle: &mut RuntimePagedGc,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep> {
        let _ = (state, cycle, config, report);
        bail!(
            "persistent collector {:?} is unavailable in this build",
            Self::KIND
        )
    }

    /// Called by the shared offset relocation step (`OFFSET_RELOCATION`)
    /// before it takes moving admission, for an unfinished cycle. Afterwards
    /// no marker state may read E's current physical backing, which the
    /// relocation copies and then retires. Marks must stay valid: a move
    /// keeps logical identities, versions and the logical E graph. A
    /// collector whose marking only runs inside GC calls has nothing to
    /// release.
    ///
    /// The caller is `TransactionState::quiesce_trace_for_relocation`, from
    /// the Store's direct moving GC (`store/transaction_direct_gc.rs`), which
    /// skips the hook when no paged cycle exists. The default does nothing
    /// (`Reference`, `RetainedGraph`, and `ParallelSnapshot` when compiled
    /// out); `ParallelSnapshot` overrides it to join its workers. An `Err`
    /// fails the relocation before it writes anything.
    fn quiesce_for_relocation(cycle: &mut RuntimePagedGc) -> Result<()> {
        let _ = cycle;
        Ok(())
    }
}

/// The reference persistent collector: a synchronous, single-threaded full
/// trace of the cycle's captured E graph with an in-memory worklist.
/// Implements `PersistentCollector` (below; its marking step is
/// `advance_reference_trace`, `state/reference.rs`).
///
/// **Selected by:** compiled in by `transaction-gc-reference` (implied by
/// `transaction-logging-undo` and `-redo`). Chosen per store at run time by
/// `TransactionComponentConfig::persistent_collector` =
/// `TransactionPersistentCollector::Reference`, bound into the manifest's
/// recovery-format byte when storage is created (6 object table, 7 offsets)
/// and required to match on reopen; every use goes through
/// `dispatch_collector!` on the bound kind. The default under Undo/Redo
/// (`compatibility::default_collector`); under Zero only when neither
/// `transaction-gc-retained` nor `-parallel` is compiled.
///
/// **Compared with siblings:** `RetainedGraph` marks in bounded durable
/// slices and `ParallelSnapshot` on worker threads; `Reference` runs
/// `durable_gc::reference::trace` (a `Vec` stack, a `BTreeSet` live set and
/// an unbounded read budget) to completion inside one trace step, then
/// imports every live id into the paged mark store (`import_completed_mark`,
/// flushing when the store asks). Trade-off: the simplest marker to check,
/// but the whole live set sits in RAM, no mark progress is durable before the
/// trace ends (recovery restarts it: `RECOVERS_RETAINED_CURSOR` is false),
/// the call cannot yield (`SYNCHRONOUS`: `max_slices` must be `None`) and it
/// never interleaves application calls. It never relocates offsets
/// (`OFFSET_RELOCATION` is false), so it never runs the moving epoch and is
/// the only collector that admits `NonMoving` reclamation in
/// `transaction-gc-offset-moving` builds (matrix rule 5).
///
/// **State:** stateless marker. The cycle's state (the captured
/// `RetainedGraphView`, the paged mark store) lives in `RuntimePagedGc`.
/// Durable codes: context marker 2, recovery format 6 or 7.
///
/// **Hot path:** not on the transaction path. Per GC cycle: one `BTreeSet`
/// insert per live object, each object's validated source frame released
/// after its edges are read, then one durable mark import per live id.
///
/// Manual: M03 3.4.8 (What each collector does differently).
pub(crate) struct Reference;
/// The retained-graph persistent collector: incremental tracing of the
/// cycle's captured E graph (the `RetainedGraphView` the cycle keeps until it
/// ends) with all mark state, the root cursor and the pending worklist, in
/// the durable paged mark store. Implements `PersistentCollector` (below; its
/// marking step is `advance_retained_trace`, `state/retained_graph.rs`).
///
/// **Selected by:** compiled in by `transaction-gc-retained`, which is in the
/// crate's default feature set (also implied by
/// `transaction-gc-offset-moving`). Chosen per store at run time by
/// `TransactionComponentConfig::persistent_collector` =
/// `TransactionPersistentCollector::RetainedGraph`, bound by recovery-format
/// byte 1 (object table), 2 (offsets) or 3 (offsets with the moving epoch).
/// The default under Zero logging whenever its feature is compiled, and the
/// fallback default when no collector feature is compiled (which then fails
/// `validate`).
///
/// **Compared with siblings:** the only collector whose marking is itself
/// incremental and durable. Each trace step either validates one pending
/// object's source (`prepare_object`, `TraceStep::PreparedSource`) or runs one
/// `PagedDurableGc::slice` over the durable root cursor and worklist, bounded
/// by `slice_work` and `slice_bytes`; progress reaches the log at every
/// flush, and recovery resumes the cursor (`RECOVERS_RETAINED_CURSOR`), where
/// `Reference` and `ParallelSnapshot` restart an unfinished trace. Trade-off:
/// mark state in RAM is the dirty mark pages (capped by
/// `metadata_cache_bytes`), not a live set (the view's validated source
/// frames are a separate cost, below), and a call may stop after any slice,
/// but marking is
/// single-threaded, runs only inside GC calls on the Store thread, and pays
/// mark-page writes at each flush. Supports interleaving and offset
/// relocation (the moving epoch in `-offset-moving` builds).
///
/// **State:** stateless marker. The cycle's state lives in `RuntimePagedGc`
/// and the paged mark store. Durable codes: context marker 0, recovery format
/// 1, 2 or 3.
///
/// **Hot path:** not on the transaction path. Per slice: one root-page read,
/// up to `slice_work` edges, and the view's validated source frames, which
/// this collector keeps in the view's `prepared` map for the whole cycle (the
/// other two release each one after its edges are read).
///
/// Manual: M03 3.4.8 (What each collector does differently).
pub(crate) struct RetainedGraph;
/// The parallel-snapshot persistent collector: concurrent tracing of the
/// immutable captured E graph by worker threads off the Store thread; the
/// Store thread then imports the completed mark set into the paged mark
/// store. Implements `PersistentCollector` (below; its marking step is
/// `advance_parallel_trace`, `state/parallel_snapshot.rs`).
///
/// **Selected by:** compiled in by `transaction-gc-parallel`. Chosen per
/// store at run time by `TransactionComponentConfig::persistent_collector` =
/// `TransactionPersistentCollector::ParallelSnapshot`, bound by
/// recovery-format byte 4 (object table), 5 (offsets) or 8 (offsets with the
/// moving epoch). The default under Zero only when `transaction-gc-retained`
/// is not compiled.
///
/// **Compared with siblings:** the only collector that marks on several
/// threads and outside GC calls. The first trace step spawns a coordinator
/// thread (`wasmtime-persistent-gc`) that reads the roots and runs 2 to 4
/// scoped markers (`wasmtime-persistent-marker`, `available_parallelism`
/// clamped to 2..=4) over clones of the view. They share one queue
/// (`MarkQueue`: a `Mutex` over a `VecDeque` worklist and a `BTreeSet` seen
/// set, with a `Condvar`) and publish discoveries in sorted, locally deduped
/// batches of up to 64 ids. With `max_slices` set the call returns
/// `TraceStep::Waiting` while the workers
/// run (application calls run in between when `interleave_transactions` is
/// set); with `max_slices = None` it waits for the join. After the join the
/// marks are imported, `slice_work` ids per step. Trade-off: marking uses
/// several cores and leaves the Store thread free, but, as with `Reference`,
/// the whole live set is in RAM and no mark progress is durable before the
/// join (recovery restarts the trace). Worker views read E between GC calls,
/// so offset relocation joins them first (`quiesce_for_relocation`).
///
/// **State:** stateless marker. The per-cycle `ParallelTrace` (the
/// coordinator's join handle, the joined marks, the import cursor
/// `imported_through`) lives in `RuntimePagedGc::parallel_trace`; dropping it
/// cancels and joins the workers. Durable codes: context marker 1, recovery
/// format 4, 5 or 8.
///
/// **Hot path:** not on the transaction path. While the workers run, a
/// bounded GC call is a poll (`parallel_trace_waiting_report` skips root
/// collection, admission and the MVCC rebase). Inside the marker each batch
/// costs one queue-lock acquisition and one `BTreeSet` insert per id.
///
/// Manual: M03 3.4.8 (What each collector does differently).
pub(crate) struct ParallelSnapshot;

impl PersistentCollector for Reference {
    const KIND: TransactionPersistentCollector = TransactionPersistentCollector::Reference;
    const AVAILABLE: bool = cfg!(feature = "transaction-gc-reference");
    /// The whole trace and its mark import run inside one trace step.
    const SYNCHRONOUS: bool = true;
    const RECOVERS_RETAINED_CURSOR: bool = false;
    /// Reference never runs the offset moving epoch or rebinds an unfinished
    /// trace, so its offset recovery format stays 7 with or without the epoch.
    const OFFSET_RELOCATION: bool = false;
    const CONTEXT_MARKER: u8 = 2;
    const RECOVERY_FORMAT: u8 = manifest_code(Self::KIND, SELECTED_KIND, SELECTED_GC_MOVING_EPOCH);

    /// Delegates to `advance_reference_trace`: the full trace and the import
    /// of every live id in this one step, always `TraceStep::Marked`; ignores
    /// `config` and fails when the cycle interleaves.
    #[cfg(feature = "transaction-gc-reference")]
    fn advance_trace(
        state: &mut TransactionState,
        cycle: &mut RuntimePagedGc,
        _config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep> {
        state.advance_reference_trace(cycle, report)
    }
}

impl PersistentCollector for RetainedGraph {
    const KIND: TransactionPersistentCollector = TransactionPersistentCollector::RetainedGraph;
    const AVAILABLE: bool = cfg!(feature = "transaction-gc-retained");
    const SYNCHRONOUS: bool = false;
    /// Its root cursor and worklist are durable mark state, so recovery
    /// resumes an unfinished trace instead of restarting it.
    const RECOVERS_RETAINED_CURSOR: bool = true;
    const OFFSET_RELOCATION: bool = true;
    const CONTEXT_MARKER: u8 = 0;
    const RECOVERY_FORMAT: u8 = manifest_code(Self::KIND, SELECTED_KIND, SELECTED_GC_MOVING_EPOCH);

    /// Delegates to `advance_retained_trace`: `TraceStep::PreparedSource`
    /// after validating part of one pending object's source, else
    /// `TraceStep::Marked` after one durable `PagedDurableGc::slice` bounded
    /// by `slice_work` and `slice_bytes`; a slice that marks no edge and needs
    /// no flush is an error.
    #[cfg(feature = "transaction-gc-retained")]
    fn advance_trace(
        state: &mut TransactionState,
        cycle: &mut RuntimePagedGc,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep> {
        state.advance_retained_trace(cycle, config, report)
    }
}

impl PersistentCollector for ParallelSnapshot {
    const KIND: TransactionPersistentCollector = TransactionPersistentCollector::ParallelSnapshot;
    const AVAILABLE: bool = cfg!(feature = "transaction-gc-parallel");
    const SYNCHRONOUS: bool = false;
    /// Marks stay volatile until the workers join and are then imported as
    /// a completed mark, so an unfinished recovered trace restarts.
    const RECOVERS_RETAINED_CURSOR: bool = false;
    /// Supported once its workers are joined (`quiesce_for_relocation`).
    const OFFSET_RELOCATION: bool = true;
    const CONTEXT_MARKER: u8 = 1;
    const RECOVERY_FORMAT: u8 = manifest_code(Self::KIND, SELECTED_KIND, SELECTED_GC_MOVING_EPOCH);

    /// Delegates to `advance_parallel_trace`: the first step starts the
    /// worker trace (and returns `TraceStep::Waiting` at once when
    /// `max_slices` is set); a bounded call returns `Waiting` while the
    /// workers run, an unbounded one joins them; once joined, each
    /// `TraceStep::Marked` step imports up to `slice_work` marks.
    #[cfg(feature = "transaction-gc-parallel")]
    fn advance_trace(
        state: &mut TransactionState,
        cycle: &mut RuntimePagedGc,
        config: TransactionPersistentGcConfig,
        report: &mut TransactionPersistentGcReport,
    ) -> Result<TraceStep> {
        state.advance_parallel_trace(cycle, config, report)
    }

    /// The marker's workers keep reading E between GC calls through views of
    /// its physical inventory. Join them and keep the completed mark set:
    /// marks are logical identities, so importing continues on the
    /// replacement backing without re-marking. A worker error fails the
    /// relocation before it writes anything.
    #[cfg(feature = "transaction-gc-parallel")]
    fn quiesce_for_relocation(cycle: &mut RuntimePagedGc) -> Result<()> {
        cycle.join_parallel_trace_for_relocation()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TransactionAddressingMode::{ObjectTable, PersistentOffset};
    use TransactionPersistentCollector as K;

    /// The durable recovery-format codes, enumerated over every collector,
    /// addressing and relocation capability (literal values).
    #[test]
    fn manifest_codes_are_the_durable_table() {
        for (collector, kind, relocation, code) in [
            (K::RetainedGraph, ObjectTable, true, 1),
            (K::RetainedGraph, ObjectTable, false, 1),
            (K::RetainedGraph, PersistentOffset, false, 2),
            (K::RetainedGraph, PersistentOffset, true, 3),
            (K::ParallelSnapshot, ObjectTable, true, 4),
            (K::ParallelSnapshot, ObjectTable, false, 4),
            (K::ParallelSnapshot, PersistentOffset, false, 5),
            (K::ParallelSnapshot, PersistentOffset, true, 8),
            (K::Reference, ObjectTable, true, 6),
            (K::Reference, ObjectTable, false, 6),
            (K::Reference, PersistentOffset, false, 7),
            (K::Reference, PersistentOffset, true, 7),
        ] {
            assert_eq!(
                manifest_code(collector, kind, relocation),
                code,
                "{collector:?} {kind:?} relocation={relocation}"
            );
        }
    }

    /// Each collector's `(MOVING, RECOVERY_FORMAT, CONTEXT_MARKER)` in this
    /// build, against the literal values the cfg expressions gave before the
    /// collector read addressing through `Addressing`.
    #[test]
    fn collector_constants_match_the_build_golden_values() {
        let offset = cfg!(feature = "transaction-address-offset");
        let moving = cfg!(feature = "transaction-gc-offset-moving");
        let expected = |available: bool, moves: bool, format: u8, marker: u8| {
            (available && moves, format, marker)
        };
        assert_eq!(
            (
                Reference::MOVING,
                Reference::RECOVERY_FORMAT,
                Reference::CONTEXT_MARKER
            ),
            expected(Reference::AVAILABLE, !offset, if offset { 7 } else { 6 }, 2)
        );
        assert_eq!(
            (
                RetainedGraph::MOVING,
                RetainedGraph::RECOVERY_FORMAT,
                RetainedGraph::CONTEXT_MARKER
            ),
            expected(
                RetainedGraph::AVAILABLE,
                !offset || moving,
                if moving {
                    3
                } else if offset {
                    2
                } else {
                    1
                },
                0
            )
        );
        assert_eq!(
            (
                ParallelSnapshot::MOVING,
                ParallelSnapshot::RECOVERY_FORMAT,
                ParallelSnapshot::CONTEXT_MARKER
            ),
            expected(
                ParallelSnapshot::AVAILABLE,
                !offset || moving,
                if moving {
                    8
                } else if offset {
                    5
                } else {
                    4
                },
                1
            )
        );
    }

    /// The moving epoch is selected by facts, the same for both concurrent
    /// collectors: every available relocating collector runs it exactly in
    /// offset-moving builds, and Reference never does.
    #[test]
    fn moving_epoch_follows_offset_relocation_and_addressing() {
        let moving = cfg!(feature = "transaction-gc-offset-moving");
        assert!(!Reference::MOVING_EPOCH);
        assert_eq!(
            RetainedGraph::MOVING_EPOCH,
            RetainedGraph::AVAILABLE && moving
        );
        assert_eq!(
            ParallelSnapshot::MOVING_EPOCH,
            ParallelSnapshot::AVAILABLE && moving
        );
        assert_eq!(
            ParallelSnapshot::AVAILABLE,
            cfg!(feature = "transaction-gc-parallel")
        );
        for collector in TransactionPersistentCollector::ALL {
            assert_eq!(
                collector.runs_moving_epoch(),
                collector.is_available() && collector.supports_offset_relocation() && moving
            );
        }
    }
}
