//! Bounded raw-object evacuation and explicit same-version relocation decisions.
//!
//! Initial progress limits: encoded objects above 64 KiB and chunks above sixteen
//! blocks are retained. All copy-stream chunks and relocation log/data records
//! remain protected, including logically dead endpoints: recovery resolves their
//! final locations before applying completed liveness. Reclaiming this history
//! requires a durable application/redirect checkpoint and dependency replacement
//! protocol. This implementation does not claim bounded long-run copy storage.
use super::*;
use crate::runtime::transaction::{PersistentObjectRecordLocation, PersistentObjectRecordSource};
use crate::runtime::vm::block_region::{
    GcBlockKind as BlockKind, GcDataRecordHeader as DataHeader, GcDataRecordRole as DataRole,
};

mod certificate;
pub(crate) use certificate::{GcCopyCertificate, GcPublicationOrigin};
mod context;
pub(crate) use context::GcCopyContext;
mod origin_index;
pub(crate) use origin_index::{GcCopyOriginIndex, GcCopyProvenance, GcCopyScope};
mod publisher;

pub(crate) const GC_RELOCATION_STREAM: u32 = 0x1fff_fffc;
pub(crate) const GC_COPY_STREAM: u32 = 0x1fff_fffb;
pub(crate) const MAX_GC_OBJECT_COPY_BYTES: usize = 64 * 1024;
pub(crate) const MAX_GC_COPY_INCREMENT: usize = 4096;

/// A physical raw TObject publication, including its 24-byte data header.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct GcObjectRecordRef {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
    pub(crate) chunk: u32,
    pub(crate) block: u32,
    pub(crate) generation: u32,
    pub(crate) offset: u32,
    pub(crate) len: u32,
    pub(crate) object: u64,
    pub(crate) version: u32,
    pub(crate) layout: u32,
    pub(crate) checksum: u32,
}

