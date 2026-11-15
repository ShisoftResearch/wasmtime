//! CXL PMEM identity validation, separate from filesystem DAX validation.
//!
//! FD entry points qualify topology only and accept parent-directory FDs for
//! preflight of nonexistent files. Before mapping, the caller must enforce
//! `ensure_fsdax_file` and revalidate topology on the actual opened file FD. This
//! module does not establish STATX_ATTR_DAX or MAP_SYNC support. The path is only
//! diagnostic: device identity comes from the supplied FD's st_dev. The caller
//! must exclude platform reconfiguration/hotplug for the mapping lifetime;
//! sysfs inspection is a snapshot, not a TOCTOU or exclusive-ownership guarantee.

use crate::prelude::*;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CxlPersistenceDomain {
    MemoryController,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CxlDirtyShutdownBaseline {
    /// Diagnostic only; sysfs names are not stable recovery identities.
    pub(crate) dimm_path: PathBuf,
    /// Canonical decimal serial from cxl/id, absent when not exposed.
    pub(crate) device_id: Option<String>,
    /// None means the kernel does not expose a counter, not zero shutdowns.
    pub(crate) count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CxlDeviceIdentity {
    /// Diagnostic only; region numbering can change across boots.
    pub(crate) region_path: PathBuf,
    /// Persistent namespace UUID from namespace/uuid; never derived from a path.
    pub(crate) namespace_uuid: Option<String>,
    pub(crate) persistence_domain: CxlPersistenceDomain,
    /// Per mapped DIMM; never combine counters from different devices.
    /// These are observations only and do not authorize disaster repair.
    pub(crate) dirty_shutdown_baseline: Vec<CxlDirtyShutdownBaseline>,
}

/// Qualify CXL topology using `file.metadata().dev()`, including directory FDs.
/// This is topology-only preflight; actual-file DAX validation belongs to mapping.
/// No configurable production sysfs root or environment override is accepted.
pub(crate) fn validate_cxl_fsdax(file: &File, path: &Path) -> Result<CxlDeviceIdentity> {
    #[cfg(target_os = "linux")]
    {
        let metadata = file.metadata()?;
        let (major, minor) = metadata_device(&metadata)?;
        identity_from_sysfs(Path::new("/sys"), major, minor).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("CXL PMEM identity for {}: {e}", path.display()),
            )
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, path);
        Err(io::Error::new(
            ErrorKind::Unsupported,
            "CXL PMEM requires Linux sysfs",
        ))
    }
}

/// Qualify Intel NFIT topology from an FD, including parent-directory FDs.
/// This does not check file type or DAX; mapping validates the actual file FD.
/// Intel vendor evidence identifies the supported Intel NFIT profile; it is not
/// a hardware model attestation or a platform persistence guarantee.
pub(crate) fn validate_optane_fsdax(file: &File, path: &Path) -> Result<()> {
    let metadata = file.metadata()?;
    let (major, minor) = metadata_device(&metadata)?;
    optane_from_sysfs(Path::new("/sys"), major, minor).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("Optane PMEM identity for {}: {e}", path.display()),
        )
    })
}

/// Topology preflight only. A missing target uses its nearest existing parent.
/// Revalidate the final open file and enforce fsdax when creating the mapping.
pub(crate) fn validate_cxl_path(path: &Path) -> Result<CxlDeviceIdentity> {
    let (major, minor) = path_device(path)?;
    identity_from_sysfs(Path::new("/sys"), major, minor)
}

/// Intel NFIT topology preflight; does not establish DAX for a future file.
pub(crate) fn validate_optane_path(path: &Path) -> Result<()> {
    let (major, minor) = path_device(path)?;
    optane_from_sysfs(Path::new("/sys"), major, minor)
}

fn metadata_device(metadata: &fs::Metadata) -> Result<(u64, u64)> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let dev = metadata.dev();
        Ok((
            ((dev >> 8) & 0xfff) | ((dev >> 32) & 0xfffff000),
            (dev & 0xff) | ((dev >> 12) & 0xffffff00),
        ))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = metadata;
        Err(io::Error::new(
            ErrorKind::Unsupported,
            "PMEM topology requires Linux sysfs",
        ))
    }
}

