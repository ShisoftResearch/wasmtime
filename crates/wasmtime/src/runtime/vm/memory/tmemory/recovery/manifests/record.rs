//! Fixed manifest discovery framing and sliced validation of the selected root.
//! Superseded roots are never CRC-read; none may be silently selected on error.
use super::super::super::durable_log::{BlockMeta, REGION_MAGIC, RegionHeader};
use super::*;
use crate::runtime::transaction::durable_gc::page_store::MAX_GC_PAGE_BYTES;
use crate::runtime::transaction::persist::gc_control::ControlScope;
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};

#[derive(Debug, Default)]
pub(super) struct Parts {
    scratch: Vec<u8>,
}
impl Parts {
    pub(super) fn part(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        at: usize,
        len: usize,
        budget: u64,
    ) -> Result<(u64, Option<Vec<u8>>)> {
        let n = (len - self.scratch.len()).min(usize::try_from(budget).unwrap_or(usize::MAX));
        ensure!(n > 0, "manifest framing requires positive bytes");
        let bytes = view.read(
            at.checked_add(self.scratch.len())
                .context("manifest range overflow")?,
            n,
        )?;
        ensure!(bytes.len() == n, "truncated manifest range");
        self.scratch.extend_from_slice(&bytes);
        Ok((
            n as u64,
            if self.scratch.len() == len {
                Some(core::mem::take(&mut self.scratch))
            } else {
                None
            },
        ))
    }
}
pub(super) fn region_parts(
    view: &BlockRegionBackendView<'_>,
    scope: ControlScope,
    bytes: &[u8],
) -> Result<RegionHeader> {
    let h = RegionHeader::from_bytes(bytes)?;
    ensure!(
        h.magic == REGION_MAGIC
            && h.block_size as usize == view.block_size()
            && h.num_blocks as usize == view.num_blocks()
            && h.storage_incarnation.high == scope.incarnation_high
            && h.storage_incarnation.low == scope.incarnation_low,
        "manifest storage scope changed"
    );
    Ok(h)
}
pub(super) fn meta_at(
    view: &BlockRegionBackendView<'_>,
    header: RegionHeader,
    block: u32,
) -> Result<usize> {
    ensure!(
        (block as usize) < view.num_blocks(),
        "manifest block outside region"
    );
    (header.block_table_start_block as usize)
        .checked_mul(view.block_size())
        .and_then(|base| {
            (block as usize)
                .checked_mul(BlockMeta::BYTE_LEN)
                .and_then(|n| base.checked_add(n))
        })
        .context("manifest metadata offset overflow")
}

/// The exact fixed-framing checks of scan_gc_manifests_for_stream_in_view.
/// This does NOT authenticate a root; its trailing checksum is an address fact.
fn candidate_prefix_len(entry: TxLogEntry, meta: BlockMeta, prefix: &[u8]) -> Result<usize> {
    ensure!(entry.validate_crc32(), "corrupt paged GC log entry");
    ensure!(
        entry.role()? == TxLogEntryRole::Gc && is_final_lp(entry),
        "paged GC stream contains a mixed or provisional log entry"
    );
    ensure!(
        meta.is_active_or_sealed()? && meta.generation == entry.data_block_generation(),
        "committed paged GC manifest points at missing or reused data"
    );
    ensure!(
        meta.kind()? == BlockKind::ObjectData,
        "paged GC log points at non-object data"
    );
    ensure!(
        prefix.len() == 40,
        "invalid manifest discovery prefix length"
    );
    let header = TxDataRecordHeader::from_bytes(&prefix[..24])?;
    ensure!(
        header.role()? == TxDataRecordRole::Gc
            && header.logical_id == entry.logical_id
            && header.version == entry.version
            && entry.version == txid(entry),
        "paged GC manifest header identity mismatch"
    );
    let len = (header.payload_len as usize)
        .checked_add(24)
        .context("GC manifest length overflow")?;
    ensure!(
        (44..=MAX_GC_PAGE_BYTES).contains(&len),
        "GC manifest exceeds bounded framing"
    );
    ensure!(
        &prefix[36..40] == b"GCM1",
        "paged GC stream contains a non-manifest record"
    );
    Ok(len)
}

