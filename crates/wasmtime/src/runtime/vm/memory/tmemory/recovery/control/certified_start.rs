//! Inactive reader authority for a closed, possibly physically retired prefix.
//!
//! This is deliberately not a decoded receipt or a writer's observed cut. The
//! production constructor accepts only a private selected semantic bundle.
//! Runtime recovery activation remains separate; test fixtures have their own
//! explicit constructor. Neither decoding nor retained-LP validation suffices.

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
    /// Only a privately constructed selected semantic bundle can supply this
    /// capability. Wire descriptors and writer preflight do not suffice.
    pub(super) fn from_bundle(
        bundle: &super::semantic::ValidatedControlBundle,
        scope: crate::runtime::transaction::persist::gc_control::ControlScope,
        stream: u32,
    ) -> Result<Self> {
        use crate::runtime::transaction::persist::gc_control::ControlResume;
        let cut = bundle
            .cut_for_start(scope, stream)?
            .context("genesis grants no prefix authority")?;
        let closed = ClosedLogPosition {
            incarnation_high: scope.incarnation_high,
            incarnation_low: scope.incarnation_low,
            region: scope.region,
            stream,
            log_block: cut.closed.block,
            log_generation: cut.closed.generation,
            block_sequence: cut.closed.sequence,
            next_entry: cut.closed.entry,
            final_txid: cut.final_txid,
        };
        let resume = match cut.resume {
            ControlResume::RetainedBoundary(_) => CertifiedResume::RetainedBoundary,
            ControlResume::RetiredThroughBlock { first_retained: p } => {
                CertifiedResume::RequiredTail(ReplayPosition {
                    incarnation: closed.replay_position().incarnation,
                    stream,
                    block: p.block,
                    generation: p.generation,
                    sequence: p.sequence,
                    entry: p.entry,
                })
            }
            ControlResume::FullyRetiredEmpty { next_log_sequence } => {
                CertifiedResume::EmptyFrontier {
                    next_log_sequence,
                    next_object_data_sequence: cut.next_object_data_sequence,
                    next_undo_data_sequence: cut.next_undo_data_sequence,
                }
            }
        };
        let value = Self {
            closed,
            seal_serial: bundle.id().serial,
            capture_nonce: bundle.id().nonce,
            resume,
        };
        value.validate_shape()?;
        Ok(value)
    }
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

/// A raw maintenance prefix authenticated by a selected complete replacement.
/// This is NOT ClosedLogPosition: its endpoint may end in provisional entries.
#[derive(Clone, Debug)]
pub(crate) struct CertifiedPrefixStart {
    scope: crate::runtime::transaction::persist::gc_control::ControlScope,
    stream: u32,
    batch: crate::runtime::transaction::persist::gc_control::ControlBatchId,
    prefix: crate::runtime::transaction::persist::gc_control::MaintenancePrefix,
}
impl CertifiedPrefixStart {
    pub(super) fn from_bundle(
        bundle: &super::semantic::ValidatedControlBundle,
        scope: crate::runtime::transaction::persist::gc_control::ControlScope,
        stream: u32,
    ) -> Result<Self> {
        let prefix = bundle
            .maintenance_prefix(scope, stream)?
            .context("stream has no selected maintenance replacement")?
            .clone();
        Ok(Self {
            scope,
            stream,
            batch: bundle.id(),
            prefix,
        })
    }
    pub(crate) fn scope(&self) -> crate::runtime::transaction::persist::gc_control::ControlScope {
        self.scope
    }
    pub(crate) fn stream(&self) -> u32 {
        self.stream
    }
    pub(crate) fn batch(&self) -> crate::runtime::transaction::persist::gc_control::ControlBatchId {
        self.batch
    }
    pub(crate) fn endpoint(
        &self,
    ) -> &crate::runtime::transaction::persist::gc_control::CapturedEndpoint {
        &self.prefix.endpoint
    }
    pub(crate) fn resume(
        &self,
    ) -> crate::runtime::transaction::persist::gc_control::MaintenanceResume {
        self.prefix.resume
    }
    pub(crate) fn validate_scope(
        &self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
    ) -> Result<()> {
        let inc = view.storage_incarnation()?;
        ensure!(
            region == self.scope.region
                && inc.high == self.scope.incarnation_high
                && inc.low == self.scope.incarnation_low,
            "maintenance prefix storage scope mismatch"
        );
        ensure!(
            self.batch.serial != 0 && self.batch.nonce != 0,
            "maintenance prefix has no authority"
        );
        Ok(())
    }
}
