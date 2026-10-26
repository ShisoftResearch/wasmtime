//! Exact, exclusive transaction boundaries. Append positions and commit counts
//! cannot be converted to these positions without checking the final LP.
use super::super::durable_log::StorageIncarnation;
use super::committed_scan::{
    CommittedScanEvent, CommittedStreamCursor, RecoveryLogIndex, ReplayPosition, ScanProgress,
    ScanStatus,
};
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ClosedLogPosition {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
    pub(crate) stream: u32,
    pub(crate) log_block: u32,
    pub(crate) log_generation: u32,
    pub(crate) block_sequence: u32,
    pub(crate) next_entry: u32,
    pub(crate) final_txid: u32,
}

impl ClosedLogPosition {
    pub(crate) fn encode(self) -> [u8; 64] {
        let mut out = [0; 64];
        out[..8].copy_from_slice(&self.incarnation_high.to_le_bytes());
        out[8..16].copy_from_slice(&self.incarnation_low.to_le_bytes());
        for (i, value) in [
            self.region,
            self.stream,
            self.log_block,
            self.log_generation,
            self.block_sequence,
            self.next_entry,
            self.final_txid,
        ]
        .into_iter()
        .enumerate()
        {
            out[16 + i * 4..20 + i * 4].copy_from_slice(&value.to_le_bytes());
        }
        out
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == 64 && bytes[44..].iter().all(|b| *b == 0),
            "invalid closed cut framing"
        );
        let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let cut = Self {
            incarnation_high: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            incarnation_low: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            region: u32_at(16),
            stream: u32_at(20),
            log_block: u32_at(24),
            log_generation: u32_at(28),
            block_sequence: u32_at(32),
            next_entry: u32_at(36),
            final_txid: u32_at(40),
        };
        ensure!(
            cut.next_entry > 0 && cut.final_txid <= u32::MAX >> 1,
            "closed cut must follow a final LP"
        );
        Ok(cut)
    }

    pub(crate) fn replay_position(self) -> ReplayPosition {
        ReplayPosition {
            incarnation: StorageIncarnation {
                high: self.incarnation_high,
                low: self.incarnation_low,
            },
            stream: self.stream,
            block: self.log_block,
            generation: self.log_generation,
            sequence: self.block_sequence,
            entry: self.next_entry,
        }
    }

    /// Check only retained log metadata and the closing LP, never its payload.
    pub(crate) fn validate(self, view: &BlockRegionBackendView<'_>, region: u32) -> Result<()> {
        ensure!(
            self.region == region
                && self.replay_position().incarnation == view.storage_incarnation()?,
            "closed cut storage identity mismatch"
        );
        let meta = view.block_meta(self.log_block)?;
        let header = view.log_block_header(self.log_block)?;
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::Log
                && meta.generation == self.log_generation
                && header.magic == LOG_BLOCK_MAGIC
                && header.stream_id == self.stream
                && header.block_seq == self.block_sequence,
            "closed cut log identity mismatch"
        );
        ensure!(
            self.next_entry > 0
                && self.next_entry <= header.entry_count
                && header.entry_count as usize
                    <= (view.block_size() - size_of::<super::super::durable_log::LogBlockHeader>())
                        / size_of::<TxLogEntry>(),
            "closed cut exceeds retained log"
        );
        let entry = view.log_block_entry(self.log_block, self.next_entry - 1)?;
        ensure!(
            entry.validate_crc32() && is_final_lp(entry) && txid(entry) == self.final_txid,
            "closed cut does not follow its committed transaction"
        );
        entry.role()?;
        Ok(())
    }

    /// `position` is the address of an ENTRY before increment, as emitted by
    /// CommittedScanEvent::Entry. Never pass Commit.after: that is a boundary.
    /// The closing LP is covered; the entry at next_entry is the first tail.
    pub(crate) fn covers_entry(self, position: ReplayPosition, region: u32) -> Result<bool> {
        ensure!(
            region == self.region
                && position.incarnation == self.replay_position().incarnation
                && position.stream == self.stream,
            "coverage storage or stream mismatch"
        );
        if position.sequence == self.block_sequence {
            ensure!(
                position.block == self.log_block && position.generation == self.log_generation,
                "coverage log address or generation mismatch"
            );
        }
        Ok((position.sequence, position.entry) < (self.block_sequence, self.next_entry))
    }
}

