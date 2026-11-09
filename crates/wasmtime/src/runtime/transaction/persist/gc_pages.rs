//! Physical addressing and publication of immutable paged-GC metadata.

use super::*;
pub(crate) use crate::runtime::transaction::durable_gc::page_store::GcPageRef;
use crate::runtime::transaction::durable_gc::page_store::{
    GcPageStore, MAX_GC_PAGE_BYTES, MAX_GC_PAGE_PAYLOAD_BYTES,
};
use crate::runtime::vm::block_region::{
    GcBlockKind as BlockKind, GcDataRecordHeader as TxDataRecordHeader,
    GcDataRecordRole as TxDataRecordRole, MappedGcReadBackend, OrdinaryCopyOrigin,
    capture_copy_origins, discover_streams, is_application_log_stream,
};

/// PGC owns this stream exclusively; DGC1 keeps its original stream.
pub(crate) const PAGED_GC_STREAM: u32 = 0x1fff_fffd;
const PAGE_MAGIC: &[u8; 4] = b"GCP1";
const MANIFEST_MAGIC: &[u8; 4] = b"GCM1";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GcCommittedPosition {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
    pub(crate) stream: u32,
    pub(crate) log_block: u32,
    pub(crate) log_generation: u32,
    pub(crate) block_sequence: u32,
    pub(crate) entry: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GcManifestCandidate {
    pub(crate) reference: GcPageRef,
    pub(crate) position: GcCommittedPosition,
}

/// O(1) resumable physical scan. Callers hold quiescent maintenance admission.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct GcManifestScanCursor {
    pub(crate) region: u32,
    pub(crate) block: u32,
    pub(crate) entry: u32,
    pub(crate) done: bool,
}

#[derive(Debug, Default)]
pub(crate) struct GcManifestScan {
    pub(crate) candidates: Vec<GcManifestCandidate>,
    pub(crate) work: usize,
    pub(crate) done: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct GcPageReader {
    regions: Vec<MappedGcReadBackend>,
}

impl GcPageReader {
    pub(crate) fn from_mapped_regions(regions: Vec<MappedGcReadBackend>) -> Result<Self> {
        ensure!(!regions.is_empty(), "GC reader requires a mapped cohort");
        u32::try_from(regions.len()).context("GC reader region count overflow")?;
        Ok(Self { regions })
    }
    /// Allocation observation only, including provisional page attempts. A
    /// selected control floor preserves removed history; remaining PGC LPs
    /// preserve maxima even without a manifest or readable data body. This is
    /// a synchronous complete physical metadata scan, not a bounded slice.
    pub(crate) fn max_observed_pgc_epoch(&self) -> Result<u64> {
        let mut maximum = 0;
        for region in 0..self.region_count()? {
            maximum = maximum.max(self.with_region_view(region, |view| {
                let inventory =
                    crate::runtime::vm::block_region::ControlPhysicalInventory::scan(view, region)?;
                let mut maximum = 0;
                if let Some(stream) = inventory.streams.get(&PAGED_GC_STREAM) {
                    for block in &stream.logs {
                        let header = view.log_block_header(block.block)?;
                        for ordinal in 0..header.entry_count {
                            let entry = view.log_block_entry(block.block, ordinal)?;
                            ensure!(
                                entry.validate_crc32()
                                    && entry.role()? == TxLogEntryRole::Gc
                                    && entry.version == entry.tx_meta >> 1,
                                "PGC epoch observation encountered invalid LP metadata"
                            );
                            maximum = maximum.max(entry.logical_id);
                        }
                    }
                }
                Ok(maximum)
            })?);
        }
        Ok(maximum)
    }

