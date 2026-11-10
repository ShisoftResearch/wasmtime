//! Only compiled policies exist here. Shared engine owns framing and authority.
use super::*;
#[cfg(feature = "logging-redo")]
mod redo;
#[cfg(feature = "logging-undo")]
mod undo;
#[cfg(feature = "logging-zero")]
mod zero;

pub(super) trait LoggingPolicy {
    fn transact(
        &self,
        s: &mut DiskStore,
        tx: u64,
        old: &[Candidate],
        updates: &[(u64, [u64; 2])],
        accept: bool,
    ) -> Result<()>;
    fn images_complete(&self, targets: &[Target]) -> bool;
    fn valid_image(&self, s: &DiskStore, tx: u64, x: &Target, r: Record) -> bool;
    fn repair(&self, s: &mut DiskStore, t: &Transaction) -> Result<()>;
}
// Enum dispatch keeps calls static and removes unavailable implementations entirely.
pub(super) enum CompiledPolicy {
    #[cfg(feature = "logging-zero")]
    Zero,
    #[cfg(feature = "logging-redo")]
    Redo,
    #[cfg(feature = "logging-undo")]
    Undo,
}
macro_rules! dispatch {
    ($policy:expr, $method:ident($($arg:expr),*)) => {
        match $policy {
            #[cfg(feature = "logging-zero")]
            CompiledPolicy::Zero => zero::Policy.$method($($arg),*),
            #[cfg(feature = "logging-redo")]
            CompiledPolicy::Redo => redo::Policy.$method($($arg),*),
            #[cfg(feature = "logging-undo")]
            CompiledPolicy::Undo => undo::Policy.$method($($arg),*),
        }
    };
}
impl LoggingPolicy for CompiledPolicy {
    fn transact(
        &self,
        s: &mut DiskStore,
        tx: u64,
        old: &[Candidate],
        updates: &[(u64, [u64; 2])],
        accept: bool,
    ) -> Result<()> {
        dispatch!(self, transact(s, tx, old, updates, accept))
    }
    fn images_complete(&self, targets: &[Target]) -> bool {
        dispatch!(self, images_complete(targets))
    }
    fn valid_image(&self, s: &DiskStore, tx: u64, x: &Target, r: Record) -> bool {
        dispatch!(self, valid_image(s, tx, x, r))
    }
    fn repair(&self, s: &mut DiskStore, t: &Transaction) -> Result<()> {
        dispatch!(self, repair(s, t))
    }
}
pub(super) fn select(mode: LogMode) -> Result<CompiledPolicy> {
    mode.ensure_compiled()?;
    match mode {
        #[cfg(feature = "logging-zero")]
        LogMode::Zero => Ok(CompiledPolicy::Zero),
        #[cfg(feature = "logging-redo")]
        LogMode::Redo => Ok(CompiledPolicy::Redo),
        #[cfg(feature = "logging-undo")]
        LogMode::Undo => Ok(CompiledPolicy::Undo),
        #[allow(unreachable_patterns)]
        _ => Err(invalid("logging policy is not compiled")),
    }
}
