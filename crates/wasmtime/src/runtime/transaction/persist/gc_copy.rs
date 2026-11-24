//! Bounded raw-object evacuation and explicit same-version relocation decisions.
//!
//! Object bytes, checksums and span validation advance in explicit ranges.
//! Allocation and physical chunk retirement still use synchronous backend
//! metadata scans; this is not a bounded allocator latency claim.
//! All copy-stream chunks and relocation log/data records
//! remain protected, including logically dead endpoints: recovery resolves their
//! final locations before applying completed liveness. Reclaiming this history
//! requires a certified scan boundary and dependency replacement
//! protocol. This implementation does not claim bounded long-run copy storage.
use super::*;
use crate::runtime::transaction::addressing::SELECTED_IS_OFFSET;
use crate::runtime::transaction::{PersistentObjectRecordLocation, PersistentObjectRecordSource};
use crate::runtime::vm::block_region::{
    GcBlockKind as BlockKind, GcDataRecordHeader as DataHeader, GcDataRecordRole as DataRole,
};

mod certificate;
#[cfg(test)]
pub(crate) use certificate::selected_certificate_for_test;
pub(crate) use certificate::{GcCopyCertificate, GcPublicationOrigin};
mod context;
pub(crate) use context::{CapturedCopyContext, GcCopyContext, GcCopyContextCaptureCursor};
mod origin_index;
pub(crate) use origin_index::{GcCopyOriginIndex, GcCopyProvenance, GcCopyScope};
mod publisher;
pub(crate) use publisher::GcCopyGroupEntry;
mod small_batch;
pub(crate) use small_batch::{GcSmallCopyBatch, GcSmallCopyProgress};

#[cfg(test)]
#[path = "gc_copy/measurement.rs"]
pub(crate) mod copy_measurement;

pub(crate) const GC_RELOCATION_STREAM: u32 = 0x1fff_fffc;
pub(crate) const GC_COPY_STREAM: u32 = 0x1fff_fffb;
pub(crate) const MAX_GC_COPY_INCREMENT: usize = 4096;

/// Immutable TObject bundle, including its 24-byte data header and any
/// immutable chain auxiliary frame. The mutable next cell is never included.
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
    #[cfg(test)]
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
                && self.len >= 56
                && self.object < (1u64 << 60)
                && self.layout != 0,
            "invalid GC object reference identity or size"
        );
        Ok(())
    }
}

/// GC integrity covers the object frame plus immutable chain metadata. Object
/// locations and both application headers retain their application-body length.
/// The bytes of a published object record, relative to its data record
/// header, that a GC proof does not certify: none where records are never
/// overwritten (`components::derived::GC_CERTIFIES_PAYLOAD`); under in-place
/// homes the object frame after its object header, which commits overwrite in
/// place. The outer header, the object header (identity, version, layout,
/// length, flags) and the offset version metadata stay certified: no home
/// write touches them.
#[inline(always)]
pub(crate) fn gc_uncertified_payload(outer: &DataHeader) -> Option<core::ops::Range<usize>> {
    use crate::runtime::transaction::object_heap::TxObjectHeader;
    if crate::runtime::transaction::components::derived::GC_CERTIFIES_PAYLOAD {
        return None;
    }
    let start = size_of::<DataHeader>() + size_of::<TxObjectHeader>();
    let end = size_of::<DataHeader>() + outer.payload_len as usize;
    (start < end).then_some(start..end)
}

/// Feed `bytes`, which lie at `at` relative to the record's data header, into
/// `crc`, leaving out the `skip` range (`gc_uncertified_payload`).
#[inline(always)]
pub(crate) fn gc_certify_bytes(
    crc: &mut crc32fast::Hasher,
    at: usize,
    bytes: &[u8],
    skip: Option<&core::ops::Range<usize>>,
) {
    let Some(skip) = skip else {
        crc.update(bytes);
        return;
    };
    let end = at + bytes.len();
    if at < skip.start {
        crc.update(&bytes[..skip.start.min(end) - at]);
    }
    if end > skip.end {
        crc.update(&bytes[skip.end.max(at) - at..]);
    }
}

/// The checksum a GC proof records for the published object record `record`
/// (its data record header first): `crc32` of the bytes the proof certifies
/// (`gc_uncertified_payload`). Exactly `crc32fast::hash(record)` where
/// records are never overwritten, so those builds keep the plain hash; the
/// offset moving epoch's sources, copies and RAM install check use it.
#[inline(always)]
pub(crate) fn gc_record_checksum(record: &[u8]) -> u32 {
    if crate::runtime::transaction::components::derived::GC_CERTIFIES_PAYLOAD {
        return crc32fast::hash(record);
    }
    let skip = (record.len() >= size_of::<DataHeader>())
        .then(|| DataHeader::from_bytes(&record[..size_of::<DataHeader>()]).ok())
        .flatten()
        .and_then(|outer| gc_uncertified_payload(&outer));
    let mut crc = crc32fast::Hasher::new();
    gc_certify_bytes(&mut crc, 0, record, skip.as_ref());
    crc.finalize()
}

pub(crate) fn gc_object_immutable_len(
    outer: DataHeader,
    inner: crate::runtime::transaction::object_heap::TxObjectHeader,
) -> Result<usize> {
    if SELECTED_IS_OFFSET {
        ensure!(
            inner.flags & super::direct_chain_format::CHAIN_RECORD_FLAG != 0,
            "native offset GC object lacks version-chain metadata"
        );
        super::direct_chain_format::immutable_record_len(outer, inner)
    } else {
        ensure!(
            inner.record_len == u64::from(outer.payload_len),
            "GC object length mismatch"
        );
        24usize
            .checked_add(outer.payload_len as usize)
            .context("GC object length overflow")
    }
}

fn gc_object_allocation_len(
    outer: DataHeader,
    inner: crate::runtime::transaction::object_heap::TxObjectHeader,
) -> Result<usize> {
    let immutable = gc_object_immutable_len(outer, inner)?;
    if SELECTED_IS_OFFSET {
        immutable
            .checked_add(
                super::direct_chain_format::AUX_ALLOCATION_BYTES
                    - super::direct_chain_format::AUX_IMMUTABLE_BYTES,
            )
            .context("GC object allocation length overflow")
    } else {
        Ok(immutable)
    }
}