fn path_device(path: &Path) -> Result<(u64, u64)> {
    let absolute = std::path::absolute(path)?;
    let mut candidate = absolute.as_path();
    loop {
        match fs::metadata(candidate) {
            Ok(metadata) => {
                if candidate != absolute && !metadata.is_dir() {
                    return Err(invalid("PMEM path ancestor is not a directory"));
                }
                return metadata_device(&metadata);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // Do not silently walk past dangling symlinks.
                match fs::symlink_metadata(candidate) {
                    Ok(_) => return Err(e),
                    Err(link_error) if link_error.kind() == ErrorKind::NotFound => {}
                    Err(link_error) => return Err(link_error),
                }
                candidate = candidate.parent().ok_or(e)?;
            }
            Err(e) => return Err(e),
        }
    }
}

fn optane_from_sysfs(root: &Path, major: u64, minor: u64) -> Result<()> {
    let topology = probe_identity(root, major, minor)?;
    if topology.provider != "ACPI.NFIT" {
        return Err(invalid(
            "Optane requires ACPI.NFIT provider; CXL is unsupported",
        ));
    }
    if !matches!(
        topology.persistence_domain.as_str(),
        "memory_controller" | "cpu_cache"
    ) {
        return Err(invalid("unknown Intel NFIT persistence domain"));
    }
    for dimm in topology.dimms {
        let vendor = attribute(&dimm.join("nfit/vendor"))?;
        // NFIT reports the DIMM's JEDEC manufacturer id. Intel Optane DC
        // persistent memory modules report 0x8089 (observed on the Optane test
        // server, `ndctl list -D`); 0x8086 is Intel's PCI vendor id and is kept
        // for platforms whose NFIT reports that instead.
        if !matches!(vendor.as_str(), "0x8089" | "0x8086") || dimm.join("cxl").try_exists()? {
            return Err(invalid(
                "Optane requires Intel NFIT vendor 0x8089 or 0x8086 on every DIMM",
            ));
        }
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.into())
}

