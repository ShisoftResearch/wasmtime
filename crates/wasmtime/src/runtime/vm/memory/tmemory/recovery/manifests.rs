//! Latest PGC snapshot discovery. Retains one address and a bounded scan result,
//! never a map of GC pages or their payloads. Full CRC validation occurs for the
//! selected root only; failure is an error, not permission to roll back.

use super::*;
use crate::runtime::transaction::persist::GcPageReader;
use crate::runtime::transaction::{
    GcManifestScanCursor, read_gc_record_in_view, scan_gc_manifests_in_view,
};

pub(crate) fn select_latest_ref(latest: &mut Option<GcPageRef>, next: GcPageRef) -> Result<()> {
    if let Some(current) = latest {
        let key = (next.epoch, next.sequence);
        let old = (current.epoch, current.sequence);
        ensure!(
            key != old || *current == next,
            "conflicting duplicate committed paged GC manifest identity"
        );
        if key <= old {
            return Ok(());
        }
    }
    *latest = Some(next);
    Ok(())
}

#[derive(Debug, Default)]
pub(crate) struct LatestManifestCursor {
    scan: GcManifestScanCursor,
    latest: Option<GcPageRef>,
    complete: bool,
    region: Option<u32>,
    incarnation: Option<super::super::durable_log::StorageIncarnation>,
    poisoned: bool,
}

impl LatestManifestCursor {
    /// At most `work` physical scan units and at most one bounded root read on
    /// completion. The storage record bound is 64 KiB. Page dependencies are
    /// validated by collector lookups, not materialized during this scan.
    /// Caller holds maintenance admission and keeps the region immutable.
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        work: usize,
    ) -> Result<bool> {
        ensure!(
            !self.poisoned,
            "manifest scan requires restart after an error"
        );
        let result = self.step_inner(view, region, work);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn step_inner(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        work: usize,
    ) -> Result<bool> {
        ensure!(work > 0, "manifest discovery budget must be positive");
        ensure!(
            self.region.is_none_or(|expected| expected == region),
            "manifest scan cannot change storage regions"
        );
        self.region = Some(region);
        let incarnation = view.storage_incarnation()?;
        ensure!(
            self.incarnation
                .is_none_or(|expected| expected == incarnation),
            "manifest scan cannot change storage incarnation"
        );
        self.incarnation = Some(incarnation);
        if self.complete {
            return Ok(true);
        }
        let result = scan_gc_manifests_in_view(view, incarnation, region, &mut self.scan, work)?;
        for candidate in result.candidates {
            select_latest_ref(&mut self.latest, candidate.reference)?;
        }
        if result.done {
            if let Some(reference) = self.latest {
                let bytes = read_gc_record_in_view(view, incarnation, reference)?;
                ensure!(
                    u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap())
                        == reference.checksum,
                    "selected GC manifest checksum identity mismatch"
                );
                let mut entry = TxLogEntry::new(
                    reference.epoch,
                    reference.txid,
                    (reference.txid << 1) | 1,
                    reference.block,
                    reference.offset,
                );
                entry.set_role(TxLogEntryRole::Gc);
                entry.set_data_block_generation(reference.generation)?;
                entry.seal_crc32();
                let record = RecoveredGcRecord::decode_record(&bytes, reference.stream, entry)?;
                ensure!(
                    record.sequence == reference.sequence && record.payload.starts_with(b"GCM1"),
                    "selected GC manifest identity or envelope mismatch"
                );
            }
            self.complete = true;
        }
        Ok(self.complete)
    }

    pub(crate) fn latest(&self) -> Option<GcPageRef> {
        if self.complete && !self.poisoned {
            self.latest
        } else {
            None
        }
    }
}

mod record;
mod validation;
pub(crate) use record::candidate_ref_parts;
pub(crate) use validation::PgcManifestValidationCursor;

#[cfg(test)]
mod tests;
