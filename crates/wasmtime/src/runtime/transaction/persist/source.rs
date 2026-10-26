//! Process-local object source identity used by resident metadata and leases.
//! This descriptor is not a persisted object map or a reclamation certificate.

use crate::prelude::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ObjectSourceRef {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
    pub(crate) chunk: u32,
    pub(crate) block: u32,
    pub(crate) generation: u32,
    pub(crate) offset: u32,
    /// Object record bytes, EXCLUDING the outer 24-byte publication header.
    pub(crate) record_len: u64,
    pub(crate) object: u64,
    pub(crate) version: u32,
    pub(crate) layout: u32,
    pub(crate) kind: u16,
}
impl ObjectSourceRef {
    pub(crate) fn validate(self) -> Result<()> {
        ensure!(
            self.incarnation_high != 0 || self.incarnation_low != 0,
            "object source has no storage identity"
        );
        ensure!(
            self.record_len >= 32
                && self.record_len <= u32::MAX as u64
                && self.layout != 0
                && self.block >= self.chunk,
            "invalid object source extent or layout"
        );
        ensure!(
            self.object < (1u64 << 60) && matches!(self.kind, 6 | 7),
            "invalid object identity"
        );
        Ok(())
    }
}