    #[cfg(test)]
    pub(crate) fn from_region_views_for_test(views: &[BlockRegionBackendView<'_>]) -> Result<Self> {
        Ok(Self {
            regions: views
                .iter()
                .map(MappedGcReadBackend::from_view)
                .collect::<Result<Vec<_>>>()?,
        })
    }

    /// Capture one quiescent GC cycle's provenance without reading historical
    /// object bodies. Discovery runs once per mapped region; only committed
    /// certificate payloads and ordinary publication metadata enter the join.
    pub(crate) fn capture_copy_context(&self) -> Result<GcCopyContext> {
        // Select committed control authority before reading any covered
        // ordinary origins. A bad newest head is fatal, never genesis replay.
        if let Some(selected) =
            crate::runtime::vm::block_region::ValidatedControlBundle::read_selected(self, 0)?
        {
            let metadata =
                crate::runtime::vm::block_region::SelectedCopyMetadata::read(self, &selected)?;
            return GcCopyContext::from_selected_scans(&selected, metadata);
        }
        let count = self.region_count()?;
        let mut ordinary = Vec::with_capacity(count as usize);
        let mut certificates = Vec::new();
        for region in 0..count {
            let (origins, copies) = self.with_region_view(region, |view| {
                let mut streams = discover_streams(view)?;
                let copies = crate::runtime::vm::block_region::capture_copy_certificates(
                    view, region, &streams,
                )?;
                streams.retain(|stream| is_application_log_stream(stream.stream_id));
                Ok((capture_copy_origins(view, region, &streams)?, copies))
            })?;
            ordinary.push(origins);
            certificates.extend(copies);
        }
        GcCopyContext::from_scans(ordinary, certificates)
    }

    pub(crate) fn region_count(&self) -> Result<u32> {
        u32::try_from(self.regions.len()).context("GC reader region count exceeds u32")
    }

    /// Capture ordinary publication provenance once under quiescent admission.
    /// The caller must keep every mapped region stable throughout this scan.
    /// Vector indices are global region indices, including empty regions; equal
    /// object/version keys in different regions remain separate for the join.
    /// Only log metadata is read, never original object bodies. Any error drops
    /// the partial result. This is derived RAM state, not reclamation authority.
    pub(crate) fn capture_ordinary_copy_origins(
        &self,
    ) -> Result<Vec<BTreeMap<(u64, u32), OrdinaryCopyOrigin>>> {
        let count = self.region_count()?;
        let mut origins = Vec::with_capacity(self.regions.len());
        for region in 0..count {
            origins.push(self.with_region_view(region, |view| {
                let mut streams = discover_streams(view)?;
                streams.retain(|stream| is_application_log_stream(stream.stream_id));
                capture_copy_origins(view, region, &streams)
            })?);
        }
        Ok(origins)
    }

    pub(crate) fn with_region_view<T>(
        &self,
        region: u32,
        f: impl FnOnce(&BlockRegionBackendView<'_>) -> Result<T>,
    ) -> Result<T> {
        let backend = self
            .regions
            .get(region as usize)
            .context("GC reader region missing")?;
        f(&BlockRegionBackendView::new(backend))
    }
    pub(crate) fn from_region_view(view: &BlockRegionBackendView<'_>) -> Result<Self> {
        Ok(Self {
            regions: vec![MappedGcReadBackend::from_view(view)?],
        })
    }
    pub(crate) fn read_page(&self, reference: GcPageRef) -> Result<Vec<u8>> {
        let backend = self
            .regions
            .get(reference.region as usize)
            .context("GC page reader region is missing")?;
        let view = BlockRegionBackendView::new(backend);
        let bytes = read_gc_record_in_view(&view, view.storage_incarnation()?, reference)?;
        let record = decode_addressed_record(reference, &bytes)?;
        let magic = if reference.kind == 0 {
            PAGE_MAGIC
        } else {
            MANIFEST_MAGIC
        };
        ensure!(
            record.payload.starts_with(magic),
            "GC reader page envelope mismatch"
        );
        Ok(record.payload[4..].to_vec())
    }
}

impl GcPageStore for GcPageReader {
    fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>> {
        GcPageReader::read_page(self, reference)
    }
    fn append_page(&mut self, _: &[u8]) -> Result<GcPageRef> {
        bail!("read-only GC page reader")
    }
    fn publish(&mut self, _: &[u8]) -> Result<GcPageRef> {
        bail!("read-only GC page reader")
    }
}

/// A short-lived adapter. Recreate after replay on any uncertain write error.
pub(crate) struct TxGcPageStore<'a> {
    log: &'a mut TxDurableLog,
    stream: u32,
    epoch: u64,
    sequence: u64,
    txid: u32,
    poisoned: bool,
    last_commit: Option<GcCommittedPosition>,
}

impl<'a> TxGcPageStore<'a> {
    pub(crate) fn new(
        log: &'a mut TxDurableLog,
        stream: u32,
        epoch: u64,
        next_sequence: u64,
        next_txid: u32,
    ) -> Result<Self> {
        ensure!(
            stream == PAGED_GC_STREAM,
            "paged GC requires its dedicated main-log stream"
        );
        ensure!(
            next_txid <= u32::MAX >> 1,
            "GC maintenance transaction id exhausted"
        );
        Ok(Self {
            log,
            stream,
            epoch,
            sequence: next_sequence,
            txid: next_txid,
            poisoned: false,
            last_commit: None,
        })
    }

