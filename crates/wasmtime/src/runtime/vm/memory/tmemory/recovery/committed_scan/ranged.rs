//! Byte-sliced physical metadata reads feeding the ordinary event state machine.
//! The outer consumer owns the observation stamp/source pin and checks it before
//! every call; this cursor keeps bytes and values, never a backend borrow.
use super::super::super::durable_log::{BlockMeta, REGION_MAGIC, RegionHeader};
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;

#[derive(Clone, Copy, Debug)]
pub(crate) struct RangedScanProgress {
    pub(crate) bytes: u64,
    /// Includes each fixed-read slice and each Begin/Commit callback.
    pub(crate) operations: usize,
    pub(crate) status: ScanStatus,
}

#[derive(Debug)]
pub(super) struct FixedRead {
    pub(super) bytes: [u8; 48],
    filled: usize,
}

impl Default for FixedRead {
    fn default() -> Self {
        Self {
            bytes: [0; 48],
            filled: 0,
        }
    }
}

impl FixedRead {
    /// Exactly one bounded physical read, with no decoder or backend reread.
    pub(super) fn advance(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        offset: usize,
        len: usize,
        remaining: &mut u64,
    ) -> Result<bool> {
        let count = (len - self.filled).min(usize::try_from(*remaining).unwrap_or(usize::MAX));
        if count == 0 {
            return Ok(false);
        }
        let at = offset
            .checked_add(self.filled)
            .context("staged replay read offset overflow")?;
        let bytes = view.read(at, count)?;
        ensure!(bytes.len() == count, "staged replay short metadata read");
        self.bytes[self.filled..self.filled + count].copy_from_slice(&bytes);
        self.filled += count;
        *remaining -= count as u64;
        Ok(self.filled == len)
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Scope,
    Meta {
        address: IndexedLogBlock,
        region: RegionHeader,
    },
    Header {
        address: IndexedLogBlock,
        meta: BlockMeta,
    },
    Entry {
        position: ReplayPosition,
    },
}

#[derive(Debug)]
pub(super) struct StagedRead {
    read: ReadCursor,
    phase: Phase,
    fixed: FixedRead,
}

impl StagedRead {
    fn new(read: ReadCursor) -> Self {
        Self {
            read,
            phase: Phase::Scope,
            fixed: FixedRead::default(),
        }
    }

