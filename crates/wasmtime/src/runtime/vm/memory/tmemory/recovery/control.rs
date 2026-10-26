//! Independently discoverable commit seals for self-contained GC control bundles.
//!
//! Discovery reads log metadata only. Serial order is encoded in the final LP,
//! so a missing/corrupt newest body can never make an older body authoritative.
//! This is bootstrap machinery, not permission to trim any history: the selected
//! envelope still needs semantic receipt/carrier validation before admission.

use super::committed_scan::ReplayPosition;
use super::*;
use crate::runtime::transaction::persist::gc_control::{ControlEnvelope, ControlScope};

mod carriers;
pub(super) mod inventory;
pub(crate) mod semantic;
pub(crate) use carriers::GC_CARRIER_STREAM;

mod certified_start;
pub(crate) use certified_start::{CertifiedResume, CertifiedStreamStart};

pub(crate) const GC_CONTROL_STREAM: u32 = 0x1fff_fff9;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ControlSeal {
    region: u32,
    position: ReplayPosition,
    entry: TxLogEntry,
}

impl ControlSeal {
    pub(crate) fn serial(self) -> u64 {
        self.entry.logical_id
    }

    /// Read only the selected envelope. Errors are terminal for this recovery;
    /// callers must not retry an older seal. This checks framing/identity/CRC,
    /// not the bundle's semantic discharge of application/control dependencies.
    pub(crate) fn read_envelope(
        self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
    ) -> Result<ControlEnvelope> {
        ensure!(
            region == self.region && view.storage_incarnation()? == self.position.incarnation,
            "control seal storage scope mismatch"
        );
        let meta = view.block_meta(self.position.block)?;
        let header = view.log_block_header(self.position.block)?;
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::Log
                && meta.generation == self.position.generation
                && meta.chunk_start == self.position.block
                && meta.chunk_blocks == 1
                && meta.owner_thread == GC_CONTROL_STREAM
                && header.magic == LOG_BLOCK_MAGIC
                && header.stream_id == GC_CONTROL_STREAM
                && header.block_seq == self.position.sequence
                && self.position.entry < header.entry_count
                && view.log_block_entry(self.position.block, self.position.entry)? == self.entry,
            "selected control seal changed during recovery"
        );
        ensure!(
            validate_entry_data_block(view, self.entry)?,
            "selected control bundle is missing or reused"
        );
        let data = view.block_meta(self.entry.data_block)?;
        ensure!(
            view.data_chunk_header(data.chunk_start)?.stream_id
                == (0x4000_0000 | GC_CONTROL_STREAM),
            "selected control bundle data stream mismatch"
        );
        let mut result = None;
        with_publication_payload(
            view,
            &DataChunkIndex,
            self.entry.data_block,
            self.entry.data_offset,
            &mut |header, _, payload| {
                // The selected seal has a fixed-size typed envelope. Check
                // this before the GC decoder copies its payload into a Vec.
                ensure!(
                    payload.len() == ControlEnvelope::ENCODED_LEN + 16,
                    "selected control envelope has invalid encoded length"
                );
                validate_gc_record_blocks(view, self.entry, payload.len())?;
                let record =
                    RecoveredGcRecord::decode(header, payload, GC_CONTROL_STREAM, self.entry)?;
                ensure!(
                    record.epoch == self.serial() && record.sequence == self.serial(),
                    "selected control bundle envelope identity mismatch"
                );
                let envelope = ControlEnvelope::decode(&record.payload)?;
                ensure!(
                    envelope.id.serial == self.serial()
                        && envelope.id.scope
                            == ControlScope {
                                incarnation_high: self.position.incarnation.high,
                                incarnation_low: self.position.incarnation.low,
                                region,
                            },
                    "selected control envelope scope or serial mismatch"
                );
                // Structural decoding alone does not validate carrier closure,
                // captured semantics, or authorize a certified replay start.
                result = Some(envelope);
                Ok(())
            },
        )?;
        result.context("selected control bundle was not read")
    }
}

