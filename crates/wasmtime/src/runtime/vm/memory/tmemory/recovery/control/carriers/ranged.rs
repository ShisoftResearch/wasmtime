//! Ranged selected-carrier reads. The caller owns the actual source protection
//! and checks its preparation stamp before every step. Fixed headers, extent
//! descriptors and body CRC reads all consume the byte budget, including 1.
//! Canonical hashing also charges bytes. Decoding owned bytes charges logical
//! work: one fixed schema (at most 528 payload bytes) or one vector element.
//! Tree operations are logarithmic in retained metadata; no wall-clock or
//! allocator bound is promised. No partial result survives a poisoned cursor.
use super::*;
use crate::runtime::transaction::persist::gc_control::{
    CarrierBatchVerifier, CarrierDecodeCursor, DecodedCarrier,
};
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use crate::runtime::vm::block_region::StorageCoordinationKey;
use crate::runtime::vm::memory::tmemory::durable_log::{
    BlockMeta, LogBlockHeader, REGION_MAGIC, RegionHeader,
};

#[derive(Clone, Copy, Debug)]
enum Phase {
    Region,
    Next,
    LogMeta,
    LogHeader,
    LogEntry,
    DataMeta,
    DataHeader,
    RecordHeader,
    Span,
    Body,
    Decode,
    Admit,
    Verify,
    Done,
}

