//! Ranged data-record framing for the nonobject gate. Root/size publications
//! have no body checksum. Only the selected record is read, except the legacy
//! no-C generic fallback's explicitly required header observations.
use super::*;
use crate::runtime::vm::block_region::StorageCoordinationKey;
use crate::runtime::vm::memory::tmemory::durable_log::{
    BlockMeta, REGION_MAGIC, RegionHeader, StorageIncarnation,
};

#[derive(Debug)]
pub(crate) struct RecordFrame {
    pub(crate) header: TxDataRecordHeader,
    pub(crate) payload_at: usize,
    pub(crate) payload_len: usize,
    source: Arc<dyn MappedRegionSource>,
    key: StorageCoordinationKey,
    geometry: (usize, usize),
}
impl RecordFrame {
    pub(crate) fn part(
        &self,
        view: &BlockRegionBackendView<'_>,
        offset: usize,
        len: usize,
        scratch: &mut Vec<u8>,
        budget: u64,
    ) -> Result<(u64, Option<Vec<u8>>)> {
        let source = view
            .mapped_region_source()
            .context("nonobject source is not mapped")?;
        ensure!(
            source.storage_coordination_key()? == self.key
                && (view.block_size(), view.num_blocks()) == self.geometry,
            "nonobject source backing or geometry changed"
        );
        let _pin = &self.source;
        ensure!(
            offset
                .checked_add(len)
                .is_some_and(|end| end <= self.payload_len),
            "nonobject read exceeds record payload"
        );
        fixed_part(
            view,
            self.payload_at
                .checked_add(offset)
                .context("nonobject payload address overflow")?,
            len,
            scratch,
            budget,
        )
    }
}

pub(super) fn fixed_part(
    view: &BlockRegionBackendView<'_>,
    at: usize,
    len: usize,
    scratch: &mut Vec<u8>,
    budget: u64,
) -> Result<(u64, Option<Vec<u8>>)> {
    ensure!(scratch.len() < len, "nonobject ranged framing changed");
    let n = (len - scratch.len()).min(usize::try_from(budget).unwrap_or(usize::MAX));
    ensure!(n > 0, "nonobject read requires positive bytes");
    let bytes = view.read(
        at.checked_add(scratch.len())
            .context("nonobject read address overflow")?,
        n,
    )?;
    ensure!(bytes.len() == n, "truncated nonobject read");
    scratch.extend_from_slice(&bytes);
    Ok((
        n as u64,
        if scratch.len() == len {
            Some(core::mem::take(scratch))
        } else {
            None
        },
    ))
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Region,
    Meta,
    Start,
    Chunk,
    Header,
    Span,
    Done,
}

