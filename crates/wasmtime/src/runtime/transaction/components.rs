//! Component selection for the Wasmtime adapter. Algorithm contracts stay in
//! concurrency, visibility, graph/page storage, and the publication coordinator.

use super::ConcurrencyControl;
use crate::TransactionPersistentGcSchedule;
use crate::prelude::*;
use std::path::PathBuf;

/// Version visibility selected when building the transaction runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransactionVisibilityMode {
    /// Read the current transactional version.
    SingleVersion,
    /// Read through the transaction's MVCC snapshot.
    Mvcc,
}

/// Persistent reference representation selected when building the runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransactionAddressingMode {
    /// Stable names whose current locations are resolved through the object table.
    ObjectTable,
    /// Physical persistent-storage offsets, with separate identity metadata.
    PersistentOffset,
}

/// Component choices already compiled into this library.
///
/// These are requirements at initialization, not runtime policy switches.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransactionBuildComponents {
    /// The single selected concurrency-control implementation.
    pub concurrency_control: ConcurrencyControl,
    /// Single-version or multiversion reads.
    pub visibility: TransactionVisibilityMode,
    /// The selected persistent reference ABI and address resolution policy.
    pub addressing: TransactionAddressingMode,
}

impl TransactionBuildComponents {
    /// Describe this library's actual build, independently of storage setup.
    pub const fn compiled() -> Self {
        Self {
            concurrency_control: ConcurrencyControl::default_for_build(),
            visibility: if cfg!(feature = "transaction-mvcc") {
                TransactionVisibilityMode::Mvcc
            } else {
                TransactionVisibilityMode::SingleVersion
            },
            addressing: if cfg!(feature = "transaction-address-offset") {
                TransactionAddressingMode::PersistentOffset
            } else {
                TransactionAddressingMode::ObjectTable
            },
        }
    }

    /// Reject a request that would silently substitute a compiled component.
    pub fn validate(self) -> Result<()> {
        self.concurrency_control.ensure_compiled_for_build()?;
        ensure!(
            self.visibility == Self::compiled().visibility,
            "transaction visibility {:?} is not compiled into this build; selected visibility is {:?}",
            self.visibility,
            Self::compiled().visibility
        );
        ensure!(
            self.addressing == Self::compiled().addressing,
            "transaction addressing {:?} is not compiled into this build; selected addressing is {:?}",
            self.addressing,
            Self::compiled().addressing
        );
        Ok(())
    }
}

/// Persistent collector selected when creating or opening checked storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransactionPersistentCollector {
    /// Durable retained-graph tracing, checkpointing and authorized reclamation.
    /// Interleaved marking retains the captured graph with either addressing policy.
    RetainedGraph,
    /// Concurrent parallel tracing of an immutable snapshot. Reuses the
    /// retained graph capture, durable liveness publication and reclamation.
    ParallelSnapshot,
}

impl Default for TransactionPersistentCollector {
    fn default() -> Self {
        if !cfg!(feature = "transaction-gc-retained") && cfg!(feature = "transaction-gc-parallel") {
            Self::ParallelSnapshot
        } else {
            Self::RetainedGraph
        }
    }
}

impl TransactionPersistentCollector {
    /// Whether the collector is available in this build and addressing profile.
    pub const fn is_available(self) -> bool {
        match self {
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
            Self::RetainedGraph if cfg!(feature = "transaction-gc-offset-moving") => 3,
            Self::RetainedGraph if cfg!(feature = "transaction-address-offset") => 2,
            Self::RetainedGraph => 1,
            Self::ParallelSnapshot if cfg!(feature = "transaction-address-offset") => 5,
            Self::ParallelSnapshot => 4,
        }
    }

    pub(crate) fn validate_gc(self, config: crate::TransactionPersistentGcConfig) -> Result<()> {
        self.validate()?;
        config.validate()?;
        ensure!(
            !config.interleave_transactions || self.supports_interleaved_marking(),
            "selected persistent collector does not support interleaved marking"
        );
        Ok(())
    }

