//! Direct-attached Optane PMEM policy, selected independently from CXL PMEM.
//! Both use the common DAX region format; device qualification and the durable
//! backend binding distinguish their persistence contracts.
use super::*;

/// The direct-attached Intel Optane PMEM policy: implements `PmemPolicy` by
/// qualifying a path or an opened file as lying on an Intel NFIT pmem device.
///
/// **Selected by:** compiled in by `transaction-storage-optane` as
/// `SelectedOptane`; chosen per store at run time by
/// `TransactionStorageConfig::OptanePmem` (`PersistentStorageBackend::OptanePmem`,
/// manifest backend tag 1, `PersistenceMode::RequireDaxPmem`). Linux only
/// (`validate_available`). Not a default.
///
/// **Compared with siblings:** `CxlPmem` requires a CXL bus, exactly the
/// `memory_controller` domain and a recovery identity. Optane requires
/// provider `ACPI.NFIT`, accepts a `memory_controller` or `cpu_cache`
/// persistence domain, and requires NFIT vendor `0x8089` or `0x8086` and no
/// `cxl` child on every DIMM (`cxl_topology::validate_optane_fsdax`). It
/// binds no recovery identity, so reopen compares no device serial or
/// dirty-shutdown count. `!` refuses every check. All share the DAX region
/// format, `DaxPmemMapping` and CLWB/SFENCE persistence.
///
/// **State:** stateless marker.
///
/// **Hot path:** no. The checks read sysfs at storage creation and open;
/// persistence cost belongs to the shared `DaxPmemMapping`.
///
/// Manual: M04 4.1 (Media qualification (Optane, CXL)).
pub(super) struct OptanePmem;
impl PmemPolicy for OptanePmem {
    const AVAILABLE: bool = true;
    /// Opens `path`, or its immediate parent (`.` for a bare name) when `path`
    /// does not exist, and checks that device's NFIT topology; a missing
    /// parent is an error. DAX itself is checked on the mapped file.
    fn preflight_path(path: &Path) -> Result<()> {
        let existing = if path.exists() {
            path
        } else {
            path.parent().unwrap_or_else(|| Path::new("."))
        };
        let file = File::open(existing)
            .with_context(|| format!("Optane PMEM path {}", existing.display()))?;
        super::cxl_topology::validate_optane_fsdax(&file, existing)?;
        Ok(())
    }
    fn validate_mapping(file: &File, path: &Path) -> Result<()> {
        super::cxl_topology::validate_optane_fsdax(file, path)?;
        Ok(())
    }
    /// Direct-attached Optane has no recovery identity: always empty. Never
    /// called, since `create_recovery_identity` returns an empty identity for
    /// Optane without asking the policy.
    fn recovery_identity(_: &Path) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
}
