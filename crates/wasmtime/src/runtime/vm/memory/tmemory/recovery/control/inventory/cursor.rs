//! Bounded physical metadata discovery. No borrowed view survives a step.
use super::super::super::super::durable_log::{
    BlockMeta, LogBlockHeader, REGION_MAGIC, RegionHeader,
};
use super::*;
use crate::runtime::transaction::durable_gc::ReadBudget;
use crate::runtime::vm::block_region::{MappedRegionSource, StorageCoordinationKey};

#[derive(Clone, Copy, Debug)]
struct Extent {
    first: u32,
    meta: BlockMeta,
    end: usize,
    next: usize,
}
#[derive(Clone, Copy, Debug)]
enum Phase {
    Region,
    Blocks,
    Span(Extent),
    Header(Extent),
    OrderLogs,
    Done,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PhysicalInventoryProgress {
    /// One range read, decoded descriptor, ordered-log transfer or transition.
    pub(crate) work: u64,
    /// Exact bytes requested from the mapped view; fixed headers are ranged too.
    pub(crate) bytes: u64,
    pub(crate) complete: bool,
}

/// Caller retains admission/source protection and checks its preparation stamp
/// before each step. Owned backing identity excludes swapping mapped sources;
/// the stamp must exclude same-backing mutation while a header is assembled.
/// Existing durable-log decoders validate every completed fixed-size header.
#[derive(Debug)]
pub(crate) struct PhysicalInventoryCursor {
    region: u32,
    log_only: bool,
    scope: Option<ControlScope>,
    header: Option<RegionHeader>,
    source: Option<Arc<dyn MappedRegionSource>>,
    key: Option<StorageCoordinationKey>,
    blocks: usize,
    at: usize,
    phase: Phase,
    scratch: Vec<u8>,
    streams: BTreeMap<u32, PhysicalStream>,
    logs: BTreeMap<(u32, u32), IndexedLogBlock>,
    poisoned: bool,
}
impl PhysicalInventoryCursor {
    /// O(1): no storage access or discovery. Scratch never exceeds 48 bytes.
    pub(crate) fn new(region: u32) -> Self {
        Self {
            region,
            log_only: false,
            scope: None,
            header: None,
            source: None,
            key: None,
            blocks: 0,
            at: 0,
            phase: Phase::Region,
            scratch: Vec::new(),
            streams: BTreeMap::new(),
            logs: BTreeMap::new(),
            poisoned: false,
        }
    }
    /// Log-only C bootstrap: decode each BlockMeta but inspect headers only
    /// for matching active control/carrier logs, exactly like attempts::inventory.
    /// This result is not a semantic physical inventory or data-floor proof.
    pub(crate) fn log_only(region: u32) -> Self {
        let mut cursor = Self::new(region);
        cursor.log_only = true;
        cursor
    }
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<PhysicalInventoryProgress> {
        ensure!(
            !self.poisoned,
            "physical inventory cursor requires restart after error"
        );
        let result = self.advance(view, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn needs_bytes(&self) -> bool {
        !matches!(self.phase, Phase::Done | Phase::OrderLogs)
            && !(matches!(self.phase, Phase::Blocks) && self.at == self.blocks)
    }
    fn advance(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<PhysicalInventoryProgress> {
        let mut progress = PhysicalInventoryProgress::default();
        if matches!(self.phase, Phase::Done) {
            progress.complete = true;
            return Ok(progress);
        }
        if budget.work == 0 {
            return Ok(progress);
        }
        ensure!(
            budget.bytes > 0 || !self.needs_bytes(),
            "physical metadata needs a positive byte budget"
        );
        let source = view
            .mapped_region_source()
            .context("physical cursor requires an owned mapped source")?;
        let key = source.storage_coordination_key()?;
        if let Some(old) = &self.key {
            ensure!(
                old == &key && self.blocks == view.num_blocks(),
                "physical inventory source changed"
            );
        } else {
            self.key = Some(key);
            self.source = Some(source);
            self.blocks = view.num_blocks();
        }
        while progress.work < budget.work && !matches!(self.phase, Phase::Done) {
            if self.needs_bytes() && progress.bytes == budget.bytes {
                break;
            }
            progress.bytes += self.unit(view, budget.bytes - progress.bytes)?;
            progress.work += 1;
        }
        progress.complete = matches!(self.phase, Phase::Done);
        Ok(progress)
    }
    fn part(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        offset: usize,
        len: usize,
        budget: u64,
    ) -> Result<(u64, Option<Vec<u8>>)> {
        ensure!(
            self.scratch.len() < len,
            "physical metadata scratch framing changed"
        );
        let count = usize::try_from(budget.min((len - self.scratch.len()) as u64))?;
        ensure!(count > 0, "physical metadata range made no progress");
        let at = offset
            .checked_add(self.scratch.len())
            .context("physical metadata range overflow")?;
        let bytes = view.read(at, count)?;
        ensure!(
            bytes.len() == count,
            "physical metadata range was truncated"
        );
        self.scratch.extend_from_slice(&bytes);
        Ok((
            count as u64,
            if self.scratch.len() == len {
                Some(core::mem::take(&mut self.scratch))
            } else {
                None
            },
        ))
    }
    fn meta_offset(&self, block: usize, view: &BlockRegionBackendView<'_>) -> Result<usize> {
        ensure!(block < self.blocks, "capture block index outside region");
        let header = self.header.context("physical region header missing")?;
        (header.block_table_start_block as usize)
            .checked_mul(view.block_size())
            .and_then(|at| {
                block
                    .checked_mul(BlockMeta::BYTE_LEN)
                    .and_then(|n| at.checked_add(n))
            })
            .context("physical metadata address overflow")
    }
    fn unit(&mut self, view: &BlockRegionBackendView<'_>, budget: u64) -> Result<u64> {
        match self.phase {
            Phase::Region => {
                let (count, bytes) = self.part(view, 0, size_of::<RegionHeader>(), budget)?;
                if let Some(bytes) = bytes {
                    let header = RegionHeader::from_bytes(bytes)?;
                    ensure!(
                        header.magic == REGION_MAGIC
                            && header.storage_incarnation.is_valid()
                            && header.block_size as usize == view.block_size()
                            && header.num_blocks as usize == self.blocks,
                        "physical region header changed"
                    );
                    self.scope = Some(ControlScope {
                        region: self.region,
                        incarnation_high: header.storage_incarnation.high,
                        incarnation_low: header.storage_incarnation.low,
                    });
                    self.header = Some(header);
                    self.phase = Phase::Blocks;
                }
                Ok(count)
            }
            Phase::Blocks => {
                if self.at == self.blocks {
                    self.phase = Phase::OrderLogs;
                    return Ok(0);
                }
                let first = u32::try_from(self.at).context("capture block index overflow")?;
                let (count, bytes) = self.part(
                    view,
                    self.meta_offset(self.at, view)?,
                    BlockMeta::BYTE_LEN,
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let meta = BlockMeta::from_bytes(bytes)?;
                    if self.log_only {
                        if !meta.is_active_or_sealed()?
                            || meta.kind()? != BlockKind::Log
                            || !matches!(
                                meta.owner_thread,
                                super::super::GC_CONTROL_STREAM | super::super::GC_CARRIER_STREAM
                            )
                        {
                            self.at += 1;
                        } else {
                            self.phase = Phase::Header(Extent {
                                first,
                                meta,
                                end: self.at + 1,
                                next: self.at + 1,
                            });
                        }
                        return Ok(count);
                    }
                    if !meta.is_active_or_sealed()? || meta.kind()? == BlockKind::Metadata {
                        self.at += 1;
                        return Ok(count);
                    }
                    ensure!(
                        meta.chunk_start == first && meta.chunk_blocks > 0,
                        "capture encountered an unanchored allocation span"
                    );
                    let end = self
                        .at
                        .checked_add(usize::try_from(meta.chunk_blocks)?)
                        .context("capture extent overflow")?;
                    ensure!(end <= self.blocks, "capture extent exceeds region");
                    ensure!(
                        meta.reserved0 == 0 && meta.reserved1 == 0,
                        "capture extent identity mismatch"
                    );
                    let extent = Extent {
                        first,
                        meta,
                        end,
                        next: self.at + 1,
                    };
                    self.phase = if extent.next == end {
                        Phase::Header(extent)
                    } else {
                        Phase::Span(extent)
                    };
                }
                Ok(count)
            }
            Phase::Span(mut extent) => {
                let (count, bytes) = self.part(
                    view,
                    self.meta_offset(extent.next, view)?,
                    BlockMeta::BYTE_LEN,
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let other = BlockMeta::from_bytes(bytes)?;
                    let meta = extent.meta;
                    ensure!(
                        other.is_active_or_sealed()?
                            && other.kind()? == meta.kind()?
                            && other.generation == meta.generation
                            && other.owner_thread == meta.owner_thread
                            && other.chunk_start == extent.first
                            && other.chunk_blocks == meta.chunk_blocks
                            && other.reserved0 == 0
                            && other.reserved1 == 0,
                        "capture extent identity mismatch"
                    );
                    extent.next += 1;
                    self.phase = if extent.next == extent.end {
                        Phase::Header(extent)
                    } else {
                        Phase::Span(extent)
                    };
                }
                Ok(count)
            }
            Phase::Header(extent) => {
                let len = match extent.meta.kind()? {
                    BlockKind::Log => size_of::<LogBlockHeader>(),
                    BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog => {
                        size_of::<DataChunkHeader>()
                    }
                    _ => bail!("capture encountered unsupported allocated block kind"),
                };
                let offset = (extent.first as usize)
                    .checked_mul(view.block_size())
                    .context("capture block offset overflow")?;
                let (count, bytes) = self.part(view, offset, len, budget)?;
                if let Some(bytes) = bytes {
                    self.header(view, extent, &bytes)?;
                    self.at = extent.end;
                    self.phase = Phase::Blocks;
                }
                Ok(count)
            }
            Phase::OrderLogs => {
                if let Some(((stream, _), block)) = self.logs.pop_first() {
                    self.streams
                        .get_mut(&stream)
                        .context("capture log stream disappeared")?
                        .logs
                        .push(block);
                } else {
                    self.phase = Phase::Done;
                }
                Ok(0)
            }
            Phase::Done => Ok(0),
        }
    }
    fn stream(&mut self, id: u32) -> Result<&mut PhysicalStream> {
        ensure!(
            id != closed_cuts::REMOVED_DIRECTORY_STREAM,
            "removed directory stream cannot enter control capture"
        );
        Ok(self.streams.entry(id).or_default())
    }

    fn header(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        extent: Extent,
        bytes: &[u8],
    ) -> Result<()> {
        let meta = extent.meta;
        match meta.kind()? {
            BlockKind::Log => {
                let header = LogBlockHeader::from_bytes(bytes)?;
                ensure!(
                    meta.chunk_start == extent.first
                        && meta.chunk_blocks == 1
                        && header.magic == LOG_BLOCK_MAGIC
                        && header.stream_id == meta.owner_thread
                        && header.stream_id <= 0x3fff_ffff,
                    "capture log header identity mismatch"
                );
                ensure!(
                    header.entry_count as usize
                        <= view
                            .block_size()
                            .checked_sub(size_of::<LogBlockHeader>())
                            .context("capture log block too small")?
                            / size_of::<TxLogEntry>(),
                    "capture log entry count exceeds capacity"
                );
                let next = header
                    .block_seq
                    .checked_add(1)
                    .context("capture log sequence exhausted")?;
                let stream = self.stream(header.stream_id)?;
                stream.next_log_sequence = stream.next_log_sequence.max(next);
                ensure!(
                    self.logs
                        .insert(
                            (header.stream_id, header.block_seq),
                            IndexedLogBlock {
                                block: extent.first,
                                generation: meta.generation,
                                sequence: header.block_seq,
                            }
                        )
                        .is_none(),
                    "duplicate capture log sequence"
                );
            }
            BlockKind::ObjectData | BlockKind::LinearUndo | BlockKind::RedoLog => {
                let header = DataChunkHeader::from_bytes(bytes)?;
                let tag = header.stream_id & 0xc000_0000;
                ensure!(
                    header.magic == DATA_CHUNK_MAGIC
                        && header.stream_id == meta.owner_thread
                        && header.chunk_blocks == meta.chunk_blocks
                        && ((meta.kind()? == BlockKind::ObjectData && tag == 0x4000_0000)
                            || (meta.kind()? == BlockKind::LinearUndo && tag == 0x8000_0000)
                            || (meta.kind()? == BlockKind::RedoLog && tag == 0xc000_0000)),
                    "capture data header identity mismatch"
                );
                ensure!(
                    chunk_tail_offset(view, header)? >= size_of::<DataChunkHeader>(),
                    "capture data tail precedes header"
                );
                let stream = self.stream(header.stream_id & 0x3fff_ffff)?;
                let next = header
                    .chunk_seq
                    .checked_add(1)
                    .context("capture data sequence exhausted")?;
                let (chunks, floor) = if tag == 0x4000_0000 {
                    (&mut stream.object_chunks, &mut stream.next_object_sequence)
                } else {
                    (&mut stream.undo_chunks, &mut stream.next_undo_sequence)
                };
                ensure!(
                    chunks
                        .insert(header.chunk_seq, (extent.first, meta.generation))
                        .is_none(),
                    "duplicate capture data sequence"
                );
                *floor = (*floor).max(next);
            }
            _ => bail!("capture encountered unsupported allocated block kind"),
        }
        Ok(())
    }

    /// Ownership transfer only. Incomplete or poisoned state exposes no result.
    pub(crate) fn finish(self) -> Result<PhysicalInventory> {
        ensure!(
            !self.poisoned && matches!(self.phase, Phase::Done),
            "physical inventory is incomplete"
        );
        Ok(PhysicalInventory {
            scope: self.scope.context("capture scope missing")?,
            streams: self.streams,
        })
    }
}

#[cfg(test)]
mod tests;
