//! Persistent collector selection and capability contract.

use super::{Addressing, SelectedAddressing, TransactionAddressingMode};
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

impl Default for TransactionPersistentCollector {
    fn default() -> Self {
        // A logging scheme may name its own default (in-place homes: the
        // reference collector, so existing configurations keep it; the
        // concurrent collectors are selected explicitly). See
        // `LoggingScheme::DEFAULT_COLLECTOR`.
        use super::logging::{LoggingScheme, SelectedLoggingScheme};
        if let Some(default) = <SelectedLoggingScheme as LoggingScheme>::DEFAULT_COLLECTOR {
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
    pub const fn supports_moving_objects(self) -> bool {
        dispatch_collector!(self, C => C::MOVING)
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

/// Static contract of one persistent collector.
///
/// The public [`TransactionPersistentCollector`] enum stays the stored and
/// configured identity: a build compiles in a set of collectors and each store
/// binds one at creation (manifest recovery format). [`dispatch_collector!`]
/// maps that enum to one of the unit types below, so every use is statically
/// dispatched. The marking step itself is `state::CollectorTrace`, which
/// extends this trait inside the state module that owns the cycle machinery.
/// The selected addressing's identity and relocation capability: the only
/// addressing facts a collector reads.
const SELECTED_KIND: TransactionAddressingMode = <SelectedAddressing as Addressing>::KIND;
const SELECTED_RELOCATION: bool = <SelectedAddressing as Addressing>::RELOCATION;

const fn is_object_table(kind: TransactionAddressingMode) -> bool {
    matches!(kind, TransactionAddressingMode::ObjectTable)
}

/// Manifest recovery-format code of a collector under an addressing, the one
/// table (codes 1-7 are durable and never change):
///
/// | collector | object table | offsets | offsets + relocation |
/// |---|---|---|---|
/// | retained graph | 1 | 2 | 3 |
/// | parallel snapshot | 4 | 5 | 5 |
/// | reference | 6 | 7 | 7 |
pub(crate) const fn manifest_code(
    collector: TransactionPersistentCollector,
    kind: TransactionAddressingMode,
    relocation: bool,
) -> u8 {
    let offsets = !is_object_table(kind);
    match collector {
        TransactionPersistentCollector::RetainedGraph => {
            if offsets && relocation {
                3
            } else if offsets {
                2
            } else {
                1
            }
        }
        TransactionPersistentCollector::ParallelSnapshot => {
            if offsets {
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

pub(crate) trait PersistentCollector: 'static {
    const KIND: TransactionPersistentCollector;
    /// Compiled into this build and addressing profile.
    const AVAILABLE: bool;
    /// Completes a cycle within one call and never interleaves application
    /// calls (structural; independent of availability).
    const SYNCHRONOUS: bool;
    /// Can yield an unfinished cycle between host calls.
    const INCREMENTAL: bool = Self::AVAILABLE && !Self::SYNCHRONOUS;
    /// Can admit application calls between marking increments.
    const INTERLEAVED_MARKING: bool = Self::INCREMENTAL;
    /// Includes moving persistent compaction in this build.
    const MOVING: bool;
    /// Recovery may resume a retained root-scan cursor; the others import a
    /// completed mark and must find an unstarted cursor (structural).
    const RECOVERS_RETAINED_CURSOR: bool;
    /// Store GC entry: the retained-graph capture path rather than the
    /// in-place path shared by the others.
    const RETAINED_GRAPH_ENTRY: bool;
    /// Supports exclusive offset relocation (`transaction_persistent_gc_relocate`).
    const OFFSET_RELOCATION: bool;
    /// Collector byte in a durable paged-GC runtime context.
    const CONTEXT_MARKER: u8;
    /// Manifest recovery-format code, addressing-dependent.
    const RECOVERY_FORMAT: u8;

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
        super::logging::validate_interleaving::<super::logging::SelectedLoggingScheme>(
            config.interleave_transactions,
        )?;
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
    const MOVING: bool = Self::AVAILABLE && is_object_table(SELECTED_KIND);
    const RECOVERS_RETAINED_CURSOR: bool = false;
    const RETAINED_GRAPH_ENTRY: bool = false;
    const OFFSET_RELOCATION: bool = false;
    const CONTEXT_MARKER: u8 = 2;
    const RECOVERY_FORMAT: u8 = manifest_code(Self::KIND, SELECTED_KIND, SELECTED_RELOCATION);
}

impl PersistentCollector for RetainedGraph {
    const KIND: TransactionPersistentCollector = TransactionPersistentCollector::RetainedGraph;
    const AVAILABLE: bool = cfg!(feature = "transaction-gc-retained");
    const SYNCHRONOUS: bool = false;
    const MOVING: bool = Self::AVAILABLE && SELECTED_RELOCATION;
    const RECOVERS_RETAINED_CURSOR: bool = true;
    const RETAINED_GRAPH_ENTRY: bool = true;
    const OFFSET_RELOCATION: bool = true;
    const CONTEXT_MARKER: u8 = 0;
    const RECOVERY_FORMAT: u8 = manifest_code(Self::KIND, SELECTED_KIND, SELECTED_RELOCATION);
}

impl PersistentCollector for ParallelSnapshot {
    const KIND: TransactionPersistentCollector = TransactionPersistentCollector::ParallelSnapshot;
    const AVAILABLE: bool = cfg!(all(
        feature = "transaction-gc-parallel",
        not(feature = "transaction-gc-offset-moving")
    ));
    const SYNCHRONOUS: bool = false;
    const MOVING: bool = Self::AVAILABLE && is_object_table(SELECTED_KIND);
    const RECOVERS_RETAINED_CURSOR: bool = false;
    const RETAINED_GRAPH_ENTRY: bool = false;
    const OFFSET_RELOCATION: bool = false;
    const CONTEXT_MARKER: u8 = 1;
    const RECOVERY_FORMAT: u8 = manifest_code(Self::KIND, SELECTED_KIND, SELECTED_RELOCATION);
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
            (K::ParallelSnapshot, PersistentOffset, true, 5),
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
                !offset,
                if offset { 5 } else { 4 },
                1
            )
        );
    }
}
