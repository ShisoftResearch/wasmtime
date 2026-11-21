//! Direct-attached Optane PMEM policy, selected independently from CXL PMEM.
//! Both use the common DAX region format; device qualification and the durable
//! backend binding distinguish their persistence contracts.
use super::*;

pub(super) struct OptanePmem;
impl PmemPolicy for OptanePmem {
    const AVAILABLE: bool = true;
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
    /// Direct-attached Optane has no recovery identity.
    fn recovery_identity(_: &Path) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
}
