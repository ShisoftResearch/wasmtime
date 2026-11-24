//! Immutable byte/LP plan for one control batch. NOT capture, reservation,
//! commitment, admission, or trim authority.
//!
//! Construction verifies structural closure and allocation-frontier arithmetic.
//! It cannot prove the producer included every required semantic fact. A physical
//! reservation must bind this exact plan under storage admission before any write;
//! no unreserved publication path is provided here. Runtime publication must also
//! read back the selected seal/closure after its actual final durability fence.
//!
//! Encoding and closure hashing are synchronous O(batch bytes), retaining the
//! encoded records in RAM without an arbitrary cap or spill path. The planner
//! must additionally reserve successors/copy/progress dependencies; these records
//! describe only the carrier/seal portion of that larger reservation.

use super::gc_control::{
    ControlBatchAccumulator, ControlBatchId, ControlCarrier, ControlEnvelope, ControlScope,
};
use super::{DurableDataStream, RecoveredGcRecord};
use crate::prelude::*;
use crate::runtime::vm::TxLogEntryRole;
use crate::runtime::vm::block_region::{
    ControlAllocationFrontiers, GC_CARRIER_STREAM, GC_CONTROL_STREAM,
};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ControlRecordKind {
    Carrier,
    Seal,
}

/// LP intent only. The actual append supplies location/generation and CRC and
/// produces its own native receipt. There is no fabricated physical LP here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ControlLpMetadata {
    logical_id: u64,
    version: u32,
    tx_meta: u32,
}
impl ControlLpMetadata {
    pub(crate) fn logical_id(&self) -> u64 {
        self.logical_id
    }
    pub(crate) fn version(&self) -> u32 {
        self.version
    }
    pub(crate) fn tx_meta(&self) -> u32 {
        self.tx_meta
    }
    pub(crate) fn role(&self) -> TxLogEntryRole {
        TxLogEntryRole::Gc
    }
}

#[derive(Debug)]
pub(crate) struct ControlPlannedRecord {
    scope: ControlScope,
    kind: ControlRecordKind,
    stream: u32,
    data_stream: u32,
    txid: u32,
    epoch: u64,
    sequence: u64,
    lp: ControlLpMetadata,
    encoded_data: Vec<u8>,
}
impl ControlPlannedRecord {
    fn new(
        scope: ControlScope,
        kind: ControlRecordKind,
        stream: u32,
        txid: u32,
        epoch: u64,
        sequence: u64,
        payload: Vec<u8>,
    ) -> Result<Self> {
        ensure!(
            txid > 0 && txid <= u32::MAX >> 1,
            "control LP transaction ID exhausted or zero"
        );
        let data_stream = DurableDataStream::ObjectPublication.file_backed_stream_id(stream)?;
        let encoded_data = RecoveredGcRecord {
            stream_id: stream,
            txid,
            epoch,
            sequence,
            payload,
        }
        .encode()?;
        Ok(Self {
            scope,
            kind,
            stream,
            data_stream,
            txid,
            epoch,
            sequence,
            lp: ControlLpMetadata {
                logical_id: epoch,
                version: txid,
                tx_meta: (txid << 1) | 1,
            },
            encoded_data,
        })
    }
    pub(crate) fn scope(&self) -> ControlScope {
        self.scope
    }
    pub(crate) fn kind(&self) -> ControlRecordKind {
        self.kind
    }
    /// Logical log stream. Data allocation uses data_stream(), not this ID.
    pub(crate) fn stream(&self) -> u32 {
        self.stream
    }
    pub(crate) fn data_stream(&self) -> u32 {
        self.data_stream
    }
    pub(crate) fn txid(&self) -> u32 {
        self.txid
    }
    #[cfg(test)]
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }
    #[cfg(test)]
    pub(crate) fn sequence(&self) -> u64 {
        self.sequence
    }
    pub(crate) fn lp_metadata(&self) -> &ControlLpMetadata {
        &self.lp
    }
    /// Complete GC record, including its 24-byte data header, wrapper and CRC.
    pub(crate) fn encoded_data(&self) -> &[u8] {
        &self.encoded_data
    }
}

/// Private fields and borrowed accessors keep reservation inputs immutable.
/// Not Clone: a future reservation should own this exact plan, rather than bind
/// only a batch ID (which by itself does not distinguish different payloads).
#[derive(Debug)]
pub(crate) struct ControlPublicationPlan {
    envelope: ControlEnvelope,
    records: Vec<ControlPlannedRecord>,
    total_data_bytes: u64,
}
const CARRIER_GROUP_TARGET: usize = 64 * 1024;

