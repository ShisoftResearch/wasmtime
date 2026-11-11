//! Structural validation and exact RTVIEW01 encoding without a terminal scan.
use super::*;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use core::ops::Bound::{Excluded, Unbounded};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Header,
    Regions,
    Streams,
    Checksum,
    Done,
}

pub(crate) struct RetainedCutEncodingCursor {
    cut: RetainedObjectCut,
    phase: Phase,
    region: usize,
    stream: Option<(u32, u32)>,
    incarnations: BTreeSet<(u64, u64)>,
    pending: Vec<u8>,
    at: usize,
    hash_pending: bool,
    hash: Option<crc32fast::Hasher>,
    bytes: Vec<u8>,
    poisoned: bool,
}

impl core::fmt::Debug for RetainedCutEncodingCursor {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RetainedCutEncodingCursor")
            .field("phase", &self.phase)
            .field("encoded_bytes", &self.bytes.len())
            .field("pending_bytes", &self.pending.len())
            .field("poisoned", &self.poisoned)
            .finish_non_exhaustive()
    }
}

impl RetainedCutEncodingCursor {
    /// O(1), taking ownership. No map walk, data read, format change, or clone.
    pub(crate) fn new(cut: RetainedObjectCut) -> Self {
        Self {
            cut,
            phase: Phase::Header,
            region: 0,
            stream: None,
            incarnations: BTreeSet::new(),
            pending: Vec::new(),
            at: 0,
            hash_pending: true,
            hash: Some(crc32fast::Hasher::new()),
            bytes: Vec::new(),
            poisoned: false,
        }
    }

    pub(crate) fn step(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "retained cut encoding requires restart after error"
        );
        let result = self.advance(budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn advance(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        let mut progress = SourcePreparation::default();
        if self.phase == Phase::Done && self.pending.is_empty() {
            progress.done = true;
            return Ok(progress);
        }
        if budget.work == 0 {
            return Ok(progress);
        }
        ensure!(
            budget.bytes > 0,
            "retained cut encoding needs a positive byte budget"
        );
        while progress.work < budget.work && (self.phase != Phase::Done || !self.pending.is_empty())
        {
            if self.at < self.pending.len() {
                let count = usize::try_from(
                    (budget.bytes - progress.bytes).min((self.pending.len() - self.at) as u64),
                )?;
                if count == 0 {
                    break;
                }
                let bytes = &self.pending[self.at..self.at + count];
                if self.hash_pending {
                    self.hash
                        .as_mut()
                        .context("retained cut hash missing")?
                        .update(bytes);
                }
                self.bytes.extend_from_slice(bytes);
                self.at += count;
                progress.bytes += count as u64;
                if self.at == self.pending.len() {
                    self.pending.clear();
                    self.at = 0;
                }
            } else {
                self.prepare()?;
            }
            progress.work += 1;
        }
        progress.done = self.phase == Phase::Done && self.pending.is_empty();
        Ok(progress)
    }

    fn prepare(&mut self) -> Result<()> {
        match self.phase {
            Phase::Header => {
                ensure!(!self.cut.regions.is_empty(), "retained cut empty cohort");
                let regions = u32::try_from(self.cut.regions.len())?;
                let streams = u32::try_from(self.cut.streams.len())?;
                // Reserve an O(1)-computed upper bound while the output is empty.
                // Later range appends never reallocate/copy an accumulated cut.
                let capacity = self
                    .cut
                    .regions
                    .len()
                    .checked_mul(20)
                    .and_then(|n| {
                        self.cut
                            .streams
                            .len()
                            .checked_mul(76)
                            .and_then(|m| n.checked_add(m))
                    })
                    .and_then(|n| n.checked_add(24 + 68 + 4))
                    .context("retained cut size overflow")?;
                self.bytes = Vec::with_capacity(capacity);
                self.pending.extend_from_slice(MAGIC);
                put32(&mut self.pending, regions);
                put32(&mut self.pending, streams);
                self.pending.push(u8::from(self.cut.baseline.is_some()));
                self.pending.extend_from_slice(&[0; 7]);
                if let Some(base) = &self.cut.baseline {
                    ensure!(
                        base.id.serial > 0
                            && base.id.nonce > 0
                            && base.id.scope.region == 0
                            && self.cut.regions.first() == Some(&base.id.scope),
                        "retained cut invalid baseline identity"
                    );
                    put_scope(&mut self.pending, base.id.scope);
                    self.pending
                        .extend_from_slice(&base.id.serial.to_le_bytes());
                    self.pending.extend_from_slice(&base.id.nonce.to_le_bytes());
                    self.pending.extend_from_slice(&base.digest);
                }
                self.phase = Phase::Regions;
            }
            Phase::Regions => {
                if let Some(&scope) = self.cut.regions.get(self.region) {
                    ensure!(
                        scope.region as usize == self.region
                            && (scope.incarnation_high != 0 || scope.incarnation_low != 0),
                        "retained cut invalid scope"
                    );
                    ensure!(
                        self.incarnations
                            .insert((scope.incarnation_high, scope.incarnation_low)),
                        "retained cut duplicate backing incarnation"
                    );
                    put_scope(&mut self.pending, scope);
                    self.region += 1;
                } else {
                    self.phase = Phase::Streams;
                }
            }
            Phase::Streams => {
                let lower = self.stream.map_or(Unbounded, Excluded);
                if let Some((&key, &boundary)) = self.cut.streams.range((lower, Unbounded)).next() {
                    let (region, stream) = key;
                    let scope = self
                        .cut
                        .regions
                        .get(region as usize)
                        .context("retained stream outside cohort")?;
                    ensure!(
                        is_application_log_stream(stream),
                        "retained cut names maintenance stream"
                    );
                    if let Some(cut) = boundary {
                        ensure!(
                            cut.region == region
                                && cut.stream == stream
                                && cut.incarnation_high == scope.incarnation_high
                                && cut.incarnation_low == scope.incarnation_low
                                && cut.next_entry > 0
                                && cut.final_txid <= u32::MAX >> 1,
                            "retained boundary scope mismatch"
                        );
                    }
                    put32(&mut self.pending, region);
                    put32(&mut self.pending, stream);
                    self.pending.push(u8::from(boundary.is_some()));
                    self.pending.extend_from_slice(&[0; 3]);
                    if let Some(boundary) = boundary {
                        self.pending.extend_from_slice(&boundary.encode());
                    }
                    self.stream = Some(key);
                } else if self.incarnations.pop_first().is_none() {
                    // Drain temporary validation metadata by one entry per unit.
                    self.phase = Phase::Checksum;
                }
            }
            Phase::Checksum => {
                self.pending.extend_from_slice(
                    &self
                        .hash
                        .take()
                        .context("retained cut hash missing")?
                        .finalize()
                        .to_le_bytes(),
                );
                self.hash_pending = false;
                self.phase = Phase::Done;
            }
            Phase::Done => {}
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<(RetainedObjectCut, Vec<u8>)> {
        ensure!(
            !self.poisoned && self.phase == Phase::Done && self.pending.is_empty(),
            "retained cut encoding incomplete"
        );
        Ok((self.cut, self.bytes))
    }
}

#[cfg(test)]
mod tests;
