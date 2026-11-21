//! Shared byte-ranged GC-wrapper authentication. Certificate mode decodes
//! GCRL2 frames; opaque mode authenticates and discards arbitrary inner bytes.
//! No object bodies are read. The outer scan retains results privately until
//! completion and checks certificate commit order/global GC identity uniqueness.
use super::super::super::durable_log::{BlockMeta, REGION_MAGIC, RegionHeader};
use super::*;
use crate::runtime::transaction::persist::{GcCopyScope, gc_control::ControlScope};
use crate::runtime::transaction::{SourcePreparation, durable_gc::ReadBudget};
use crate::runtime::vm::block_region::StorageCoordinationKey;

#[derive(Clone, Copy, Debug)]
enum Phase {
    Region,
    First,
    Head,
    Chunk,
    Header,
    Span { next: u32, last: u32 },
    Wrapper,
    Frames,
    Opaque,
    Checksum,
    Done,
}

pub(crate) struct CertificateRecordCursor {
    scope: ControlScope,
    entry: TxLogEntry,
    stream: u32,
    opaque: bool,
    body_read: usize,
    phase: Phase,
    region: Option<RegionHeader>,
    first: Option<BlockMeta>,
    key: Option<StorageCoordinationKey>,
    scratch: Vec<u8>,
    offset: usize,
    tail: usize,
    payload_len: usize,
    count: usize,
    sequence: u64,
    checksum: crc32fast::Hasher,
    certificates: Vec<GcCopyCertificate>,
    poisoned: bool,
}

impl core::fmt::Debug for CertificateRecordCursor {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CertificateRecordCursor")
            .field("scope", &self.scope)
            .field("phase", &self.phase)
            .field("frames", &self.certificates.len())
            .field("poisoned", &self.poisoned)
            .finish_non_exhaustive()
    }
}

impl CertificateRecordCursor {
    /// O(1), no reads. Only an entry from the existing committed scanner is
    /// accepted; a GC transaction must contain exactly one final LP.
    pub(crate) fn new(scope: ControlScope, event: CommittedScanEvent) -> Result<Self> {
        let CommittedScanEvent::Entry {
            entry,
            position,
            publication,
        } = event
        else {
            bail!("certificate reader requires a committed entry event");
        };
        // Standalone GC LPs commit copies only (a witness is committed by the
        // selected seal alone): a mode without copies has none.
        ensure!(
            <crate::runtime::transaction::SelectedGcFormat as crate::runtime::transaction::GcRecordFormat>::GC_COPIES_SURVIVORS,
            "direct survivor witnesses require a selected main control seal"
        );
        ensure!(
            entry.role()? == TxLogEntryRole::Gc
                && is_final_lp(entry)
                && publication.ordinal == 0
                && position == publication.final_lp
                && position.stream == GC_RELOCATION_STREAM,
            "certificate transaction must be a singleton GC final LP"
        );
        ensure!(
            position.incarnation.high == scope.incarnation_high
                && position.incarnation.low == scope.incarnation_low,
            "certificate publication scope mismatch"
        );
        Ok(Self::record(scope, entry, GC_RELOCATION_STREAM, false))
    }

    fn record(scope: ControlScope, entry: TxLogEntry, stream: u32, opaque: bool) -> Self {
        Self {
            scope,
            entry,
            stream,
            opaque,
            body_read: 0,
            phase: Phase::Region,
            region: None,
            first: None,
            key: None,
            scratch: Vec::new(),
            offset: 0,
            tail: 0,
            payload_len: 0,
            count: 0,
            sequence: 0,
            checksum: crc32fast::Hasher::new(),
            certificates: Vec::new(),
            poisoned: false,
        }
    }

