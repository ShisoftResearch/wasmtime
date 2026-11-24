//! Exact RGC4 encoding, staged by output bytes and named-stream entries.
use super::*;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};

#[derive(Debug)]
pub(super) struct FrontierEncoder {
    named: BTreeMap<u32, u64>,
    pending: [u8; frontier::HEADER_LEN],
    at: usize,
    len: usize,
    bytes: Vec<u8>,
    total: u64,
    done: bool,
    poisoned: bool,
}
impl FrontierEncoder {
    pub(super) fn new(named: BTreeMap<u32, u64>, birth: u64, anonymous: u64) -> Result<Self> {
        let capacity = named
            .len()
            .checked_mul(12)
            .and_then(|n| n.checked_add(frontier::HEADER_LEN))
            .context("F frontier size overflow")?;
        let pending = frontier::header(u64::try_from(named.len())?, birth, anonymous);
        Ok(Self {
            named,
            pending,
            at: 0,
            len: frontier::HEADER_LEN,
            bytes: Vec::with_capacity(capacity),
            total: anonymous,
            done: false,
            poisoned: false,
        })
    }
    pub(super) fn step(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        ensure!(!self.poisoned, "F frontier encoding requires restart");
        let result = self.advance(budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn advance(&mut self, budget: ReadBudget) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        ensure!(
            self.done || budget.work == 0 || budget.bytes > 0,
            "F frontier needs positive bytes"
        );
        while p.work < budget.work && !self.done {
            if self.at < self.len {
                let count =
                    usize::try_from((budget.bytes - p.bytes).min((self.len - self.at) as u64))?;
                if count == 0 {
                    break;
                }
                self.bytes
                    .extend_from_slice(&self.pending[self.at..self.at + count]);
                self.at += count;
                p.bytes += count as u64;
            } else if let Some((stream, count)) = self.named.pop_first() {
                ensure!(
                    crate::runtime::vm::block_region::is_application_log_stream(stream),
                    "invalid GC runtime frontier stream"
                );
                self.total = self
                    .total
                    .checked_add(count)
                    .context("GC application count overflow")?;
                self.pending[..4].copy_from_slice(&stream.to_le_bytes());
                self.pending[4..12].copy_from_slice(&count.to_le_bytes());
                self.at = 0;
                self.len = 12;
            } else {
                self.done = true;
            }
            p.work += 1;
        }
        p.done = self.done;
        Ok(p)
    }
    #[cfg(test)]
    pub(super) fn encoded_len(&self) -> usize {
        self.bytes.len()
    }
    pub(super) fn finish(self) -> Result<Vec<u8>> {
        ensure!(
            self.done && !self.poisoned,
            "F frontier encoding incomplete"
        );
        Ok(self.bytes)
    }
}
