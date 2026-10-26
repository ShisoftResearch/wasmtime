//! Addressed immutable GC metadata in the main transaction-log storage.
//!
//! Appended pages are not publications. Only `publish` makes a manifest visible
//! to recovery, after all prior pages have reached persistence. A publication
//! error has an uncertain outcome: discard the adapter and rediscover committed
//! manifests before issuing another publication.

use crate::prelude::*;
use alloc::vec::Vec;

/// Bound on one complete encoded metadata record, including storage framing.
pub const MAX_GC_PAGE_BYTES: usize = 64 * 1024;
/// Existing GC framing (40 bytes) plus the addressed-record envelope (4 bytes).
pub const MAX_GC_PAGE_PAYLOAD_BYTES: usize = MAX_GC_PAGE_BYTES - 44;

/// Fixed, portable address; block numbers are region-local, never composite.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct GcPageRef {
    pub incarnation_high: u64,
    pub incarnation_low: u64,
    pub region: u32,
    pub chunk: u32,
    pub block: u32,
    pub generation: u32,
    pub offset: u32,
    /// Complete encoded record length, including framing and checksum.
    pub len: u32,
    pub stream: u32,
    pub txid: u32,
    pub epoch: u64,
    pub sequence: u64,
    /// Stored framing CRC (all encoded bytes before the checksum trailer).
    pub checksum: u32,
    /// Zero is an immutable page, one is a committed-manifest candidate.
    pub kind: u32,
}

impl GcPageRef {
    pub const ENCODED_LEN: usize = 80;

    pub fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let mut bytes = [0; Self::ENCODED_LEN];
        bytes[..8].copy_from_slice(&self.incarnation_high.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.incarnation_low.to_le_bytes());
        for (i, value) in [
            self.region,
            self.chunk,
            self.block,
            self.generation,
            self.offset,
            self.len,
            self.stream,
            self.txid,
        ]
        .into_iter()
        .enumerate()
        {
            bytes[16 + i * 4..20 + i * 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[48..56].copy_from_slice(&self.epoch.to_le_bytes());
        bytes[56..64].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[64..68].copy_from_slice(&self.checksum.to_le_bytes());
        bytes[68..72].copy_from_slice(&self.kind.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == Self::ENCODED_LEN && bytes[72..] == [0; 8],
            "invalid GC page reference encoding"
        );
        let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let u64_at = |at| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let reference = Self {
            incarnation_high: u64_at(0),
            incarnation_low: u64_at(8),
            region: u32_at(16),
            chunk: u32_at(20),
            block: u32_at(24),
            generation: u32_at(28),
            offset: u32_at(32),
            len: u32_at(36),
            stream: u32_at(40),
            txid: u32_at(44),
            epoch: u64_at(48),
            sequence: u64_at(56),
            checksum: u32_at(64),
            kind: u32_at(68),
        };
        reference.validate()?;
        Ok(reference)
    }

    pub fn validate(self) -> Result<()> {
        ensure!(
            self.incarnation_high != 0 || self.incarnation_low != 0,
            "GC page reference has no storage incarnation"
        );
        ensure!(
            (40..=MAX_GC_PAGE_BYTES).contains(&(self.len as usize))
                && self.kind <= 1
                && self.txid <= u32::MAX >> 1,
            "invalid GC page reference bounds or identity"
        );
        Ok(())
    }
}

/// Backend independent persistence contract used by paged GC metadata.
pub trait GcPageStore {
    /// Read and validate one addressed page; this does not prove publication.
    fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>>;
    /// Stage an immutable page without adding a main-log entry.
    fn append_page(&mut self, payload: &[u8]) -> Result<GcPageRef>;
    /// Persist staged pages, commit this manifest in the main log, and fence.
    fn publish(&mut self, payload: &[u8]) -> Result<GcPageRef>;
}