    /// Caller checks the outer preparation stamp BEFORE every call and keeps
    /// the source stable during it. Ranges can span calls, including at bytes=1.
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        ensure!(
            !self.poisoned,
            "certificate reader requires restart after error"
        );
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
        let mut progress = SourcePreparation::default();
        if matches!(self.phase, Phase::Done) {
            progress.done = true;
            return Ok(progress);
        }
        if budget.work == 0 {
            return Ok(progress);
        }
        ensure!(
            budget.bytes > 0,
            "certificate reader needs a positive byte budget"
        );
        let key = view
            .mapped_region_source()
            .context("certificate reader requires an owned mapped source")?
            .storage_coordination_key()?;
        if let Some(old) = &self.key {
            ensure!(old == &key, "certificate mapped source changed");
        } else {
            self.key = Some(key);
        }
        while progress.work < budget.work
            && progress.bytes < budget.bytes
            && !matches!(self.phase, Phase::Done)
        {
            progress.bytes += self.unit(view, budget.bytes - progress.bytes)?;
            progress.work += 1;
        }
        progress.done = matches!(self.phase, Phase::Done);
        Ok(progress)
    }

    fn part(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        offset: usize,
        len: usize,
        budget: u64,
        hash: bool,
    ) -> Result<(u64, Option<Vec<u8>>)> {
        ensure!(
            self.scratch.len() < len,
            "certificate range framing changed"
        );
        let count = usize::try_from(budget.min((len - self.scratch.len()) as u64))?;
        ensure!(count > 0, "certificate range made no progress");
        let at = offset
            .checked_add(self.scratch.len())
            .context("certificate range overflow")?;
        let bytes = view.read(at, count)?;
        ensure!(bytes.len() == count, "certificate range truncated");
        if hash {
            self.checksum.update(&bytes);
        }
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

    fn meta_offset(&self, view: &BlockRegionBackendView<'_>, block: u32) -> Result<usize> {
        ensure!(
            (block as usize) < view.num_blocks(),
            "certificate block outside region"
        );
        let header = self.region.context("certificate region header missing")?;
        (header.block_table_start_block as usize)
            .checked_mul(view.block_size())
            .and_then(|at| {
                (block as usize)
                    .checked_mul(BlockMeta::BYTE_LEN)
                    .and_then(|n| at.checked_add(n))
            })
            .context("certificate metadata address overflow")
    }

    fn unit(&mut self, view: &BlockRegionBackendView<'_>, budget: u64) -> Result<u64> {
        match self.phase {
            Phase::Region => {
                let (n, bytes) = self.part(view, 0, size_of::<RegionHeader>(), budget, false)?;
                if let Some(bytes) = bytes {
                    let header = RegionHeader::from_bytes(bytes)?;
                    ensure!(
                        header.magic == REGION_MAGIC
                            && header.storage_incarnation.is_valid()
                            && header.storage_incarnation.high == self.scope.incarnation_high
                            && header.storage_incarnation.low == self.scope.incarnation_low
                            && header.block_size as usize == view.block_size()
                            && header.num_blocks as usize == view.num_blocks(),
                        "certificate region header changed"
                    );
                    self.region = Some(header);
                    self.phase = Phase::First;
                }
                Ok(n)
            }
            Phase::First | Phase::Head | Phase::Span { .. } => {
                let first = self.first;
                let block = match self.phase {
                    Phase::First => self.entry.data_block,
                    Phase::Head => first.context("certificate extent missing")?.chunk_start,
                    Phase::Span { next, .. } => next,
                    _ => unreachable!(),
                };
                let (n, bytes) = self.part(
                    view,
                    self.meta_offset(view, block)?,
                    BlockMeta::BYTE_LEN,
                    budget,
                    false,
                )?;
                if let Some(bytes) = bytes {
                    let meta = BlockMeta::from_bytes(bytes)?;
                    match self.phase {
                        Phase::First => {
                            ensure!(
                                meta.is_active_or_sealed()?
                                    && meta.kind()? == BlockKind::ObjectData
                                    && meta.generation == self.entry.data_block_generation(),
                                "committed certificate data is missing"
                            );
                            self.first = Some(meta);
                            self.phase = Phase::Head;
                        }
                        Phase::Head => {
                            let first = first.context("certificate extent missing")?;
                            ensure!(
                                meta.is_active_or_sealed()?
                                    && meta.kind == first.kind
                                    && meta.chunk_start == first.chunk_start
                                    && meta.chunk_blocks == first.chunk_blocks
                                    && meta.generation == first.generation,
                                "publication data chunk identity mismatch"
                            );
                            self.phase = Phase::Chunk;
                        }
                        Phase::Span { next, last } => {
                            let first = first.context("certificate extent missing")?;
                            ensure!(
                                meta.is_active_or_sealed()?
                                    && meta.kind()? == BlockKind::ObjectData
                                    && meta.generation == self.entry.data_block_generation()
                                    && meta.chunk_start == first.chunk_start
                                    && meta.chunk_blocks == first.chunk_blocks
                                    && meta.owner_thread == first.owner_thread,
                                "GC record chunk identity or generation mismatch"
                            );
                            self.phase = if next == last {
                                Phase::Wrapper
                            } else {
                                Phase::Span {
                                    next: next
                                        .checked_add(1)
                                        .context("certificate span overflow")?,
                                    last,
                                }
                            };
                        }
                        _ => unreachable!(),
                    }
                }
                Ok(n)
            }
            Phase::Chunk => {
                let first = self.first.context("certificate extent missing")?;
                let start = (first.chunk_start as usize)
                    .checked_mul(view.block_size())
                    .context("certificate chunk offset overflow")?;
                let (n, bytes) =
                    self.part(view, start, size_of::<DataChunkHeader>(), budget, false)?;
                if let Some(bytes) = bytes {
                    let header = DataChunkHeader::from_bytes(bytes)?;
                    ensure!(
                        header.magic == DATA_CHUNK_MAGIC
                            && header.chunk_blocks == first.chunk_blocks,
                        "publication data chunk header mismatch"
                    );
                    let end = first
                        .chunk_start
                        .checked_add(first.chunk_blocks)
                        .context("certificate extent overflow")?;
                    ensure!(
                        self.entry.data_block >= first.chunk_start
                            && self.entry.data_block < end
                            && end as usize <= view.num_blocks()
                            && (self.entry.data_offset as usize) < view.block_size(),
                        "publication data record is not inside a data chunk"
                    );
                    let relative = ((self.entry.data_block - first.chunk_start) as usize)
                        .checked_mul(view.block_size())
                        .and_then(|n| n.checked_add(self.entry.data_offset as usize))
                        .context("certificate record offset overflow")?;
                    let tail = chunk_tail_offset(view, header)?;
                    ensure!(
                        relative >= size_of::<DataChunkHeader>()
                            && relative.checked_add(24).is_some_and(|n| n <= tail),
                        "publication data record is not fully inside a data chunk"
                    );
                    self.offset = start
                        .checked_add(relative)
                        .context("certificate record offset overflow")?;
                    self.tail = start
                        .checked_add(tail)
                        .context("certificate chunk tail overflow")?;
                    self.phase = Phase::Header;
                }
                Ok(n)
            }
            Phase::Header => {
                let (n, bytes) = self.part(view, self.offset, 24, budget, true)?;
                if let Some(bytes) = bytes {
                    let header = TxDataRecordHeader::from_bytes(bytes)?;
                    let len = usize::try_from(header.payload_len)?;
                    RecoveredGcRecord::validate_header(header, len, self.entry)?;
                    ensure!(
                        self.offset
                            .checked_add(24)
                            .and_then(|n| n.checked_add(len))
                            .is_some_and(|n| n <= self.tail),
                        "committed GC record exceeds published chunk tail"
                    );
                    if !self.opaque {
                        ensure!(
                            len >= 16 + GcCopyCertificate::ENCODED_LEN
                                && (len - 16) % GcCopyCertificate::ENCODED_LEN == 0,
                            "invalid committed GCRL2 certificate group size"
                        );
                    }
                    let first = self.first.context("certificate extent missing")?;
                    let record_end = (self.entry.data_offset as usize)
                        .checked_add(24)
                        .and_then(|n| n.checked_add(len))
                        .context("GC record block range overflow")?;
                    let last = self
                        .entry
                        .data_block
                        .checked_add(u32::try_from((record_end - 1) / view.block_size())?)
                        .context("GC record block range overflow")?;
                    ensure!(
                        first.chunk_start <= self.entry.data_block
                            && last
                                < first
                                    .chunk_start
                                    .checked_add(first.chunk_blocks)
                                    .context("GC chunk block range overflow")?,
                        "GC record extends outside chunk identity"
                    );
                    self.payload_len = len;
                    if !self.opaque {
                        self.count = (len - 16) / GcCopyCertificate::ENCODED_LEN;
                        // No populated vector is grown/copied by a later slice.
                        self.certificates.try_reserve_exact(self.count)?;
                    }
                    self.phase = Phase::Span {
                        next: first.chunk_start,
                        last,
                    };
                }
                Ok(n)
            }
            Phase::Wrapper => {
                let (n, bytes) = self.part(view, self.offset + 24, 12, budget, true)?;
                if let Some(bytes) = bytes {
                    self.sequence = RecoveredGcRecord::validate_wrapper(&bytes, self.stream)?;
                    self.phase = if self.opaque {
                        if self.payload_len == 16 {
                            Phase::Checksum
                        } else {
                            Phase::Opaque
                        }
                    } else {
                        Phase::Frames
                    };
                }
                Ok(n)
            }
            Phase::Opaque => {
                // Opaque DGC bytes have no additional interpretation in the old
                // F recovery path. Authenticate every byte, retain none. The
                // fixed range ceiling also applies to an unbounded drain.
                let remaining = self.payload_len - 16 - self.body_read;
                let count = usize::try_from(budget.min(remaining.min(4096) as u64))?;
                ensure!(count > 0, "opaque GC range made no progress");
                let offset = self
                    .offset
                    .checked_add(36)
                    .and_then(|at| at.checked_add(self.body_read))
                    .context("opaque GC range overflow")?;
                let bytes = view.read(offset, count)?;
                ensure!(bytes.len() == count, "opaque GC range truncated");
                self.checksum.update(&bytes);
                self.body_read += count;
                if self.body_read == self.payload_len - 16 {
                    self.phase = Phase::Checksum;
                }
                Ok(count as u64)
            }
            Phase::Frames => {
                let offset = self
                    .offset
                    .checked_add(36)
                    .and_then(|at| {
                        self.certificates
                            .len()
                            .checked_mul(GcCopyCertificate::ENCODED_LEN)
                            .and_then(|n| at.checked_add(n))
                    })
                    .context("certificate frame offset overflow")?;
                let (n, bytes) =
                    self.part(view, offset, GcCopyCertificate::ENCODED_LEN, budget, true)?;
                if let Some(bytes) = bytes {
                    let certificate = GcCopyCertificate::decode(&bytes)?;
                    ensure!(
                        !certificate.is_witness(),
                        "direct survivor witnesses require a selected main control seal"
                    );
                    for source in [
                        certificate.origin.initial,
                        certificate.expected,
                        certificate.replacement,
                    ] {
                        ensure!(
                            source.region == self.scope.region
                                && source.incarnation_high == self.scope.incarnation_high
                                && source.incarnation_low == self.scope.incarnation_low,
                            "certificate storage scope mismatch"
                        );
                    }
                    if let Some(first) = self.certificates.first() {
                        ensure!(
                            certificate.epoch == first.epoch
                                && GcCopyScope::of(certificate.expected)
                                    == GcCopyScope::of(first.expected),
                            "GC copy certificate group epoch or storage scope mismatch"
                        );
                        ensure!(
                            certificate.serial
                                > self
                                    .certificates
                                    .last()
                                    .context("certificate group missing tail")?
                                    .serial,
                            "GC copy certificate group serials are not strictly increasing"
                        );
                    } else {
                        ensure!(
                            certificate.epoch == self.entry.logical_id
                                && certificate.serial == self.sequence,
                            "certificate envelope epoch or serial mismatch"
                        );
                    }
                    // Provisional private decode only. finish remains gated by
                    // complete record CRC; outer publication requires Commit.
                    self.certificates.push(certificate);
                    if self.certificates.len() == self.count {
                        self.phase = Phase::Checksum;
                    }
                }
                Ok(n)
            }
            Phase::Checksum => {
                let offset = self
                    .offset
                    .checked_add(24)
                    .and_then(|n| n.checked_add(self.payload_len - 4))
                    .context("certificate checksum offset overflow")?;
                let (n, bytes) = self.part(view, offset, 4, budget, false)?;
                if let Some(bytes) = bytes {
                    let checksum =
                        core::mem::replace(&mut self.checksum, crc32fast::Hasher::new()).finalize();
                    ensure!(
                        checksum == u32::from_le_bytes(bytes.as_slice().try_into().unwrap()),
                        "GC record checksum mismatch"
                    );
                    self.phase = Phase::Done;
                }
                Ok(n)
            }
            Phase::Done => Ok(0),
        }
    }

    /// Authenticated record only, still private to the outer GC transaction.
    /// A pending record at scan end or mismatched Commit must be discarded.
    pub(crate) fn finish(self) -> Result<Vec<GcCopyCertificate>> {
        ensure!(
            !self.poisoned && !self.opaque && matches!(self.phase, Phase::Done),
            "certificate record is incomplete"
        );
        Ok(self.certificates)
    }
}

