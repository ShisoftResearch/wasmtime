//! Storage policy selection. PMEM policies share layout/allocation, not file-I/O
//! durability: their mapped data is persisted by cache writeback and a fence.
use crate::prelude::*;
use crate::runtime::vm::block_region::PersistenceMode;
use std::fs::File;
use std::path::Path;

#[cfg(feature = "transaction-storage-cxl")]
mod cxl;
#[cfg(any(
    feature = "transaction-storage-cxl",
    feature = "transaction-storage-optane"
))]
mod cxl_topology;
#[cfg(feature = "transaction-storage-optane")]
mod optane;

/// The device checks of a native PMEM policy. A policy whose feature is off
/// is `!`, which refuses every check.
///
/// Implemented by `OptanePmem` (`storage/optane.rs`) and `CxlPmem`
/// (`storage/cxl.rs`), selected as `SelectedOptane` and `SelectedCxl`, and by
/// `!`. Only `PersistentStorageBackend` calls it, after
/// `validate_available` has refused a medium whose policy is not compiled
/// in; `FileBacked` storage has no policy. Callers of those methods: `Store`
/// storage setup (`preflight_path`), the DAX mapping constructors
/// (`validate_mapping`) and the checked-module manifest
/// (`create_recovery_identity`, `verify_recovery_identity`). What each
/// policy checks: M04 4.1, media qualification.
///
/// One policy per native medium, in its own `storage/<name>.rs` declared
/// once under its `transaction-storage-<name>` feature and named by a
/// `Selected*` alias here; `PersistentStorageBackend` dispatches to the
/// aliases. The checks are all a medium adds: every native medium shares the
/// DAX region format and `DaxPmemMapping` (fsdax file, `MAP_SYNC` mapping,
/// CLWB/SFENCE persistence). A policy must fail closed: anything it cannot
/// positively qualify is an error, never a fallback.
///
/// # Implementing
///
/// Provide a unit type in `storage/<name>.rs` with `AVAILABLE = true` and the
/// three checks, a `Selected<Name>` alias (`!` in its `_` arm), and a
/// `PersistentStorageBackend` variant that dispatches to the alias. Checklist: component manual M04 4.11 steps 1 and 2.
trait PmemPolicy {
    /// The policy is compiled into this build: `true` for every real
    /// policy, `false` only for `!`. Read by
    /// `PersistentStorageBackend::validate_available`, which refuses the
    /// medium (`requires transaction-storage-<name>`) when it is `false`, so
    /// no check of `!` runs in practice.
    const AVAILABLE: bool;
    /// Qualify `path` before any storage is created or opened
    /// (`Store` storage setup, after the manifest paths are validated, and on
    /// reopen after the manifest is verified): open
    /// the path, or its immediate parent (`.` for a bare name) when the path
    /// does not exist yet, and check that it lies on a medium of this kind
    /// (device topology). A missing parent is an error: neither policy walks
    /// further up. Must not create or change anything.
    fn preflight_path(path: &Path) -> Result<()>;
    /// Qualify the file actually opened for the mapping (`file`, at `path`),
    /// after the shared fsdax check and before the storage is used, on
    /// creation (before the file is mapped) and on every reopen (after it is
    /// mapped, before the execution owner claims it): the open file
    /// descriptor is the authority, so a path swapped after preflight is
    /// still refused. An `Err` aborts the open (on creation the new file is
    /// removed).
    fn validate_mapping(file: &File, path: &Path) -> Result<()>;
    /// The device identity that recovery must find unchanged: the bytes
    /// written into the checked-module manifest when storage is created
    /// (`create_recovery_identity`) and compared byte for byte on reopen
    /// (`verify_recovery_identity`; a change refuses recovery). CXL binds the
    /// namespace UUID and each device's serial and dirty-shutdown count.
    /// Only the CXL arm calls it: `create_recovery_identity` returns an empty
    /// identity for Optane without asking the policy, so
    /// `OptanePmem::recovery_identity` (also empty) is never called.
    fn recovery_identity(path: &Path) -> Result<Vec<u8>>;
}

/// A native PMEM policy that is not compiled into this build: `!`, never a
/// value. Selected as `SelectedOptane` or `SelectedCxl` in the `_` arm, when
/// `transaction-storage-optane` or `-cxl` is off. `AVAILABLE` is false, so
/// `validate_available` refuses the medium before any check runs; the checks
/// refuse too, as a fail-closed backstop.
impl PmemPolicy for ! {
    const AVAILABLE: bool = false;
    fn preflight_path(_: &Path) -> Result<()> {
        bail!("selected persistent memory backend is not compiled")
    }
    fn validate_mapping(_: &File, _: &Path) -> Result<()> {
        bail!("a native PMEM mapping requires an enabled PMEM backend")
    }
    fn recovery_identity(_: &Path) -> Result<Vec<u8>> {
        bail!("CXL PMEM backend is not compiled")
    }
}