    pub(crate) fn next_sequence(&self) -> u64 {
        self.sequence
    }
    pub(crate) fn next_txid(&self) -> u32 {
        self.txid
    }
    pub(crate) fn last_commit_position(&self) -> Option<GcCommittedPosition> {
        self.last_commit
    }
    pub(crate) fn reader(&self) -> Result<GcPageReader> {
        self.log.gc_page_reader()
    }

    fn append(&mut self, payload: &[u8], publish: bool) -> Result<GcPageRef> {
        ensure!(
            !self.poisoned,
            "GC page store requires replay after a failed write"
        );
        ensure!(
            payload.len() <= MAX_GC_PAGE_PAYLOAD_BYTES,
            "GC page payload exceeds 64 KiB framing limit"
        );
        let next_sequence = self
            .sequence
            .checked_add(1)
            .context("GC page sequence exhausted")?;
        let next_txid = self
            .txid
            .checked_add(1)
            .filter(|id| *id <= u32::MAX >> 1)
            .context("GC maintenance transaction id exhausted")?;
        let mut envelope = Vec::with_capacity(payload.len() + 4);
        envelope.extend_from_slice(if publish { MANIFEST_MAGIC } else { PAGE_MAGIC });
        envelope.extend_from_slice(payload);
        // Poison before entering storage: even a returned error may have committed.
        self.poisoned = true;
        let reference = self.log.append_gc_record_ref_impl(
            self.stream,
            self.txid,
            self.epoch,
            self.sequence,
            &envelope,
            u32::from(publish),
            publish,
        )?;
        if publish {
            self.last_commit = Some(self.log.storage.gc_last_commit_position(self.stream)?);
        }
        self.sequence = next_sequence;
        self.txid = next_txid;
        self.poisoned = false;
        Ok(reference)
    }
}

impl GcPageStore for TxGcPageStore<'_> {
    fn read_page(&mut self, reference: GcPageRef) -> Result<Vec<u8>> {
        self.log.read_gc_page_ref(reference)
    }
    fn append_page(&mut self, payload: &[u8]) -> Result<GcPageRef> {
        self.append(payload, false)
    }
    fn publish(&mut self, payload: &[u8]) -> Result<GcPageRef> {
        self.append(payload, true)
    }
}

impl TxDurableLog {
    pub(crate) fn gc_page_reader(&self) -> Result<GcPageReader> {
        Ok(GcPageReader {
            regions: self.storage.gc_reader_regions()?,
        })
    }
    pub(crate) fn gc_page_store(
        &mut self,
        stream: u32,
        epoch: u64,
        sequence: u64,
        txid: u32,
    ) -> Result<TxGcPageStore<'_>> {
        TxGcPageStore::new(self, stream, epoch, sequence, txid)
    }

