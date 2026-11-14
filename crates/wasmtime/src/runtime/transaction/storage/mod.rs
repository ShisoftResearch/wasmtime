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
                    cfg!(feature = "transaction-storage-optane"),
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
                    cfg!(feature = "transaction-storage-cxl"),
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
            #[cfg(feature = "transaction-storage-optane")]
            Self::OptanePmem => optane::OptanePmem::preflight_path(path),
            #[cfg(feature = "transaction-storage-cxl")]
            Self::CxlPmem => cxl::CxlPmem::preflight_path(path),
            #[cfg(not(all(
                feature = "transaction-storage-optane",
                feature = "transaction-storage-cxl"
            )))]
            _ => bail!("selected persistent memory backend is not compiled"),
        }
    }
    pub(crate) fn validate_mapping(self, file: &File, path: &Path) -> Result<()> {
        let _ = (file, path);
        self.validate_available()?;
        match self {
            #[cfg(feature = "transaction-storage-optane")]
            Self::OptanePmem => optane::OptanePmem::validate_mapping(file, path),
            #[cfg(feature = "transaction-storage-cxl")]
            Self::CxlPmem => cxl::CxlPmem::validate_mapping(file, path),
            _ => bail!("a native PMEM mapping requires an enabled PMEM backend"),
        }
    }
    pub(crate) fn create_recovery_identity(self, path: &Path) -> Result<Vec<u8>> {
        let _ = path;
        self.validate_available()?;
        match self {
            #[cfg(feature = "transaction-storage-cxl")]
            Self::CxlPmem => cxl::CxlPmem::recovery_identity(path),
            #[cfg(not(feature = "transaction-storage-cxl"))]
            Self::CxlPmem => bail!("CXL PMEM backend is not compiled"),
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
