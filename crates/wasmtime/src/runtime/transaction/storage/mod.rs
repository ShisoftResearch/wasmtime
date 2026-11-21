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
/// is [`UnavailablePmem`].
trait PmemPolicy {
    /// The policy is compiled into this build.
    const AVAILABLE: bool;
    fn preflight_path(path: &Path) -> Result<()>;
    fn validate_mapping(file: &File, path: &Path) -> Result<()>;
    /// The device identity that recovery must find unchanged.
    fn recovery_identity(path: &Path) -> Result<Vec<u8>>;
}

/// A native PMEM policy that is not compiled into this build.
#[allow(dead_code, reason = "unused when every PMEM policy is compiled in")]
struct UnavailablePmem;
impl PmemPolicy for UnavailablePmem {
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

#[cfg(feature = "transaction-storage-optane")]
type SelectedOptane = optane::OptanePmem;
#[cfg(not(feature = "transaction-storage-optane"))]
type SelectedOptane = UnavailablePmem;
#[cfg(feature = "transaction-storage-cxl")]
type SelectedCxl = cxl::CxlPmem;
#[cfg(not(feature = "transaction-storage-cxl"))]
type SelectedCxl = UnavailablePmem;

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