/// Authentication only for ordinary/reserved-stream GC wrappers. It accepts
/// committed multi-entry transactions, arbitrary opaque payloads (including
/// empty), and both addressing modes; relocation singleton rules do not apply.
#[derive(Debug)]
pub(crate) struct GcRecordValidationCursor(CertificateRecordCursor);
impl GcRecordValidationCursor {
    pub(crate) fn new(scope: ControlScope, stream: u32, event: CommittedScanEvent) -> Result<Self> {
        let CommittedScanEvent::Entry {
            entry, position, ..
        } = event
        else {
            bail!("GC record validation requires a committed entry event");
        };
        ensure!(
            entry.role()? == TxLogEntryRole::Gc
                && position.stream == stream
                && position.incarnation.high == scope.incarnation_high
                && position.incarnation.low == scope.incarnation_low,
            "GC record publication scope or role mismatch"
        );
        Ok(Self(CertificateRecordCursor::record(
            scope, entry, stream, true,
        )))
    }
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        budget: ReadBudget,
    ) -> Result<SourcePreparation> {
        self.0.step(view, budget)
    }
    pub(crate) fn finish(self) -> Result<(u64, u64)> {
        ensure!(
            !self.0.poisoned && matches!(self.0.phase, Phase::Done),
            "GC record validation incomplete"
        );
        Ok((self.0.entry.logical_id, self.0.sequence))
    }
}

#[cfg(test)]
mod opaque_tests;
#[cfg(test)]
mod tests;
