//! Component selection for the Wasmtime adapter. Algorithm contracts stay in
//! concurrency, visibility, graph/page storage, and the publication coordinator.

use super::{TransactionConcurrencyPolicy, TransactionLoggingScheme, TransactionPersistentCollector};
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

impl TransactionVisibilityMode {
    /// `Visibility::MULTIVERSION` of this mode.
    pub(crate) const fn multiversion(self) -> bool {
        matches!(self, Self::Mvcc)
    }
}

impl TransactionAddressingMode {
    /// `Addressing::MUTABLE_HOMES` of this mode. The offset type is compiled
    /// only into offset builds, so its value is stated here and checked
    /// against the selected type in `addressing.rs`.
    pub(crate) const fn mutable_homes(self) -> bool {
        match self {
            Self::ObjectTable => <super::addressing::ObjectTableAddressing as super::Addressing>::MUTABLE_HOMES,
            Self::PersistentOffset => true,
        }
    }

    /// `Addressing::OUT_OF_PLACE_HISTORY_IN_RECORDS` of this mode (stated
    /// here for the offset type, as `mutable_homes`).
    pub(crate) const fn out_of_place_history_in_records(self) -> bool {
        match self {
            Self::ObjectTable => <super::addressing::ObjectTableAddressing as super::Addressing>::OUT_OF_PLACE_HISTORY_IN_RECORDS,
            Self::PersistentOffset => true,
        }
    }

    /// `GcRecordFormat::GC_WITNESSES_SURVIVORS` of this mode's GC record
    /// format. The format types are compiled into every build, so the
    /// offsets' value is read from the offsets' format of this build
    /// (`SelectedOffsetGcFormat`).
    pub(crate) const fn gc_witnesses_survivors(self) -> bool {
        match self {
            Self::ObjectTable => <<super::addressing::ObjectTableAddressing as super::Addressing>::Gc as super::addressing::GcRecordFormat>::GC_WITNESSES_SURVIVORS,
            Self::PersistentOffset => <super::addressing::SelectedOffsetGcFormat as super::addressing::GcRecordFormat>::GC_WITNESSES_SURVIVORS,
        }
    }

    /// `GcRecordFormat::GC_MOVING_EPOCH` of this mode's GC record format.
    /// Offsets have the epoch only with `transaction-gc-offset-moving`
    /// (`SelectedOffsetGcFormat`), which implies offset addressing; a build
    /// without offsets therefore states false.
    pub(crate) const fn gc_moving_epoch(self) -> bool {
        match self {
            Self::ObjectTable => <<super::addressing::ObjectTableAddressing as super::Addressing>::Gc as super::addressing::GcRecordFormat>::GC_MOVING_EPOCH,
            Self::PersistentOffset => <super::addressing::SelectedOffsetGcFormat as super::addressing::GcRecordFormat>::GC_MOVING_EPOCH,
        }
    }
}

impl TransactionAddressingMode {
    /// The reference ABI that generated code targets for this mode.
    pub(crate) const fn reference_abi(self) -> wasmtime_environ::TransactionAddressing {
        match self {
            Self::ObjectTable => wasmtime_environ::TransactionAddressing::ObjectTable,
            Self::PersistentOffset => wasmtime_environ::TransactionAddressing::PersistentOffset,
        }
    }
}

impl From<TransactionAddressingMode> for wasmtime_environ::TransactionAddressing {
    /// The reference ABI that generated code targets for an addressing mode.
    fn from(mode: TransactionAddressingMode) -> Self {
        mode.reference_abi()
    }
}

/// Component choices already compiled into this library.
///
/// These are requirements at initialization, not runtime policy switches.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransactionBuildComponents {
    /// The single selected concurrency-control implementation.
    pub concurrency_control: TransactionConcurrencyPolicy,
    /// Single-version or multiversion reads.
    pub visibility: TransactionVisibilityMode,
    /// The selected persistent reference ABI and address resolution policy.
    pub addressing: TransactionAddressingMode,
    /// The primary durability logging scheme.
    pub logging: TransactionLoggingScheme,
}

