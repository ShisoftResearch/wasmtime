//! Owned ranged fixed metadata and fixed-size selected envelope authentication.
pub(super) use super::super::super::super::super::durable_log::{
    BlockMeta, LogBlockHeader, REGION_MAGIC, RegionHeader,
};
use super::*;

#[derive(Debug, Default)]
pub(super) struct MetadataRead {
    pub(super) region: Option<RegionHeader>,
    scratch: Vec<u8>,
}
impl MetadataRead {
    pub(super) fn part(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        at: usize,
        len: usize,
        bytes: u64,
    ) -> Result<(u64, Option<Vec<u8>>)> {
        ensure!(
            self.scratch.len() < len,
            "selected metadata framing changed"
        );
        let n = (len - self.scratch.len()).min(usize::try_from(bytes).unwrap_or(usize::MAX));
        ensure!(n != 0, "selected metadata needs bytes");
        let bytes = view.read(
            at.checked_add(self.scratch.len())
                .context("selected metadata address overflow")?,
            n,
        )?;
        ensure!(bytes.len() == n, "selected metadata truncated");
        self.scratch.extend_from_slice(&bytes);
        Ok((
            n as u64,
            (self.scratch.len() == len).then(|| core::mem::take(&mut self.scratch)),
        ))
    }
    pub(super) fn scope(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        scope: ControlScope,
        bytes: u64,
    ) -> Result<(u64, bool)> {
        let (n, value) = self.part(view, 0, size_of::<RegionHeader>(), bytes)?;
        if let Some(value) = value {
            let h = RegionHeader::from_bytes(value)?;
            ensure!(
                h.magic == REGION_MAGIC
                    && h.block_size as usize == view.block_size()
                    && h.num_blocks as usize == view.num_blocks()
                    && h.storage_incarnation.high == scope.incarnation_high
                    && h.storage_incarnation.low == scope.incarnation_low,
                "selected metadata scope changed"
            );
            self.region = Some(h);
        }
        Ok((n, self.region.is_some()))
    }
    pub(super) fn block(view: &BlockRegionBackendView<'_>, block: u32) -> Result<usize> {
        ensure!(
            (block as usize) < view.num_blocks(),
            "selected block outside region"
        );
        (block as usize)
            .checked_mul(view.block_size())
            .context("selected block address overflow")
    }
    pub(super) fn meta(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        block: u32,
        bytes: u64,
    ) -> Result<(u64, Option<BlockMeta>)> {
        Self::block(view, block)?;
        let at = (self
            .region
            .context("selected region header missing")?
            .block_table_start_block as usize)
            .checked_mul(view.block_size())
            .and_then(|at| {
                (block as usize)
                    .checked_mul(BlockMeta::BYTE_LEN)
                    .and_then(|n| at.checked_add(n))
            })
            .context("selected metadata offset overflow")?;
        let (n, value) = self.part(view, at, BlockMeta::BYTE_LEN, bytes)?;
        Ok((n, value.map(BlockMeta::from_bytes).transpose()?))
    }
    pub(super) fn log(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        block: u32,
        bytes: u64,
    ) -> Result<(u64, Option<LogBlockHeader>)> {
        let (n, value) = self.part(
            view,
            Self::block(view, block)?,
            size_of::<LogBlockHeader>(),
            bytes,
        )?;
        Ok((n, value.map(LogBlockHeader::from_bytes).transpose()?))
    }
    pub(super) fn entry(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        p: ReplayPosition,
        bytes: u64,
    ) -> Result<(u64, Option<TxLogEntry>)> {
        let at = Self::block(view, p.block)?
            .checked_add(size_of::<LogBlockHeader>())
            .and_then(|at| {
                (p.entry as usize)
                    .checked_mul(size_of::<TxLogEntry>())
                    .and_then(|n| at.checked_add(n))
            })
            .context("selected entry offset overflow")?;
        let (n, value) = self.part(view, at, size_of::<TxLogEntry>(), bytes)?;
        Ok((n, value.map(TxLogEntry::from_bytes).transpose()?))
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Scope,
    LogMeta,
    Log,
    Entry,
    DataMeta,
    Data,
    Header,
    Span,
    Body,
    Done,
}
#[derive(Debug)]
pub(super) struct EnvelopeCursor {
    seal: ControlSeal,
    read: MetadataRead,
    phase: Phase,
    log_meta: Option<BlockMeta>,
    log: Option<LogBlockHeader>,
    data_meta: Option<BlockMeta>,
    data: Option<DataChunkHeader>,
    header: Option<TxDataRecordHeader>,
    next: u32,
    last: u32,
    record_at: usize,
    envelope: Option<ControlEnvelope>,
}
impl EnvelopeCursor {
    pub(super) fn new(seal: ControlSeal) -> Self {
        Self {
            seal,
            read: MetadataRead::default(),
            phase: Phase::Scope,
            log_meta: None,
            log: None,
            data_meta: None,
            data: None,
            header: None,
            next: 0,
            last: 0,
            record_at: 0,
            envelope: None,
        }
    }
    pub(super) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut p = SourcePreparation::default();
        while p.work < budget.work && p.bytes < budget.bytes && !matches!(self.phase, Phase::Done) {
            p.bytes += self.unit(view, budget.bytes - p.bytes)?;
            p.work += 1;
        }
        p.done = matches!(self.phase, Phase::Done);
        Ok(p)
    }
    fn unit(&mut self, view: &BlockRegionBackendView<'_>, bytes: u64) -> Result<u64> {
        let e = self.seal.entry();
        let pos = self.seal.position();
        match self.phase {
            Phase::Scope => {
                let scope = self.seal_scope();
                let (n, done) = self.read.scope(view, scope, bytes)?;
                if done {
                    self.phase = Phase::LogMeta;
                }
                Ok(n)
            }
            Phase::LogMeta => {
                let (n, m) = self.read.meta(view, pos.block, bytes)?;
                if let Some(m) = m {
                    self.log_meta = Some(m);
                    self.phase = Phase::Log;
                }
                Ok(n)
            }
            Phase::Log => {
                let (n, h) = self.read.log(view, pos.block, bytes)?;
                if let Some(h) = h {
                    self.log = Some(h);
                    self.phase = Phase::Entry;
                }
                Ok(n)
            }
            Phase::Entry => {
                let (n, current) = self.read.entry(view, pos, bytes)?;
                if let Some(current) = current {
                    let m = self.log_meta.unwrap();
                    let h = self.log.unwrap();
                    ensure!(
                        m.is_active_or_sealed()?
                            && m.kind()? == BlockKind::Log
                            && m.generation == pos.generation
                            && m.chunk_start == pos.block
                            && m.chunk_blocks == 1
                            && m.owner_thread == GC_CONTROL_STREAM
                            && h.magic == LOG_BLOCK_MAGIC
                            && h.stream_id == GC_CONTROL_STREAM
                            && h.block_seq == pos.sequence
                            && pos.entry < h.entry_count
                            && current == e
                            && current.validate_crc32(),
                        "selected control seal changed during recovery"
                    );
                    ensure!(
                        h.entry_count as usize
                            <= view
                                .block_size()
                                .checked_sub(size_of::<LogBlockHeader>())
                                .context("selected log too small")?
                                / size_of::<TxLogEntry>(),
                        "selected control log capacity exceeded"
                    );
                    self.phase = Phase::DataMeta;
                }
                Ok(n)
            }
            Phase::DataMeta => {
                let (n, m) = self.read.meta(view, e.data_block, bytes)?;
                if let Some(m) = m {
                    ensure!(
                        m.is_active_or_sealed()?
                            && m.kind()? == BlockKind::ObjectData
                            && m.generation == e.data_block_generation(),
                        "selected control bundle is missing or reused"
                    );
                    ensure!(
                        m.chunk_blocks != 0
                            && m.chunk_start <= e.data_block
                            && m.chunk_start
                                .checked_add(m.chunk_blocks)
                                .is_some_and(
                                    |end| e.data_block < end && end as usize <= view.num_blocks()
                                ),
                        "publication data record is not inside a data chunk"
                    );
                    ensure!(
                        (e.data_offset as usize) < view.block_size(),
                        "publication data offset exceeds block size"
                    );
                    self.data_meta = Some(m);
                    self.phase = Phase::Data;
                }
                Ok(n)
            }
            Phase::Data => {
                let m = self.data_meta.unwrap();
                let (n, h) = self.read.part(
                    view,
                    MetadataRead::block(view, m.chunk_start)?,
                    size_of::<DataChunkHeader>(),
                    bytes,
                )?;
                if let Some(h) = h {
                    let h = DataChunkHeader::from_bytes(h)?;
                    ensure!(
                        h.magic == DATA_CHUNK_MAGIC
                            && h.chunk_blocks == m.chunk_blocks
                            && h.stream_id == (0x4000_0000 | GC_CONTROL_STREAM),
                        "selected control bundle data stream mismatch"
                    );
                    self.record_at = MetadataRead::block(view, e.data_block)?
                        .checked_add(e.data_offset as usize)
                        .context("selected record overflow")?;
                    let within = self
                        .record_at
                        .checked_sub(MetadataRead::block(view, m.chunk_start)?)
                        .context("selected record precedes chunk")?;
                    ensure!(
                        within >= size_of::<DataChunkHeader>()
                            && within
                                .checked_add(size_of::<TxDataRecordHeader>())
                                .is_some_and(|end| end <= chunk_tail_offset(view, h).unwrap_or(0)),
                        "publication data record is not fully inside a data chunk"
                    );
                    self.data = Some(h);
                    self.phase = Phase::Header;
                }
                Ok(n)
            }
            Phase::Header => {
                let (n, h) =
                    self.read
                        .part(view, self.record_at, size_of::<TxDataRecordHeader>(), bytes)?;
                if let Some(h) = h {
                    let h = TxDataRecordHeader::from_bytes(h)?;
                    // Bound malformed lengths before reading/copying/hashing any payload.
                    ensure!(
                        h.payload_len as usize == ControlEnvelope::ENCODED_LEN + 16,
                        "selected control envelope has invalid encoded length"
                    );
                    RecoveredGcRecord::validate_header(h, h.payload_len as usize, e)?;
                    let m = self.data_meta.unwrap();
                    let within = self.record_at - MetadataRead::block(view, m.chunk_start)?;
                    ensure!(
                        within
                            .checked_add(size_of::<TxDataRecordHeader>())
                            .and_then(|n| n.checked_add(h.payload_len as usize))
                            .is_some_and(|end| end
                                <= chunk_tail_offset(view, self.data.unwrap()).unwrap_or(0)),
                        "publication data record extends beyond data chunk tail"
                    );
                    let end = (e.data_offset as usize)
                        .checked_add(size_of::<TxDataRecordHeader>())
                        .and_then(|n| n.checked_add(h.payload_len as usize))
                        .context("selected span overflow")?;
                    self.last = e
                        .data_block
                        .checked_add(u32::try_from((end - 1) / view.block_size())?)
                        .context("selected span overflow")?;
                    ensure!(
                        self.last
                            < m.chunk_start
                                .checked_add(m.chunk_blocks)
                                .context("selected span overflow")?,
                        "GC record extends outside chunk identity"
                    );
                    self.next = m.chunk_start;
                    self.header = Some(h);
                    self.phase = Phase::Span;
                }
                Ok(n)
            }
            Phase::Span => {
                let (n, m) = self.read.meta(view, self.next, bytes)?;
                if let Some(m) = m {
                    let first = self.data_meta.unwrap();
                    ensure!(
                        m.is_active_or_sealed()?
                            && m.kind()? == BlockKind::ObjectData
                            && m.generation == first.generation
                            && m.owner_thread == first.owner_thread
                            && m.chunk_start == first.chunk_start
                            && m.chunk_blocks == first.chunk_blocks
                            && m.reserved0 == 0
                            && m.reserved1 == 0,
                        "GC record chunk member identity mismatch"
                    );
                    if self.next == self.last {
                        self.phase = Phase::Body;
                    } else {
                        self.next += 1;
                    }
                }
                Ok(n)
            }
            Phase::Body => {
                let h = self.header.unwrap();
                let (n, body) = self.read.part(
                    view,
                    self.record_at
                        .checked_add(size_of::<TxDataRecordHeader>())
                        .context("selected body address overflow")?,
                    h.payload_len as usize,
                    bytes,
                )?;
                if let Some(body) = body {
                    let record = RecoveredGcRecord::decode(h, &body, GC_CONTROL_STREAM, e)?;
                    ensure!(
                        record.epoch == self.seal.serial() && record.sequence == self.seal.serial(),
                        "selected control bundle envelope identity mismatch"
                    );
                    let envelope = ControlEnvelope::decode(&record.payload)?;
                    ensure!(
                        envelope.id.serial == self.seal.serial()
                            && envelope.id.scope == self.seal_scope(),
                        "selected control envelope scope or serial mismatch"
                    );
                    self.envelope = Some(envelope);
                    self.phase = Phase::Done;
                }
                Ok(n)
            }
            Phase::Done => unreachable!(),
        }
    }
    fn seal_scope(&self) -> ControlScope {
        let p = self.seal.position();
        ControlScope {
            incarnation_high: p.incarnation.high,
            incarnation_low: p.incarnation.low,
            region: self.seal.region,
        }
    }
    pub(super) fn finish(self) -> Result<ControlEnvelope> {
        ensure!(
            matches!(self.phase, Phase::Done),
            "selected envelope incomplete"
        );
        self.envelope.context("selected envelope missing")
    }
}