    /// Addressed legacy append; the DGC1 wrapper remains unchanged.
    pub(crate) fn append_gc_record_ref(
        &mut self,
        stream: u32,
        txid: u32,
        epoch: u64,
        sequence: u64,
        payload: &[u8],
    ) -> Result<GcPageRef> {
        self.append_gc_record_ref_impl(stream, txid, epoch, sequence, payload, 0, true)
    }

    fn append_gc_record_ref_impl(
        &mut self,
        stream: u32,
        txid: u32,
        epoch: u64,
        sequence: u64,
        payload: &[u8],
        kind: u32,
        publish: bool,
    ) -> Result<GcPageRef> {
        DurableDataStream::ObjectPublication.file_backed_stream_id(stream)?;
        let bytes = RecoveredGcRecord {
            stream_id: stream,
            txid,
            epoch,
            sequence,
            payload: payload.to_vec(),
        }
        .encode()?;
        ensure!(
            bytes.len() <= MAX_GC_PAGE_BYTES,
            "addressed GC record exceeds 64 KiB"
        );
        let pointer = self.storage.append_data_record(
            stream,
            DurableDataStream::ObjectPublication,
            &bytes,
        )?;
        let incarnation = self
            .storage
            .gc_storage_incarnation(pointer.durable_region_index)?;
        let reference = GcPageRef {
            incarnation_high: incarnation.high,
            incarnation_low: incarnation.low,
            region: pointer.durable_region_index,
            chunk: pointer.chunk_start_block,
            block: pointer.data_block,
            generation: pointer.data_block_generation,
            offset: pointer.data_offset,
            len: u32::try_from(bytes.len())?,
            stream,
            txid,
            epoch,
            sequence,
            checksum: u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap()),
            kind,
        };
        if publish {
            // Includes all pages staged before this manifest, across all regions.
            self.storage.flush_gc_dependencies()?;
            let entry = gc_entry(reference)?;
            self.storage.append_log_entry(stream, entry)?;
            self.storage.flush_log()?;
            self.storage.fence()?;
        }
        Ok(reference)
    }

    pub(crate) fn read_gc_record_ref(&self, reference: GcPageRef) -> Result<RecoveredGcRecord> {
        reference.validate()?;
        let bytes = self.storage.read_gc_record_bytes(reference)?;
        decode_addressed_record(reference, &bytes)
    }

    pub(crate) fn read_gc_page_ref(&self, reference: GcPageRef) -> Result<Vec<u8>> {
        let record = self.read_gc_record_ref(reference)?;
        let magic = if reference.kind == 0 {
            PAGE_MAGIC
        } else {
            MANIFEST_MAGIC
        };
        ensure!(
            record.payload.starts_with(magic),
            "GC page envelope kind mismatch"
        );
        Ok(record.payload[4..].to_vec())
    }

    pub(crate) fn scan_gc_manifests_step(
        &self,
        cursor: &mut GcManifestScanCursor,
        work: usize,
    ) -> Result<GcManifestScan> {
        self.storage.scan_gc_manifests_step(cursor, work)
    }
}

fn gc_entry(reference: GcPageRef) -> Result<TxLogEntry> {
    let mut entry = TxLogEntry::new(
        reference.epoch,
        reference.txid,
        (reference.txid << 1) | 1,
        reference.block,
        reference.offset,
    );
    entry.set_role(TxLogEntryRole::Gc);
    entry.set_data_block_generation(reference.generation)?;
    entry.seal_crc32();
    Ok(entry)
}

pub(super) fn decode_addressed_record(
    reference: GcPageRef,
    bytes: &[u8],
) -> Result<RecoveredGcRecord> {
    ensure!(
        bytes.len() == reference.len as usize && bytes.len() >= 40,
        "addressed GC record length mismatch"
    );
    ensure!(
        u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap()) == reference.checksum,
        "addressed GC record checksum identity mismatch"
    );
    let record = RecoveredGcRecord::decode_record(bytes, reference.stream, gc_entry(reference)?)?;
    ensure!(
        record.epoch == reference.epoch
            && record.sequence == reference.sequence
            && record.txid == reference.txid,
        "addressed GC record identity mismatch"
    );
    Ok(record)
}