#[derive(Debug)]
pub(crate) struct RecordCursor {
    incarnation: StorageIncarnation,
    block: u32,
    offset: u32,
    generation: u32,
    entry: Option<TxLogEntry>,
    #[cfg(feature = "transaction-address-offset")]
    direct: Option<crate::runtime::transaction::direct_address::PersistentDirectRef>,
    allow_missing: bool,
    validate_span: bool,
    phase: Phase,
    source: Option<Arc<dyn MappedRegionSource>>,
    key: Option<StorageCoordinationKey>,
    geometry: Option<(usize, usize)>,
    region: Option<RegionHeader>,
    meta: Option<BlockMeta>,
    chunk: Option<DataChunkHeader>,
    header: Option<TxDataRecordHeader>,
    record_at: usize,
    scratch: Vec<u8>,
    next: u32,
    last: u32,
    missing: bool,
    poisoned: bool,
}
impl RecordCursor {
    pub(super) fn publication(
        origin: OrdinaryPublication,
        allow_missing: bool,
        validate_span: bool,
    ) -> Self {
        Self::new(
            origin.publication.final_lp.incarnation,
            origin.entry.data_block,
            origin.entry.data_offset,
            origin.entry.data_block_generation(),
            Some(origin.entry),
            allow_missing,
            validate_span,
        )
    }
    /// Header/extent preparation only, never undo eligibility, body validation
    /// or commit authority. Missing selection policy belongs to undo recovery.
    pub(crate) fn undo(
        incarnation: StorageIncarnation,
        entry: TxLogEntry,
        allow_missing: bool,
    ) -> Result<Self> {
        ensure!(
            entry.role()? == TxLogEntryRole::TMemoryUndo,
            "framed undo requires an undo entry"
        );
        Ok(Self::new(
            incarnation,
            entry.data_block,
            entry.data_offset,
            entry.data_block_generation(),
            Some(entry),
            allow_missing,
            false,
        ))
    }
    #[cfg(feature = "transaction-address-offset")]
    pub(super) fn direct(
        incarnation: StorageIncarnation,
        reference: crate::runtime::transaction::direct_address::PersistentDirectRef,
    ) -> Result<Self> {
        let mut cursor = Self::new(
            incarnation,
            u32::try_from(reference.file_offset() / BLOCK_SIZE as u64)?,
            u32::try_from(reference.file_offset() % BLOCK_SIZE as u64)?,
            reference.generation(),
            None,
            false,
            false,
        );
        cursor.direct = Some(reference);
        Ok(cursor)
    }
    fn new(
        incarnation: StorageIncarnation,
        block: u32,
        offset: u32,
        generation: u32,
        entry: Option<TxLogEntry>,
        allow_missing: bool,
        validate_span: bool,
    ) -> Self {
        Self {
            incarnation,
            block,
            offset,
            generation,
            entry,
            #[cfg(feature = "transaction-address-offset")]
            direct: None,
            allow_missing,
            validate_span,
            phase: Phase::Region,
            source: None,
            key: None,
            geometry: None,
            region: None,
            meta: None,
            chunk: None,
            header: None,
            record_at: 0,
            scratch: Vec::new(),
            next: 0,
            last: 0,
            missing: false,
            poisoned: false,
        }
    }
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        ensure!(!self.poisoned, "nonobject record requires restart");
        let result = self.advance(view, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn advance(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        if matches!(self.phase, Phase::Done) {
            p.done = true;
            return Ok(p);
        }
        if budget.work == 0 {
            return Ok(p);
        }
        let source = view
            .mapped_region_source()
            .context("nonobject record requires mapped source")?;
        let key = source.storage_coordination_key()?;
        let geometry = (view.block_size(), view.num_blocks());
        if let Some(old) = &self.key {
            ensure!(
                old == &key && self.geometry == Some(geometry),
                "nonobject record backing or geometry changed"
            );
        } else {
            self.key = Some(key);
            self.geometry = Some(geometry);
            self.source = Some(source);
        }
        while p.work < budget.work && !matches!(self.phase, Phase::Done) {
            if p.bytes == budget.bytes {
                break;
            }
            p.bytes += self.unit(view, budget.bytes - p.bytes)?;
            p.work += 1;
        }
        p.done = matches!(self.phase, Phase::Done);
        Ok(p)
    }
    fn block_at(&self, view: &BlockRegionBackendView<'_>, block: u32) -> Result<usize> {
        ensure!(
            (block as usize) < view.num_blocks(),
            "nonobject block outside region"
        );
        (block as usize)
            .checked_mul(view.block_size())
            .context("nonobject block address overflow")
    }
    fn meta_at(&self, view: &BlockRegionBackendView<'_>, block: u32) -> Result<usize> {
        self.block_at(view, block)?;
        (self.region.unwrap().block_table_start_block as usize)
            .checked_mul(view.block_size())
            .and_then(|at| {
                (block as usize)
                    .checked_mul(BlockMeta::BYTE_LEN)
                    .and_then(|n| at.checked_add(n))
            })
            .context("nonobject metadata address overflow")
    }
    fn part(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        at: usize,
        len: usize,
        budget: u64,
    ) -> Result<(u64, Option<Vec<u8>>)> {
        fixed_part(view, at, len, &mut self.scratch, budget)
    }
    fn unit(&mut self, view: &BlockRegionBackendView<'_>, budget: u64) -> Result<u64> {
        match self.phase {
            Phase::Region => {
                let (n, bytes) = self.part(view, 0, size_of::<RegionHeader>(), budget)?;
                if let Some(bytes) = bytes {
                    let h = RegionHeader::from_bytes(bytes)?;
                    ensure!(
                        h.magic == REGION_MAGIC
                            && h.block_size as usize == view.block_size()
                            && h.num_blocks as usize == view.num_blocks()
                            && h.storage_incarnation == self.incarnation,
                        "selected nonobject storage incarnation changed"
                    );
                    self.region = Some(h);
                    self.phase = Phase::Meta;
                }
                Ok(n)
            }
            Phase::Meta => {
                let (n, bytes) = self.part(
                    view,
                    self.meta_at(view, self.block)?,
                    BlockMeta::BYTE_LEN,
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let m = BlockMeta::from_bytes(bytes)?;
                    #[cfg(feature = "transaction-address-offset")]
                    if let Some(reference) = self.direct {
                        validate_direct_root_allocation(reference, m)?;
                    }
                    let kind = self
                        .entry
                        .map(|entry| entry.role().map(expected_data_kind))
                        .transpose()?
                        .unwrap_or(BlockKind::ObjectData);
                    let active = m.is_active_or_sealed()?;
                    let undo = self.entry.is_some_and(|entry| {
                        matches!(entry.role(), Ok(TxLogEntryRole::TMemoryUndo))
                    });
                    let missing = if undo {
                        // Committed obsolete undo may be gone/reused. An
                        // active SAME-generation wrong-kind record is corrupt,
                        // not an absent record that eligibility may ignore.
                        if active && m.generation == self.generation {
                            ensure!(
                                m.kind()? == BlockKind::LinearUndo,
                                "retained undo data block has wrong kind"
                            );
                            false
                        } else {
                            true
                        }
                    } else {
                        !active || m.kind()? != kind || m.generation != self.generation
                    };
                    if missing {
                        ensure!(
                            self.allow_missing,
                            "selected nonobject body missing or reused"
                        );
                        self.missing = true;
                        self.phase = Phase::Done;
                        return Ok(n);
                    }
                    ensure!(
                        (self.offset as usize) < view.block_size(),
                        "publication data offset exceeds block size"
                    );
                    ensure!(
                        m.chunk_blocks > 0
                            && m.chunk_start <= self.block
                            && m.chunk_start
                                .checked_add(m.chunk_blocks)
                                .is_some_and(
                                    |end| self.block < end && end as usize <= view.num_blocks()
                                ),
                        "publication data record is not inside a data chunk"
                    );
                    self.meta = Some(m);
                    self.phase = Phase::Start;
                }
                Ok(n)
            }
            Phase::Start => {
                let m = self.meta.unwrap();
                let (n, bytes) = self.part(
                    view,
                    self.meta_at(view, m.chunk_start)?,
                    BlockMeta::BYTE_LEN,
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let start = BlockMeta::from_bytes(bytes)?;
                    ensure!(
                        start.is_active_or_sealed()?
                            && start.kind == m.kind
                            && start.chunk_start == m.chunk_start
                            && start.chunk_blocks == m.chunk_blocks
                            && start.generation == m.generation,
                        "publication data chunk identity mismatch"
                    );
                    self.phase = Phase::Chunk;
                }
                Ok(n)
            }
            Phase::Chunk => {
                let m = self.meta.unwrap();
                let (n, bytes) = self.part(
                    view,
                    self.block_at(view, m.chunk_start)?,
                    size_of::<DataChunkHeader>(),
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let h = DataChunkHeader::from_bytes(bytes)?;
                    ensure!(
                        h.magic == DATA_CHUNK_MAGIC && h.chunk_blocks == m.chunk_blocks,
                        "publication data chunk header mismatch"
                    );
                    self.record_at = self
                        .block_at(view, self.block)?
                        .checked_add(self.offset as usize)
                        .context("nonobject record address overflow")?;
                    let in_chunk = self.record_at - self.block_at(view, m.chunk_start)?;
                    let tail = chunk_tail_offset(view, h)?;
                    ensure!(
                        in_chunk >= size_of::<DataChunkHeader>(),
                        "publication data record points into data chunk header"
                    );
                    ensure!(
                        in_chunk
                            .checked_add(size_of::<TxDataRecordHeader>())
                            .is_some_and(|end| end <= tail),
                        "publication data record is not fully inside a data chunk"
                    );
                    self.chunk = Some(h);
                    self.phase = Phase::Header;
                }
                Ok(n)
            }
            Phase::Header => {
                let (n, bytes) = self.part(
                    view,
                    self.record_at,
                    size_of::<TxDataRecordHeader>(),
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let h = TxDataRecordHeader::from_bytes(bytes)?;
                    let m = self.meta.unwrap();
                    let in_chunk = self.record_at - self.block_at(view, m.chunk_start)?;
                    let tail = chunk_tail_offset(view, self.chunk.unwrap())?;
                    ensure!(
                        in_chunk
                            .checked_add(size_of::<TxDataRecordHeader>())
                            .and_then(|at| at.checked_add(h.payload_len as usize))
                            .is_some_and(|end| end <= tail),
                        "publication data record extends beyond data chunk tail"
                    );
                    if let Some(entry) = self.entry {
                        ensure!(
                            h.logical_id == entry.logical_id,
                            "committed data record logical id does not match log entry"
                        );
                        ensure!(
                            h.version == entry.version,
                            "committed data record version does not match log entry"
                        );
                        match entry.role()? {
                            TxLogEntryRole::TObjectPub => ensure!(
                                h.role()? == TxDataRecordRole::TObjectPub,
                                "recovered object publication data record has non-publication role"
                            ),
                            TxLogEntryRole::TMemoryUndo => ensure!(
                                h.role()? == TxDataRecordRole::TMemoryUndo,
                                "tmemory undo data record has non-undo role"
                            ),
                            TxLogEntryRole::Gc => ensure!(
                                h.role()? == TxDataRecordRole::Gc,
                                "GC data record has non-GC role"
                            ),
                            TxLogEntryRole::RedoImage => ensure!(
                                h.role()? == TxDataRecordRole::RedoImage,
                                "redo data record has non-redo role"
                            ),
                        }
                    }
                    self.header = Some(h);
                    if self.validate_span {
                        let end = (self.offset as usize)
                            .checked_add(size_of::<TxDataRecordHeader>())
                            .and_then(|at| at.checked_add(h.payload_len as usize))
                            .context("GC record block range overflow")?;
                        self.last = self
                            .block
                            .checked_add(u32::try_from((end - 1) / view.block_size())?)
                            .context("GC record block range overflow")?;
                        ensure!(
                            self.last
                                < m.chunk_start
                                    .checked_add(m.chunk_blocks)
                                    .context("GC chunk block range overflow")?,
                            "GC record extends outside chunk identity"
                        );
                        self.next = m.chunk_start;
                        self.phase = Phase::Span;
                    } else {
                        self.phase = Phase::Done;
                    }
                }
                Ok(n)
            }
            Phase::Span => {
                let (n, bytes) = self.part(
                    view,
                    self.meta_at(view, self.next)?,
                    BlockMeta::BYTE_LEN,
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let m = BlockMeta::from_bytes(bytes)?;
                    let first = self.meta.unwrap();
                    ensure!(
                        m.is_active_or_sealed()?
                            && m.kind()? == BlockKind::ObjectData
                            && m.generation == self.generation
                            && m.chunk_start == first.chunk_start
                            && m.chunk_blocks == first.chunk_blocks
                            && m.owner_thread == first.owner_thread,
                        "GC record chunk identity or generation mismatch"
                    );
                    if self.next == self.last {
                        self.phase = Phase::Done;
                    } else {
                        self.next += 1;
                    }
                }
                Ok(n)
            }
            Phase::Done => Ok(0),
        }
    }
    pub(crate) fn finish(mut self) -> Result<Option<RecordFrame>> {
        ensure!(
            !self.poisoned && matches!(self.phase, Phase::Done),
            "nonobject record incomplete or failed"
        );
        if self.missing {
            return Ok(None);
        }
        let header = self.header.context("nonobject record header missing")?;
        Ok(Some(RecordFrame {
            header,
            payload_at: self
                .record_at
                .checked_add(size_of::<TxDataRecordHeader>())
                .context("nonobject payload address overflow")?,
            payload_len: header.payload_len as usize,
            source: self.source.take().unwrap(),
            key: self.key.take().unwrap(),
            geometry: self.geometry.unwrap(),
        }))
    }
}