    fn advance(
        &mut self,
        cursor: &mut CommittedStreamCursor,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        bytes: &mut u64,
    ) -> Result<Option<ReadResult>> {
        match self.phase {
            Phase::Scope => {
                if !self
                    .fixed
                    .advance(view, 0, size_of::<RegionHeader>(), bytes)?
                {
                    return Ok(None);
                }
                let region =
                    RegionHeader::from_bytes(&self.fixed.bytes[..size_of::<RegionHeader>()])?;
                ensure!(
                    region.magic == REGION_MAGIC && region.storage_incarnation.is_valid(),
                    "GC discovery requires a valid persistent region incarnation"
                );
                ensure!(
                    region.block_size as usize == view.block_size()
                        && region.num_blocks as usize == view.num_blocks(),
                    "GC reader region header changed"
                );
                if let Some(start) = cursor.certified_start {
                    start.validate_scope_parts(
                        region.storage_incarnation,
                        view.block_size(),
                        start.closed().region,
                    )?;
                }
                if let Some(start) = &cursor.certified_prefix {
                    start.validate_scope_parts(
                        region.storage_incarnation,
                        view.block_size(),
                        start.scope().region,
                    )?;
                }
                ensure!(
                    region.storage_incarnation == cursor.incarnation,
                    "ranged replay storage incarnation changed"
                );
                let Some(address) = index.resident_block_at(self.read.ordinal)? else {
                    ensure!(
                        cursor.certified_start.is_none() || self.read.previous_sequence.is_none(),
                        "certified replay tail disappeared from its index"
                    );
                    if let Some(start) = cursor.initial_certified_start {
                        ensure!(
                            matches!(start.resume(), CertifiedResume::EmptyFrontier { .. }),
                            "certified replay required tail is missing"
                        );
                    }
                    return Ok(Some(ReadResult::End));
                };
                ensure!(
                    (address.block as usize) < view.num_blocks(),
                    "GC reader block outside region"
                );
                self.phase = Phase::Meta { address, region };
            }
            Phase::Meta { address, region } => {
                let offset = (region.block_table_start_block as usize)
                    .checked_mul(view.block_size())
                    .and_then(|base| {
                        (address.block as usize)
                            .checked_mul(BlockMeta::BYTE_LEN)
                            .and_then(|delta| base.checked_add(delta))
                    })
                    .context("staged replay block metadata offset overflow")?;
                if !self
                    .fixed
                    .advance(view, offset, BlockMeta::BYTE_LEN, bytes)?
                {
                    return Ok(None);
                }
                let meta = BlockMeta::from_bytes(&self.fixed.bytes[..BlockMeta::BYTE_LEN])?;
                self.phase = Phase::Header { address, meta };
            }
            Phase::Header { address, meta } => {
                let offset = (address.block as usize)
                    .checked_mul(view.block_size())
                    .context("staged replay log offset overflow")?;
                if !self
                    .fixed
                    .advance(view, offset, size_of::<LogBlockHeader>(), bytes)?
                {
                    return Ok(None);
                }
                let header =
                    LogBlockHeader::from_bytes(&self.fixed.bytes[..size_of::<LogBlockHeader>()])?;
                let position = cursor.validate_read_metadata(
                    view.block_size(),
                    address,
                    meta,
                    header,
                    &mut self.read,
                )?;
                if self.read.entry == header.entry_count {
                    let next = self
                        .read
                        .ordinal
                        .checked_add(1)
                        .context("replay log ordinal overflow")?;
                    if index.resident_block_at(next)?.is_none() {
                        return Ok(Some(ReadResult::End));
                    }
                    self.read.ordinal = next;
                    self.read.entry = 0;
                    return Ok(Some(ReadResult::BlockEnd));
                }
                self.phase = Phase::Entry { position };
            }
            Phase::Entry { position } => {
                let offset = (position.block as usize)
                    .checked_mul(view.block_size())
                    .and_then(|base| base.checked_add(size_of::<LogBlockHeader>()))
                    .and_then(|base| {
                        (self.read.entry as usize)
                            .checked_mul(size_of::<TxLogEntry>())
                            .and_then(|delta| base.checked_add(delta))
                    })
                    .context("replay entry byte offset overflow")?;
                if !self
                    .fixed
                    .advance(view, offset, size_of::<TxLogEntry>(), bytes)?
                {
                    return Ok(None);
                }
                let entry = CommittedStreamCursor::validate_read_entry(
                    &self.fixed.bytes[..size_of::<TxLogEntry>()],
                    position,
                )?;
                self.read.entry += 1;
                return Ok(Some(ReadResult::Entry(entry, position)));
            }
        }
        self.fixed = FixedRead::default();
        Ok(None)
    }
}

impl CommittedStreamCursor {
    /// Uses the same Begin/Entry/Commit reducer and validators as `step`, with
    /// every RegionHeader/BlockMeta/LogHeader/entry read charged in byte slices.
    /// Callback work is external: emit at most one bounded consumer operation.
    /// A resident index and stable persistent view are mandatory. Neither this
    /// method nor its fixed decoders authenticates variable-size record bodies.
    pub(crate) fn step_ranged(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        budget: ReadBudget,
        emit: &mut dyn FnMut(CommittedScanEvent) -> Result<()>,
    ) -> Result<RangedScanProgress> {
        let result = (|| {
            ensure!(
                !self.poisoned,
                "committed scan cursor invalidated by prior error"
            );
            ensure!(
                budget.work > 0 && budget.bytes > 0,
                "ranged replay budget must be positive"
            );
            let mut remaining = budget.bytes;
            let progress = self.step_inner(
                view,
                index,
                usize::try_from(budget.work).unwrap_or(usize::MAX),
                emit,
                Some(&mut remaining),
            )?;
            Ok(RangedScanProgress {
                bytes: budget.bytes - remaining,
                operations: progress.operations,
                status: progress.status,
            })
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    pub(super) fn read_staged(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        index: &dyn RecoveryLogIndex,
        read: &mut ReadCursor,
        bytes: &mut u64,
    ) -> Result<Option<ReadResult>> {
        let mut staged = self
            .ranged_read
            .take()
            .unwrap_or_else(|| StagedRead::new(*read));
        // Once header validation advances its private read, the caller's read
        // remains at the operation start until entry/end completion.
        let result = staged.advance(self, view, index, bytes)?;
        if result.is_some() {
            *read = staged.read;
        } else {
            self.ranged_read = Some(staged);
        }
        Ok(result)
    }
}