/// Header/extent description only. No checksum or backing validity is implied.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GcObjectExtent {
    reference: GcObjectRecordRef,
}
impl GcObjectExtent {
    pub(crate) fn address(self) -> GcObjectRecordRef {
        self.reference
    }
    pub(crate) fn remap_region(&mut self, region: u32) {
        self.reference.region = region;
    }
}

/// Private-constructor proof of a complete ranged validation under the caller's
/// held quiescent admission. This is neither a root nor a durable authority.
#[derive(Clone, Debug)]
pub(crate) struct GcValidatedObject {
    reference: GcObjectRecordRef,
    kind: u32,
    object_record_len: u64,
    chunk_blocks: u32,
    unpublished: bool,
}
impl GcValidatedObject {
    pub(crate) fn reference(&self) -> GcObjectRecordRef {
        self.reference
    }
    pub(crate) fn kind(&self) -> u32 {
        self.kind
    }
    pub(crate) fn object_record_len(&self) -> u64 {
        self.object_record_len
    }
    pub(crate) fn remap_region(&mut self, region: u32) {
        self.reference.region = region;
    }
    fn check(&self, view: &BlockRegionBackendView<'_>) -> Result<()> {
        let geometry = checked_object_extent(view, self.reference, self.unpublished)?;
        ensure!(
            geometry.chunk_blocks == self.chunk_blocks,
            "GC verified extent changed"
        );
        let (kind, _, inner) =
            checked_object_prefix(view, self.reference, geometry.absolute, self.unpublished)?;
        ensure!(
            kind == self.kind && inner.record_len == self.object_record_len,
            "GC verified object kind or application length changed"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct ObjectGeometry {
    absolute: usize,
    last_block: u32,
    chunk_blocks: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GcValidationProgress {
    pub(crate) bytes: usize,
    pub(crate) blocks: usize,
    pub(crate) done: bool,
}

/// Resumable physical extent/generation scan followed by ranged CRC. Validation
/// reads at most `max_bytes` and checks at most `max_blocks` span/range blocks
/// per step, plus fixed chunk metadata. No whole-object Vec is allocated.
#[derive(Debug)]
pub(crate) struct GcObjectValidation {
    reference: GcObjectRecordRef,
    expected_checksum: Option<u32>,
    unpublished: bool,
    geometry: Option<ObjectGeometry>,
    kind: u32,
    object_record_len: u64,
    next_block: u64,
    read: usize,
    crc: crc32fast::Hasher,
    poisoned: bool,
    prefix: Option<(
        DataHeader,
        crate::runtime::transaction::object_heap::TxObjectHeader,
    )>,
    aux: [u8; super::direct_chain_format::AUX_IMMUTABLE_BYTES],
}
impl GcObjectValidation {
    pub(crate) fn from_reference(reference: GcObjectRecordRef, unpublished: bool) -> Result<Self> {
        Self::new(reference, Some(reference.checksum), unpublished)
    }
    pub(crate) fn from_extent(extent: GcObjectExtent) -> Result<Self> {
        Self::new(extent.reference, None, false)
    }
    fn new(
        reference: GcObjectRecordRef,
        expected_checksum: Option<u32>,
        unpublished: bool,
    ) -> Result<Self> {
        reference.validate()?;
        Ok(Self {
            reference,
            expected_checksum,
            unpublished,
            geometry: None,
            kind: 0,
            object_record_len: 0,
            next_block: u64::from(reference.block),
            read: 0,
            crc: crc32fast::Hasher::new(),
            poisoned: false,
            prefix: None,
            aux: [0; super::direct_chain_format::AUX_IMMUTABLE_BYTES],
        })
    }
    pub(crate) fn reference(&self) -> GcObjectRecordRef {
        self.reference
    }
    pub(crate) fn step(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        max_bytes: usize,
        max_blocks: usize,
    ) -> Result<GcValidationProgress> {
        ensure!(!self.poisoned, "GC validation requires restart");
        let result = self.step_inner(view, max_bytes, max_blocks);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn step_inner(
        &mut self,
        view: &BlockRegionBackendView<'_>,
        max_bytes: usize,
        max_blocks: usize,
    ) -> Result<GcValidationProgress> {
        ensure!(
            max_bytes >= 56 && max_blocks > 0,
            "GC validation needs fixed header and block budget"
        );
        let mut used = GcValidationProgress::default();
        let mut geometry = checked_object_extent(view, self.reference, self.unpublished)?;
        if let Some(previous) = self.geometry {
            ensure!(
                previous.absolute == geometry.absolute
                    && previous.chunk_blocks == geometry.chunk_blocks,
                "GC validation extent changed"
            );
            geometry.last_block = previous.last_block;
        } else {
            let (kind, outer, inner) =
                checked_object_prefix(view, self.reference, geometry.absolute, self.unpublished)?;
            geometry.last_block = u32::try_from(
                (geometry
                    .absolute
                    .checked_add(gc_object_allocation_len(outer, inner)?)
                    .context("GC allocation span overflow")?
                    - 1)
                    / view.block_size(),
            )?;
            self.kind = kind;
            self.object_record_len = inner.record_len;
            if SELECTED_IS_OFFSET
                || !crate::runtime::transaction::derived::GC_CERTIFIES_PAYLOAD
            {
                self.prefix = Some((outer, inner));
            }
            used.bytes = 56;
            self.geometry = Some(geometry);
        }
        // Validate ALL source blocks before allocation can receive a proof.
        while self.next_block <= u64::from(geometry.last_block) && used.blocks < max_blocks {
            check_object_block(
                view,
                self.reference,
                self.next_block as u32,
                geometry.chunk_blocks,
            )?;
            self.next_block += 1;
            used.blocks += 1;
        }
        if self.next_block <= u64::from(geometry.last_block) {
            return Ok(used);
        }
        if self.read < self.reference.len as usize
            && used.blocks < max_blocks
            && used.bytes < max_bytes
        {
            let at = geometry
                .absolute
                .checked_add(self.read)
                .context("GC range offset overflow")?;
            let block = u32::try_from(at / view.block_size())?;
            check_object_block(view, self.reference, block, geometry.chunk_blocks)?;
            let count = (max_bytes - used.bytes)
                .min(MAX_GC_COPY_INCREMENT)
                .min(self.reference.len as usize - self.read)
                .min(view.block_size() - at % view.block_size());
            let bytes = view.read(at, count)?;
            if SELECTED_IS_OFFSET {
                let aux_start = self.reference.len as usize - self.aux.len();
                let start = self.read.max(aux_start);
                let end = self.read + count;
                if start < end {
                    self.aux[start - aux_start..end - aux_start]
                        .copy_from_slice(&bytes[start - self.read..]);
                }
            }
            let skip = self
                .prefix
                .as_ref()
                .and_then(|(outer, _)| gc_uncertified_payload(outer));
            gc_certify_bytes(&mut self.crc, self.read, &bytes, skip.as_ref());
            self.read += count;
            used.bytes += count;
            used.blocks += 1;
        }
        used.done = self.read == self.reference.len as usize;
        if used.done {
            if SELECTED_IS_OFFSET {
                let (outer, _) = self.prefix.unwrap();
                super::direct_chain_format::metadata_from_aux(outer, &self.aux)?;
            }
            let checksum = self.crc.clone().finalize();
            ensure!(
                self.expected_checksum
                    .is_none_or(|expected| expected == checksum),
                "GC raw object checksum mismatch"
            );
        }
        Ok(used)
    }
    pub(crate) fn finish(self) -> Result<GcValidatedObject> {
        ensure!(
            !self.poisoned && self.geometry.is_some() && self.read == self.reference.len as usize,
            "GC object validation incomplete"
        );
        let reference = GcObjectRecordRef {
            checksum: self.crc.finalize(),
            ..self.reference
        };
        Ok(GcValidatedObject {
            reference,
            kind: self.kind,
            object_record_len: self.object_record_len,
            chunk_blocks: self.geometry.unwrap().chunk_blocks,
            unpublished: self.unpublished,
        })
    }
    pub(crate) fn remap_region(&mut self, region: u32) {
        self.reference.region = region;
    }
}

/// Check all arithmetic and chunk/tail bounds before reading object bytes or
/// allocating a destination. Per-block generations are checked by the cursor.
fn checked_object_extent(
    view: &BlockRegionBackendView<'_>,
    reference: GcObjectRecordRef,
    unpublished: bool,
) -> Result<ObjectGeometry> {
    reference.validate()?;
    let incarnation = view.storage_incarnation()?;
    ensure!(
        incarnation.high == reference.incarnation_high
            && incarnation.low == reference.incarnation_low,
        "GC object storage incarnation mismatch"
    );
    let block_size = view.block_size();
    ensure!(
        block_size != 0
            && reference.block >= reference.chunk
            && (reference.offset as usize) < block_size,
        "GC object address outside chunk"
    );
    let meta = view.block_meta(reference.chunk)?;
    ensure!(
        meta.is_active_or_sealed()?
            && meta.kind()? == BlockKind::ObjectData
            && meta.chunk_start == reference.chunk
            && meta.generation == reference.generation
            && meta.chunk_blocks > 0,
        "GC object chunk generation or extent mismatch"
    );
    let chunk_end = u64::from(reference.chunk)
        .checked_add(u64::from(meta.chunk_blocks))
        .context("GC chunk block extent overflow")?;
    ensure!(
        chunk_end <= view.num_blocks() as u64,
        "GC chunk exceeds storage"
    );
    let capacity = (meta.chunk_blocks as usize)
        .checked_mul(block_size)
        .context("GC chunk capacity overflow")?;
    let relative = ((reference.block - reference.chunk) as usize)
        .checked_mul(block_size)
        .and_then(|n| n.checked_add(reference.offset as usize))
        .context("GC object offset overflow")?;
    let end = relative
        .checked_add(reference.len as usize)
        .context("GC object extent overflow")?;
    let header = view.data_chunk_header(reference.chunk)?;
    let tail = (header.tail_block_delta as usize)
        .checked_mul(block_size)
        .and_then(|n| n.checked_add(header.tail_in_block as usize))
        .context("GC object tail overflow")?;
    ensure!(
        header.chunk_blocks == meta.chunk_blocks
            && tail <= capacity
            && relative >= core::mem::size_of_val(&header)
            && end <= capacity
            && (unpublished || end <= tail),
        "GC object extends beyond durable data tail"
    );
    let absolute = (reference.chunk as usize)
        .checked_mul(block_size)
        .and_then(|n| n.checked_add(relative))
        .context("GC object absolute offset overflow")?;
    let absolute_end = absolute
        .checked_add(reference.len as usize)
        .context("GC object absolute extent overflow")?;
    ensure!(
        absolute_end <= view.bytes_len(),
        "GC object exceeds mapped storage"
    );
    let last_block = u32::try_from((absolute_end - 1) / block_size)?;
    Ok(ObjectGeometry {
        absolute,
        last_block,
        chunk_blocks: meta.chunk_blocks,
    })
}

fn check_object_block(
    view: &BlockRegionBackendView<'_>,
    reference: GcObjectRecordRef,
    block: u32,
    chunk_blocks: u32,
) -> Result<()> {
    let span = view.block_meta(block)?;
    ensure!(
        span.is_active_or_sealed()?
            && span.kind()? == BlockKind::ObjectData
            && span.chunk_start == reference.chunk
            && span.generation == reference.generation
            && span.chunk_blocks == chunk_blocks,
        "GC object span generation mismatch"
    );
    Ok(())
}

fn checked_object_prefix(
    view: &BlockRegionBackendView<'_>,
    reference: GcObjectRecordRef,
    absolute: usize,
    unpublished: bool,
) -> Result<(
    u32,
    DataHeader,
    crate::runtime::transaction::object_heap::TxObjectHeader,
)> {
    let bytes = view.read(absolute, 56)?;
    let header = DataHeader::from_bytes(&bytes[..24])?;
    let (domain, object) = crate::runtime::vm::unpack_object_granule_id(header.logical_id)?;
    ensure!(
        header.role()? == DataRole::TObjectPub
            && object == reference.object
            && header.version == reference.version
            && header.kind == domain as u16
            && header.type_info == reference.layout,
        "GC raw object publication identity mismatch"
    );
    let inner =
        crate::runtime::transaction::object_heap::TxObjectHeader::read_from_prefix(&bytes[24..])?;
    ensure!(
        !SELECTED_IS_OFFSET
            || inner.flags & crate::runtime::transaction::direct_address::DIRECT_OBJECT_RECORD_FLAG
                != 0,
        "GC source uses the old non-direct record format"
    );
    ensure!(
        ((domain == PackedGranuleDomain::TStruct
            && inner.kind == crate::runtime::transaction::ObjectKind::Struct as u16)
            || (domain == PackedGranuleDomain::TArray
                && inner.kind == crate::runtime::transaction::ObjectKind::Array as u16))
            && inner.object_id == reference.object
            && inner.version == reference.version
            && inner.type_layout_id == reference.layout
            && gc_object_immutable_len(header, inner)? == reference.len as usize,
        "GC raw object header mismatch"
    );
    // The cell has no integrity role, but its full allocation must exist in
    // the same admitted chunk, including a possible final span block.
    let allocation_len = gc_object_allocation_len(header, inner)?;
    let end = absolute
        .checked_add(allocation_len)
        .context("GC allocation end overflow")?;
    let chunk = view.data_chunk_header(reference.chunk)?;
    let tail = (reference.chunk as usize)
        .checked_add(chunk.tail_block_delta as usize)
        .and_then(|n| n.checked_mul(view.block_size()))
        .and_then(|n| n.checked_add(chunk.tail_in_block as usize))
        .context("GC allocation tail overflow")?;
    let capacity_end = (reference.chunk as usize)
        .checked_add(chunk.chunk_blocks as usize)
        .and_then(|n| n.checked_mul(view.block_size()))
        .context("GC allocation capacity overflow")?;
    // Unpublished destinations are within reserved capacity, beyond the tail.
    ensure!(
        end <= capacity_end && end <= view.bytes_len(),
        "GC allocation exceeds chunk"
    );
    if allocation_len != reference.len as usize {
        ensure!(
            unpublished || end <= tail,
            "GC chain cell exceeds durable tail"
        );
    }
    Ok((domain as u32, header, inner))
}

#[derive(Debug)]
pub(crate) struct GcObjectCopy {
    pub(crate) source: GcObjectRecordRef,
    pub(crate) destination: GcObjectRecordRef,
    pub(crate) written: usize,
    source_proof: GcValidatedObject,
    readback: Option<GcObjectValidation>,
    destination_proof: Option<GcValidatedObject>,
    reservation: Option<RawCopyReservation>,
    allocation_len: u32,
    cell_written: usize,
}
impl GcObjectCopy {
    pub(crate) fn source_proof(&self) -> &GcValidatedObject {
        &self.source_proof
    }
    pub(crate) fn remap_region(&mut self, region: u32) {
        self.source.region = region;
        self.destination.region = region;
        self.source_proof.remap_region(region);
        if let Some(cursor) = &mut self.readback {
            cursor.remap_region(region);
        }
        if let Some(proof) = &mut self.destination_proof {
            proof.remap_region(region);
        }
    }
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
        extent: GcObjectExtent,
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
        retain: &mut dyn FnMut(GcObjectExtent) -> Result<bool>,
    ) -> Result<GcMixedRetirementReport> {
        self.storage
            .retire_mixed_object_chunk_step(cursor, work, retain)
    }
    pub(crate) fn describe_gc_object_source(
        &self,
        location: PersistentRecoveredRecordLocation,
    ) -> Result<GcObjectRecordRef> {
        self.storage.describe_gc_object_source(location)
    }
    /// Fixed header/extent description only; callers must advance the ranged
    /// validator before treating any source bytes as verified.
    pub(crate) fn describe_gc_object_extent(
        &self,
        location: PersistentRecoveredRecordLocation,
    ) -> Result<GcObjectExtent> {
        self.storage.describe_gc_object_extent(location)
    }

    /// Resolve a resident source by its actual backing and file offset. Live
    /// publications use region-local coordinates; merged recovery sources use
    /// cohort coordinates. Numeric blocks alone cannot distinguish those two
    /// namespaces, nor authenticate a second mapping of the same file.
    pub(crate) fn describe_gc_resident_object_extent(
        &self,
        entry: &crate::runtime::transaction::object_directory::PersistentObjectDirectoryEntry,
    ) -> Result<GcObjectExtent> {
        let source = entry
            .record_source
            .as_ref()
            .context("resident object has no durable source")?;
        let location = &source.location;
        let block_size = crate::runtime::vm::block_region::BLOCK_SIZE;
        let encoded_offset = u64::from(location.data_block)
            .checked_mul(u64::try_from(block_size)?)
            .and_then(|n| n.checked_add(u64::from(location.data_offset)))
            .context("resident source offset overflow")?;
        ensure!(
            location.data_offset < u32::try_from(block_size)?
                && encoded_offset == location.data_record_offset,
            "resident source coordinate fields disagree"
        );
        let mut len = None;
        source.mapped_source.with_mapped_slice(
            usize::try_from(location.data_record_offset)?,
            56,
            &mut |prefix| {
                let outer = DataHeader::from_bytes(&prefix[..24])?;
                let inner =
                    crate::runtime::transaction::object_heap::TxObjectHeader::read_from_prefix(
                        &prefix[24..],
                    )?;
                ensure!(
                    u64::from(outer.payload_len) == location.record_len,
                    "resident object body length mismatch"
                );
                len = Some(gc_object_immutable_len(outer, inner)?);
                Ok(())
            },
        )?;
        let len = len.context("resident source omitted object prefix")?;
        let (key, physical) = source
            .mapped_source
            .storage_coordination_key_for_range(usize::try_from(location.data_record_offset)?, len)?
            .context("resident source lacks physical range identity")?;
        let reader = self.gc_page_reader()?;
        let mut block_base = 0usize;
        let mut resolved = None;
        for region in 0..reader.region_count()? {
            let (blocks, matches) = reader.with_region_view(region, |view| {
                ensure!(
                    view.block_size() == block_size,
                    "resident source block geometry mismatch"
                );
                let mapped = view
                    .mapped_region_source()
                    .context("resident source region is unmapped")?;
                let (region_key, origin) = mapped
                    .storage_coordination_key_for_range(0, 0)?
                    .context("resident region lacks physical range identity")?;
                ensure!(
                    origin == 0,
                    "resident region mapping has an unsupported file origin"
                );
                if region_key == key {
                    // Authenticate the entire record range against this exact
                    // region before allowing the backend to inspect its header.
                    ensure!(
                        mapped.storage_coordination_key_for_range(physical, len)?
                            == Some((key.clone(), physical)),
                        "resident source range differs from region backing"
                    );
                    Ok((view.num_blocks(), true))
                } else {
                    Ok((view.num_blocks(), false))
                }
            })?;
            if matches {
                ensure!(
                    resolved.is_none(),
                    "resident source backing is ambiguous in cohort"
                );
                let block = block_base
                    .checked_add(physical / block_size)
                    .context("resident virtual block overflow")?;
                resolved = Some(PersistentRecoveredRecordLocation {
                    object_id: entry.object_id,
                    version: entry.record_version,
                    data_block: u32::try_from(block)?,
                    data_offset: u32::try_from(physical % block_size)?,
                    record_len: location.record_len,
                });
            }
            block_base = block_base
                .checked_add(blocks)
                .context("resident cohort extent overflow")?;
        }
        self.describe_gc_object_extent(
            resolved.context("resident source backing is outside cohort")?,
        )
    }
    /// Called under quiescent GC admission after the failed maintenance cursor
    /// has been dropped. No abandoned scratch bytes become commit evidence.
    pub(crate) fn refresh_after_gc_failure(&mut self) -> Result<()> {
        self.storage.refresh_after_gc_failure()
    }
    pub(crate) fn stabilize_gc_log_history(&mut self) -> Result<()> {
        self.storage.stabilize_gc_log_history()
    }
    pub(crate) fn begin_gc_object_copy(
        &mut self,
        source: GcValidatedObject,
    ) -> Result<GcObjectCopy> {
        #[cfg(test)]
        let _timer = copy_measurement::enter(copy_measurement::Phase::Allocate);
        ensure!(
            !SELECTED_IS_OFFSET,
            "direct GC cannot move physical records without Store root authority"
        );
        self.storage.begin_gc_object_copy(source)
    }
    pub(crate) fn gc_copy_object_step(
        &mut self,
        copy: &mut GcObjectCopy,
        max_bytes: usize,
    ) -> Result<bool> {
        #[cfg(test)]
        let _timer = copy_measurement::enter(copy_measurement::Phase::Copy);
        ensure!(
            max_bytes > 0 && max_bytes <= MAX_GC_COPY_INCREMENT,
            "GC copy increment exceeds 4 KiB"
        );
        self.storage.gc_copy_object_step(copy, max_bytes)
    }
    pub(crate) fn finish_gc_object_copy(
        &mut self,
        copy: &mut GcObjectCopy,
    ) -> Result<(GcValidatedObject, PersistentObjectRecordSource)> {
        #[cfg(test)]
        let _timer = copy_measurement::enter(copy_measurement::Phase::Finish);
        self.storage.finish_gc_object_copy(copy)
    }
    pub(crate) fn validate_gc_object_step(
        &self,
        validation: &mut GcObjectValidation,
        bytes: usize,
        blocks: usize,
    ) -> Result<GcValidationProgress> {
        #[cfg(test)]
        let _timer = copy_measurement::enter(copy_measurement::Phase::SourceValidation);
        ensure!(
            bytes >= 56 && blocks > 0,
            "GC validation needs fixed header and block budget"
        );
        self.storage
            .gc_validate_object_step(validation, bytes, blocks)
    }
    pub(crate) fn verify_gc_copy_step(
        &self,
        copy: &mut GcObjectCopy,
        bytes: usize,
        blocks: usize,
    ) -> Result<GcValidationProgress> {
        #[cfg(test)]
        let _timer = copy_measurement::enter(copy_measurement::Phase::Readback);
        ensure!(
            bytes >= 56 && blocks > 0,
            "GC readback needs fixed header and block budget"
        );
        ensure!(
            copy.written == copy.source.len as usize
                && copy.cell_written == (copy.allocation_len - copy.source.len) as usize,
            "GC raw copy incomplete before readback"
        );
        if copy.destination_proof.is_some() {
            return Ok(GcValidationProgress {
                done: true,
                ..Default::default()
            });
        }
        if copy.readback.is_none() {
            copy.readback = Some(GcObjectValidation::from_reference(copy.destination, true)?);
        }
        let progress =
            self.validate_gc_object_step(copy.readback.as_mut().unwrap(), bytes, blocks)?;
        if progress.done {
            copy.destination_proof = Some(copy.readback.take().unwrap().finish()?);
        }
        Ok(progress)
    }
}

pub(crate) fn read_gc_object_ref_in_view(
    view: &BlockRegionBackendView<'_>,
    incarnation: StorageIncarnation,
    reference: GcObjectRecordRef,
    unpublished: bool,
) -> Result<Vec<u8>> {
    ensure!(
        incarnation.high == reference.incarnation_high
            && incarnation.low == reference.incarnation_low,
        "GC object storage incarnation mismatch"
    );
    let mut validation = GcObjectValidation::from_reference(reference, unpublished)?;
    while !validation.step(view, MAX_GC_COPY_INCREMENT, 1)?.done {}
    validation.finish()?;
    // Explicit materializing reader for callers that requested owned bytes.
    // Maintenance uses the ranged validator/proofs, never this allocation.
    let geometry = checked_object_extent(view, reference, unpublished)?;
    view.read(geometry.absolute, reference.len as usize)
}

#[cfg(test)]
pub(crate) fn read_gc_object_record_in_view(
    view: &BlockRegionBackendView<'_>,
    incarnation: StorageIncarnation,
    reference: GcObjectRecordRef,
) -> Result<Vec<u8>> {
    read_gc_object_ref_in_view(view, incarnation, reference, false)
}

pub(super) fn describe_in_region<R: DurableRegionStorage>(
    log: &DurableRegionLog<R>,
    location: PersistentRecoveredRecordLocation,
) -> Result<GcObjectRecordRef> {
    let extent = describe_extent_in_region(log, location)?;
    // Explicit synchronous descriptor API for non-maintenance callers. It
    // hashes ranges without allocating a record-sized temporary buffer.
    let mut validation = GcObjectValidation::from_extent(extent)?;
    while !validation
        .step(&log.region.view(), MAX_GC_COPY_INCREMENT, 1)?
        .done
    {}
    Ok(validation.finish()?.reference())
}

/// Read only fixed metadata and the 56-byte object prefix. No payload CRC, span
/// scan, or durable-publication claim is hidden in this description.
pub(super) fn describe_extent_in_region<R: DurableRegionStorage>(
    log: &DurableRegionLog<R>,
    location: PersistentRecoveredRecordLocation,
) -> Result<GcObjectExtent> {
    let view = log.region.view();
    ensure!(
        (location.data_offset as usize) < view.block_size(),
        "GC source offset outside block"
    );
    let meta = view.block_meta(location.data_block)?;
    let at = (location.data_block as usize)
        .checked_mul(view.block_size())
        .and_then(|n| n.checked_add(location.data_offset as usize))
        .context("GC source address overflow")?;
    let prefix = view.read(at, 56)?;
    let header = DataHeader::from_bytes(&prefix[..24])?;
    let inner =
        crate::runtime::transaction::object_heap::TxObjectHeader::read_from_prefix(&prefix[24..])?;
    ensure!(
        u64::from(header.payload_len) == location.record_len,
        "GC descriptor object body length mismatch"
    );
    let total = u32::try_from(gc_object_immutable_len(header, inner)?)
        .context("GC object length exceeds encoded u32 format")?;
    let r = GcObjectRecordRef {
        incarnation_high: log.storage_incarnation.high,
        incarnation_low: log.storage_incarnation.low,
        region: 0,
        chunk: meta.chunk_start,
        block: location.data_block,
        generation: meta.generation,
        offset: location.data_offset,
        len: total,
        object: location.object_id.object_index,
        version: location.version,
        layout: header.type_info,
        checksum: 0,
    };
    r.validate()?;
    Ok(GcObjectExtent { reference: r })
}

fn ensure_copy_reservation(
    reservation: &RawCopyReservation,
    reference: GcObjectRecordRef,
    allocation_len: u32,
) -> Result<()> {
    let extent = reservation.extent();
    ensure!(
        (
            extent.chunk,
            extent.block,
            extent.offset,
            extent.generation,
            extent.len
        ) == (
            reference.chunk,
            reference.block,
            reference.offset,
            reference.generation,
            allocation_len
        ),
        "GC copy destination differs from its private reservation"
    );
    Ok(())
}

pub(super) fn begin_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    source_proof: GcValidatedObject,
) -> Result<GcObjectCopy> {
    ensure!(!source_proof.unpublished, "GC copy source is unpublished");
    source_proof.check(&log.region.view())?;
    let source = source_proof.reference();
    // This allocation may scan/update chunk metadata synchronously. All source
    // span generations and CRC have already passed BEFORE this call.
    let view = log.region.view();
    let geometry = checked_object_extent(&view, source, false)?;
    let (_, outer, inner) = checked_object_prefix(&view, source, geometry.absolute, false)?;
    let allocation_len = u32::try_from(gc_object_allocation_len(outer, inner)?)?;
    let reservation = log.region.gc_reserve_raw_copy(allocation_len)?;
    let extent = reservation.extent();
    ensure!(
        extent.len == allocation_len,
        "GC reservation length mismatch"
    );
    let destination = GcObjectRecordRef {
        chunk: extent.chunk,
        block: extent.block,
        offset: extent.offset,
        generation: extent.generation,
        ..source
    };
    Ok(GcObjectCopy {
        source,
        destination,
        written: 0,
        source_proof,
        readback: None,
        destination_proof: None,
        reservation: Some(reservation),
        allocation_len,
        cell_written: 0,
    })
}

pub(super) fn copy_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    copy: &mut GcObjectCopy,
    max_bytes: usize,
) -> Result<bool> {
    ensure!(
        max_bytes > 0 && max_bytes <= MAX_GC_COPY_INCREMENT,
        "GC raw copy increment exceeds 4 KiB"
    );
    ensure!(
        copy.source == copy.source_proof.reference
            && copy.destination.len == copy.source.len
            && copy.written <= copy.source.len as usize,
        "GC raw copy identity or cursor changed"
    );
    if copy.written == copy.source.len as usize {
        return copy_fresh_cell_in_region(log, copy, max_bytes);
    }
    let view = log.region.view();
    let geometry = checked_object_extent(&view, copy.source, false)?;
    let at = geometry
        .absolute
        .checked_add(copy.written)
        .context("GC copy range overflow")?;
    let count = max_bytes
        .min(copy.source.len as usize - copy.written)
        .min(view.block_size() - at % view.block_size());
    check_object_block(
        &view,
        copy.source,
        u32::try_from(at / view.block_size())?,
        geometry.chunk_blocks,
    )?;
    let bytes = view.read(at, count)?;
    let reservation = copy
        .reservation
        .as_mut()
        .context("GC copy reservation was consumed")?;
    ensure_copy_reservation(reservation, copy.destination, copy.allocation_len)?;
    log.region
        .gc_write_raw_copy(reservation, copy.written, &bytes)?;
    copy.written += count;
    if copy.written == copy.source.len as usize {
        return copy_fresh_cell_in_region(log, copy, max_bytes - count);
    }
    Ok(false)
}

fn copy_fresh_cell_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    copy: &mut GcObjectCopy,
    budget: usize,
) -> Result<bool> {
    let cell_len = (copy.allocation_len - copy.source.len) as usize;
    const RESERVED: usize = if SELECTED_IS_OFFSET {
        super::direct_chain_format::AUX_ALLOCATION_BYTES
            - super::direct_chain_format::AUX_IMMUTABLE_BYTES
    } else {
        0
    };
    ensure!(
        cell_len <= RESERVED && copy.cell_written <= cell_len,
        "invalid GC cell copy cursor"
    );
    let count = budget.min(cell_len - copy.cell_written);
    if count != 0 {
        let reservation = copy
            .reservation
            .as_mut()
            .context("GC copy reservation was consumed")?;
        ensure_copy_reservation(reservation, copy.destination, copy.allocation_len)?;
        // Never clone a live successor cell into a new allocation. Cell writes
        // share this step's byte budget with the immutable record bytes.
        log.region.gc_write_raw_copy(
            reservation,
            copy.written + copy.cell_written,
            &[0; RESERVED][..count],
        )?;
        copy.cell_written += count;
    }
    Ok(copy.cell_written == cell_len)
}

pub(super) fn finish_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    copy: &mut GcObjectCopy,
) -> Result<(GcValidatedObject, PersistentObjectRecordSource)> {
    ensure!(
        copy.written == copy.source.len as usize
            && copy.cell_written == (copy.allocation_len - copy.source.len) as usize,
        "GC raw copy incomplete"
    );
    let mut proof = copy
        .destination_proof
        .clone()
        .context("GC copy readback verification incomplete")?;
    ensure!(
        proof.reference == copy.destination && copy.source == copy.source_proof.reference,
        "GC copy verification identity changed"
    );
    proof.check(&log.region.view())?;
    ensure_copy_reservation(
        copy.reservation
            .as_ref()
            .context("GC copy reservation was consumed")?,
        copy.destination,
        copy.allocation_len,
    )?;
    // Completion consumes the unique reservation. A failed durable finish must
    // be recovered, never retried through an address-only destination handle.
    log.region
        .gc_finish_raw_copy(copy.reservation.take().unwrap())?;
    proof.unpublished = false;
    let reference = proof.reference;
    let view = log.region.view();
    let geometry = checked_object_extent(&view, reference, false)?;
    let (_, outer, _) = checked_object_prefix(&view, reference, geometry.absolute, false)?;
    let source = PersistentObjectRecordSource {
        mapped_source: view
            .mapped_region_source()
            .context("GC copy requires mapped storage")?,
        location: PersistentObjectRecordLocation {
            data_block: reference.block,
            data_offset: reference.offset,
            data_record_offset: u64::from(reference.block)
                .checked_mul(view.block_size() as u64)
                .and_then(|n| n.checked_add(u64::from(reference.offset)))
                .context("GC mapped source offset overflow")?,
            record_len: u64::from(outer.payload_len),
        },
    };
    Ok((proof, source))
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
            && chunk.blocks > 0,
        "GC candidate chunk generation changed"
    );
    let header = view.data_chunk_header(chunk.chunk)?;
    if header.stream_id == (0x4000_0000 | GC_COPY_STREAM)
        || log.region.gc_chunk_is_writable(chunk.chunk)?
    {
        return Ok(GcObjectChunkRead::RetainChunk { oversize: false });
    }
    let tail = (header.tail_block_delta as usize)
        .checked_mul(view.block_size())
        .and_then(|n| n.checked_add(header.tail_in_block as usize))
        .context("GC candidate tail overflow")?;
    let capacity = (chunk.blocks as usize)
        .checked_mul(view.block_size())
        .context("GC candidate capacity overflow")?;
    ensure!(
        header.chunk_blocks == chunk.blocks && tail <= capacity,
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
    ensure!(
        offset.checked_add(24).is_some_and(|end| end <= tail),
        "truncated GC candidate data header"
    );
    let at = (chunk.chunk as usize)
        .checked_mul(view.block_size())
        .and_then(|n| n.checked_add(offset))
        .context("GC candidate address overflow")?;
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
    ensure!(h.payload_len >= 32, "truncated GC candidate object header");
    let inner = crate::runtime::transaction::object_heap::TxObjectHeader::read_from_prefix(
        &view.read(at + 24, 32)?,
    )?;
    let len = gc_object_immutable_len(h, inner)?;
    let allocation_len = gc_object_allocation_len(h, inner)?;
    ensure!(
        offset
            .checked_add(allocation_len)
            .is_some_and(|end| end <= tail),
        "GC candidate bundle exceeds tail"
    );
    let reference = GcObjectRecordRef {
        incarnation_high: log.storage_incarnation.high,
        incarnation_low: log.storage_incarnation.low,
        region: chunk.region,
        chunk: chunk.chunk,
        block: chunk
            .chunk
            .checked_add(u32::try_from(offset / view.block_size())?)
            .context("GC candidate block overflow")?,
        generation: chunk.generation,
        offset: u32::try_from(offset % view.block_size())?,
        len: u32::try_from(len).context("GC candidate exceeds encoded u32 length")?,
        object,
        version: h.version,
        layout: h.type_info,
        checksum: 0,
    };
    reference.validate()?;
    Ok(GcObjectChunkRead::Record {
        extent: GcObjectExtent { reference },
        next_offset: (offset + allocation_len) as u64,
    })
}