// The native PMEM policies of this build: each medium is compiled in by its
// own feature, and `!` (refusing every open) stands in otherwise, so no arm
// is an error.
cfg_select! {
    feature = "transaction-storage-optane" => {
        /// The Optane policy under `transaction-storage-optane`: `OptanePmem`.
        /// Without the feature the `_` arm selects `!`, which refuses every check.
        type SelectedOptane = optane::OptanePmem;
    }
    _ => {
        /// The Optane policy without `transaction-storage-optane`: `!`, so
        /// `validate_available` refuses `PersistentStorageBackend::OptanePmem`.
        /// The feature arm selects `OptanePmem`.
        type SelectedOptane = !;
    }
}
cfg_select! {
    feature = "transaction-storage-cxl" => {
        /// The CXL policy under `transaction-storage-cxl`: `CxlPmem`. Without
        /// the feature the `_` arm selects `!`, which refuses every check.
        type SelectedCxl = cxl::CxlPmem;
    }
    _ => {
        /// The CXL policy without `transaction-storage-cxl`: `!`, so
        /// `validate_available` refuses `PersistentStorageBackend::CxlPmem`.
        /// The feature arm selects `CxlPmem`.
        type SelectedCxl = !;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PersistentStorageBackend {
    FileBacked,
    OptanePmem,
    CxlPmem,
}

impl PersistentStorageBackend {
    pub(crate) fn tag(self) -> u8 {
        match self {
            Self::FileBacked => 0,
            Self::OptanePmem => 1,
            Self::CxlPmem => 2,
        }
    }
    pub(crate) fn validate_available(self) -> Result<()> {
        match self {
            Self::FileBacked => Ok(()),
            Self::OptanePmem => {
                ensure!(
                    SelectedOptane::AVAILABLE,
                    "Optane PMEM backend requires transaction-storage-optane"
                );
                ensure!(
                    cfg!(target_os = "linux"),
                    "Optane PMEM requires Linux fsdax"
                );
                Ok(())
            }
            Self::CxlPmem => {
                ensure!(
                    SelectedCxl::AVAILABLE,
                    "CXL PMEM backend requires transaction-storage-cxl"
                );
                ensure!(cfg!(target_os = "linux"), "CXL PMEM requires Linux fsdax");
                Ok(())
            }
        }
    }
    pub(crate) fn preflight_path(self, path: &Path) -> Result<()> {
        let _ = path; // Also compiled when both native policies are disabled.
        self.validate_available()?;
        match self {
            Self::FileBacked => Ok(()),
            Self::OptanePmem => SelectedOptane::preflight_path(path),
            Self::CxlPmem => SelectedCxl::preflight_path(path),
        }
    }
    pub(crate) fn validate_mapping(self, file: &File, path: &Path) -> Result<()> {
        let _ = (file, path);
        self.validate_available()?;
        match self {
            Self::OptanePmem => SelectedOptane::validate_mapping(file, path),
            Self::CxlPmem => SelectedCxl::validate_mapping(file, path),
            Self::FileBacked => bail!("a native PMEM mapping requires an enabled PMEM backend"),
        }
    }
    pub(crate) fn create_recovery_identity(self, path: &Path) -> Result<Vec<u8>> {
        let _ = path;
        self.validate_available()?;
        match self {
            Self::CxlPmem => SelectedCxl::recovery_identity(path),
            Self::FileBacked | Self::OptanePmem => Ok(Vec::new()),
        }
    }
    pub(crate) fn verify_recovery_identity(self, path: &Path, baseline: &[u8]) -> Result<()> {
        let current = self.create_recovery_identity(path)?;
        ensure!(
            current == baseline,
            "persistent storage identity or CXL dirty-shutdown count changed; recovery is refused"
        );
        Ok(())
    }
    pub(crate) fn persistence_mode(self) -> Result<PersistenceMode> {
        self.validate_available()?;
        match self {
            Self::OptanePmem => Ok(PersistenceMode::RequireDaxPmem),
            Self::CxlPmem => Ok(PersistenceMode::RequireCxlPmem),
            Self::FileBacked => bail!("file-backed persistence is not native PMEM"),
        }
    }
}