fn attribute(path: &Path) -> Result<String> {
    fs::read_to_string(path)
        .map(|s| s.trim().to_owned())
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

// Missing/empty identity attributes remain unavailable, never synthetic IDs.
// Other read errors fail closed instead of hiding an inaccessible identity.
fn optional_attribute(path: &Path) -> Result<Option<String>> {
    match attribute(path) {
        Ok(value) if value.is_empty() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn resolve(root: &Path, path: &Path) -> Result<PathBuf> {
    let resolved = fs::canonicalize(path)?;
    if !resolved.starts_with(root) {
        return Err(invalid("sysfs link escapes sysfs root"));
    }
    Ok(resolved)
}

fn device_name(name: &str) -> Result<&str> {
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err(invalid("invalid sysfs device name"));
    }
    Ok(name)
}

struct PmemTopology {
    region_path: PathBuf,
    namespace_path: PathBuf,
    provider: String,
    persistence_domain: String,
    dimms: Vec<PathBuf>,
}

// The root parameter is private and exists only for deterministic fixtures.
fn probe_identity(root: &Path, major: u64, minor: u64) -> Result<PmemTopology> {
    let root = fs::canonicalize(root)?;
    let mut block = resolve(&root, &root.join(format!("dev/block/{major}:{minor}")))?;
    if block.join("partition").try_exists()? {
        block = block
            .parent()
            .ok_or_else(|| invalid("partition has no disk"))?
            .to_owned();
    }
    let device = resolve(&root, &block.join("device"))?;
    let driver = resolve(&root, &device.join("driver"))?;
    if driver.file_name().and_then(|s| s.to_str()) != Some("nd_pmem") {
        return Err(invalid("block device is not driven by nd_pmem"));
    }
    // In fsdax memory mode the disk's parent can be a PFN personality device;
    // its namespace attribute names the namespace, which is a sibling in sysfs.
    let namespace = if device.join("namespace").try_exists()? {
        let name = attribute(&device.join("namespace"))?;
        resolve(
            &root,
            &root.join("bus/nd/devices").join(device_name(&name)?),
        )?
    } else {
        device.clone()
    };
    // UAPI linux/ndctl.h: ND_DEVICE_NAMESPACE_PMEM = 5; region nstype
    // reports namespace type, not ND_DEVICE_REGION_PMEM (2).
    if attribute(&namespace.join("modalias"))? != "nd:t5" {
        return Err(invalid("namespace is not persistent memory (nd:t5)"));
    }
    let mode = attribute(&namespace.join("mode"))?;
    if mode != "memory" && mode != "raw" {
        return Err(invalid(
            "namespace is not a filesystem-capable PMEM namespace",
        ));
    }
    let region = namespace
        .parent()
        .ok_or_else(|| invalid("namespace has no region"))?;
    if device != namespace && device.parent() != Some(region) {
        return Err(invalid("PFN and namespace belong to different regions"));
    }
    if attribute(&region.join("nstype"))? != "5" {
        return Err(invalid("NVDIMM region is not persistent memory"));
    }
    let bus = region
        .parent()
        .ok_or_else(|| invalid("region has no NVDIMM bus"))?;
    let mappings: usize = attribute(&region.join("mappings"))?
        .parse()
        .map_err(|_| invalid("invalid region mapping count"))?;
    // Linux exposes mapping0..mapping31; reject empty or uninspectable mappings.
    if mappings == 0 || mappings > 32 {
        return Err(invalid("unsupported region mapping count"));
    }
    let mut dimms = Vec::new();
    for index in 0..mappings {
        let mapping = attribute(&region.join(format!("mapping{index}")))?;
        let name = device_name(mapping.split(',').next().unwrap_or(""))?;
        let dimm = resolve(&root, &root.join("bus/nd/devices").join(name))?;
        if dimm.parent() != Some(bus) {
            return Err(invalid("mapped DIMM belongs to a different NVDIMM bus"));
        }
        dimms.push(dimm);
    }
    Ok(PmemTopology {
        region_path: region.to_owned(),
        namespace_path: namespace.clone(),
        provider: attribute(&bus.join("provider"))?,
        persistence_domain: attribute(&region.join("persistence_domain"))?,
        dimms,
    })
}

fn identity_from_sysfs(root: &Path, major: u64, minor: u64) -> Result<CxlDeviceIdentity> {
    let root = fs::canonicalize(root)?;
    let topology = probe_identity(&root, major, minor)?;
    if topology.provider != "CXL" {
        return Err(invalid("NVDIMM bus provider is not CXL"));
    }
    if topology.persistence_domain != "memory_controller" {
        return Err(invalid("CXL requires memory_controller persistence_domain"));
    }
    let namespace_uuid = optional_attribute(&topology.namespace_path.join("uuid"))?;
    let mut baselines = Vec::new();
    for dimm in topology.dimms {
        let provider = attribute(&dimm.join("cxl/provider"))?;
        let provider = resolve(
            &root,
            &root.join("bus/cxl/devices").join(device_name(&provider)?),
        )?;
        let driver = resolve(&root, &provider.join("driver"))?;
        if driver != root.join("bus/cxl/drivers/cxl_nvdimm") {
            return Err(invalid("mapped DIMM provider is not driven by cxl_nvdimm"));
        }
        let count = match attribute(&dimm.join("cxl/dirty_shutdown")) {
            Ok(value) => Some(
                value
                    .parse()
                    .map_err(|_| invalid("invalid CXL dirty_shutdown count"))?,
            ),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let device_id = optional_attribute(&dimm.join("cxl/id"))?
            .map(|value| {
                value
                    .parse::<u64>()
                    .map(|serial| serial.to_string())
                    .map_err(|_| invalid("invalid CXL device serial"))
            })
            .transpose()?;
        baselines.push(CxlDirtyShutdownBaseline {
            dimm_path: dimm,
            device_id,
            count,
        });
    }
    Ok(CxlDeviceIdentity {
        region_path: topology.region_path,
        namespace_uuid,
        persistence_domain: CxlPersistenceDomain::MemoryController,
        dirty_shutdown_baseline: baselines,
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Fixture {
        root: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "cxl-topology-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let f = Self { root };
            for dir in [
                "bus/nd/devices",
                "bus/cxl/devices",
                "bus/cxl/drivers/cxl_nvdimm",
                "bus/nd/drivers/nd_pmem",
                "dev/block",
                "devices/bridge/ndbus7/region42/namespace42.3/block/pmem19",
                "devices/bridge/ndbus7/nmem8/cxl",
                "devices/cxl/mem9/pmem9",
            ] {
                fs::create_dir_all(f.root.join(dir)).unwrap();
            }
            f.write("devices/bridge/ndbus7/provider", "CXL\n");
            f.write("devices/bridge/ndbus7/region42/nstype", "5\n");
            f.write(
                "devices/bridge/ndbus7/region42/persistence_domain",
                "memory_controller\n",
            );
            f.write("devices/bridge/ndbus7/region42/mappings", "1\n");
            f.write(
                "devices/bridge/ndbus7/region42/mapping0",
                "nmem8,0,1073741824,0\n",
            );
            f.write(
                "devices/bridge/ndbus7/region42/namespace42.3/modalias",
                "nd:t5\n",
            );
            f.write(
                "devices/bridge/ndbus7/region42/namespace42.3/mode",
                "memory\n",
            );
            f.write("devices/bridge/ndbus7/nmem8/cxl/provider", "pmem9\n");
            f.link(
                "devices/bridge/ndbus7/region42/namespace42.3",
                "bus/nd/devices/namespace42.3",
            );
            f.link("devices/bridge/ndbus7/nmem8", "bus/nd/devices/nmem8");
            f.link("devices/cxl/mem9/pmem9", "bus/cxl/devices/pmem9");
            f.link(
                "bus/cxl/drivers/cxl_nvdimm",
                "devices/cxl/mem9/pmem9/driver",
            );
            f.link(
                "bus/nd/drivers/nd_pmem",
                "devices/bridge/ndbus7/region42/namespace42.3/driver",
            );
            f.link(
                "devices/bridge/ndbus7/region42/namespace42.3",
                "devices/bridge/ndbus7/region42/namespace42.3/block/pmem19/device",
            );
            f.link(
                "devices/bridge/ndbus7/region42/namespace42.3/block/pmem19",
                "dev/block/259:7",
            );
            f
        }
        fn write(&self, path: &str, value: &str) {
            fs::write(self.root.join(path), value).unwrap();
        }
        fn link(&self, target: &str, path: &str) {
            symlink(self.root.join(target), self.root.join(path)).unwrap();
        }
        fn validate(&self) -> Result<CxlDeviceIdentity> {
            identity_from_sysfs(&self.root, 259, 7)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn optane_requires_intel_nfit_and_rejects_cxl() {
        let f = Fixture::new();
        assert!(optane_from_sysfs(&f.root, 259, 7).is_err());
        f.write("devices/bridge/ndbus7/provider", "ACPI.NFIT");
        fs::remove_dir_all(f.root.join("devices/bridge/ndbus7/nmem8/cxl")).unwrap();
        fs::create_dir(f.root.join("devices/bridge/ndbus7/nmem8/nfit")).unwrap();
        assert!(optane_from_sysfs(&f.root, 259, 7).is_err());
        f.write("devices/bridge/ndbus7/nmem8/nfit/vendor", "0x1234");
        assert!(optane_from_sysfs(&f.root, 259, 7).is_err());
        f.write("devices/bridge/ndbus7/nmem8/nfit/vendor", "0x8086\n");
        assert!(optane_from_sysfs(&f.root, 259, 7).is_ok());
        // Real Optane DCPMM modules report the JEDEC Intel id.
        f.write("devices/bridge/ndbus7/nmem8/nfit/vendor", "0x8089\n");
        assert!(optane_from_sysfs(&f.root, 259, 7).is_ok());
        assert!(f.validate().is_err());
        f.write(
            "devices/bridge/ndbus7/region42/persistence_domain",
            "cpu_cache",
        );
        assert!(optane_from_sysfs(&f.root, 259, 7).is_ok());
        f.write(
            "devices/bridge/ndbus7/region42/persistence_domain",
            "unknown",
        );
        assert!(optane_from_sysfs(&f.root, 259, 7).is_err());
    }

    #[test]
    fn optane_checks_every_mapping() {
        let f = Fixture::new();
        f.write("devices/bridge/ndbus7/provider", "ACPI.NFIT");
        fs::remove_dir_all(f.root.join("devices/bridge/ndbus7/nmem8/cxl")).unwrap();
        fs::create_dir(f.root.join("devices/bridge/ndbus7/nmem8/nfit")).unwrap();
        f.write("devices/bridge/ndbus7/nmem8/nfit/vendor", "0x8086");
        f.write("devices/bridge/ndbus7/region42/mappings", "2");
        f.write(
            "devices/bridge/ndbus7/region42/mapping1",
            "nmem12,0,1073741824,1",
        );
        fs::create_dir_all(f.root.join("devices/bridge/ndbus7/nmem12/nfit")).unwrap();
        f.link("devices/bridge/ndbus7/nmem12", "bus/nd/devices/nmem12");
        f.write("devices/bridge/ndbus7/nmem12/nfit/vendor", "0x1234");
        assert!(optane_from_sysfs(&f.root, 259, 7).is_err());
        f.write("devices/bridge/ndbus7/nmem12/nfit/vendor", "0x8086");
        assert!(optane_from_sysfs(&f.root, 259, 7).is_ok());
    }

    #[test]
    fn missing_target_preflight_uses_existing_parent() {
        let f = Fixture::new();
        assert_eq!(
            path_device(&f.root.join("missing/nested/file")).unwrap(),
            metadata_device(&fs::metadata(&f.root).unwrap()).unwrap()
        );
        symlink("absent", f.root.join("dangling")).unwrap();
        assert!(path_device(&f.root.join("dangling")).is_err());
        f.write("regular", "data");
        assert!(path_device(&f.root.join("regular/child")).is_err());
    }

    #[test]
    fn stable_namespace_and_dimm_identity() {
        let f = Fixture::new();
        let missing = f.validate().unwrap();
        assert_eq!(missing.namespace_uuid, None);
        assert_eq!(missing.dirty_shutdown_baseline[0].device_id, None);
        assert_eq!(missing.dirty_shutdown_baseline[0].count, None);
        f.write(
            "devices/bridge/ndbus7/region42/namespace42.3/uuid",
            "8b7531e8-298f-4bf3-8edf-3a9e93ddc98b\n",
        );
        f.write(
            "devices/bridge/ndbus7/nmem8/cxl/id",
            "18446744073709551615\n",
        );
        let present = f.validate().unwrap();
        assert_eq!(
            present.namespace_uuid.as_deref(),
            Some("8b7531e8-298f-4bf3-8edf-3a9e93ddc98b")
        );
        assert_eq!(
            present.dirty_shutdown_baseline[0].device_id.as_deref(),
            Some("18446744073709551615")
        );
        assert_eq!(present.dirty_shutdown_baseline[0].count, None);
        f.write("devices/bridge/ndbus7/nmem8/cxl/id", "0");
        f.write("devices/bridge/ndbus7/nmem8/cxl/dirty_shutdown", "0");
        let zero = f.validate().unwrap();
        assert_eq!(
            zero.dirty_shutdown_baseline[0].device_id.as_deref(),
            Some("0")
        );
        assert_eq!(zero.dirty_shutdown_baseline[0].count, Some(0));
        f.write("devices/bridge/ndbus7/nmem8/cxl/id", "unknown");
        assert!(f.validate().is_err());
        f.write("devices/bridge/ndbus7/nmem8/cxl/id", "\n");
        f.write("devices/bridge/ndbus7/region42/namespace42.3/uuid", "\n");
        let empty = f.validate().unwrap();
        assert_eq!(empty.namespace_uuid, None);
        assert_eq!(empty.dirty_shutdown_baseline[0].device_id, None);
    }

    #[test]
    fn cxl_pmem_without_counter() {
        let f = Fixture::new();
        let id = f.validate().unwrap();
        assert_eq!(
            id.region_path,
            f.root.join("devices/bridge/ndbus7/region42")
        );
        assert_eq!(
            id.persistence_domain,
            CxlPersistenceDomain::MemoryController
        );
        assert_eq!(id.dirty_shutdown_baseline[0].count, None);
    }
    #[test]
    fn dirty_shutdown_is_an_optional_baseline() {
        let f = Fixture::new();
        f.write("devices/bridge/ndbus7/nmem8/cxl/dirty_shutdown", "17\n");
        assert_eq!(
            f.validate().unwrap().dirty_shutdown_baseline[0].count,
            Some(17)
        );
        f.write("devices/bridge/ndbus7/nmem8/cxl/dirty_shutdown", "unknown");
        assert!(f.validate().is_err());
    }
    #[test]
    fn optane_rejected() {
        let f = Fixture::new();
        f.write("devices/bridge/ndbus7/provider", "ACPI.NFIT");
        assert!(f.validate().is_err());
    }
    #[test]
    fn persistence_domain_fails_closed() {
        let f = Fixture::new();
        for value in ["cpu_cache", "", "unknown"] {
            f.write("devices/bridge/ndbus7/region42/persistence_domain", value);
            assert!(f.validate().is_err());
        }
        fs::remove_file(
            f.root
                .join("devices/bridge/ndbus7/region42/persistence_domain"),
        )
        .unwrap();
        assert!(f.validate().is_err());
    }
    #[test]
    fn volatile_and_devdax_rejected() {
        let f = Fixture::new();
        f.write("devices/bridge/ndbus7/region42/nstype", "4");
        assert!(f.validate().is_err());
        f.write("devices/bridge/ndbus7/region42/nstype", "5");
        f.write("devices/bridge/ndbus7/region42/namespace42.3/mode", "dax");
        assert!(f.validate().is_err());
        f.write(
            "devices/bridge/ndbus7/region42/namespace42.3/mode",
            "memory",
        );
        f.write(
            "devices/bridge/ndbus7/region42/namespace42.3/modalias",
            "nd:t4",
        );
        assert!(f.validate().is_err());
    }
    #[test]
    fn partition_ascends_to_disk() {
        let f = Fixture::new();
        let disk = "devices/bridge/ndbus7/region42/namespace42.3/block/pmem19";
        fs::create_dir(f.root.join(disk).join("pmem19p2")).unwrap();
        f.write(&format!("{disk}/pmem19p2/partition"), "2");
        f.link(&format!("{disk}/pmem19p2"), "dev/block/259:8");
        assert_eq!(
            identity_from_sysfs(&f.root, 259, 8).unwrap(),
            f.validate().unwrap()
        );
    }
    #[test]
    fn pfn_personality_resolves_namespace() {
        let f = Fixture::new();
        let pfn = "devices/bridge/ndbus7/region42/pfn42.1";
        fs::create_dir_all(f.root.join(pfn).join("block/pmem23")).unwrap();
        f.write(&format!("{pfn}/namespace"), "namespace42.3");
        f.link("bus/nd/drivers/nd_pmem", &format!("{pfn}/driver"));
        f.link(pfn, &format!("{pfn}/block/pmem23/device"));
        f.link(&format!("{pfn}/block/pmem23"), "dev/block/259:9");
        assert_eq!(
            identity_from_sysfs(&f.root, 259, 9).unwrap(),
            f.validate().unwrap()
        );
    }
    #[test]
    fn every_mapped_dimm_must_be_cxl() {
        let f = Fixture::new();
        f.write("devices/bridge/ndbus7/region42/mappings", "2");
        f.write(
            "devices/bridge/ndbus7/region42/mapping1",
            "nmem12,0,1073741824,1",
        );
        fs::create_dir_all(f.root.join("devices/bridge/ndbus7/nmem12/cxl")).unwrap();
        f.link("devices/bridge/ndbus7/nmem12", "bus/nd/devices/nmem12");
        assert!(f.validate().is_err());
        f.write("devices/bridge/ndbus7/nmem12/cxl/provider", "pmem9");
        assert_eq!(f.validate().unwrap().dirty_shutdown_baseline.len(), 2);
        f.write("devices/bridge/ndbus7/nmem12/cxl/provider", "../pmem9");
        assert!(f.validate().is_err());
    }
    #[test]
    fn missing_mappings_and_unbound_provider_rejected() {
        let f = Fixture::new();
        for value in ["0", "33", "garbage", "2"] {
            f.write("devices/bridge/ndbus7/region42/mappings", value);
            assert!(f.validate().is_err());
        }
        f.write("devices/bridge/ndbus7/region42/mappings", "1");
        fs::remove_file(f.root.join("devices/cxl/mem9/pmem9/driver")).unwrap();
        assert!(f.validate().is_err());
    }
    #[test]
    fn wrong_driver_and_foreign_dimm_rejected() {
        let f = Fixture::new();
        fs::remove_file(f.root.join("devices/cxl/mem9/pmem9/driver")).unwrap();
        f.link("bus/nd/drivers/nd_pmem", "devices/cxl/mem9/pmem9/driver");
        assert!(f.validate().is_err());
        fs::remove_file(f.root.join("devices/cxl/mem9/pmem9/driver")).unwrap();
        f.link(
            "bus/cxl/drivers/cxl_nvdimm",
            "devices/cxl/mem9/pmem9/driver",
        );
        fs::create_dir_all(f.root.join("devices/other/ndbus8/nmem8")).unwrap();
        fs::remove_file(f.root.join("bus/nd/devices/nmem8")).unwrap();
        f.link("devices/other/ndbus8/nmem8", "bus/nd/devices/nmem8");
        assert!(f.validate().is_err());
    }

    #[test]
    fn ordinary_filesystem_has_no_nd_pmem_identity() {
        let f = Fixture::new();
        assert!(identity_from_sysfs(&f.root, 8, 0).is_err());
        // Even an identity-valid fixture says nothing about STATX_ATTR_DAX;
        // that check is explicitly delegated to the caller on the open fd.
        assert!(f.validate().is_ok());
    }
}
