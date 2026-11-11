//! Metadata-only authentication of a replay index, one descriptor per unit.
use super::super::super::durable_log::{BlockMeta, REGION_MAGIC, RegionHeader};
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
mod ranged;

#[derive(Debug)]
enum Start {
    Closed(CertifiedStreamStart),
    Prefix(CertifiedPrefixStart),
}

/// Owns only the opaque authority and fixed traversal state. No replay cursor
/// is available until the entire index and exact resume claim validate.
#[derive(Debug)]
pub(crate) struct CertifiedReplayCursorBuilder {
    start: Start,
    region: u32,
    ordinal: usize,
    previous: Option<u32>,
    first: Option<(usize, IndexedLogBlock)>,
    incarnation: Option<StorageIncarnation>,
    done: bool,
    poisoned: bool,
    staged: Option<ranged::BuilderRead>,
}

impl CertifiedReplayCursorBuilder {
    pub(crate) fn from_start(start: CertifiedStreamStart, region: u32) -> Self {
        Self::new(Start::Closed(start), region)
    }

    /// A preparation-only claim can be constructed only inside the private
    /// selected closure. The caller retains this builder/cursor there until
    /// every semantic gate succeeds; it cannot substitute for a bundle proof.
    pub(in crate::runtime::vm::memory::tmemory::recovery) fn from_selection(
        claim: super::super::control::semantic::selection::SelectionReplayClaim,
    ) -> Result<Self> {
        let region = claim.cut().scope.region;
        Ok(Self::from_start(
            CertifiedStreamStart::from_selection(&claim)?,
            region,
        ))
    }

    pub(crate) fn from_prefix(start: CertifiedPrefixStart, region: u32) -> Self {
        Self::new(Start::Prefix(start), region)
    }

    fn new(start: Start, region: u32) -> Self {
        Self {
            start,
            region,
            ordinal: 0,
            previous: None,
            first: None,
            incarnation: None,
            done: false,
            poisoned: false,
            staged: None,
        }
    }