pub(crate) fn candidate_ref_parts(
    scope: ControlScope,
    entry: TxLogEntry,
    meta: BlockMeta,
    prefix: &[u8],
    checksum: &[u8],
) -> Result<GcPageRef> {
    let len = candidate_prefix_len(entry, meta, prefix)?;
    ensure!(
        checksum.len() == 4,
        "invalid manifest discovery checksum length"
    );
    Ok(GcPageRef {
        incarnation_high: scope.incarnation_high,
        incarnation_low: scope.incarnation_low,
        region: scope.region,
        chunk: meta.chunk_start,
        block: entry.data_block,
        generation: entry.data_block_generation(),
        offset: entry.data_offset,
        len: len as u32,
        stream: crate::runtime::transaction::PAGED_GC_STREAM,
        txid: entry.version,
        epoch: entry.logical_id,
        sequence: u64::from_le_bytes(prefix[24..32].try_into().unwrap()),
        checksum: u32::from_le_bytes(checksum.try_into().unwrap()),
        kind: 1,
    })
}

#[derive(Clone, Copy, Debug)]
enum CandidatePhase {
    Region,
    Meta,
    Prefix,
    Checksum,
    Done,
}
#[derive(Debug)]
pub(super) struct ManifestCandidateCursor {
    scope: ControlScope,
    entry: TxLogEntry,
    phase: CandidatePhase,
    parts: Parts,
    region: Option<RegionHeader>,
    meta: Option<BlockMeta>,
    prefix: Option<Vec<u8>>,
    result: Option<GcPageRef>,
}
impl ManifestCandidateCursor {
    pub(super) fn new(scope: ControlScope, entry: TxLogEntry) -> Result<Self> {
        ensure!(
            entry.validate_crc32() && entry.role()? == TxLogEntryRole::Gc && is_final_lp(entry),
            "paged GC stream contains a mixed or provisional log entry"
        );
        Ok(Self {
            scope,
            entry,
            phase: CandidatePhase::Region,
            parts: Parts::default(),
            region: None,
            meta: None,
            prefix: None,
            result: None,
        })
    }
    fn at(&self, view: &BlockRegionBackendView<'_>) -> Result<usize> {
        (self.entry.data_block as usize)
            .checked_mul(view.block_size())
            .and_then(|n| n.checked_add(self.entry.data_offset as usize))
            .context("manifest data address overflow")
    }
    pub(super) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        while p.work < budget.work
            && p.bytes < budget.bytes
            && !matches!(self.phase, CandidatePhase::Done)
        {
            p.bytes += self.unit(view, budget.bytes - p.bytes)?;
            p.work += 1;
        }
        p.done = matches!(self.phase, CandidatePhase::Done);
        Ok(p)
    }
    fn unit(&mut self, view: &BlockRegionBackendView<'_>, budget: u64) -> Result<u64> {
        match self.phase {
            CandidatePhase::Region => {
                let (n, bytes) = self
                    .parts
                    .part(view, 0, size_of::<RegionHeader>(), budget)?;
                if let Some(bytes) = bytes {
                    self.region = Some(region_parts(view, self.scope, &bytes)?);
                    self.phase = CandidatePhase::Meta;
                }
                Ok(n)
            }
            CandidatePhase::Meta => {
                let at = meta_at(view, self.region.unwrap(), self.entry.data_block)?;
                let (n, bytes) = self.parts.part(view, at, BlockMeta::BYTE_LEN, budget)?;
                if let Some(bytes) = bytes {
                    let m = BlockMeta::from_bytes(bytes)?;
                    ensure!(
                        m.is_active_or_sealed()?
                            && m.generation == self.entry.data_block_generation(),
                        "committed paged GC manifest points at missing or reused data"
                    );
                    ensure!(
                        m.kind()? == BlockKind::ObjectData,
                        "paged GC log points at non-object data"
                    );
                    self.meta = Some(m);
                    self.phase = CandidatePhase::Prefix;
                }
                Ok(n)
            }
            CandidatePhase::Prefix => {
                let (n, bytes) = self.parts.part(view, self.at(view)?, 40, budget)?;
                if let Some(bytes) = bytes {
                    // Fixed framing is checked before computing trailer address.
                    candidate_prefix_len(self.entry, self.meta.unwrap(), &bytes)?;
                    self.prefix = Some(bytes);
                    self.phase = CandidatePhase::Checksum;
                }
                Ok(n)
            }
            CandidatePhase::Checksum => {
                let prefix = self.prefix.as_ref().unwrap();
                let header = TxDataRecordHeader::from_bytes(&prefix[..24])?;
                let at = self
                    .at(view)?
                    .checked_add(header.payload_len as usize)
                    .and_then(|n| n.checked_add(20))
                    .context("manifest checksum address overflow")?;
                let (n, bytes) = self.parts.part(view, at, 4, budget)?;
                if let Some(bytes) = bytes {
                    self.result = Some(candidate_ref_parts(
                        self.scope,
                        self.entry,
                        self.meta.unwrap(),
                        self.prefix.as_ref().unwrap(),
                        &bytes,
                    )?);
                    self.phase = CandidatePhase::Done;
                }
                Ok(n)
            }
            CandidatePhase::Done => Ok(0),
        }
    }
    pub(super) fn finish(self) -> Result<GcPageRef> {
        self.result.context("manifest discovery incomplete")
    }
}

