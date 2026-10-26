//! Inactive reader authority for a closed, possibly physically retired prefix.
//!
//! This is deliberately not a decoded receipt or a writer's observed cut. There
//! is no production constructor: a future control-module semantic validator
//! must first select the latest committed seal, validate scope/nonce/carrier
//! closure and all cumulative class discharges, then mint this capability.
//! Neither decoding a codec descriptor nor validating a retained closing LP is
//! sufficient. A test-only constructor supplies those assumptions in fixtures.

use super::super::closed_cuts::ClosedLogPosition;
use super::super::committed_scan::ReplayPosition;
use super::super::*;

/// Resume claims transferred by a validated control authority. These descriptors
/// alone confer no authority; only the opaque wrapper can start certified replay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CertifiedResume {
    /// Keep the cut block, including any entries following the cut in that block.
    RetainedBoundary,
    /// The closing block was wholly covered and permanently removed from the
    /// append path. This exact successor must remain, even when it is empty.
    RequiredTail(ReplayPosition),
    /// No retained successor was required at capture. Reopen must seed these
    /// allocation floors before allowing appends. Future tails start exactly at
    /// next_log_sequence; this does not detect illegal erasure of every later LP.
    EmptyFrontier {
        next_log_sequence: u32,
        next_object_data_sequence: u32,
        next_undo_data_sequence: u32,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CertifiedStreamStart {
    closed: ClosedLogPosition,
    seal_serial: u64,
    capture_nonce: u64,
    resume: CertifiedResume,
}

impl CertifiedStreamStart {
    pub(crate) fn closed(self) -> ClosedLogPosition {
        self.closed
    }

    pub(crate) fn resume(self) -> CertifiedResume {
        self.resume
    }

    /// Structural checks on already certified authority; this grants nothing
    /// from raw bytes and never loads the retired closing block or its LP.
    pub(crate) fn validate_scope(
        self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
    ) -> Result<()> {
        self.validate_shape()?;
        ensure!(
            self.closed.region == region
                && self.closed.replay_position().incarnation == view.storage_incarnation()?,
            "certified replay storage scope mismatch"
        );
        let capacity = view
            .block_size()
            .checked_sub(size_of::<super::super::super::durable_log::LogBlockHeader>())
            .context("certified replay block is smaller than its log header")?
            / size_of::<TxLogEntry>();
        ensure!(
            self.closed.next_entry as usize <= capacity,
            "certified closing position exceeds log capacity"
        );
        Ok(())
    }

    fn validate_shape(self) -> Result<()> {
        ensure!(
            self.seal_serial != 0 && self.capture_nonce != 0,
            "certified replay authority identity is empty"
        );
        // Generation zero is the allocator's valid initial generation, not an
        // absent-reference sentinel. The cursor checks exact retained identity.
        ensure!(
            self.closed.next_entry != 0 && self.closed.final_txid <= u32::MAX >> 1,
            "certified replay cut is not a closed transaction position"
        );
        match self.resume {
            CertifiedResume::RetainedBoundary => {}
            CertifiedResume::RequiredTail(first) => {
                ensure!(
                    first.incarnation == self.closed.replay_position().incarnation
                        && first.stream == self.closed.stream
                        && first.entry == 0
                        && self.closed.block_sequence.checked_add(1) == Some(first.sequence),
                    "certified successor identity or sequence mismatch"
                );
            }
            CertifiedResume::EmptyFrontier {
                next_log_sequence, ..
            } => {
                ensure!(
                    self.closed.block_sequence.checked_add(1) == Some(next_log_sequence),
                    "certified empty frontier sequence mismatch"
                );
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        closed: ClosedLogPosition,
        seal_serial: u64,
        capture_nonce: u64,
        resume: CertifiedResume,
    ) -> Result<Self> {
        let start = Self {
            closed,
            seal_serial,
            capture_nonce,
            resume,
        };
        start.validate_shape()?;
        Ok(start)
    }
}