pub(super) fn in_memory_manifest_ref(
    incarnation: StorageIncarnation,
    entry: TxLogEntry,
    bytes: &[u8],
) -> Result<GcPageRef> {
    ensure!(
        (44..=MAX_GC_PAGE_BYTES).contains(&bytes.len()) && &bytes[36..40] == MANIFEST_MAGIC,
        "invalid in-memory GC manifest framing"
    );
    let reference = GcPageRef {
        incarnation_high: incarnation.high,
        incarnation_low: incarnation.low,
        region: 0,
        chunk: entry.data_block,
        block: entry.data_block,
        generation: 0,
        offset: 0,
        len: bytes.len() as u32,
        stream: PAGED_GC_STREAM,
        txid: entry.version,
        epoch: entry.logical_id,
        sequence: u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
        checksum: u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap()),
        kind: 1,
    };
    // In-memory discovery also avoids copying old manifest payloads.
    ensure!(
        entry.data_offset == 0 && entry.data_block_generation() == 0,
        "invalid GC manifest location"
    );
    Ok(reference)
}

/// Validate the physical extent using current durable metadata, with O(1) RAM.
pub(crate) fn read_gc_record_in_view(
    view: &BlockRegionBackendView<'_>,
    incarnation: StorageIncarnation,
    reference: GcPageRef,
) -> Result<Vec<u8>> {
    reference.validate()?;
    ensure!(
        incarnation.high == reference.incarnation_high
            && incarnation.low == reference.incarnation_low,
        "GC page storage incarnation mismatch"
    );
    let start = view.block_meta(reference.chunk)?;
    ensure!(
        start.is_active_or_sealed()?
            && start.kind()? == BlockKind::ObjectData
            && start.chunk_start == reference.chunk
            && start.generation == reference.generation,
        "GC page chunk generation or kind mismatch"
    );
    let header = view.data_chunk_header(reference.chunk)?;
    ensure!(
        header.chunk_blocks == start.chunk_blocks,
        "GC page chunk extent mismatch"
    );
    let block_size = view.block_size();
    ensure!(
        (reference.offset as usize) < block_size && reference.block >= reference.chunk,
        "GC page offset outside chunk"
    );
    let relative =
        (reference.block - reference.chunk) as usize * block_size + reference.offset as usize;
    let end = relative
        .checked_add(reference.len as usize)
        .context("GC page extent overflow")?;
    let tail = header.tail_block_delta as usize * block_size + header.tail_in_block as usize;
    ensure!(
        relative >= core::mem::size_of_val(&header)
            && end <= tail
            && tail <= start.chunk_blocks as usize * block_size,
        "GC page extends beyond published data tail"
    );
    let end_block = reference
        .block
        .checked_add(((reference.offset as usize + reference.len as usize - 1) / block_size) as u32)
        .context("GC page block range overflow")?;
    for block in reference.block..=end_block {
        let meta = view.block_meta(block)?;
        ensure!(
            meta.is_active_or_sealed()?
                && meta.kind()? == BlockKind::ObjectData
                && meta.chunk_start == reference.chunk
                && meta.generation == reference.generation,
            "GC page data generation mismatch"
        );
    }
    let bytes = view.read(
        reference.block as usize * block_size + reference.offset as usize,
        reference.len as usize,
    )?;
    #[cfg(test)]
    crate::runtime::transaction::recovery_measurement::record_gc_read(reference);
    Ok(bytes)
}

/// Discover only committed manifest addresses. Reads fixed headers and checksum
/// trailers; it never loads page payloads or retains a heap-wide record map.
pub(crate) fn scan_gc_manifests_in_view(
    view: &BlockRegionBackendView<'_>,
    incarnation: StorageIncarnation,
    region: u32,
    cursor: &mut GcManifestScanCursor,
    work: usize,
) -> Result<GcManifestScan> {
    scan_gc_manifests_for_stream_in_view(view, incarnation, region, PAGED_GC_STREAM, cursor, work)
}

