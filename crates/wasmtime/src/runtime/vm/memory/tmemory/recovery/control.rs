//! Independently discoverable commit seals for self-contained GC control bundles.
//!
//! Discovery reads log metadata only. Serial order is encoded in the final LP,
//! so a missing/corrupt newest body can never make an older body authoritative.
//! This is bootstrap machinery, not permission to trim any history: the selected
//! envelope still needs semantic receipt/carrier validation before admission.

use super::committed_scan::ReplayPosition;
use super::*;
use crate::runtime::transaction::persist::gc_control::{ControlEnvelope, ControlScope};

pub(crate) mod attempts;
pub(crate) mod capture_nonobjects;
mod carriers;
pub(super) mod inventory;
pub(crate) use inventory::{ObservedCaptureEndpoint, PhysicalInventory, PhysicalStream};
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
    pub(crate) fn position(self) -> ReplayPosition {
        self.position
    }
    pub(crate) fn entry(self) -> TxLogEntry {
        self.entry
    }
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
    inventory: Option<inventory::PhysicalInventory>,
    scan: attempts::ControlAttemptCursor,
    attempts: Option<Arc<attempts::ControlAttemptMetadata>>,
    ordinal: usize,
    seals: BTreeMap<u64, ControlSeal>,
    pending_txid: Option<u32>,
    done: bool,
    poisoned: bool,
}
impl ControlSealCursor {
    pub(crate) fn from_attempts(attempts: Arc<attempts::ControlAttemptMetadata>) -> Self {
        Self {
            attempts: Some(attempts),
            ..Self::default()
        }
    }
    /// Standalone convenience API. First step captures control/carrier log-only inventory
    /// synchronously; shared recovery should use from_attempts instead.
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
        if self.attempts.is_none() {
            if self.inventory.is_none() {
                self.inventory = Some(attempts::inventory(view, region)?);
            }
            ensure!(
                self.inventory.as_ref().unwrap().scope.region == region,
                "control seal discovery storage scope changed"
            );
            if self
                .scan
                .step(view, self.inventory.as_ref().unwrap(), work)?
            {
                self.attempts = Some(core::mem::take(&mut self.scan).finish()?);
                self.inventory = None;
            }
            return Ok(false);
        }
        let metadata = Arc::clone(self.attempts.as_ref().unwrap());
        let inc = view.storage_incarnation()?;
        ensure!(
            metadata.scope()
                == ControlScope {
                    region,
                    incarnation_high: inc.high,
                    incarnation_low: inc.low
                },
            "control seal discovery storage scope changed"
        );
        for _ in 0..work {
            if self.done {
                break;
            }
            let Some(located) = metadata
                .entries(attempts::AttemptStream::Control)
                .get(self.ordinal)
            else {
                self.done = true;
                break;
            };
            located.validate(view)?;
            self.ordinal += 1;
            self.reduce(*located, region)?;
        }
        Ok(self.done)
    }
    /// Reduce the complete immutable attempt observation under the outer
    /// preparation stamp/source pin. No physical reads or partial authority.
    pub(crate) fn step_authenticated(&mut self, region: u32, work: usize) -> Result<bool> {
        ensure!(!self.poisoned, "control seal discovery requires restart");
        let result = (|| {
            let metadata = self.attempts.as_ref().context("control attempts missing")?;
            ensure!(
                metadata.scope().region == region,
                "control seal discovery storage scope changed"
            );
            for _ in 0..work {
                if self.done {
                    break;
                }
                let located = self
                    .attempts
                    .as_ref()
                    .unwrap()
                    .entries(attempts::AttemptStream::Control)
                    .get(self.ordinal)
                    .copied();
                let Some(located) = located else {
                    self.done = true;
                    break;
                };
                self.ordinal += 1;
                self.reduce(located, region)?;
            }
            Ok(self.done)
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn reduce(&mut self, located: attempts::AttemptEntry, region: u32) -> Result<()> {
        let seal = ControlSeal {
            region,
            position: located.position,
            entry: located.entry,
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
    /// Destructive bounded cleanup after the caller has saved latest(). No
    /// subsequent selection query may use this reduced scratch collection.
    pub(crate) fn discard_one(&mut self) -> Result<bool> {
        ensure!(
            self.done && !self.poisoned,
            "control seal cleanup before completion"
        );
        Ok(self.seals.pop_first().is_some())
    }
    pub(crate) fn attempt_metadata(&self) -> Result<Arc<attempts::ControlAttemptMetadata>> {
        ensure!(
            self.done && !self.poisoned,
            "control seal discovery is incomplete or invalid"
        );
        self.attempts
            .clone()
            .context("control attempt metadata missing")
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