#[derive(Debug)]
pub(crate) struct RangedCarrierScanCursor {
    envelope: ControlEnvelope,
    attempts: Arc<ControlAttemptMetadata>,
    verifier: Option<CarrierBatchVerifier>,
    phase: Phase,
    region_header: Option<RegionHeader>,
    source: Option<Arc<dyn MappedRegionSource>>,
    key: Option<StorageCoordinationKey>,
    geometry: Option<(usize, usize)>,
    ordinal: usize,
    located: Option<attempts::AttemptEntry>,
    log_meta: Option<BlockMeta>,
    log_header: Option<LogBlockHeader>,
    pending_txid: Option<u32>,
    data_meta: Option<BlockMeta>,
    data_header: Option<DataChunkHeader>,
    record_header: Option<TxDataRecordHeader>,
    record_at: usize,
    span_next: u32,
    span_last: u32,
    scratch: Vec<u8>,
    body: Vec<u8>,
    crc: Option<crc32fast::Hasher>,
    sequence: u64,
    frame_at: usize,
    frame_end: usize,
    decoder: Option<CarrierDecodeCursor>,
    group: BTreeMap<usize, DecodedCarrier>,
    last_frame: Option<(
        crate::runtime::transaction::persist::gc_control::ControlBatchId,
        u64,
    )>,
    poisoned: bool,
}
impl RangedCarrierScanCursor {
    pub(super) fn new(
        envelope: ControlEnvelope,
        attempts: Arc<ControlAttemptMetadata>,
    ) -> Result<Self> {
        let envelope = ControlEnvelope::decode(&envelope.encode()?)?;
        ensure!(
            envelope.id.scope == attempts.scope(),
            "control carrier scan storage scope mismatch"
        );
        let verifier = CarrierBatchVerifier::new(envelope.clone())?;
        Ok(Self {
            envelope,
            attempts,
            verifier: Some(verifier),
            phase: Phase::Region,
            region_header: None,
            source: None,
            key: None,
            geometry: None,
            ordinal: 0,
            located: None,
            log_meta: None,
            log_header: None,
            pending_txid: None,
            data_meta: None,
            data_header: None,
            record_header: None,
            record_at: 0,
            span_next: 0,
            span_last: 0,
            scratch: Vec::new(),
            body: Vec::new(),
            crc: None,
            sequence: 0,
            frame_at: 0,
            frame_end: 0,
            decoder: None,
            group: BTreeMap::new(),
            last_frame: None,
            poisoned: false,
        })
    }
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        ensure!(!self.poisoned, "ranged carrier scan requires restart");
        let result = self.advance(view, region, budget);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn advance(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        region: u32,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        let mut progress = SourcePreparation::default();
        if matches!(self.phase, Phase::Done) {
            progress.done = true;
            return Ok(progress);
        }
        if budget.work == 0 {
            return Ok(progress);
        }
        ensure!(
            region == self.envelope.id.scope.region,
            "control carrier scan storage scope mismatch"
        );
        let source = view
            .mapped_region_source()
            .context("ranged carrier requires mapped source")?;
        let key = source.storage_coordination_key()?;
        let geometry = (view.block_size(), view.num_blocks());
        if let Some(old) = &self.key {
            ensure!(
                old == &key && self.geometry == Some(geometry),
                "ranged carrier backing or geometry changed"
            );
        } else {
            self.key = Some(key);
            self.source = Some(source);
            self.geometry = Some(geometry);
        }
        while progress.work < budget.work && !matches!(self.phase, Phase::Done) {
            if matches!(self.phase, Phase::Verify) {
                let more = self.verifier.as_mut().unwrap().step(ReadBudget {
                    bytes: budget.bytes - progress.bytes,
                    work: budget.work - progress.work,
                })?;
                progress.bytes += more.bytes;
                progress.work += more.work;
                if more.done {
                    self.phase = Phase::Done;
                }
                break;
            }
            if self.needs_bytes() && progress.bytes == budget.bytes {
                break;
            }
            progress.bytes += self.unit(view, budget.bytes - progress.bytes)?;
            progress.work += 1;
        }
        progress.done = matches!(self.phase, Phase::Done);
        Ok(progress)
    }
    fn needs_bytes(&self) -> bool {
        matches!(
            self.phase,
            Phase::Region
                | Phase::LogMeta
                | Phase::LogHeader
                | Phase::LogEntry
                | Phase::DataMeta
                | Phase::DataHeader
                | Phase::RecordHeader
                | Phase::Span
                | Phase::Body
        )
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
            "ranged carrier fixed framing changed"
        );
        let n = (len - self.scratch.len()).min(usize::try_from(budget).unwrap_or(usize::MAX));
        ensure!(n > 0, "ranged carrier read needs bytes");
        let at = offset
            .checked_add(self.scratch.len())
            .context("ranged carrier address overflow")?;
        let bytes = view.read(at, n)?;
        ensure!(bytes.len() == n, "truncated ranged carrier read");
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
    fn block_at(&self, view: &BlockRegionBackendView<'_>, block: u32) -> Result<usize> {
        ensure!(
            (block as usize) < view.num_blocks(),
            "carrier block outside region"
        );
        (block as usize)
            .checked_mul(view.block_size())
            .context("carrier block address overflow")
    }
    fn meta_at(&self, view: &BlockRegionBackendView<'_>, block: u32) -> Result<usize> {
        self.block_at(view, block)?;
        let header = self
            .region_header
            .context("carrier region header missing")?;
        (header.block_table_start_block as usize)
            .checked_mul(view.block_size())
            .and_then(|at| {
                (block as usize)
                    .checked_mul(BlockMeta::BYTE_LEN)
                    .and_then(|n| at.checked_add(n))
            })
            .context("carrier metadata address overflow")
    }
    fn entry(&self) -> TxLogEntry {
        self.located.as_ref().unwrap().entry
    }
    fn unit(&mut self, view: &BlockRegionBackendView<'_>, budget: u64) -> Result<u64> {
        match self.phase {
            Phase::Region => {
                let (n, bytes) = self.part(view, 0, size_of::<RegionHeader>(), budget)?;
                if let Some(bytes) = bytes {
                    let h = RegionHeader::from_bytes(bytes)?;
                    let scope = self.envelope.id.scope;
                    ensure!(
                        h.magic == REGION_MAGIC
                            && h.block_size as usize == view.block_size()
                            && h.num_blocks as usize == view.num_blocks()
                            && h.storage_incarnation.high == scope.incarnation_high
                            && h.storage_incarnation.low == scope.incarnation_low,
                        "control carrier scan storage scope mismatch"
                    );
                    self.region_header = Some(h);
                    self.phase = Phase::Next;
                }
                Ok(n)
            }
            Phase::Next => {
                if let Some(entry) = self
                    .attempts
                    .entries(attempts::AttemptStream::Carrier)
                    .get(self.ordinal)
                    .copied()
                {
                    self.located = Some(entry);
                    self.ordinal += 1;
                    self.phase = Phase::LogMeta;
                } else {
                    self.phase = Phase::Verify;
                }
                Ok(0)
            }
            Phase::LogMeta => {
                let p = self.located.unwrap().position;
                let (n, bytes) = self.part(
                    view,
                    self.meta_at(view, p.block)?,
                    BlockMeta::BYTE_LEN,
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    self.log_meta = Some(BlockMeta::from_bytes(bytes)?);
                    self.phase = Phase::LogHeader;
                }
                Ok(n)
            }
            Phase::LogHeader => {
                let p = self.located.unwrap().position;
                let (n, bytes) = self.part(
                    view,
                    self.block_at(view, p.block)?,
                    size_of::<LogBlockHeader>(),
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    self.log_header = Some(LogBlockHeader::from_bytes(bytes)?);
                    self.phase = Phase::LogEntry;
                }
                Ok(n)
            }
            Phase::LogEntry => {
                let located = self.located.unwrap();
                let p = located.position;
                let at = self
                    .block_at(view, p.block)?
                    .checked_add(size_of::<LogBlockHeader>())
                    .and_then(|at| {
                        (p.entry as usize)
                            .checked_mul(size_of::<TxLogEntry>())
                            .and_then(|n| at.checked_add(n))
                    })
                    .context("carrier log entry address overflow")?;
                let (n, bytes) = self.part(view, at, size_of::<TxLogEntry>(), budget)?;
                if let Some(bytes) = bytes {
                    let e = TxLogEntry::from_bytes(bytes)?;
                    located.validate_observation(
                        self.region_header.unwrap().storage_incarnation,
                        self.log_meta.unwrap(),
                        self.log_header.unwrap(),
                        e,
                    )?;
                    let capacity = view
                        .block_size()
                        .checked_sub(size_of::<LogBlockHeader>())
                        .context("carrier block shorter than header")?
                        / size_of::<TxLogEntry>();
                    ensure!(
                        self.log_header.unwrap().entry_count as usize <= capacity,
                        "selected carrier log changed during scan"
                    );
                    let txid = e.tx_meta >> 1;
                    if e.tx_meta & 1 == 0 {
                        self.pending_txid = Some(txid);
                        self.phase = Phase::Next;
                    } else {
                        ensure!(
                            self.pending_txid != Some(txid),
                            "carrier must commit a singleton transaction"
                        );
                        self.pending_txid = None;
                        self.phase = if e.logical_id == self.envelope.id.nonce {
                            Phase::DataMeta
                        } else {
                            Phase::Next
                        };
                    }
                }
                Ok(n)
            }
            Phase::DataMeta => {
                let e = self.entry();
                let (n, bytes) = self.part(
                    view,
                    self.meta_at(view, e.data_block)?,
                    BlockMeta::BYTE_LEN,
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let m = BlockMeta::from_bytes(bytes)?;
                    ensure!(
                        m.is_active_or_sealed()?
                            && m.kind()? == BlockKind::ObjectData
                            && m.generation == e.data_block_generation(),
                        "selected carrier body is missing or reused"
                    );
                    ensure!(
                        m.chunk_blocks > 0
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
                    self.phase = Phase::DataHeader;
                }
                Ok(n)
            }
            Phase::DataHeader => {
                let m = self.data_meta.unwrap();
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
                    ensure!(
                        h.stream_id == (0x4000_0000 | GC_CARRIER_STREAM),
                        "selected carrier data stream mismatch"
                    );
                    self.record_at = self
                        .block_at(view, self.entry().data_block)?
                        .checked_add(self.entry().data_offset as usize)
                        .context("carrier record address overflow")?;
                    let in_chunk = self
                        .record_at
                        .checked_sub(self.block_at(view, m.chunk_start)?)
                        .context("carrier chunk address overflow")?;
                    ensure!(
                        in_chunk >= size_of::<DataChunkHeader>(),
                        "publication data record points into data chunk header"
                    );
                    let tail = chunk_tail_offset(view, h)?;
                    ensure!(
                        in_chunk
                            .checked_add(size_of::<TxDataRecordHeader>())
                            .is_some_and(|end| end <= tail),
                        "publication data record is not fully inside a data chunk"
                    );
                    self.data_header = Some(h);
                    self.phase = Phase::RecordHeader;
                }
                Ok(n)
            }
            Phase::RecordHeader => {
                let (n, bytes) = self.part(
                    view,
                    self.record_at,
                    size_of::<TxDataRecordHeader>(),
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let h = TxDataRecordHeader::from_bytes(bytes)?;
                    RecoveredGcRecord::validate_header(h, h.payload_len as usize, self.entry())?;
                    let m = self.data_meta.unwrap();
                    let in_chunk = self.record_at - self.block_at(view, m.chunk_start)?;
                    let tail = chunk_tail_offset(view, self.data_header.unwrap())?;
                    ensure!(
                        in_chunk
                            .checked_add(size_of::<TxDataRecordHeader>())
                            .and_then(|end| end.checked_add(h.payload_len as usize))
                            .is_some_and(|end| end <= tail),
                        "publication data record extends beyond data chunk tail"
                    );
                    let record_end = (self.entry().data_offset as usize)
                        .checked_add(size_of::<TxDataRecordHeader>())
                        .and_then(|end| end.checked_add(h.payload_len as usize))
                        .context("GC record block range overflow")?;
                    self.span_last = self
                        .entry()
                        .data_block
                        .checked_add(u32::try_from((record_end - 1) / view.block_size())?)
                        .context("GC record block range overflow")?;
                    ensure!(
                        self.span_last
                            < m.chunk_start
                                .checked_add(m.chunk_blocks)
                                .context("GC chunk block range overflow")?,
                        "GC record extends outside chunk identity"
                    );
                    self.span_next = m.chunk_start;
                    self.record_header = Some(h);
                    self.phase = Phase::Span;
                    let mut crc = crc32fast::Hasher::new();
                    crc.update(&h.as_bytes());
                    self.crc = Some(crc);
                    self.body.clear();
                    if self.body.capacity() < h.payload_len as usize {
                        // Allocate an empty destination once. Growing a live
                        // body Vec by ranges could copy the entire prefix.
                        self.body = Vec::new();
                        self.body
                            .try_reserve_exact(h.payload_len as usize)
                            .context("carrier body allocation failed")?;
                    }
                }
                Ok(n)
            }
            Phase::Span => {
                let (n, bytes) = self.part(
                    view,
                    self.meta_at(view, self.span_next)?,
                    BlockMeta::BYTE_LEN,
                    budget,
                )?;
                if let Some(bytes) = bytes {
                    let m = BlockMeta::from_bytes(bytes)?;
                    let first = self.data_meta.unwrap();
                    ensure!(
                        m.is_active_or_sealed()?
                            && m.kind()? == BlockKind::ObjectData
                            && m.generation == self.entry().data_block_generation()
                            && m.chunk_start == first.chunk_start
                            && m.chunk_blocks == first.chunk_blocks
                            && m.owner_thread == first.owner_thread,
                        "GC record chunk identity or generation mismatch"
                    );
                    if self.span_next == self.span_last {
                        self.phase = Phase::Body;
                    } else {
                        self.span_next += 1;
                    }
                }
                Ok(n)
            }
            Phase::Body => {
                let len = self.record_header.unwrap().payload_len as usize;
                let n = (len - self.body.len()).min(usize::try_from(budget).unwrap_or(usize::MAX));
                ensure!(n > 0, "ranged carrier body needs bytes");
                let start = self.body.len();
                let at = self
                    .record_at
                    .checked_add(size_of::<TxDataRecordHeader>())
                    .and_then(|at| at.checked_add(start))
                    .context("carrier body address overflow")?;
                let bytes = view.read(at, n)?;
                ensure!(bytes.len() == n, "truncated ranged carrier body");
                let hashed = n.min((len - 4).saturating_sub(start));
                self.crc.as_mut().unwrap().update(&bytes[..hashed]);
                self.body
                    .try_reserve(n)
                    .context("carrier body allocation failed")?;
                self.body.extend_from_slice(&bytes);
                if self.body.len() == len {
                    let expected = u32::from_le_bytes(self.body[len - 4..].try_into().unwrap());
                    ensure!(
                        self.crc.take().unwrap().finalize() == expected,
                        "GC record checksum mismatch"
                    );
                    self.sequence =
                        RecoveredGcRecord::validate_wrapper(&self.body[..12], GC_CARRIER_STREAM)?;
                    ensure!(len > 16, "empty control carrier group");
                    self.frame_at = 12;
                    self.last_frame = None;
                    self.phase = Phase::Decode;
                }
                Ok(n as u64)
            }
            Phase::Decode => {
                if let Some(decoder) = &mut self.decoder {
                    if decoder.step(&self.body[self.frame_at..self.frame_end])? {
                        let decoded = self.decoder.take().unwrap().finish()?;
                        let identity = decoded.identity();
                        if let Some((id, ordinal)) = self.last_frame {
                            ensure!(
                                identity.0 == id && ordinal.checked_add(1) == Some(identity.1),
                                "control group identity or ordinal mismatch"
                            );
                        } else {
                            ensure!(
                                self.sequence == identity.1,
                                "selected carrier wrapper identity mismatch"
                            );
                        }
                        self.last_frame = Some(identity);
                        self.group.insert(self.frame_at, decoded);
                        self.frame_at = self.frame_end;
                    }
                } else if self.frame_at == self.body.len() - 4 {
                    self.phase = Phase::Admit;
                } else {
                    let body = &self.body[self.frame_at..self.body.len() - 4];
                    let n = body.get(8..12).context("truncated control group frame")?;
                    let len = u32::from_le_bytes(n.try_into().unwrap()) as usize;
                    ensure!(len >= 64, "invalid control group frame length");
                    ensure!(len <= body.len(), "truncated control group frame");
                    self.frame_end = self.frame_at + len;
                    self.decoder = Some(CarrierDecodeCursor::new());
                }
                Ok(0)
            }
            Phase::Admit => {
                if let Some((_, decoded)) = self.group.pop_first() {
                    self.verifier.as_mut().unwrap().push(decoded)?;
                } else {
                    self.body.clear();
                    self.phase = Phase::Next;
                }
                Ok(0)
            }
            Phase::Verify | Phase::Done => Ok(0),
        }
    }
    pub(crate) fn finish(mut self) -> Result<Vec<ControlCarrier>> {
        ensure!(
            !self.poisoned && matches!(self.phase, Phase::Done),
            "ranged carrier scan incomplete or failed"
        );
        self.verifier.take().unwrap().finish()
    }
}

#[cfg(test)]
mod tests;
