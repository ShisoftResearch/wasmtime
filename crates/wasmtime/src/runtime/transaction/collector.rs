//! Persistent collector selection and capability contract.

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
    /// Every collector, in stored-code order.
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
/// dispatched. The marking step itself is `state::CollectorTrace`, which
/// extends this trait inside the state module that owns the cycle machinery.
/// Everything else a cycle does (admission, capture, the paged durable mark
/// store, post-mark reclamation, recovery) is shared code that reads these
/// constants.
///
/// Implementors: the unit types [`Reference`], [`RetainedGraph`] and
/// [`ParallelSnapshot`]. There is no `Selected*` alias: the collector is a
/// runtime choice bound by the store, and every caller goes through
/// `dispatch_collector!` on the stored kind (the `TransactionPersistentCollector`
/// methods above, the paged cycle loop, recovery and the Store's GC entry
/// points). Invariants: the structural facts (`SYNCHRONOUS`,
/// `OFFSET_RELOCATION`, `RECOVERS_RETAINED_CURSOR`) do not depend on
/// features; the durable codes (`CONTEXT_MARKER`, `RECOVERY_FORMAT`) are
/// unique per collector and never change. Manual M03 3.2.6.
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
/// derived. The type must also implement `state::CollectorTrace` (its marking
/// step), even when compiled out, where it reports itself unavailable.
/// Checklist: component manual M03 3.6.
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
    /// `state::CollectorTrace::quiesce_for_relocation`. `true` for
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
    fn validate_gc(config: super::state::TransactionPersistentGcConfig) -> Result<()> {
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
}

/// Synchronous single-threaded full tracing with an in-memory worklist.
pub(crate) struct Reference;
/// Durable retained-graph tracing, checkpointing and authorized reclamation.
pub(crate) struct RetainedGraph;
/// Concurrent parallel tracing of an immutable snapshot.
pub(crate) struct ParallelSnapshot;

impl PersistentCollector for Reference {
    const KIND: TransactionPersistentCollector = TransactionPersistentCollector::Reference;
    const AVAILABLE: bool = cfg!(feature = "transaction-gc-reference");
    const SYNCHRONOUS: bool = true;
    const RECOVERS_RETAINED_CURSOR: bool = false;
    const OFFSET_RELOCATION: bool = false;
    const CONTEXT_MARKER: u8 = 2;
    const RECOVERY_FORMAT: u8 = manifest_code(Self::KIND, SELECTED_KIND, SELECTED_GC_MOVING_EPOCH);
}

impl PersistentCollector for RetainedGraph {
    const KIND: TransactionPersistentCollector = TransactionPersistentCollector::RetainedGraph;
    const AVAILABLE: bool = cfg!(feature = "transaction-gc-retained");
    const SYNCHRONOUS: bool = false;
    const RECOVERS_RETAINED_CURSOR: bool = true;
    const OFFSET_RELOCATION: bool = true;
    const CONTEXT_MARKER: u8 = 0;
    const RECOVERY_FORMAT: u8 = manifest_code(Self::KIND, SELECTED_KIND, SELECTED_GC_MOVING_EPOCH);
}

impl PersistentCollector for ParallelSnapshot {
    const KIND: TransactionPersistentCollector = TransactionPersistentCollector::ParallelSnapshot;
    const AVAILABLE: bool = cfg!(feature = "transaction-gc-parallel");
    const SYNCHRONOUS: bool = false;
    const RECOVERS_RETAINED_CURSOR: bool = false;
    const OFFSET_RELOCATION: bool = true;
    const CONTEXT_MARKER: u8 = 1;
    const RECOVERY_FORMAT: u8 = manifest_code(Self::KIND, SELECTED_KIND, SELECTED_GC_MOVING_EPOCH);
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