impl ControlPublicationPlan {
    pub(crate) fn new(
        envelope: ControlEnvelope,
        carriers: Vec<ControlCarrier>,
        frontiers: &ControlAllocationFrontiers,
    ) -> Result<Self> {
        Self::with_carrier_target(envelope, carriers, frontiers, CARRIER_GROUP_TARGET)
    }

    fn with_carrier_target(
        envelope: ControlEnvelope,
        carriers: Vec<ControlCarrier>,
        frontiers: &ControlAllocationFrontiers,
        target: usize,
    ) -> Result<Self> {
        ensure!(target > 0, "zero control carrier group target");
        ensure!(
            envelope.id.scope == frontiers.scope,
            "control plan frontier scope mismatch"
        );
        ensure!(
            envelope.id.serial == frontiers.next_control_serial
                && envelope.id.nonce == frontiers.next_attempt_nonce,
            "control plan does not use fresh serial and nonce frontiers"
        );
        ensure!(
            frontiers.next_control_txid > 0
                && frontiers.next_control_txid <= u32::MAX >> 1
                && frontiers.next_carrier_txid > 0
                && frontiers.next_carrier_txid <= u32::MAX >> 1,
            "control plan transaction frontier exhausted or zero"
        );
        ensure!(
            envelope.total == u64::try_from(carriers.len())?,
            "control plan carrier count mismatch"
        );
        let mut accumulator = ControlBatchAccumulator::new(envelope.id)?;
        for carrier in carriers {
            accumulator.push(carrier)?;
        }
        let carriers = accumulator.verify(&envelope)?;
        let mut records = Vec::new();
        let mut payload = Vec::new();
        let mut first_ordinal = 0;
        for carrier in carriers {
            let frame = carrier.encode()?;
            let combined = payload
                .len()
                .checked_add(frame.len())
                .context("control group length overflow")?;
            if !payload.is_empty() && combined > target {
                Self::push_group(
                    &mut records,
                    &envelope,
                    frontiers,
                    first_ordinal,
                    core::mem::take(&mut payload),
                )?;
            }
            if payload.is_empty() {
                first_ordinal = carrier.ordinal;
            }
            payload
                .try_reserve(frame.len())
                .context("cannot reserve control group payload")?;
            payload.extend_from_slice(&frame);
        }
        if !payload.is_empty() {
            Self::push_group(&mut records, &envelope, frontiers, first_ordinal, payload)?;
        }
        let seal = ControlPlannedRecord::new(
            envelope.id.scope,
            ControlRecordKind::Seal,
            GC_CONTROL_STREAM,
            frontiers.next_control_txid,
            envelope.id.serial,
            envelope.id.serial,
            envelope.encode()?,
        )?;
        records
            .try_reserve(1)
            .context("cannot reserve control seal")?;
        records.push(seal);
        let total_data_bytes = records.iter().try_fold(0u64, |total, record| {
            total
                .checked_add(u64::try_from(record.encoded_data.len())?)
                .context("control plan byte count overflow")
        })?;
        Ok(Self {
            envelope,
            records,
            total_data_bytes,
        })
    }
    fn push_group(
        records: &mut Vec<ControlPlannedRecord>,
        envelope: &ControlEnvelope,
        frontiers: &ControlAllocationFrontiers,
        first_ordinal: u64,
        payload: Vec<u8>,
    ) -> Result<()> {
        // LP identities count physical groups, independently of fact ordinals.
        // All arithmetic and encoding finish before reservation or durable I/O.
        let txid = frontiers
            .next_carrier_txid
            .checked_add(u32::try_from(records.len())?)
            .context("control carrier transaction range overflow")?;
        let record = ControlPlannedRecord::new(
            envelope.id.scope,
            ControlRecordKind::Carrier,
            GC_CARRIER_STREAM,
            txid,
            envelope.id.nonce,
            first_ordinal,
            payload,
        )?;
        records
            .try_reserve(1)
            .context("cannot reserve control group record")?;
        records.push(record);
        Ok(())
    }
    pub(crate) fn id(&self) -> ControlBatchId {
        self.envelope.id
    }
    pub(crate) fn envelope(&self) -> &ControlEnvelope {
        &self.envelope
    }
    /// Groups of complete frames in canonical ordinal order, followed by one
    /// seal. Each group uses one singleton GC final LP and the unchanged
    /// data/LP/visible-count persistence acknowledgments. A single frame larger
    /// than the grouping target is kept whole; the target is not a codec cap.
    pub(crate) fn records(&self) -> &[ControlPlannedRecord] {
        &self.records
    }
    pub(crate) fn total_data_bytes(&self) -> u64 {
        self.total_data_bytes
    }
}

#[cfg(test)]
mod tests;
