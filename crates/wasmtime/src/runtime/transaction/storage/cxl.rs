//! CXL persistent-memory policy: CPU caches are outside the persistent domain;
//! Linux's CXL PMEM region exposes a protected memory-controller domain.
//! CLWB + SFENCE reaches that domain. Power-failure GPF is a platform/device
//! responsibility, not a per-transaction software mailbox command.
use super::*;

/// The CXL persistent-memory policy: implements `PmemPolicy` by qualifying a
/// CXL NVDIMM region whose persistence domain is the memory controller, and
/// by binding the namespace and each device's dirty-shutdown count as the
/// store's recovery identity.
///
/// **Selected by:** compiled in by `transaction-storage-cxl` as `SelectedCxl`;
/// chosen per store at run time by `TransactionStorageConfig::CxlPmem`
/// (`PersistentStorageBackend::CxlPmem`, manifest backend tag 2,
/// `PersistenceMode::RequireCxlPmem`). Linux only. Not a default.
///
/// **Compared with siblings:** stricter than `OptanePmem`. The bus provider
/// must be `CXL`, the domain exactly `memory_controller`, and every mapped
/// DIMM's provider driven by `cxl_nvdimm` (`cxl_topology::validate_cxl_fsdax`).
/// It is the only policy with a recovery identity (`encode_identity`: the
/// namespace UUID, then each device's nonzero serial and dirty-shutdown count,
/// sorted by serial). The identity is written into the module manifest at
/// creation and compared byte for byte on reopen, so a dirty shutdown or a
/// device change since creation refuses recovery. The cost: a platform that
/// exposes no namespace UUID, serial or counter is refused, and every check
/// encodes the identity. `!` refuses every check.
///
/// **State:** stateless marker.
///
/// **Hot path:** no. The checks read sysfs at storage creation and open;
/// persistence cost belongs to the shared `DaxPmemMapping`.
///
/// Manual: M04 4.1 (Media qualification (Optane, CXL)).
pub(super) struct CxlPmem;
impl PmemPolicy for CxlPmem {
    const AVAILABLE: bool = true;
    /// Resolves `path` (walking up to its nearest existing ancestor) to its
    /// device's CXL topology and encodes the identity; any missing or
    /// untrustworthy field is an error, never an empty identity.
    fn recovery_identity(path: &Path) -> Result<Vec<u8>> {
        encode_identity(super::cxl_topology::validate_cxl_path(path)?)
    }
    /// Opens `path`, or its immediate parent (`.` for a bare name) when `path`
    /// does not exist, checks that device's CXL topology and requires an
    /// encodable identity; a missing parent is an error.
    fn preflight_path(path: &Path) -> Result<()> {
        let existing = if path.exists() {
            path
        } else {
            path.parent().unwrap_or_else(|| Path::new("."))
        };
        let file = File::open(existing)
            .with_context(|| format!("CXL PMEM path {}", existing.display()))?;
        let identity = super::cxl_topology::validate_cxl_fsdax(&file, existing)?;
        encode_identity(identity)?;
        Ok(())
    }
    /// The same topology and identity checks on the opened file's device; the
    /// identity is not compared with the manifest here (reopen does that).
    fn validate_mapping(file: &File, path: &Path) -> Result<()> {
        let identity = super::cxl_topology::validate_cxl_fsdax(file, path)?;
        encode_identity(identity)?;
        Ok(())
    }
}

// Bind persistent namespace identity and each device's own counter. Never sum
// counters, accept a missing counter as zero, or reset the baseline on reopen.
fn encode_identity(identity: super::cxl_topology::CxlDeviceIdentity) -> Result<Vec<u8>> {
    let namespace = identity
        .namespace_uuid
        .context("CXL PMEM requires a persistent namespace UUID")?;
    ensure!(
        !namespace.is_empty() && namespace.len() <= 128,
        "invalid CXL namespace UUID"
    );
    ensure!(
        !identity.dirty_shutdown_baseline.is_empty(),
        "CXL PMEM lacks mapped-device shutdown health"
    );
    let mut devices = Vec::new();
    for device in identity.dirty_shutdown_baseline {
        let id = device
            .device_id
            .context("CXL PMEM requires a stable device serial")?;
        let serial = id.parse::<u64>().context("invalid CXL device serial")?;
        ensure!(serial != 0, "CXL PMEM device serial is unknown");
        let count = device
            .count
            .context("CXL PMEM requires usable dirty-shutdown tracking")?;
        ensure!(
            count < u64::from(u32::MAX),
            "CXL PMEM shutdown counter is untrustworthy"
        );
        devices.push((serial, count));
    }
    devices.sort_unstable();
    ensure!(
        devices.windows(2).all(|pair| pair[0].0 != pair[1].0),
        "CXL PMEM device identities are ambiguous"
    );
    let mut bytes = b"cxl-platform-memory-controller-v1\0".to_vec();
    bytes.extend_from_slice(&u32::try_from(namespace.len())?.to_le_bytes());
    bytes.extend_from_slice(namespace.as_bytes());
    bytes.extend_from_slice(&u32::try_from(devices.len())?.to_le_bytes());
    for (id, count) in devices {
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&count.to_le_bytes());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::super::cxl_topology::{
        CxlDeviceIdentity, CxlDirtyShutdownBaseline, CxlPersistenceDomain,
    };
    use super::*;
    fn identity() -> CxlDeviceIdentity {
        CxlDeviceIdentity {
            region_path: "/sys/region-test".into(),
            namespace_uuid: Some("4da4e755-3cd5-4d08-a768-b1cddc34fdc4".into()),
            persistence_domain: CxlPersistenceDomain::MemoryController,
            dirty_shutdown_baseline: vec![CxlDirtyShutdownBaseline {
                dimm_path: "/sys/nmem-test".into(),
                device_id: Some("42".into()),
                count: Some(7),
            }],
        }
    }
    #[test]
    fn recovery_identity_binds_counter_device_and_namespace_not_sysfs_names() -> Result<()> {
        let original = encode_identity(identity())?;
        let mut changed = identity();
        changed.region_path = "/sys/region-new".into();
        changed.dirty_shutdown_baseline[0].dimm_path = "/sys/nmem-new".into();
        assert_eq!(encode_identity(changed)?, original);
        for field in 0..3 {
            let mut changed = identity();
            match field {
                0 => changed.dirty_shutdown_baseline[0].count = Some(8),
                1 => changed.dirty_shutdown_baseline[0].device_id = Some("43".into()),
                _ => changed.namespace_uuid = Some("different-namespace".into()),
            }
            assert_ne!(encode_identity(changed)?, original);
        }
        Ok(())
    }
    #[test]
    fn missing_or_untrustworthy_shutdown_health_is_not_clean() {
        for fault in 0..8 {
            let mut broken = identity();
            match fault {
                0 => broken.namespace_uuid = None,
                1 => broken.dirty_shutdown_baseline[0].device_id = None,
                2 => broken.dirty_shutdown_baseline[0].count = None,
                3 => broken.dirty_shutdown_baseline[0].count = Some(u64::MAX),
                4 => broken.dirty_shutdown_baseline.clear(),
                6 => broken.dirty_shutdown_baseline[0].count = Some(u64::from(u32::MAX)),
                7 => broken.dirty_shutdown_baseline[0].count = Some(u64::from(u32::MAX) + 1),
                _ => broken
                    .dirty_shutdown_baseline
                    .push(broken.dirty_shutdown_baseline[0].clone()),
            }
            assert!(encode_identity(broken).is_err());
        }
    }
}
