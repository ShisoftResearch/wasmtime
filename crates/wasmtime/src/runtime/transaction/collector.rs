//! Persistent collector selection and capability contract.

use crate::prelude::*;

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
        // In-place homes (Undo, Redo logging) support only the reference
        // collector; see `TransactionLoggingScheme::validate_components`.
        if super::TransactionLoggingScheme::compiled().in_place_objects() {
            Self::Reference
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
    /// Whether the collector is available in this build and addressing profile.
    pub const fn is_available(self) -> bool {
        match self {
            Self::Reference => cfg!(feature = "transaction-gc-reference"),
            Self::RetainedGraph => cfg!(feature = "transaction-gc-retained"),
            Self::ParallelSnapshot => cfg!(all(
                feature = "transaction-gc-parallel",
                not(feature = "transaction-gc-offset-moving")
            )),
        }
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
        match self {
            Self::Reference if cfg!(feature = "transaction-address-offset") => 7,
            Self::Reference => 6,
            Self::RetainedGraph if cfg!(feature = "transaction-gc-offset-moving") => 3,
            Self::RetainedGraph if cfg!(feature = "transaction-address-offset") => 2,
            Self::RetainedGraph => 1,
            Self::ParallelSnapshot if cfg!(feature = "transaction-address-offset") => 5,
            Self::ParallelSnapshot => 4,
        }
    }

    pub(crate) fn validate_gc(
        self,
        config: super::state::TransactionPersistentGcConfig,
    ) -> Result<()> {
        self.validate()?;
        config.validate()?;
        ensure!(
            !config.interleave_transactions || self.supports_interleaved_marking(),
            "selected persistent collector does not support interleaved marking"
        );
        ensure!(
            self.supports_incremental_collection() || config.max_slices.is_none(),
            "reference collection is synchronous and requires max_slices = None"
        );
        Ok(())
    }

    /// Whether collection can yield an unfinished cycle between host calls.
    /// Reference collection instead completes synchronously or returns an error.
    pub const fn supports_incremental_collection(self) -> bool {
        self.is_available() && !matches!(self, Self::Reference)
    }

    /// Whether this collector can admit application calls between marking
    /// increments in this build. This capability is independent of application
    /// MVCC. Storage must still provide protected, reconstructible E records,
    /// accepted publication history and the runtime's admission guarantees.
    pub const fn supports_interleaved_marking(self) -> bool {
        self.supports_incremental_collection()
    }

    /// Whether the selected build includes moving persistent compaction.
    /// Offset movement is a separately selected exclusive strategy.
    pub const fn supports_moving_objects(self) -> bool {
        match self {
            Self::Reference => self.is_available() && !cfg!(feature = "transaction-address-offset"),
            Self::RetainedGraph => {
                self.is_available()
                    && (!cfg!(feature = "transaction-address-offset")
                        || cfg!(feature = "transaction-gc-offset-moving"))
            }
            Self::ParallelSnapshot => {
                self.is_available() && !cfg!(feature = "transaction-address-offset")
            }
        }
    }
}