impl TransactionBuildComponents {
    /// Describe this library's actual build, independently of storage setup.
    pub const fn compiled() -> Self {
        Self {
            concurrency_control: TransactionConcurrencyPolicy::default_for_build(),
            visibility: <super::visibility::SelectedVisibility as super::visibility::Visibility>::KIND,
            addressing: <super::SelectedAddressing as super::Addressing>::KIND,
            logging: <super::SelectedLoggingScheme as super::LoggingScheme>::KIND,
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
        ensure!(
            self.logging == Self::compiled().logging,
            "transaction logging scheme {:?} is not compiled into this build; selected scheme is {:?}",
            self.logging,
            Self::compiled().logging
        );
        Ok(())
    }
}

/// Persistent-store lifecycle operation, independent of the selected backend.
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
/// Native PMEM choices support checked persistent object roots. Transactional
/// linear memory is rejected for these choices before storage is touched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TransactionStorageConfig {
    /// Process-local storage. No persistent GC schedule or recovery contract.
    Volatile,
    /// Checked file storage for supported native transactional object roots
    /// and for transactional linear memory. Linear memory is a raw byte file
    /// at `memory_path`, written in place; its committed contents and size
    /// survive a reopen. On `Open`, the undo images in the log roll back
    /// linear writes of a commit that did not complete.
    FileBacked {
        /// Backing file of transactional linear memory (a raw byte file,
        /// created lazily if used).
        memory_path: PathBuf,
        /// Main object, transaction and GC log path.
        log_path: PathBuf,
        /// Explicit creation or recovery.
        mode: TransactionStorageMode,
    },
    /// Native Optane PMEM object log. Requires `transaction-storage-optane` and
    /// a platform-validated fsdax path; ordinary filesystems are rejected.
    OptanePmem {
        /// Reserved linear-memory path; modules containing tmemory are unsupported.
        memory_path: PathBuf,
        /// Native persistent object, transaction and GC log path.
        log_path: PathBuf,
        /// Explicit creation or recovery.
        mode: TransactionStorageMode,
    },
    /// Native CXL PMEM object log. Requires `transaction-storage-cxl` and a
    /// platform-validated CXL fsdax path with supported persistence semantics.
    CxlPmem {
        /// Reserved linear-memory path; modules containing tmemory are unsupported.
        memory_path: PathBuf,
        /// Native persistent object, transaction and GC log path.
        log_path: PathBuf,
        /// Explicit creation or recovery.
        mode: TransactionStorageMode,
    },
}

impl TransactionStorageConfig {
    pub(crate) fn persistent_parts(
        &self,
    ) -> Option<(
        super::storage::PersistentStorageBackend,
        &std::path::Path,
        &std::path::Path,
        TransactionStorageMode,
    )> {
        use super::storage::PersistentStorageBackend as Backend;
        let (backend, memory_path, log_path, mode) = match self {
            Self::Volatile => return None,
            Self::FileBacked {
                memory_path,
                log_path,
                mode,
            } => (Backend::FileBacked, memory_path, log_path, mode),
            Self::OptanePmem {
                memory_path,
                log_path,
                mode,
            } => (Backend::OptanePmem, memory_path, log_path, mode),
            Self::CxlPmem {
                memory_path,
                log_path,
                mode,
            } => (Backend::CxlPmem, memory_path, log_path, mode),
        };
        Some((backend, memory_path.as_path(), log_path.as_path(), *mode))
    }
}

/// Explicit composition of the components supported by the Wasmtime adapter.
///
/// Pass this to [`crate::Store::configure_transaction_components`] before
/// instantiation. Build choices must match the linked library. Storage is
/// selected during setup. Checked persistent storage binds its backend, collector and recovery
/// format when created and verifies that binding before reopening.
/// Collector selection is dormant for volatile storage, whose object reclamation
/// remains available through [`crate::Store::transaction_gc`].
#[derive(Clone, Debug)]
pub struct TransactionComponentConfig {
    /// Required build-time choices. Defaults to the actual linked build.
    pub build: TransactionBuildComponents,
    /// Storage and its explicit lifecycle operation.
    pub storage: TransactionStorageConfig,
    /// The persistent collector implementation for checked persistent storage.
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
        if let Some((backend, _, _, mode)) = self.storage.persistent_parts() {
            backend.validate_available()?;
            if let TransactionStorageMode::Create { log_blocks } = mode {
                ensure!(log_blocks > 0, "transaction log capacity must be nonzero");
            }
            self.persistent_collector.validate()?;
            compatibility::validate(self.build, Some(self.persistent_collector))?;
        } else {
            ensure!(
                self.automatic_gc.is_none(),
                "automatic persistent GC requires checked persistent storage"
            );
        }
        if let Some(schedule) = self.automatic_gc {
            schedule.validate(self.persistent_collector)?;
        }
        Ok(())
    }
}

pub(crate) mod bundle;
pub(crate) mod compatibility;
pub(crate) mod derived;
#[cfg(test)]
mod compatibility_golden;
#[cfg(test)]
mod tests;
