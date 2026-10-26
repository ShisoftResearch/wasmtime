//! Flat main-log carrier discovery for an already selected control envelope.
//!
//! This proves committed framing and batch closure, not semantic completeness
//! or retirement authority. Old attempts' bodies are never read. Metadata and
//! carrier buffers grow with scanned history/batch size. One work unit can read
//! and decode an entire carrier; this is not a byte-bounded maintenance API.

use super::super::committed_scan::ReplayPosition;
use super::super::*;
use crate::runtime::transaction::persist::gc_control::{
    ControlBatchAccumulator, ControlCarrier, ControlEnvelope,
};

pub(crate) const GC_CARRIER_STREAM: u32 = 0x1fff_fff8;

#[derive(Clone, Copy, Debug)]
struct LocatedCarrier {
    position: ReplayPosition,
    entry: TxLogEntry,
}

#[derive(Debug)]
pub(crate) struct CarrierScanCursor {
    envelope: ControlEnvelope,
    accumulator: ControlBatchAccumulator,
    block: u32,
    entry: u32,
    blocks: BTreeMap<u32, (u32, u32)>,
    entries: BTreeMap<(u32, u32), LocatedCarrier>,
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
            entry: 0,
            blocks: BTreeMap::new(),
            entries: BTreeMap::new(),
            pending_txid: None,
            done: false,
            poisoned: false,
        })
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
        for _ in 0..work {
            if self.done {
                break;
            }
            if self.block as usize >= view.num_blocks() {
                self.reduce_one(view)?;
                continue;
            }
            let meta = view.block_meta(self.block)?;
            if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::Log {
                self.next_block()?;
                continue;
            }
            let header = view.log_block_header(self.block)?;
            ensure!(
                header.magic == LOG_BLOCK_MAGIC,
                "corrupt carrier discovery log header"
            );
            if header.stream_id != GC_CARRIER_STREAM {
                self.next_block()?;
                continue;
            }
            ensure!(
                meta.chunk_start == self.block
                    && meta.chunk_blocks == 1
                    && meta.owner_thread == GC_CARRIER_STREAM,
                "invalid carrier log allocation geometry"
            );
            let capacity = view
                .block_size()
                .checked_sub(size_of::<super::super::super::durable_log::LogBlockHeader>())
                .context("carrier block shorter than header")?
                / size_of::<TxLogEntry>();
            ensure!(
                header.entry_count as usize <= capacity,
                "carrier log count exceeds capacity"
            );
            if self.entry == 0 {
                ensure!(
                    self.blocks
                        .insert(header.block_seq, (self.block, meta.generation))
                        .is_none(),
                    "duplicate carrier log block sequence"
                );
            }
            if self.entry >= header.entry_count {
                self.next_block()?;
                continue;
            }
            let entry = view.log_block_entry(self.block, self.entry)?;
            ensure!(entry.validate_crc32(), "corrupt carrier log entry");
            ensure!(
                entry.role()? == TxLogEntryRole::Gc
                    && entry.version == entry.tx_meta >> 1
                    && entry.logical_id != 0,
                "invalid carrier log identity"
            );
            let position = ReplayPosition {
                incarnation,
                stream: GC_CARRIER_STREAM,
                block: self.block,
                generation: meta.generation,
                sequence: header.block_seq,
                entry: self.entry,
            };
            ensure!(
                self.entries
                    .insert(
                        (position.sequence, position.entry),
                        LocatedCarrier { position, entry }
                    )
                    .is_none(),
                "duplicate carrier log position"
            );
            self.entry += 1;
        }
        Ok(self.done)
    }

    fn reduce_one(&mut self, view: &BlockRegionBackendView<'_>) -> Result<()> {
        let Some((_, located)) = self.entries.pop_first() else {
            self.done = true;
            return Ok(());
        };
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
                let carrier = ControlCarrier::decode(&record.payload)?;
                ensure!(
                    record.epoch == self.envelope.id.nonce && record.sequence == carrier.ordinal,
                    "selected carrier wrapper identity mismatch"
                );
                self.accumulator.push(carrier)
            },
        )
    }

    fn next_block(&mut self) -> Result<()> {
        self.block = self
            .block
            .checked_add(1)
            .context("carrier block cursor exhausted")?;
        self.entry = 0;
        Ok(())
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