impl GcObjectRecordRef {
    pub(crate) const ENCODED_LEN: usize = 64;
    pub(crate) fn encode(self) -> [u8; 64] {
        let mut out = [0; 64];
        out[..8].copy_from_slice(&self.incarnation_high.to_le_bytes());
        out[8..16].copy_from_slice(&self.incarnation_low.to_le_bytes());
        for (i, v) in [
            self.region,
            self.chunk,
            self.block,
            self.generation,
            self.offset,
            self.len,
        ]
        .into_iter()
        .enumerate()
        {
            out[16 + i * 4..20 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        out[40..48].copy_from_slice(&self.object.to_le_bytes());
        out[48..52].copy_from_slice(&self.version.to_le_bytes());
        out[52..56].copy_from_slice(&self.layout.to_le_bytes());
        out[56..60].copy_from_slice(&self.checksum.to_le_bytes());
        out
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == 64 && bytes[60..] == [0; 4],
            "invalid GC object reference framing"
        );
        let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let u64_at = |at| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let r = Self {
            incarnation_high: u64_at(0),
            incarnation_low: u64_at(8),
            region: u32_at(16),
            chunk: u32_at(20),
            block: u32_at(24),
            generation: u32_at(28),
            offset: u32_at(32),
            len: u32_at(36),
            object: u64_at(40),
            version: u32_at(48),
            layout: u32_at(52),
            checksum: u32_at(56),
        };
        r.validate()?;
        Ok(r)
    }
    pub(crate) fn validate(self) -> Result<()> {
        ensure!(
            (self.incarnation_high != 0 || self.incarnation_low != 0)
                && (56..=MAX_GC_OBJECT_COPY_BYTES).contains(&(self.len as usize))
                && self.layout != 0,
            "invalid GC object reference identity or size"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GcRelocationRecord {
    pub(crate) expected: GcObjectRecordRef,
    pub(crate) replacement: GcObjectRecordRef,
}

impl GcRelocationRecord {
    pub(crate) const ENCODED_LEN: usize = 136;
    pub(crate) fn encode(self) -> Result<[u8; 136]> {
        self.validate()?;
        let mut out = [0; 136];
        out[..5].copy_from_slice(b"GCRL1");
        out[8..72].copy_from_slice(&self.expected.encode());
        out[72..136].copy_from_slice(&self.replacement.encode());
        Ok(out)
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == 136 && &bytes[..5] == b"GCRL1" && bytes[5..8] == [0; 3],
            "invalid GC relocation decision framing"
        );
        let r = Self {
            expected: GcObjectRecordRef::decode(&bytes[8..72])?,
            replacement: GcObjectRecordRef::decode(&bytes[72..136])?,
        };
        r.validate()?;
        Ok(r)
    }
    pub(crate) fn validate(self) -> Result<()> {
        self.expected.validate()?;
        self.replacement.validate()?;
        ensure!(
            self.expected.object == self.replacement.object
                && self.expected.version == self.replacement.version
                && self.expected.region == self.replacement.region
                && self.expected.incarnation_high == self.replacement.incarnation_high
                && self.expected.incarnation_low == self.replacement.incarnation_low
                && self.expected.layout == self.replacement.layout
                && self.expected.len == self.replacement.len
                && self.expected.checksum == self.replacement.checksum
                && self.expected != self.replacement,
            "GC relocation changes logical object contents or identity"
        );
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct GcObjectCopy {
    pub(crate) source: GcObjectRecordRef,
    pub(crate) destination: GcObjectRecordRef,
    pub(crate) written: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GcObjectChunkRef {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
    pub(crate) chunk: u32,
    pub(crate) generation: u32,
    pub(crate) blocks: u32,
}
#[derive(Debug, Default)]
pub(crate) struct GcObjectChunkScanCursor {
    pub(crate) region: u32,
    pub(crate) block: u32,
    pub(crate) done: bool,
}
#[derive(Debug, Default)]
pub(crate) struct GcObjectChunkScan {
    pub(crate) chunk: Option<GcObjectChunkRef>,
    pub(crate) work: usize,
    pub(crate) done: bool,
}
#[derive(Debug)]
pub(crate) enum GcObjectChunkRead {
    Record {
        reference: GcObjectRecordRef,
        next_offset: u64,
    },
    End,
    RetainChunk {
        oversize: bool,
    },
}
#[derive(Debug)]
pub(crate) struct GcMixedRetirementCursor {
    pub(crate) chunk: GcObjectChunkRef,
    offset: u64,
    pub(crate) done: bool,
}
impl GcMixedRetirementCursor {
    pub(crate) fn new(chunk: GcObjectChunkRef) -> Self {
        Self {
            chunk,
            offset: 0,
            done: false,
        }
    }
}
#[derive(Debug, Default)]
pub(crate) struct GcMixedRetirementReport {
    pub(crate) work: usize,
    pub(crate) done: bool,
    pub(crate) retired: bool,
}

impl TxDurableLog {
    pub(crate) fn next_gc_object_chunk(
        &self,
        cursor: &mut GcObjectChunkScanCursor,
        work: usize,
    ) -> Result<GcObjectChunkScan> {
        self.storage.next_gc_object_chunk(cursor, work)
    }
    pub(crate) fn gc_object_chunk_record(
        &self,
        chunk: GcObjectChunkRef,
        offset: u64,
    ) -> Result<GcObjectChunkRead> {
        self.storage.gc_object_chunk_record(chunk, offset)
    }
    pub(crate) fn retire_mixed_object_chunk_step(
        &mut self,
        cursor: &mut GcMixedRetirementCursor,
        work: usize,
        retain: &mut dyn FnMut(GcObjectRecordRef) -> Result<bool>,
    ) -> Result<GcMixedRetirementReport> {
        self.storage
            .retire_mixed_object_chunk_step(cursor, work, retain)
    }
    pub(crate) fn publish_gc_relocation_auto(
        &mut self,
        record: GcRelocationRecord,
        epoch: u64,
    ) -> Result<()> {
        let txid = self
            .storage
            .gc_next_relocation_txid(record.expected.region)?;
        self.publish_gc_relocation(record, epoch, txid as u64, txid)
    }
    pub(crate) fn describe_gc_object_source(
        &self,
        location: PersistentRecoveredRecordLocation,
    ) -> Result<GcObjectRecordRef> {
        self.storage.describe_gc_object_source(location)
    }
    pub(crate) fn begin_gc_object_copy(
        &mut self,
        source: GcObjectRecordRef,
    ) -> Result<GcObjectCopy> {
        source.validate()?;
        self.storage.begin_gc_object_copy(source)
    }
    pub(crate) fn gc_copy_object_step(
        &mut self,
        copy: &mut GcObjectCopy,
        max_bytes: usize,
    ) -> Result<bool> {
        ensure!(
            max_bytes > 0 && max_bytes <= MAX_GC_COPY_INCREMENT,
            "GC copy increment exceeds 4 KiB"
        );
        self.storage.gc_copy_object_step(copy, max_bytes)
    }
    pub(crate) fn finish_gc_object_copy(
        &mut self,
        copy: &GcObjectCopy,
    ) -> Result<(GcObjectRecordRef, PersistentObjectRecordSource)> {
        self.storage.finish_gc_object_copy(copy)
    }
    /// Caller holds exclusive GC admission and validates the expected directory
    /// source immediately before this durable decision. This is not an online CAS.
    pub(crate) fn publish_gc_relocation(
        &mut self,
        record: GcRelocationRecord,
        epoch: u64,
        sequence: u64,
        txid: u32,
    ) -> Result<()> {
        record.validate()?;
        self.storage
            .ensure_gc_relocation_region(record.expected.region)?;
        self.storage.validate_gc_object_ref(record.expected)?;
        self.storage.validate_gc_object_ref(record.replacement)?;
        self.append_gc_record(
            GC_RELOCATION_STREAM,
            txid,
            epoch,
            sequence,
            &record.encode()?,
        )
    }
}

pub(crate) fn read_gc_object_ref_in_view(
    view: &BlockRegionBackendView<'_>,
    incarnation: StorageIncarnation,
    reference: GcObjectRecordRef,
    unpublished: bool,
) -> Result<Vec<u8>> {
    reference.validate()?;
    ensure!(
        incarnation.high == reference.incarnation_high
            && incarnation.low == reference.incarnation_low,
        "GC object storage incarnation mismatch"
    );
    let meta = view.block_meta(reference.chunk)?;
    ensure!(
        meta.is_active_or_sealed()?
            && meta.kind()? == BlockKind::ObjectData
            && meta.generation == reference.generation
            && meta.chunk_start == reference.chunk
            && meta.chunk_blocks <= 16,
        "GC object chunk generation or extent mismatch"
    );
    ensure!(
        reference.block >= reference.chunk && (reference.offset as usize) < view.block_size(),
        "GC object address outside chunk"
    );
    let relative = (reference.block - reference.chunk) as usize * view.block_size()
        + reference.offset as usize;
    let header = view.data_chunk_header(reference.chunk)?;
    let tail = header.tail_block_delta as usize * view.block_size() + header.tail_in_block as usize;
    let end = relative
        .checked_add(reference.len as usize)
        .context("GC object extent overflow")?;
    ensure!(
        relative >= core::mem::size_of_val(&header)
            && end <= meta.chunk_blocks as usize * view.block_size()
            && (unpublished || end <= tail),
        "GC object extends beyond durable data tail"
    );
    let last = reference
        .block
        .checked_add(
            ((reference.offset as usize + reference.len as usize - 1) / view.block_size()) as u32,
        )
        .context("GC object block span overflow")?;
    for block in reference.block..=last {
        let span = view.block_meta(block)?;
        ensure!(
            span.is_active_or_sealed()?
                && span.kind()? == BlockKind::ObjectData
                && span.chunk_start == reference.chunk
                && span.generation == reference.generation,
            "GC object span generation mismatch"
        );
    }
    let bytes = view.read(
        reference.block as usize * view.block_size() + reference.offset as usize,
        reference.len as usize,
    )?;
    validate_gc_object_bytes(reference, &bytes)?;
    Ok(bytes)
}

pub(crate) fn read_gc_object_record_in_view(
    view: &BlockRegionBackendView<'_>,
    incarnation: StorageIncarnation,
    reference: GcObjectRecordRef,
) -> Result<Vec<u8>> {
    read_gc_object_ref_in_view(view, incarnation, reference, false)
}

fn validate_gc_object_bytes(reference: GcObjectRecordRef, bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() == reference.len as usize && crc32fast::hash(bytes) == reference.checksum,
        "GC raw object checksum mismatch"
    );
    let header = DataHeader::from_bytes(&bytes[..24])?;
    let (domain, object) = crate::runtime::vm::unpack_object_granule_id(header.logical_id)?;
    ensure!(
        header.role()? == DataRole::TObjectPub
            && object == reference.object
            && header.version == reference.version
            && header.kind == domain as u16
            && header.type_info == reference.layout
            && header.payload_len as usize + 24 == bytes.len(),
        "GC raw object publication identity mismatch"
    );
    let object =
        crate::runtime::transaction::object_heap::TxObjectHeader::read_from_prefix(&bytes[24..])?;
    ensure!(
        object.object_id == reference.object
            && object.version == reference.version
            && object.type_layout_id == reference.layout
            && object.record_len as usize == bytes.len() - 24,
        "GC raw object header mismatch"
    );
    Ok(())
}

pub(super) fn describe_in_region<R: DurableRegionStorage>(
    log: &DurableRegionLog<R>,
    location: PersistentRecoveredRecordLocation,
) -> Result<GcObjectRecordRef> {
    let total = location
        .record_len
        .checked_add(24)
        .context("GC object encoded length overflow")?;
    ensure!(
        total <= MAX_GC_OBJECT_COPY_BYTES as u64,
        "GC mixed cleaner retains oversized objects"
    );
    let view = log.region.view();
    let meta = view.block_meta(location.data_block)?;
    let bytes = view.read(
        location.data_block as usize * view.block_size() + location.data_offset as usize,
        total as usize,
    )?;
    let header = DataHeader::from_bytes(bytes.get(..24).context("truncated GC object source")?)?;
    let r = GcObjectRecordRef {
        incarnation_high: log.storage_incarnation.high,
        incarnation_low: log.storage_incarnation.low,
        region: 0,
        chunk: meta.chunk_start,
        block: location.data_block,
        generation: meta.generation,
        offset: location.data_offset,
        len: u32::try_from(total)?,
        object: location.object_id.object_index,
        version: location.version,
        layout: header.type_info,
        checksum: crc32fast::hash(&bytes),
    };
    read_gc_object_ref_in_view(&view, log.storage_incarnation, r, false)?;
    Ok(r)
}

pub(super) fn begin_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    source: GcObjectRecordRef,
) -> Result<GcObjectCopy> {
    read_gc_object_ref_in_view(&log.region.view(), log.storage_incarnation, source, false)?;
    let (chunk, block, offset, generation) = log.region.gc_reserve_raw_copy(source.len)?;
    let destination = GcObjectRecordRef {
        chunk,
        block,
        offset,
        generation,
        ..source
    };
    Ok(GcObjectCopy {
        source,
        destination,
        written: 0,
    })
}

pub(super) fn copy_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    copy: &mut GcObjectCopy,
    max_bytes: usize,
) -> Result<bool> {
    copy.source.validate()?;
    copy.destination.validate()?;
    ensure!(
        copy.written <= copy.source.len as usize,
        "GC raw copy cursor overflow"
    );
    if copy.written == copy.source.len as usize {
        return Ok(true);
    }
    let view = log.region.view();
    let meta = view.block_meta(copy.source.block)?;
    ensure!(
        meta.is_active_or_sealed()?
            && meta.generation == copy.source.generation
            && meta.chunk_start == copy.source.chunk,
        "GC raw copy source generation changed"
    );
    let count = max_bytes.min(copy.source.len as usize - copy.written);
    let bytes = view.read(
        copy.source.block as usize * view.block_size() + copy.source.offset as usize + copy.written,
        count,
    )?;
    log.region
        .gc_write_raw_copy(copy.destination, copy.written, &bytes)?;
    copy.written += count;
    Ok(copy.written == copy.source.len as usize)
}

pub(super) fn finish_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    copy: &GcObjectCopy,
) -> Result<(GcObjectRecordRef, PersistentObjectRecordSource)> {
    ensure!(
        copy.written == copy.source.len as usize,
        "GC raw copy is incomplete"
    );
    read_gc_object_ref_in_view(
        &log.region.view(),
        log.storage_incarnation,
        copy.destination,
        true,
    )?;
    log.region.gc_finish_raw_copy(copy.destination)?;
    let reference = copy.destination;
    let view = log.region.view();
    let source = PersistentObjectRecordSource {
        mapped_source: view
            .mapped_region_source()
            .context("GC copy requires mapped storage")?,
        location: PersistentObjectRecordLocation {
            data_block: reference.block,
            data_offset: reference.offset,
            data_record_offset: reference.block as u64 * view.block_size() as u64
                + reference.offset as u64,
            record_len: reference.len as u64 - 24,
        },
    };
    Ok((reference, source))
}

pub(super) fn next_chunk_in_region<R: DurableRegionStorage>(
    log: &DurableRegionLog<R>,
    cursor: &mut GcObjectChunkScanCursor,
    work: usize,
) -> Result<GcObjectChunkScan> {
    let mut report = GcObjectChunkScan::default();
    let view = log.region.view();
    while !cursor.done && report.work < work {
        if cursor.block as usize >= view.num_blocks() {
            cursor.done = true;
            break;
        }
        report.work += 1;
        let block = cursor.block;
        cursor.block = cursor
            .block
            .checked_add(1)
            .context("GC chunk cursor exhausted")?;
        let meta = view.block_meta(block)?;
        if !meta.is_active_or_sealed()?
            || meta.kind()? != BlockKind::ObjectData
            || meta.chunk_start != block
            || meta.chunk_blocks > 16
        {
            continue;
        }
        let header = view.data_chunk_header(block)?;
        if header.stream_id == (0x4000_0000 | GC_COPY_STREAM)
            || log.region.gc_chunk_is_writable(block)?
        {
            continue;
        }
        cursor.block = block
            .checked_add(meta.chunk_blocks)
            .context("GC chunk cursor exhausted")?;
        report.chunk = Some(GcObjectChunkRef {
            incarnation_high: log.storage_incarnation.high,
            incarnation_low: log.storage_incarnation.low,
            region: 0,
            chunk: block,
            generation: meta.generation,
            blocks: meta.chunk_blocks,
        });
        break;
    }
    report.done = cursor.done;
    Ok(report)
}

pub(super) fn chunk_record_in_region<R: DurableRegionStorage>(
    log: &DurableRegionLog<R>,
    chunk: GcObjectChunkRef,
    offset: u64,
) -> Result<GcObjectChunkRead> {
    ensure!(
        chunk.incarnation_high == log.storage_incarnation.high
            && chunk.incarnation_low == log.storage_incarnation.low,
        "GC candidate storage incarnation mismatch"
    );
    let view = log.region.view();
    let meta = view.block_meta(chunk.chunk)?;
    ensure!(
        meta.is_active_or_sealed()?
            && meta.kind()? == BlockKind::ObjectData
            && meta.chunk_start == chunk.chunk
            && meta.generation == chunk.generation
            && meta.chunk_blocks == chunk.blocks
            && chunk.blocks <= 16,
        "GC candidate chunk generation changed"
    );
    let header = view.data_chunk_header(chunk.chunk)?;
    if header.stream_id == (0x4000_0000 | GC_COPY_STREAM)
        || log.region.gc_chunk_is_writable(chunk.chunk)?
    {
        return Ok(GcObjectChunkRead::RetainChunk { oversize: false });
    }
    let tail = header.tail_block_delta as usize * view.block_size() + header.tail_in_block as usize;
    ensure!(
        tail <= chunk.blocks as usize * view.block_size(),
        "GC candidate tail exceeds chunk"
    );
    let offset = if offset == 0 {
        core::mem::size_of_val(&header)
    } else {
        usize::try_from(offset)?
    };
    ensure!(offset <= tail, "GC candidate record cursor exceeds tail");
    if offset == tail {
        return Ok(GcObjectChunkRead::End);
    }
    ensure!(offset + 24 <= tail, "truncated GC candidate data header");
    let at = chunk.chunk as usize * view.block_size() + offset;
    let bytes = view.read(at, 24)?;
    let h = DataHeader::from_bytes(bytes)?;
    let len = 24usize
        .checked_add(h.payload_len as usize)
        .context("GC candidate length overflow")?;
    ensure!(
        offset.checked_add(len).is_some_and(|end| end <= tail),
        "GC candidate record exceeds tail"
    );
    if h.role()? != DataRole::TObjectPub {
        return Ok(GcObjectChunkRead::RetainChunk { oversize: false });
    }
    let Ok((_, object)) = crate::runtime::vm::unpack_object_granule_id(h.logical_id) else {
        return Ok(GcObjectChunkRead::RetainChunk { oversize: false });
    };
    if len > MAX_GC_OBJECT_COPY_BYTES {
        return Ok(GcObjectChunkRead::RetainChunk { oversize: true });
    }
    let bytes = view.read(at, len)?;
    let reference = GcObjectRecordRef {
        incarnation_high: log.storage_incarnation.high,
        incarnation_low: log.storage_incarnation.low,
        region: chunk.region,
        chunk: chunk.chunk,
        block: chunk.chunk + (offset / view.block_size()) as u32,
        generation: chunk.generation,
        offset: (offset % view.block_size()) as u32,
        len: len as u32,
        object,
        version: h.version,
        layout: h.type_info,
        checksum: crc32fast::hash(&bytes),
    };
    validate_gc_object_bytes(reference, &bytes)?;
    Ok(GcObjectChunkRead::Record {
        reference,
        next_offset: (offset + len) as u64,
    })
}

pub(super) fn retire_mixed_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    cursor: &mut GcMixedRetirementCursor,
    work: usize,
    retain: &mut dyn FnMut(GcObjectRecordRef) -> Result<bool>,
) -> Result<GcMixedRetirementReport> {
    let mut report = GcMixedRetirementReport::default();
    while !cursor.done && report.work < work {
        report.work += 1;
        match chunk_record_in_region(log, cursor.chunk, cursor.offset)? {
            GcObjectChunkRead::Record {
                reference,
                next_offset,
            } => {
                if retain(reference)? {
                    cursor.done = true;
                    break;
                }
                cursor.offset = next_offset;
            }
            GcObjectChunkRead::RetainChunk { .. } => {
                cursor.done = true;
                break;
            }
            GcObjectChunkRead::End => {
                report.retired = log.region.gc_retire_generation(
                    cursor.chunk.chunk,
                    cursor.chunk.generation,
                    false,
                )?;
                cursor.done = true;
            }
        }
    }
    report.done = cursor.done;
    Ok(report)
}

#[cfg(test)]
mod tests;