pub(crate) fn scan_gc_manifests_for_stream_in_view(
    view: &BlockRegionBackendView<'_>,
    incarnation: StorageIncarnation,
    region: u32,
    stream: u32,
    cursor: &mut GcManifestScanCursor,
    work: usize,
) -> Result<GcManifestScan> {
    ensure!(
        stream == PAGED_GC_STREAM,
        "invalid manifest discovery stream"
    );
    let mut result = GcManifestScan::default();
    while !cursor.done && result.work < work {
        if cursor.block as usize >= view.num_blocks() {
            cursor.done = true;
            break;
        }
        result.work += 1;
        let meta = view.block_meta(cursor.block)?;
        if !meta.is_active_or_sealed()? || meta.kind()? != BlockKind::Log {
            cursor.block += 1;
            cursor.entry = 0;
            continue;
        }
        let header = view.log_block_header(cursor.block)?;
        if header.stream_id != stream || cursor.entry >= header.entry_count {
            cursor.block += 1;
            cursor.entry = 0;
            continue;
        }
        let index = cursor.entry;
        let entry = view.log_block_entry(cursor.block, index)?;
        ensure!(entry.validate_crc32(), "corrupt paged GC log entry");
        cursor.entry += 1;
        ensure!(
            entry.role()? == TxLogEntryRole::Gc && entry.tx_meta & 1 != 0,
            "paged GC stream contains a mixed or provisional log entry"
        );
        let data_meta = view.block_meta(entry.data_block)?;
        // Only an independently validated newer manifest can authorize skipping
        // retired pointers. Discovery itself cannot assume such an anchor.
        ensure!(
            data_meta.is_active_or_sealed()?
                && data_meta.generation == entry.data_block_generation(),
            "committed paged GC manifest points at missing or reused data"
        );
        ensure!(
            data_meta.kind()? == BlockKind::ObjectData,
            "paged GC log points at non-object data"
        );
        let at = entry.data_block as usize * view.block_size() + entry.data_offset as usize;
        let prefix = view.read(at, 40)?;
        let data_header = TxDataRecordHeader::from_bytes(&prefix[..24])?;
        ensure!(
            data_header.role()? == TxDataRecordRole::Gc
                && data_header.logical_id == entry.logical_id
                && data_header.version == entry.version
                && entry.version == entry.tx_meta >> 1,
            "paged GC manifest header identity mismatch"
        );
        let len = (data_header.payload_len as usize)
            .checked_add(24)
            .context("GC manifest length overflow")?;
        ensure!(
            (44..=MAX_GC_PAGE_BYTES).contains(&len),
            "GC manifest exceeds bounded framing"
        );
        ensure!(
            &prefix[36..40] == MANIFEST_MAGIC,
            "paged GC stream contains a non-manifest record"
        );
        let checksum = view.read(at + len - 4, 4)?;
        let reference = GcPageRef {
            incarnation_high: incarnation.high,
            incarnation_low: incarnation.low,
            region,
            chunk: data_meta.chunk_start,
            block: entry.data_block,
            generation: entry.data_block_generation(),
            offset: entry.data_offset,
            len: len as u32,
            stream: header.stream_id,
            txid: entry.version,
            epoch: entry.logical_id,
            sequence: u64::from_le_bytes(prefix[24..32].try_into().unwrap()),
            checksum: u32::from_le_bytes(checksum.try_into().unwrap()),
            kind: 1,
        };
        result.candidates.push(GcManifestCandidate {
            reference,
            position: GcCommittedPosition {
                incarnation_high: incarnation.high,
                incarnation_low: incarnation.low,
                region,
                stream: header.stream_id,
                log_block: cursor.block,
                log_generation: meta.generation,
                block_sequence: header.block_seq,
                entry: index,
            },
        });
    }
    result.done = cursor.done;
    #[cfg(test)]
    crate::runtime::transaction::recovery_measurement::manifest_step(
        result.work,
        result.candidates.len(),
    );
    Ok(result)
}

#[cfg(test)]
mod origin_tests;
#[cfg(test)]
mod tests;