#[derive(Clone, Copy, Debug)]
enum RootPhase {
    Region,
    Start,
    Chunk,
    Span,
    Prefix,
    Body,
    Checksum,
    Done,
}
#[derive(Debug)]
pub(super) struct ManifestRootCursor {
    reference: GcPageRef,
    phase: RootPhase,
    parts: Parts,
    region: Option<RegionHeader>,
    start: Option<BlockMeta>,
    next: u32,
    last: u32,
    at: usize,
    body: usize,
    hasher: crc32fast::Hasher,
}
impl ManifestRootCursor {
    pub(super) fn new(reference: GcPageRef) -> Result<Self> {
        reference.validate()?;
        Ok(Self {
            reference,
            phase: RootPhase::Region,
            parts: Parts::default(),
            region: None,
            start: None,
            next: 0,
            last: 0,
            at: 0,
            body: 0,
            hasher: crc32fast::Hasher::new(),
        })
    }
    pub(super) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        while p.work < budget.work
            && p.bytes < budget.bytes
            && !matches!(self.phase, RootPhase::Done)
        {
            p.bytes += self.unit(view, budget.bytes - p.bytes)?;
            p.work += 1;
        }
        p.done = matches!(self.phase, RootPhase::Done);
        Ok(p)
    }
    fn unit(&mut self, view: &BlockRegionBackendView<'_>, budget: u64) -> Result<u64> {
        let r = self.reference;
        match self.phase {
            RootPhase::Region => {
                let (n, bytes) = self
                    .parts
                    .part(view, 0, size_of::<RegionHeader>(), budget)?;
                if let Some(bytes) = bytes {
                    self.region = Some(region_parts(
                        view,
                        ControlScope {
                            region: r.region,
                            incarnation_high: r.incarnation_high,
                            incarnation_low: r.incarnation_low,
                        },
                        &bytes,
                    )?);
                    self.phase = RootPhase::Start;
                }
                Ok(n)
            }
            RootPhase::Start | RootPhase::Span => {
                let block = if matches!(self.phase, RootPhase::Start) {
                    r.chunk
                } else {
                    self.next
                };
                let (n, bytes) = self.parts.part(
                    view,
                    meta_at(view, self.region.unwrap(), block)?,
                    BlockMeta::BYTE_LEN,
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let meta = BlockMeta::from_bytes(bytes)?;
                    ensure!(
                        meta.is_active_or_sealed()?
                            && meta.kind()? == BlockKind::ObjectData
                            && meta.chunk_start == r.chunk
                            && meta.generation == r.generation,
                        "GC page chunk generation or kind mismatch"
                    );
                    if matches!(self.phase, RootPhase::Start) {
                        self.start = Some(meta);
                        self.phase = RootPhase::Chunk;
                    } else if self.next == self.last {
                        self.phase = RootPhase::Prefix;
                    } else {
                        self.next = self
                            .next
                            .checked_add(1)
                            .context("GC page block range overflow")?;
                    }
                }
                Ok(n)
            }
            RootPhase::Chunk => {
                let base = (r.chunk as usize)
                    .checked_mul(view.block_size())
                    .context("GC page chunk offset overflow")?;
                let (n, bytes) =
                    self.parts
                        .part(view, base, size_of::<DataChunkHeader>(), budget)?;
                if let Some(bytes) = bytes {
                    let header = DataChunkHeader::from_bytes(bytes)?;
                    let start = self.start.unwrap();
                    ensure!(
                        header.chunk_blocks == start.chunk_blocks,
                        "GC page chunk extent mismatch"
                    );
                    ensure!(
                        (r.offset as usize) < view.block_size() && r.block >= r.chunk,
                        "GC page offset outside chunk"
                    );
                    let relative = ((r.block - r.chunk) as usize)
                        .checked_mul(view.block_size())
                        .and_then(|n| n.checked_add(r.offset as usize))
                        .context("GC page extent overflow")?;
                    let end = relative
                        .checked_add(r.len as usize)
                        .context("GC page extent overflow")?;
                    let tail = (header.tail_block_delta as usize)
                        .checked_mul(view.block_size())
                        .and_then(|n| n.checked_add(header.tail_in_block as usize))
                        .context("GC page tail overflow")?;
                    let capacity = (start.chunk_blocks as usize)
                        .checked_mul(view.block_size())
                        .context("GC page capacity overflow")?;
                    ensure!(
                        relative >= size_of::<DataChunkHeader>() && end <= tail && tail <= capacity,
                        "GC page extends beyond published data tail"
                    );
                    self.at = (r.block as usize)
                        .checked_mul(view.block_size())
                        .and_then(|n| n.checked_add(r.offset as usize))
                        .context("GC page address overflow")?;
                    self.next = r.block;
                    self.last = r
                        .block
                        .checked_add(u32::try_from(
                            (r.offset as usize + r.len as usize - 1) / view.block_size(),
                        )?)
                        .context("GC page block range overflow")?;
                    self.phase = RootPhase::Span;
                }
                Ok(n)
            }
            RootPhase::Prefix => {
                let (n, bytes) = self.parts.part(view, self.at, 40, budget)?;
                if let Some(bytes) = bytes {
                    ensure!(
                        r.len >= 44,
                        "selected GC manifest is shorter than its framing"
                    );
                    let header = TxDataRecordHeader::from_bytes(&bytes[..24])?;
                    let mut entry =
                        TxLogEntry::new(r.epoch, r.txid, (r.txid << 1) | 1, r.block, r.offset);
                    entry.set_role(TxLogEntryRole::Gc);
                    entry.set_data_block_generation(r.generation)?;
                    entry.seal_crc32();
                    RecoveredGcRecord::validate_header(header, r.len as usize - 24, entry)?;
                    let sequence = RecoveredGcRecord::validate_wrapper(&bytes[24..36], r.stream)?;
                    ensure!(
                        sequence == r.sequence && &bytes[36..40] == b"GCM1",
                        "selected GC manifest identity or envelope mismatch"
                    );
                    self.hasher.update(&bytes);
                    self.phase = if r.len == 44 {
                        RootPhase::Checksum
                    } else {
                        RootPhase::Body
                    };
                }
                Ok(n)
            }
            RootPhase::Body => {
                let remaining = r.len as usize - 44 - self.body;
                let count = remaining
                    .min(4096)
                    .min(usize::try_from(budget).unwrap_or(usize::MAX));
                ensure!(count > 0, "manifest CRC made no byte progress");
                let at = self
                    .at
                    .checked_add(40)
                    .and_then(|n| n.checked_add(self.body))
                    .context("manifest body address overflow")?;
                let bytes = view.read(at, count)?;
                ensure!(bytes.len() == count, "truncated manifest CRC range");
                self.hasher.update(&bytes);
                self.body += count;
                if self.body == r.len as usize - 44 {
                    self.phase = RootPhase::Checksum;
                }
                Ok(count as u64)
            }
            RootPhase::Checksum => {
                let at = self
                    .at
                    .checked_add(r.len as usize - 4)
                    .context("manifest checksum offset overflow")?;
                let (n, bytes) = self.parts.part(view, at, 4, budget)?;
                if let Some(bytes) = bytes {
                    let expected = u32::from_le_bytes(bytes.as_slice().try_into().unwrap());
                    ensure!(
                        expected == r.checksum,
                        "selected GC manifest checksum identity mismatch"
                    );
                    ensure!(
                        self.hasher.clone().finalize() == expected,
                        "GC record checksum mismatch"
                    );
                    self.phase = RootPhase::Done;
                }
                Ok(n)
            }
            RootPhase::Done => Ok(0),
        }
    }
}
