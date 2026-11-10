//! Stateless streaming policy; no retained object inventory.
use super::{Candidate, FinderStats, ObjectSource, Result, stream_selection};
pub(super) struct Scan;
impl Scan {
    pub(super) fn lookup(
        &self,
        source: &mut impl ObjectSource,
        stats: &mut FinderStats,
        id: u64,
    ) -> Result<Option<Candidate>> {
        stream_selection::best(source, stats, id)
    }
}
