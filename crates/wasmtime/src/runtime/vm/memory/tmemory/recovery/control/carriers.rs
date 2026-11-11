//! Flat main-log carrier discovery for an already selected control envelope.
//!
//! This proves committed framing and batch closure, not semantic completeness
//! or retirement authority. Old attempts' bodies are never read. Metadata and
//! carrier buffers grow with scanned history/batch size. One work unit can read
//! and decode an entire carrier group; this is not a byte-bounded maintenance API.

use super::super::*;
use super::attempts::{self, ControlAttemptCursor, ControlAttemptMetadata};
use super::inventory::PhysicalInventory;
use crate::runtime::transaction::persist::gc_control::{
    ControlBatchAccumulator, ControlCarrier, ControlEnvelope,
};

pub(crate) const GC_CARRIER_STREAM: u32 = 0x1fff_fff8;

#[derive(Debug)]
pub(crate) struct CarrierScanCursor {
    envelope: ControlEnvelope,
    accumulator: ControlBatchAccumulator,
    block: u32,
    inventory: Option<PhysicalInventory>,
    scan: ControlAttemptCursor,
    attempts: Option<Arc<ControlAttemptMetadata>>,
    ordinal: usize,
    pending_txid: Option<u32>,
    done: bool,
    poisoned: bool,
}

impl CarrierScanCursor {
    pub(crate) fn new(envelope: ControlEnvelope) -> Result<Self> {
        // Check envelope structure without granting any semantic authority.
        let envelope = ControlEnvelope::decode(&envelope.encode()?)?;
        Ok(Self {
            accumulator: ControlBatchAccumulator::new(envelope.id)?,
            envelope,
            block: 0,
            inventory: None,
            scan: ControlAttemptCursor::default(),
            attempts: None,
            ordinal: 0,
            pending_txid: None,
            done: false,
            poisoned: false,
        })
    }

    pub(crate) fn from_attempts(
        envelope: ControlEnvelope,
        attempts: Arc<ControlAttemptMetadata>,
    ) -> Result<Self> {
        ensure!(
            envelope.id.scope == attempts.scope(),
            "control carrier scan storage scope mismatch"
        );
        let mut cursor = Self::new(envelope)?;
        cursor.attempts = Some(attempts);
        Ok(cursor)
    }
    /// No bootstrap scan: the caller supplies complete attempt metadata and
    /// retains source protection/current preparation authority across steps.
    pub(crate) fn from_attempts_ranged(
        envelope: ControlEnvelope,
        attempts: Arc<ControlAttemptMetadata>,
    ) -> Result<RangedCarrierScanCursor> {
        RangedCarrierScanCursor::new(envelope, attempts)
    }
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        work: usize,
    ) -> Result<bool> {
        ensure!(!self.poisoned, "control carrier scan requires restart");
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
        ensure!(work > 0, "control carrier scan needs positive work");
        let incarnation = view.storage_incarnation()?;
        let scope = self.envelope.id.scope;
        ensure!(
            region == scope.region
                && incarnation.high == scope.incarnation_high
                && incarnation.low == scope.incarnation_low,
            "control carrier scan storage scope mismatch"
        );
        if self.attempts.is_none() {
            if self.inventory.is_none() {
                self.inventory = Some(attempts::inventory(view, region)?);
            }
            if self
                .scan
                .step(view, self.inventory.as_ref().unwrap(), work)?
            {
                self.attempts = Some(core::mem::take(&mut self.scan).finish()?);
                self.inventory = None;
                self.block = u32::try_from(view.num_blocks())?;
            }
            return Ok(false);
        }
        for _ in 0..work {
            if self.done {
                break;
            }
            self.reduce_one(view)?;
        }
        Ok(self.done)
    }

    fn reduce_one(&mut self, view: &BlockRegionBackendView<'_>) -> Result<()> {
        let Some(located) = self
            .attempts
            .as_ref()
            .context("carrier attempt metadata missing")?
            .entries(attempts::AttemptStream::Carrier)
            .get(self.ordinal)
            .copied()
        else {
            self.done = true;
            return Ok(());
        };
        located.validate(view)?;
        self.ordinal += 1;
        let entry = located.entry;
        let txid = entry.tx_meta >> 1;
        if entry.tx_meta & 1 == 0 {
            self.pending_txid = Some(txid);
            return Ok(());
        }
        ensure!(
            self.pending_txid != Some(txid),
            "carrier must commit a singleton transaction"
        );
        self.pending_txid = None;
        if entry.logical_id != self.envelope.id.nonce {
            return Ok(());
        }
        let position = located.position;
        let meta = view.block_meta(position.block)?;
        let header = view.log_block_header(position.block)?;
        let capacity = view
            .block_size()
            .checked_sub(size_of::<super::super::super::durable_log::LogBlockHeader>())
            .context("carrier block shorter than header")?
            / size_of::<TxLogEntry>();
        ensure!(
            view.storage_incarnation()? == position.incarnation
                && meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::Log
                && meta.generation == position.generation
                && meta.chunk_start == position.block
                && meta.chunk_blocks == 1
                && meta.owner_thread == GC_CARRIER_STREAM
                && header.magic == LOG_BLOCK_MAGIC
                && header.stream_id == GC_CARRIER_STREAM
                && header.block_seq == position.sequence
                && header.entry_count as usize <= capacity
                && position.entry < header.entry_count
                && view.log_block_entry(position.block, position.entry)? == entry,
            "selected carrier log changed during scan"
        );
        ensure!(
            validate_entry_data_block(view, entry)?,
            "selected carrier body is missing or reused"
        );
        let data = view.block_meta(entry.data_block)?;
        ensure!(
            view.data_chunk_header(data.chunk_start)?.stream_id
                == (0x4000_0000 | GC_CARRIER_STREAM),
            "selected carrier data stream mismatch"
        );
        with_publication_payload(
            view,
            &DataChunkIndex,
            entry.data_block,
            entry.data_offset,
            &mut |header, _, payload| {
                validate_gc_record_blocks(view, entry, payload.len())?;
                let record = RecoveredGcRecord::decode(header, payload, GC_CARRIER_STREAM, entry)?;
                // Decode and validate the complete LP payload before retaining
                // any frame, including when a later frame is malformed.
                let carriers = ControlCarrier::decode_group(&record.payload)?;
                let first = carriers.first().context("empty selected carrier group")?;
                ensure!(
                    record.epoch == self.envelope.id.nonce && record.sequence == first.ordinal,
                    "selected carrier wrapper identity mismatch"
                );
                for carrier in carriers {
                    self.accumulator.push(carrier)?;
                }
                Ok(())
            },
        )
    }

    pub(crate) fn finish(self) -> Result<Vec<ControlCarrier>> {
        ensure!(
            self.done && !self.poisoned,
            "control carrier scan incomplete or failed"
        );
        self.accumulator.verify(&self.envelope)
    }
}

#[cfg(test)]
mod tests;

mod ranged;
pub(crate) use ranged::RangedCarrierScanCursor;