    /// Whether this collector can admit application calls between marking
    /// increments in this build. This capability is independent of application
    /// MVCC. Storage must still provide protected, reconstructible E records,
    /// accepted publication history and the runtime's admission guarantees.
    pub const fn supports_interleaved_marking(self) -> bool {
        self.is_available()
    }

    /// Whether the selected build includes moving persistent compaction.
    /// Offset movement is a separately selected exclusive strategy.
    pub const fn supports_moving_objects(self) -> bool {
        match self {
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

/// File-store lifecycle operation; this is not a second storage implementation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransactionStorageMode {
    /// Create fresh storage without overwriting an existing store.
    Create {
        /// Initial log capacity in 512 KiB blocks; must be nonzero.
        log_blocks: u32,
    },
    /// Open existing storage; never fall back to creating it.
    Open,
}

/// Storage choices exposed by the checked Wasmtime embedding adapter.
///
/// The internal DAX research backend is intentionally not advertised by this
/// interface: it does not yet have the checked public setup path used here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TransactionStorageConfig {
    /// Process-local storage. No persistent GC schedule or recovery contract.
    Volatile,
    /// Checked file storage for supported native transactional object roots.
    /// This does not establish persistence for transactional linear memory.
    FileBacked {
        /// Reserved backing path for transactional linear memory.
        memory_path: PathBuf,
        /// Main object, transaction and GC log path.
        log_path: PathBuf,
        /// Explicit creation or recovery.
        mode: TransactionStorageMode,
    },
}

/// Explicit composition of the components supported by the Wasmtime adapter.
///
/// Pass this to [`crate::Store::configure_transaction_components`] before
/// instantiation. Build choices must match the linked library. Storage is
/// selected during setup. Checked file storage binds its collector and recovery
/// format when created and verifies that binding before reopening.
/// Collector selection is dormant for volatile storage, whose object reclamation
/// remains available through [`crate::Store::transaction_gc`].
#[derive(Clone, Debug)]
pub struct TransactionComponentConfig {
    /// Required build-time choices. Defaults to the actual linked build.
    pub build: TransactionBuildComponents,
    /// Storage and its explicit lifecycle operation.
    pub storage: TransactionStorageConfig,
    /// The persistent collector implementation for checked file storage.
    pub persistent_collector: TransactionPersistentCollector,
    /// Optional process-local automatic maintenance. None selects manual calls.
    /// The schedule is reapplied on reopen; the durable cycle mode and progress
    /// still come from storage, not from this initialization configuration.
    pub automatic_gc: Option<TransactionPersistentGcSchedule>,
}

impl TransactionComponentConfig {
    /// Select storage while retaining the actual compiled CC/visibility choices.
    pub fn new(storage: TransactionStorageConfig) -> Self {
        Self {
            build: TransactionBuildComponents::compiled(),
            storage,
            persistent_collector: TransactionPersistentCollector::default(),
            automatic_gc: None,
        }
    }

    /// Validate build and component compatibility without touching storage.
    /// Module, path and storage integrity checks belong to the setup operation.
    pub fn validate(&self) -> Result<()> {
        self.build.validate()?;
        match self.storage {
            TransactionStorageConfig::Volatile => ensure!(
                self.automatic_gc.is_none(),
                "automatic persistent GC requires checked file-backed storage"
            ),
            TransactionStorageConfig::FileBacked {
                mode: TransactionStorageMode::Create { log_blocks },
                ..
            } => ensure!(log_blocks > 0, "transaction log capacity must be nonzero"),
            TransactionStorageConfig::FileBacked { .. } => {}
        }
        if matches!(self.storage, TransactionStorageConfig::FileBacked { .. }) {
            self.persistent_collector.validate()?;
        }
        if let Some(schedule) = self.automatic_gc {
            schedule.validate(self.persistent_collector)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