    /// Work accounting covers one index descriptor (or terminal absence) per
    /// unit. Fixed metadata reads here are NOT byte-sliced; callers needing a
    /// byte bound must also stage their plan preparation, not hide this drain.
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        work: usize,
    ) -> Result<ScanProgress> {
        let result = self.step_inner(view, index, work);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn step_inner(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        work: usize,
    ) -> Result<ScanProgress> {
        ensure!(
            !self.poisoned,
            "certified replay builder invalidated by prior error"
        );
        ensure!(work > 0, "certified replay builder budget must be positive");
        if self.done {
            return Ok(ScanProgress {
                operations: 0,
                status: ScanStatus::Exhausted,
            });
        }
        match &self.start {
            Start::Closed(start) => start.validate_scope(view, self.region)?,
            Start::Prefix(start) => start.validate_scope(view, self.region)?,
        }
        let incarnation = view.storage_incarnation()?;
        ensure!(
            self.incarnation.is_none_or(|old| old == incarnation),
            "certified replay builder storage changed"
        );
        self.incarnation = Some(incarnation);
        ensure!(
            self.staged.is_none(),
            "cannot switch builder mode during a staged read"
        );
        let (stream, _) = self.stream_floor();
        for operation in 0..work {
            let Some(address) = index.block_at(view, self.ordinal)? else {
                self.validate_finish()?;
                self.done = true;
                return Ok(ScanProgress {
                    operations: operation + 1,
                    status: ScanStatus::Exhausted,
                });
            };
            validate_certified_block(view, address, stream)?;
            let header = view.log_block_header(address.block)?;
            self.consume(address, header)?;
        }
        Ok(ScanProgress {
            operations: work,
            status: ScanStatus::More,
        })
    }

    fn stream_floor(&self) -> (u32, u32) {
        match &self.start {
            Start::Closed(start) => (
                start.closed().stream,
                match start.resume() {
                    CertifiedResume::RetainedBoundary => start.closed().block_sequence,
                    CertifiedResume::RequiredTail(first) => first.sequence,
                    CertifiedResume::EmptyFrontier {
                        next_log_sequence, ..
                    } => next_log_sequence,
                },
            ),
            Start::Prefix(start) => (start.stream(), start.endpoint().next_log_sequence),
        }
    }

    fn consume(&mut self, address: IndexedLogBlock, header: LogBlockHeader) -> Result<()> {
        let (_, first_sequence) = self.stream_floor();
        if let Some(previous) = self.previous {
            ensure!(
                address.sequence > previous,
                "certified replay index is not strictly ordered"
            );
            if previous >= first_sequence {
                ensure!(
                    previous.checked_add(1) == Some(address.sequence),
                    "certified replay index has an uncovered gap"
                );
            }
        }
        match &self.start {
            Start::Closed(start) => {
                let cut = start.closed();
                if address.sequence == cut.block_sequence {
                    ensure!(
                        address.block == cut.log_block && address.generation == cut.log_generation,
                        "certified cut block identity mismatch"
                    );
                    if !matches!(start.resume(), CertifiedResume::RetainedBoundary) {
                        ensure!(
                            header.entry_count == cut.next_entry,
                            "certified retired cut block still contains an uncovered tail"
                        );
                    }
                }
                if address.sequence >= first_sequence && self.first.is_none() {
                    let entry = if matches!(start.resume(), CertifiedResume::RetainedBoundary) {
                        cut.next_entry
                    } else {
                        0
                    };
                    validate_certified_first(*start, address, entry)?;
                    ensure!(
                        entry <= header.entry_count,
                        "certified replay boundary exceeds retained tail"
                    );
                }
            }
            Start::Prefix(start) => {
                if let Some(end) = start.endpoint().last_log {
                    if address.sequence == end.sequence {
                        ensure!(
                            address.block == end.block
                                && address.generation == end.generation
                                && header.entry_count == end.entry,
                            "retained maintenance endpoint changed"
                        );
                    }
                }
            }
        }
        if address.sequence >= first_sequence && self.first.is_none() {
            self.first = Some((self.ordinal, address));
        }
        self.previous = Some(address.sequence);
        self.ordinal = self
            .ordinal
            .checked_add(1)
            .context("certified replay index ordinal overflow")?;
        Ok(())
    }

    fn validate_finish(&self) -> Result<()> {
        match &self.start {
            Start::Closed(start) => {
                ensure!(
                    self.first.is_some()
                        || matches!(start.resume(), CertifiedResume::EmptyFrontier { .. }),
                    "certified replay required tail is missing"
                );
            }
            Start::Prefix(start) => match (start.resume(), self.first) {
                (MaintenanceResume::RequiredTail(expected), Some((_, actual))) => ensure!(
                    actual.sequence == start.endpoint().next_log_sequence
                        && actual.sequence == expected.sequence
                        && actual.block == expected.block
                        && actual.generation == expected.generation
                        && expected.entry == 0,
                    "maintenance replay required successor changed"
                ),
                (MaintenanceResume::RequiredTail(_), None) => {
                    bail!("maintenance replay required successor missing")
                }
                (MaintenanceResume::EmptyFrontier, Some((_, actual))) => ensure!(
                    actual.sequence == start.endpoint().next_log_sequence,
                    "maintenance replay does not begin at exact sequence floor"
                ),
                (MaintenanceResume::EmptyFrontier, None) => {}
            },
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<CommittedStreamCursor> {
        ensure!(
            !self.poisoned && self.done,
            "certified replay builder incomplete or poisoned"
        );
        let incarnation = self
            .incarnation
            .context("certified replay builder has no scope")?;
        let stream = match &self.start {
            Start::Closed(start) => start.closed().stream,
            Start::Prefix(start) => start.stream(),
        };
        let mut cursor = CommittedStreamCursor::new(incarnation, stream);
        cursor.read.ordinal = self.first.map_or(self.ordinal, |(at, _)| at);
        match self.start {
            Start::Closed(start) => {
                cursor.read.entry = if matches!(start.resume(), CertifiedResume::RetainedBoundary) {
                    start.closed().next_entry
                } else {
                    0
                };
                cursor.safe_position = Some(start.closed().replay_position());
                cursor.certified_start = Some(start);
                cursor.initial_certified_start = Some(start);
            }
            Start::Prefix(start) => {
                if let Some((_, address)) = self.first {
                    cursor.initial_boundary = Some(ReplayPosition {
                        incarnation,
                        stream,
                        block: address.block,
                        generation: address.generation,
                        sequence: address.sequence,
                        entry: 0,
                    });
                }
                cursor.certified_prefix = Some(start);
            }
        }
        Ok(cursor)
    }
}
