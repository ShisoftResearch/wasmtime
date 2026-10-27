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
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }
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
impl ControlPublicationPlan {
    pub(crate) fn new(
        envelope: ControlEnvelope,
        carriers: Vec<ControlCarrier>,
        frontiers: &ControlAllocationFrontiers,
    ) -> Result<Self> {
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
        // Check the entire txid range before hashing/encoding any record. Serial,
        // nonce and ordinal are u64 identities independent of these 31-bit IDs.
        if !carriers.is_empty() {
            let last = frontiers
                .next_carrier_txid
                .checked_add(u32::try_from(carriers.len() - 1)?)
                .context("control carrier transaction range overflow")?;
            ensure!(
                last <= u32::MAX >> 1,
                "control carrier transaction range exhausted"
            );
        }
        let record_count = carriers
            .len()
            .checked_add(1)
            .context("control record count overflow")?;
        let mut accumulator = ControlBatchAccumulator::new(envelope.id)?;
        for carrier in carriers {
            accumulator.push(carrier)?;
        }
        let carriers = accumulator.verify(&envelope)?;
        let mut records = Vec::new();
        records
            .try_reserve_exact(record_count)
            .context("cannot reserve control plan records")?;
        let mut total_data_bytes = 0u64;
        for (index, carrier) in carriers.into_iter().enumerate() {
            let txid = frontiers
                .next_carrier_txid
                .checked_add(u32::try_from(index)?)
                .context("control carrier transaction range overflow")?;
            let record = ControlPlannedRecord::new(
                envelope.id.scope,
                ControlRecordKind::Carrier,
                GC_CARRIER_STREAM,
                txid,
                envelope.id.nonce,
                carrier.ordinal,
                carrier.encode()?,
            )?;
            total_data_bytes = total_data_bytes
                .checked_add(u64::try_from(record.encoded_data.len())?)
                .context("control plan byte count overflow")?;
            records.push(record);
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
        total_data_bytes = total_data_bytes
            .checked_add(u64::try_from(seal.encoded_data.len())?)
            .context("control plan byte count overflow")?;
        records.push(seal);
        Ok(Self {
            envelope,
            records,
            total_data_bytes,
        })
    }
    pub(crate) fn id(&self) -> ControlBatchId {
        self.envelope.id
    }
    pub(crate) fn envelope(&self) -> &ControlEnvelope {
        &self.envelope
    }
    /// Canonical ordinal order, followed by exactly one seal. Each needs one
    /// singleton GC final LP and its own actual persistence acknowledgment.
    pub(crate) fn records(&self) -> &[ControlPlannedRecord] {
        &self.records
    }
    pub(crate) fn total_data_bytes(&self) -> u64 {
        self.total_data_bytes
    }
}

#[cfg(test)]
mod tests;
