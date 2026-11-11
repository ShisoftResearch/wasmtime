//! Rolling, advisory block observations. No allocation or retirement authority.

use super::TransactionPersistentGcSpace;
use crate::prelude::*;
use crate::runtime::transaction::persist::GcPageReader;

// Bound metadata reads and region transitions independently of storage size.
// The existing small-store probe still finishes in one boundary.
pub(super) const SAMPLE_WORK: usize = 1024;

#[derive(Default)]
pub(super) struct PressureSampler {
    pub(super) scan: Option<PressureScan>,
    pub(super) initialized: bool,
    pub(super) after_collection: bool,
}

impl PressureSampler {
    pub(super) fn blocks_admission(&self) -> bool {
        !self.initialized || self.after_collection
    }

    pub(super) fn pending(&self) -> bool {
        self.scan.is_some() || self.blocks_admission()
    }
}

pub(super) struct PressureScan {
    reader: GcPageReader,
    regions: u32,
    region: u32,
    block: u64,
    run: u64,
    spaces: Vec<TransactionPersistentGcSpace>,
}

impl PressureScan {
    pub(super) fn new(reader: GcPageReader) -> Result<Self> {
        Ok(Self {
            regions: reader.region_count()?,
            reader,
            region: 0,
            block: 0,
            run: 0,
            spaces: Vec::new(),
        })
    }

    /// Retain the cursor across ordinary calls. Counts and adjacent free runs
    /// are sampled at different times; they are never an atomic capacity image.
    /// Only a completed pass replaces the public observation. The returned
    /// boolean proves every region exceeded the watermark in this batch alone.
    pub(super) fn step(
        &mut self,
        sampled: &mut u64,
        watermark: Option<u64>,
    ) -> Result<(Option<Vec<TransactionPersistentGcSpace>>, bool)> {
        let mut work = SAMPLE_WORK;
        let mut headroom_regions = 0;
        while self.region < self.regions && work > 0 {
            let region = self.region;
            // This counter describes only this batch, never the rolling prefix.
            let mut current_free = 0;
            self.reader.with_region_view(region, |view| {
                if self.spaces.len() == region as usize {
                    self.spaces.push(TransactionPersistentGcSpace {
                        region,
                        total_blocks: u64::try_from(view.num_blocks())?,
                        ..Default::default()
                    });
                }
                let space = &mut self.spaces[region as usize];
                while self.block < space.total_blocks && work > 0 {
                    work -= 1;
                    *sampled += 1;
                    let meta = view.block_meta(u32::try_from(self.block)?)?;
                    if meta.state()? as u8 == 0 && meta.kind()? as u8 != 4 {
                        current_free += 1;
                        space.free_blocks += 1;
                        self.run += 1;
                        space.largest_free_run = space.largest_free_run.max(self.run);
                    } else {
                        self.run = 0;
                    }
                    self.block += 1;
                }
                Ok(())
            })?;
            if watermark.is_some_and(|floor| current_free > floor) {
                headroom_regions += 1;
            }
            if self.block == self.spaces[region as usize].total_blocks {
                self.region += 1;
                self.block = 0;
                self.run = 0;
                // Charge even an empty region so it cannot create an unbounded
                // loop. Finishing the last block can consume the last unit.
                work = work.saturating_sub(1);
            }
        }
        // All witnesses must have been read under the same observation interlock.
        // An unvisited region, including a previously finished one, has no witness.
        let headroom = self.regions > 0 && headroom_regions == self.regions;
        Ok((
            (self.region == self.regions).then(|| core::mem::take(&mut self.spaces)),
            headroom,
        ))
    }
}