/// Capture under one immutable admission view. An unresolved tail may expose a
/// previous boundary for diagnostics, but `closed_position` refuses to certify
/// a snapshot until the scanner reaches an exhausted, resolved stream.
pub(crate) struct ClosedCutCaptureCursor {
    incarnation: StorageIncarnation,
    scan: CommittedStreamCursor,
    region: u32,
    cut: Option<ClosedLogPosition>,
    ready: bool,
    poisoned: bool,
}

impl ClosedCutCaptureCursor {
    pub(crate) fn new(incarnation: StorageIncarnation, region: u32, stream: u32) -> Self {
        Self {
            incarnation,
            scan: CommittedStreamCursor::new(incarnation, stream),
            region,
            cut: None,
            ready: false,
            poisoned: false,
        }
    }

    pub(crate) fn from_boundary(cut: ClosedLogPosition, ordinal: usize) -> Result<Self> {
        Ok(Self {
            incarnation: cut.replay_position().incarnation,
            scan: CommittedStreamCursor::from_boundary(
                cut.replay_position().incarnation,
                cut.stream,
                ordinal,
                cut.replay_position(),
            )?,
            region: cut.region,
            cut: Some(cut),
            ready: false,
            poisoned: false,
        })
    }

    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        work: usize,
    ) -> Result<ScanProgress> {
        ensure!(!self.poisoned, "closed cut capture requires restart");
        if view.storage_incarnation()? != self.incarnation {
            self.poisoned = true;
            bail!("closed cut capture incarnation mismatch");
        }
        self.ready = false;
        let region = self.region;
        let cut = &mut self.cut;
        let result = self.scan.step(view, index, work, &mut |event| {
            if let CommittedScanEvent::Commit { txid, after } = event {
                *cut = Some(ClosedLogPosition {
                    incarnation_high: after.incarnation.high,
                    incarnation_low: after.incarnation.low,
                    region,
                    stream: after.stream,
                    log_block: after.block,
                    log_generation: after.generation,
                    block_sequence: after.sequence,
                    next_entry: after.entry,
                    final_txid: txid,
                });
            }
            Ok(())
        });
        match result {
            Ok(progress) => {
                self.ready = progress.status == ScanStatus::Exhausted;
                Ok(progress)
            }
            Err(error) => {
                self.poisoned = true;
                Err(error)
            }
        }
    }

    pub(crate) fn closed_position(&self) -> Result<Option<ClosedLogPosition>> {
        ensure!(
            self.ready && !self.poisoned,
            "closed cut capture has unresolved transactions or is incomplete"
        );
        Ok(self.cut)
    }
}

// Reserved maintenance stream identities must never be reassigned to application
// logs, including the removed directory stream. This is rejection/classification,
// not a reader for its former format.
pub(crate) const REMOVED_DIRECTORY_STREAM: u32 = 0x1fff_fffa;

pub(crate) fn is_application_log_stream(stream: u32) -> bool {
    use crate::runtime::transaction::{GC_COPY_STREAM, GC_RELOCATION_STREAM, PAGED_GC_STREAM};
    stream <= 0x3fff_ffff
        && !matches!(
            stream,
            REMOVED_DIRECTORY_STREAM
                | super::control::GC_CONTROL_STREAM
                | super::control::GC_CARRIER_STREAM
                | GC_COPY_STREAM
                | GC_RELOCATION_STREAM
                | PAGED_GC_STREAM
                | 0x1fff_fffe
        )
}
