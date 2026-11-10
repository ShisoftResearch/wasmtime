use crate::storage::{CopyPlan, Location, PreparedCopy, Result};

#[cfg(feature = "address-object-table")]
pub mod object_table;
#[cfg(feature = "address-offset")]
pub mod offset;

/// Additional admission that a selected relocation implementation requires.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelocationRequirements {
    /// References are stable; only the address map changes.
    StableNames,
    /// Every live direct reference must be identifiable and writable.
    RewriteAtSafepoint,
}

mod sealed {
    pub trait Sealed {}
}

/// Common addressing contract. It deliberately has no reference-rewrite method.
pub trait Addressing: sealed::Sealed + Default {
    type Relocator: GcRelocation<Self>;
    const TAG: u64;
    const REQUIREMENTS: RelocationRequirements;
    fn encode(key: u64, location: Location) -> u64;
    fn locate(&self, reference: u64) -> Result<Location>;
    fn install(&mut self, key: u64, location: Location) -> Result<()>;
    fn resident_entries(&self) -> usize;
}

/// The collector delegates physical copying to the addressing strategy.
/// Mapping installation and reference rewriting are different implementations.
pub trait GcRelocation<A: Addressing> {
    fn prepare(plan: &CopyPlan) -> Result<PreparedCopy>;
}
