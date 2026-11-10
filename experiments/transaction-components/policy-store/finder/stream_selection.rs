//! Constant-space source selection shared by policy implementations.
use super::{Candidate, FinderStats, ObjectSource, Result, invalid};

pub(super) fn best(
    source: &mut impl ObjectSource,
    stats: &mut FinderStats,
    id: u64,
) -> Result<Option<Candidate>> {
    let mut maximum: Option<u64> = None;
    source.scan(&mut |candidate| {
        stats.scanned_candidates = stats.scanned_candidates.saturating_add(1);
        if candidate.record.id == id {
            maximum = Some(maximum.map_or(candidate.record.version, |v| {
                v.max(candidate.record.version)
            }));
        }
        Ok(())
    })?;
    let Some(version) = maximum else {
        return Ok(None);
    };
    let mut best: Option<Candidate> = None;
    source.scan(&mut |candidate| {
        stats.scanned_candidates = stats.scanned_candidates.saturating_add(1);
        if candidate.record.id != id || candidate.record.version != version {
            return Ok(());
        }
        if let Some(previous) = best {
            if candidate.record != previous.record {
                return Err(invalid("conflicting highest object versions"));
            }
            if candidate.offset < previous.offset {
                best = Some(candidate);
            }
        } else {
            best = Some(candidate);
        }
        Ok(())
    })?;
    if best.is_none() {
        return Err(invalid("selected version disappeared during scan"));
    }
    Ok(best)
}