#[derive(Debug, Default)]
pub(crate) struct ControlSealCursor {
    block: u32,
    entry: u32,
    scope: Option<(super::super::durable_log::StorageIncarnation, u32)>,
    // Detect conflicting serial reuse even for older seals observed after the
    // newest one. This is derived RAM state, with no policy cap or spill path.
    seals: BTreeMap<u64, ControlSeal>,
    log_blocks: BTreeMap<u32, (u32, u32)>,
    entries: BTreeMap<(u32, u32), ControlSeal>,
    pending_txid: Option<u32>,
    done: bool,
    poisoned: bool,
}

impl ControlSealCursor {
    /// Each unit examines one physical block/header or scans/reduces one log entry. No bundle
    /// bytes or body allocation metadata are consulted, even for missing bodies.
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        work: usize,
    ) -> Result<bool> {
        ensure!(
            !self.poisoned,
            "control seal discovery requires restart after error"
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
        ensure!(work > 0, "control seal discovery requires positive work");
        let scope = (view.storage_incarnation()?, region);
        ensure!(
            self.scope.is_none_or(|expected| expected == scope),
            "control seal discovery storage scope changed"
        );
        self.scope = Some(scope);
        for _ in 0..work {
            if self.done {
                break;
            }
            if self.block as usize >= view.num_blocks() {
                self.reduce_entry()?;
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
                "corrupt control discovery log header"
            );
            if header.stream_id != GC_CONTROL_STREAM {
                self.next_block()?;
                continue;
            }
            ensure!(
                meta.chunk_start == self.block
                    && meta.chunk_blocks == 1
                    && meta.owner_thread == GC_CONTROL_STREAM,
                "invalid control log allocation geometry"
            );
            ensure!(
                header.entry_count as usize
                    <= (view.block_size() - size_of::<super::super::durable_log::LogBlockHeader>())
                        / size_of::<TxLogEntry>(),
                "control seal log count exceeds block capacity"
            );
            if self.entry == 0 {
                let identity = (self.block, meta.generation);
                if let Some(previous) = self.log_blocks.insert(header.block_seq, identity) {
                    ensure!(
                        previous == identity,
                        "conflicting control log block sequence"
                    );
                }
            }
            if self.entry >= header.entry_count {
                self.next_block()?;
                continue;
            }
            let entry = view.log_block_entry(self.block, self.entry)?;
            ensure!(entry.validate_crc32(), "corrupt control seal log entry");
            ensure!(
                entry.role()? == TxLogEntryRole::Gc
                    && entry.version == entry.tx_meta >> 1
                    && entry.logical_id != 0,
                "invalid control seal log identity"
            );
            let position = ReplayPosition {
                incarnation: scope.0,
                stream: GC_CONTROL_STREAM,
                block: self.block,
                generation: meta.generation,
                sequence: header.block_seq,
                entry: self.entry,
            };
            self.entry += 1;
            let seal = ControlSeal {
                region,
                position,
                entry,
            };
            ensure!(
                self.entries
                    .insert((position.sequence, position.entry), seal)
                    .is_none(),
                "duplicate control log entry position"
            );
        }
        Ok(self.done)
    }

    fn reduce_entry(&mut self) -> Result<()> {
        let Some((_, seal)) = self.entries.pop_first() else {
            self.done = true;
            return Ok(());
        };
        let txid = seal.entry.tx_meta >> 1;
        if seal.entry.tx_meta & 1 == 0 {
            self.pending_txid = Some(txid);
            return Ok(());
        }
        ensure!(
            self.pending_txid != Some(txid),
            "control seal must commit a singleton transaction"
        );
        self.pending_txid = None;
        if let Some(previous) = self.seals.get(&seal.serial()) {
            ensure!(
                *previous == seal,
                "conflicting committed control seal serial"
            );
        } else {
            self.seals.insert(seal.serial(), seal);
        }
        Ok(())
    }

    fn next_block(&mut self) -> Result<()> {
        self.block = self
            .block
            .checked_add(1)
            .context("control seal block cursor exhausted")?;
        self.entry = 0;
        Ok(())
    }

    pub(crate) fn latest(&self) -> Result<Option<ControlSeal>> {
        ensure!(
            self.done && !self.poisoned,
            "control seal discovery is incomplete or invalid"
        );
        Ok(self.seals.last_key_value().map(|(_, seal)| *seal))
    }
}

#[cfg(test)]
mod tests;
