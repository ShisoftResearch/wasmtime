use super::*;
use crate::storage::{RootChanges, invalid};

/// No resident per-object resolver or directory.
#[derive(Default)]
pub struct Offsets;
impl sealed::Sealed for Offsets {}
impl Addressing for Offsets {
    type Relocator = OffsetRelocation;
    const TAG: u64 = 2;
    const REQUIREMENTS: RelocationRequirements = RelocationRequirements::RewriteAtSafepoint;
    fn encode(_: u64, location: Location) -> u64 {
        location.0
    }
    fn locate(&self, reference: u64) -> Result<Location> {
        Location::checked(reference)
    }
    fn install(&mut self, _: u64, _: Location) -> Result<()> {
        Ok(())
    }
    fn resident_entries(&self) -> usize {
        0
    }
}

/// Offset-only extension. ObjectTable does not implement this trait.
pub trait DirectReferenceRewriter {
    fn rewrite_offset(&self, old: u64) -> Result<u64>;
}
impl DirectReferenceRewriter for CopyPlan {
    fn rewrite_offset(&self, old: u64) -> Result<u64> {
        if old == 0 {
            return Ok(0);
        }
        self.destinations
            .get(&Location::checked(old)?)
            .map(|l| l.0)
            .ok_or_else(|| invalid("reference absent from complete relocation plan"))
    }
}

pub struct OffsetRelocation;
impl GcRelocation<Offsets> for OffsetRelocation {
    fn prepare(plan: &CopyPlan) -> Result<PreparedCopy> {
        let records = plan
            .records
            .iter()
            .map(|(_, old)| {
                let mut new = *old;
                for reference in &mut new.references {
                    *reference = plan.rewrite_offset(*reference)?;
                }
                Ok(new)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut roots = plan.roots.clone();
        for value in roots.durable.values_mut() {
            *value = plan.rewrite_offset(*value)?;
        }
        for values in roots.retained.values_mut() {
            for value in values {
                *value = plan.rewrite_offset(*value)?;
            }
        }
        let live = plan
            .live
            .iter()
            .map(|r| plan.rewrite_offset(*r))
            .collect::<Result<Vec<_>>>()?;
        Ok(PreparedCopy {
            records,
            root_changes: Some(RootChanges { roots, live }),
        })
    }
}