pub(super) fn retire_mixed_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    cursor: &mut GcMixedRetirementCursor,
    work: usize,
    retain: &mut dyn FnMut(GcObjectExtent) -> Result<bool>,
) -> Result<GcMixedRetirementReport> {
    let mut report = GcMixedRetirementReport::default();
    while !cursor.done && report.work < work {
        report.work += 1;
        match chunk_record_in_region(log, cursor.chunk, cursor.offset)? {
            GcObjectChunkRead::Record {
                extent,
                next_offset,
            } => {
                if retain(extent)? {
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

#[cfg(all(test, target_os = "linux"))]
mod multi_region_tests;

#[cfg(all(test, feature = "transaction-address-offset", unix))]
mod chain_bundle_tests {
    use super::*;
    use crate::runtime::transaction::direct_address::PersistentDirectRef;
    use crate::runtime::transaction::direct_chain::DirectPublicationKey;
    use crate::runtime::transaction::object_heap::encode_object_record_for_test;
    use crate::runtime::transaction::persist::direct_chain_format::{
        self, AUX_IMMUTABLE_BYTES, VersionMetadata,
    };
    use crate::runtime::transaction::{ObjectId, ObjectPayload, ObjectValue};
    use crate::runtime::vm::block_region::BLOCK_SIZE;

    fn fixture(
        fields: usize,
    ) -> Result<(
        tempfile::TempDir,
        DurableRegionLog<FileBackedMemoryBlockRegion>,
        PersistentRecoveredRecordLocation,
    )> {
        let directory = tempfile::tempdir()?;
        let mut region =
            FileBackedMemoryBlockRegion::create_for_test(&directory.path().join("bundle"), 64)?;
        let body = encode_object_record_for_test(
            7,
            1,
            101,
            &ObjectPayload::Struct(vec![ObjectValue::I32(7); fields]),
        )?;
        let record_len = body.len() as u64;
        let outer = DataHeader {
            logical_id: pack_object_granule_id(PackedGranuleDomain::TStruct, 7)?,
            version: 1,
            kind: PackedGranuleDomain::TStruct as u16,
            role: 0,
            payload_len: body.len() as u32,
            type_info: 101,
        };
        let object = [outer.as_bytes().as_slice(), body.as_slice()].concat();
        let allocation = direct_chain_format::encode_version_record(
            object,
            VersionMetadata {
                predecessor: 0,
                timestamp: 9,
                publication: DirectPublicationKey {
                    stream: 7,
                    transaction: 1,
                },
            },
        )?;
        let stream = region.stream_cursor(0x4000_0007);
        let batch = region.prepare_direct_records(stream, &[allocation.len()])?;
        let location = batch.locations()[0];
        region.write_direct_records(batch, &[allocation])?;
        Ok((
            directory,
            DurableRegionLog::new(region, None)?,
            PersistentRecoveredRecordLocation {
                object_id: ObjectId { object_index: 7 },
                version: 1,
                data_block: location.data_block,
                data_offset: location.data_offset,
                record_len,
            },
        ))
    }

    fn validate(
        log: &DurableRegionLog<FileBackedMemoryBlockRegion>,
        reference: GcObjectRecordRef,
    ) -> Result<GcValidatedObject> {
        let mut validation = GcObjectValidation::from_reference(reference, false)?;
        while !validation.step(&log.region.view(), 56, 1)?.done {}
        validation.finish()
    }

    #[test]
    fn gc_bundle_reference_survives_mutable_cell_changes_during_ranged_validation() -> Result<()> {
        // Aux metadata straddles a physical block as well as 56-byte increments.
        let (_directory, log, location) = fixture(199)?;
        let reference = describe_in_region(&log, location)?;
        assert_eq!(
            reference.len as u64,
            24 + location.record_len + AUX_IMMUTABLE_BYTES as u64
        );
        let view = log.region.view();
        let absolute = reference.block as usize * BLOCK_SIZE + reference.offset as usize;
        let cell = super::direct_chain_format::forward_cell_offset(
            absolute + reference.len as usize - AUX_IMMUTABLE_BYTES,
        )?;
        let mapped = view.mapped_region_source().unwrap();
        let before = read_gc_object_ref_in_view(&view, log.storage_incarnation, reference, false)?;
        let mut validation = GcObjectValidation::from_reference(reference, false)?;
        assert!(!validation.step(&view, 56, 1)?.done);
        for next in [
            PersistentDirectRef::new(4096 + 28, 1)?.as_raw(),
            u64::MAX,
            0,
        ] {
            mapped.store_rebuildable_forward_cell(cell, next)?;
            assert_eq!(validate(&log, reference)?.reference(), reference);
            assert_eq!(describe_in_region(&log, location)?, reference);
            assert_eq!(
                read_gc_object_ref_in_view(&view, log.storage_incarnation, reference, false)?,
                before
            );
        }
        while !validation.step(&view, 56, 1)?.done {}
        assert_eq!(validation.finish()?.reference(), reference);
        assert_eq!(gc_record_checksum(&before), reference.checksum);
        Ok(())
    }

    #[test]
    fn gc_bundle_ranged_validation_checks_native_aux_crc_even_without_expected_gc_crc() -> Result<()>
    {
        let (_directory, mut log, location) = fixture(199)?;
        let reference = describe_in_region(&log, location)?;
        let absolute = reference.block as usize * BLOCK_SIZE + reference.offset as usize;
        let aux = absolute + 24 + location.record_len as usize;
        // Corrupt the immutable timestamp. From-extent validation has no
        // expected full-record CRC and must still check the native envelope.
        log.region.write(aux + 40, &10u64.to_le_bytes())?;
        let mut validation =
            GcObjectValidation::from_extent(describe_extent_in_region(&log, location)?)?;
        let error = loop {
            match validation.step(&log.region.view(), 56, 1) {
                Ok(progress) => assert!(!progress.done, "corrupt native aux was accepted"),
                Err(error) => break error,
            }
        };
        assert!(error.to_string().contains("metadata checksum mismatch"));
        assert!(validation.finish().is_err());
        Ok(())
    }

    #[test]
    fn gc_bundle_copy_allocates_a_fresh_cell_but_retains_immutable_reference_length() -> Result<()>
    {
        let (_directory, mut log, location) = fixture(2)?;
        let reference = describe_in_region(&log, location)?;
        let cell = super::direct_chain_format::forward_cell_offset(
            reference.block as usize * BLOCK_SIZE
                + reference.offset as usize
                + reference.len as usize
                - AUX_IMMUTABLE_BYTES,
        )?;
        log.region
            .view()
            .mapped_region_source()
            .unwrap()
            .store_rebuildable_forward_cell(cell, u64::MAX)?;
        // Exercise private byte-copy machinery only. This publishes no moving
        // authority and does not grant the public copier Store root admission.
        let source_proof = validate(&log, reference)?;
        let mut copy = begin_in_region(&mut log, source_proof)?;
        while !copy_in_region(&mut log, &mut copy, 56)? {}
        let mut validation = GcObjectValidation::from_reference(copy.destination, true)?;
        while !validation.step(&log.region.view(), 56, 1)?.done {}
        copy.destination_proof = Some(validation.finish()?);
        let (proof, source) = finish_in_region(&mut log, &mut copy)?;
        assert_eq!(proof.reference().len, reference.len);
        assert_eq!(proof.reference().checksum, reference.checksum);
        assert_eq!(source.location.record_len, location.record_len);
        let destination_cell = super::direct_chain_format::forward_cell_offset(
            proof.reference().block as usize * BLOCK_SIZE
                + proof.reference().offset as usize
                + proof.reference().len as usize
                - AUX_IMMUTABLE_BYTES,
        )?;
        assert_eq!(log.region.view().read(destination_cell, 8)?, [0; 8]);
        assert_eq!(
            validate(&log, proof.reference())?.reference(),
            proof.reference()
        );
        Ok(())
    }
}
