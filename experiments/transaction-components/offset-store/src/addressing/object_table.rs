use super::*;
use crate::storage::invalid;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct ObjectTable(BTreeMap<u64, Location>);
impl sealed::Sealed for ObjectTable {}

impl Addressing for ObjectTable {
    type Relocator = TableRelocation;
    const TAG: u64 = 1;
    const REQUIREMENTS: RelocationRequirements = RelocationRequirements::StableNames;
    fn encode(key: u64, _: Location) -> u64 {
        key
    }
    fn locate(&self, reference: u64) -> Result<Location> {
        self.0
            .get(&reference)
            .copied()
            .ok_or_else(|| invalid("unknown object name"))
    }
    fn install(&mut self, key: u64, location: Location) -> Result<()> {
        if self.0.insert(key, location).is_some() {
            return Err(invalid("duplicate object name"));
        }
        Ok(())
    }
    fn resident_entries(&self) -> usize {
        self.0.len()
    }
}

pub struct TableRelocation;
impl GcRelocation<ObjectTable> for TableRelocation {
    fn prepare(plan: &CopyPlan) -> Result<PreparedCopy> {
        // Stable names in fields need no rewriting.
        Ok(PreparedCopy {
            records: plan.records.iter().map(|(_, r)| *r).collect(),
            root_changes: None,
        })
    }
}
