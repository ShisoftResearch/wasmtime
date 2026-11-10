//! Retained object descriptors; compiled only for object-table-indexed.
use super::{Candidate, FinderStats, ObjectSource, Result, invalid, stream_selection, validate};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Indexed {
    table: BTreeMap<u64, Candidate>,
}
impl Indexed {
    pub(super) fn resident_entries(&self) -> usize {
        self.table.len()
    }
    pub(super) fn lookup(&self, id: u64) -> Option<Candidate> {
        self.table.get(&id).copied()
    }
    pub(super) fn build(source: &mut impl ObjectSource, stats: &mut FinderStats) -> Result<Self> {
        let mut table = BTreeMap::<u64, Candidate>::new();
        source.scan(&mut |candidate| {
            stats.scanned_candidates = stats.scanned_candidates.saturating_add(1);
            let slot = table.entry(candidate.record.id).or_insert(candidate);
            if candidate.record.version > slot.record.version {
                *slot = candidate;
            }
            Ok(())
        })?;
        for (&id, slot) in &mut table {
            // Validate ties at the final maximum, independent of scan order.
            *slot = stream_selection::best(source, stats, id)?
                .ok_or_else(|| invalid("object disappeared during table construction"))?;
            validate(source, stats, *slot)?;
        }
        Ok(Self { table })
    }
}
