//! Authoritative directory checkpoint storage. Admission spans every session step.
//! Immutable pages alone never authorize retirement. Source reads are deferred
//! until recovery has resolved the protected relocation tail.
use super::*;
use crate::runtime::transaction::durable_gc::{context, page_store::GcPageStore};
pub(crate) use crate::runtime::vm::block_region::ClosedLogPosition;
use crate::runtime::vm::block_region::{
    GcBlockKind as BlockKind, GcDataRecordHeader as DataHeader, GcDataRecordRole as DataRole,
};

pub(crate) const GC_DIRECTORY_STREAM: u32 = 0x1fff_fffa;

/// Typed union of current directory and cut-tree dependencies. The context
/// reader conservatively retains unknown formats; a supported but obsolete
/// radix page is known to be outside a positional cut tree and must not become
/// retained merely by falling through that unknown-format rule.
pub(crate) fn directory_checkpoint_contains_page(
    store: &mut impl GcPageStore,
    directory: crate::runtime::transaction::durable_gc::directory::DirectoryRoot,
    cuts: DirectoryCutRoot,
    candidate: GcPageRef,
) -> Result<bool> {
    cuts.validate(store)?;
    if directory.contains_page_ref(store, candidate)? {
        return Ok(true);
    }
    if crate::runtime::transaction::durable_gc::directory::is_stable_key_page_ref(store, candidate)?
    {
        return Ok(false);
    }
    cuts.contains_page_ref(store, candidate)
}

/// Runtime application leases occupy 0x20000000..=0x3fffffff, ABOVE the
/// maintenance IDs. Exclude exact reserved identities, never a numeric suffix.
pub(crate) fn is_directory_application_stream(stream: u32) -> bool {
    stream <= 0x3fff_ffff
        && !matches!(
            stream,
            GC_DIRECTORY_STREAM
                | GC_COPY_STREAM
                | GC_RELOCATION_STREAM
                | PAGED_GC_STREAM
                | 0x1fff_fffe
        )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectorySourceRef {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) region: u32,
    pub(crate) chunk: u32,
    pub(crate) block: u32,
    pub(crate) generation: u32,
    pub(crate) offset: u32,
    /// Object record bytes, EXCLUDING the outer 24-byte publication header.
    pub(crate) record_len: u64,
    pub(crate) object: u64,
    pub(crate) version: u32,
    pub(crate) layout: u32,
    pub(crate) kind: u16,
}
impl DirectorySourceRef {
    pub(crate) const ENCODED_LEN: usize = 80;
    pub(crate) fn validate(self) -> Result<()> {
        ensure!(
            self.incarnation_high != 0 || self.incarnation_low != 0,
            "directory source has no storage identity"
        );
        ensure!(
            self.record_len >= 32
                && self.record_len <= u32::MAX as u64
                && self.layout != 0
                && self.block >= self.chunk,
            "invalid directory source extent or layout"
        );
        ensure!(
            self.object < (1u64 << 60) && matches!(self.kind, 6 | 7),
            "invalid directory object identity"
        );
        Ok(())
    }
    pub(crate) fn encode(self) -> [u8; 80] {
        let mut out = [0; 80];
        out[0..8].copy_from_slice(&self.incarnation_high.to_le_bytes());
        out[8..16].copy_from_slice(&self.incarnation_low.to_le_bytes());
        for (i, v) in [
            self.region,
            self.chunk,
            self.block,
            self.generation,
            self.offset,
        ]
        .into_iter()
        .enumerate()
        {
            out[16 + i * 4..20 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        out[40..48].copy_from_slice(&self.record_len.to_le_bytes());
        out[48..56].copy_from_slice(&self.object.to_le_bytes());
        out[56..60].copy_from_slice(&self.version.to_le_bytes());
        out[60..64].copy_from_slice(&self.layout.to_le_bytes());
        out[64..66].copy_from_slice(&self.kind.to_le_bytes());
        out
    }
    pub(crate) fn decode(b: &[u8]) -> Result<Self> {
        ensure!(
            b.len() == 80 && b[36..40] == [0; 4] && b[66..80] == [0; 14],
            "invalid directory source framing"
        );
        let r = Self {
            incarnation_high: u64_at(b, 0),
            incarnation_low: u64_at(b, 8),
            region: u32_at(b, 16),
            chunk: u32_at(b, 20),
            block: u32_at(b, 24),
            generation: u32_at(b, 28),
            offset: u32_at(b, 32),
            record_len: u64_at(b, 40),
            object: u64_at(b, 48),
            version: u32_at(b, 56),
            layout: u32_at(b, 60),
            kind: u16::from_le_bytes(b[64..66].try_into().unwrap()),
        };
        r.validate()?;
        Ok(r)
    }
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

#[derive(Debug, Default)]
pub(crate) struct DirectorySourceValidationCursor {
    reference: Option<DirectorySourceRef>,
    next: u32,
    last: u32,
    done: bool,
}

impl GcPageReader {
    pub(crate) fn describe_directory_source(
        &self,
        l: PersistentRecoveredRecordLocation,
    ) -> Result<DirectorySourceRef> {
        self.with_region_view(0, |view| {
            let inc = view.storage_incarnation()?;
            let meta = view.block_meta(l.data_block)?;
            let at = (l.data_block as usize)
                .checked_mul(view.block_size())
                .and_then(|n| n.checked_add(l.data_offset as usize))
                .context("directory source offset overflow")?;
            let h = DataHeader::from_bytes(view.read(at, 24)?)?;
            let (kind, object) = crate::runtime::vm::unpack_object_granule_id(h.logical_id)?;
            ensure!(
                object == l.object_id.object_index
                    && h.version == l.version
                    && h.payload_len as u64 == l.record_len,
                "directory source location mismatch"
            );
            let r = DirectorySourceRef {
                incarnation_high: inc.high,
                incarnation_low: inc.low,
                region: 0,
                chunk: meta.chunk_start,
                block: l.data_block,
                generation: meta.generation,
                offset: l.data_offset,
                record_len: l.record_len,
                object,
                version: h.version,
                layout: h.type_info,
                kind: match kind {
                    PackedGranuleDomain::TStruct => 6,
                    PackedGranuleDomain::TArray => 7,
                    _ => bail!("invalid object domain"),
                },
            };
            source_bounds(view, r)?;
            Ok(r)
        })
    }
    pub(crate) fn validate_directory_source_step(
        &self,
        r: DirectorySourceRef,
        c: &mut DirectorySourceValidationCursor,
        work: usize,
    ) -> Result<bool> {
        ensure!(work > 0, "directory source validation needs work");
        self.with_region_view(r.region, |view| {
            let last = source_bounds(view, r)?;
            if let Some(old) = c.reference {
                ensure!(old == r, "directory source validation identity changed");
            } else {
                c.reference = Some(r);
                c.next = r.block;
                c.last = last;
            }
            for _ in 0..work {
                if c.done {
                    break;
                }
                let m = view.block_meta(c.next)?;
                ensure!(
                    m.is_active_or_sealed()?
                        && m.kind()? == BlockKind::ObjectData
                        && m.chunk_start == r.chunk
                        && m.generation == r.generation
                        && m.chunk_blocks == view.block_meta(r.chunk)?.chunk_blocks
                        && m.owner_thread == view.block_meta(r.chunk)?.owner_thread,
                    "directory source span reused or missing"
                );
                if c.next == c.last {
                    c.done = true;
                } else {
                    c.next = c.next.checked_add(1).context("directory span overflow")?;
                }
            }
            Ok(c.done)
        })
    }
    pub(crate) fn resolve_directory_source(
        &self,
        r: DirectorySourceRef,
        c: &DirectorySourceValidationCursor,
    ) -> Result<super::super::PersistentObjectRecordSource> {
        ensure!(
            c.done && c.reference == Some(r),
            "directory source requires completed span validation"
        );
        self.with_region_view(r.region, |view| {
            source_bounds(view, r)?;
            Ok(super::super::PersistentObjectRecordSource {
                mapped_source: view
                    .mapped_region_source()
                    .context("directory source requires mapped region")?,
                location: super::super::PersistentObjectRecordLocation {
                    data_block: r.block,
                    data_offset: r.offset,
                    data_record_offset: (r.block as u64) * (view.block_size() as u64)
                        + r.offset as u64,
                    record_len: r.record_len,
                },
            })
        })
    }
    /// The caller already validated every final source span and retains its
    /// committed directory/pins. Never use this for unresolved raw base entries.
    pub(crate) fn resolve_authoritative_directory_source(
        &self,
        r: DirectorySourceRef,
    ) -> Result<super::super::PersistentObjectRecordSource> {
        self.with_region_view(r.region, |view| {
            source_bounds(view, r)?;
            Ok(super::super::PersistentObjectRecordSource {
                mapped_source: view
                    .mapped_region_source()
                    .context("directory mapped source missing")?,
                location: super::super::PersistentObjectRecordLocation {
                    data_block: r.block,
                    data_offset: r.offset,
                    data_record_offset: r.block as u64 * view.block_size() as u64 + r.offset as u64,
                    record_len: r.record_len,
                },
            })
        })
    }
    pub(crate) fn scan_directory_manifests_step(
        &self,
        c: &mut GcManifestScanCursor,
        work: usize,
    ) -> Result<GcManifestScan> {
        ensure!(
            c.region == 0,
            "directory checkpoint supports region zero only"
        );
        self.with_region_view(0, |view| {
            gc_pages::scan_gc_manifests_for_stream_in_view(
                view,
                view.storage_incarnation()?,
                0,
                GC_DIRECTORY_STREAM,
                c,
                work,
            )
        })
    }
}
pub(super) fn source_bounds(
    view: &BlockRegionBackendView<'_>,
    r: DirectorySourceRef,
) -> Result<u32> {
    r.validate()?;
    ensure!(r.region == 0, "directory source region unsupported");
    let inc = view.storage_incarnation()?;
    ensure!(
        (inc.high, inc.low) == (r.incarnation_high, r.incarnation_low),
        "directory source storage identity mismatch"
    );
    let m = view.block_meta(r.chunk)?;
    ensure!(
        m.is_active_or_sealed()?
            && m.kind()? == BlockKind::ObjectData
            && m.chunk_start == r.chunk
            && m.generation == r.generation
            && (r.offset as usize) < view.block_size(),
        "directory source chunk mismatch"
    );
    let h = view.data_chunk_header(r.chunk)?;
    ensure!(
        h.magic == 0x5444_4154
            && h.chunk_blocks == m.chunk_blocks
            && m.chunk_blocks > 0
            && h.tail_block_delta <= m.chunk_blocks
            && (h.tail_in_block as usize) < view.block_size()
            && h.tail_block_delta as u64 * view.block_size() as u64 + h.tail_in_block as u64
                <= m.chunk_blocks as u64 * view.block_size() as u64
            && h.stream_id == m.owner_thread,
        "directory chunk header mismatch"
    );
    let relative = (r.block - r.chunk) as u64 * view.block_size() as u64 + r.offset as u64;
    let end = relative
        .checked_add(24)
        .and_then(|n| n.checked_add(r.record_len))
        .context("directory source extent overflow")?;
    let tail = h.tail_block_delta as u64 * view.block_size() as u64 + h.tail_in_block as u64;
    ensure!(
        relative >= core::mem::size_of_val(&h) as u64
            && end <= tail
            && end <= m.chunk_blocks as u64 * view.block_size() as u64,
        "directory source exceeds chunk or durable tail"
    );
    let at = (r.block as usize)
        .checked_mul(view.block_size())
        .and_then(|n| n.checked_add(r.offset as usize))
        .context("directory source address overflow")?;
    let bytes = view.read(at, 56)?;
    let data = DataHeader::from_bytes(&bytes[..24])?;
    let object =
        crate::runtime::transaction::object_heap::TxObjectHeader::read_from_prefix(&bytes[24..])?;
    ensure!(
        data.role()? == DataRole::TObjectPub
            && data.logical_id == (((r.kind as u64) << 60) | r.object)
            && data.kind == r.kind
            && data.version == r.version
            && data.type_info == r.layout
            && data.payload_len as u64 == r.record_len
            && matches!((r.kind, object.kind), (6, 0) | (7, 1))
            && object.object_id == r.object
            && object.version == r.version
            && object.type_layout_id == r.layout
            && object.record_len == r.record_len,
        "directory source header identity mismatch"
    );
    r.chunk
        .checked_add(u32::try_from((end - 1) / view.block_size() as u64)?)
        .context("directory source last block overflow")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectoryCheckpointManifest {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) generation: u64,
    pub(crate) directory_root: GcPageRef,
    pub(crate) directory_count: u64,
    pub(crate) cuts_root: GcPageRef,
    pub(crate) cuts_count: u64,
    pub(crate) relocation_cut: Option<ClosedLogPosition>,
    pub(crate) allocation_frontier: u64,
    pub(crate) directory_frontier: u64,
}
impl DirectoryCheckpointManifest {
    pub(crate) const ENCODED_LEN: usize = 320;
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.generation > 0 && (self.incarnation_high != 0 || self.incarnation_low != 0),
            "directory manifest missing identity"
        );
        for r in [self.directory_root, self.cuts_root] {
            r.validate()?;
            ensure!(
                r.stream == GC_DIRECTORY_STREAM
                    && r.kind == 0
                    && r.region == 0
                    && (r.incarnation_high, r.incarnation_low)
                        == (self.incarnation_high, self.incarnation_low),
                "directory root identity mismatch"
            );
        }
        if let Some(c) = self.relocation_cut {
            ensure!(
                c.stream == GC_RELOCATION_STREAM
                    && c.region == 0
                    && (c.incarnation_high, c.incarnation_low)
                        == (self.incarnation_high, self.incarnation_low),
                "directory relocation cut mismatch"
            );
        }
        self.cuts_count
            .checked_mul(64)
            .context("directory cuts length overflow")?;
        Ok(())
    }
    pub(crate) fn encode(&self) -> Result<[u8; 320]> {
        self.validate()?;
        let mut b = [0; 320];
        b[..8].copy_from_slice(b"GCRS1\0\0\0");
        b[8..12].copy_from_slice(&1u32.to_le_bytes());
        for (i, n) in [
            self.incarnation_high,
            self.incarnation_low,
            self.generation,
            self.allocation_frontier,
            self.directory_frontier,
            self.directory_count,
            self.cuts_count,
        ]
        .into_iter()
        .enumerate()
        {
            b[16 + i * 8..24 + i * 8].copy_from_slice(&n.to_le_bytes());
        }
        b[72..152].copy_from_slice(&self.directory_root.encode());
        b[152..232].copy_from_slice(&self.cuts_root.encode());
        if let Some(c) = self.relocation_cut {
            b[232] = 1;
            b[240..304].copy_from_slice(&c.encode());
        }
        let crc = crc32fast::hash(&b[..316]);
        b[316..320].copy_from_slice(&crc.to_le_bytes());
        Ok(b)
    }
    pub(crate) fn decode(b: &[u8]) -> Result<Self> {
        ensure!(
            b.len() == 320
                && &b[..8] == b"GCRS1\0\0\0"
                && u32_at(b, 8) == 1
                && b[12..16] == [0; 4]
                && b[233..240] == [0; 7]
                && b[304..316] == [0; 12]
                && crc32fast::hash(&b[..316]) == u32_at(b, 316),
            "invalid directory manifest framing"
        );
        let relocation_cut = match b[232] {
            0 => {
                ensure!(b[240..304] == [0; 64], "invalid absent relocation cut");
                None
            }
            1 => Some(ClosedLogPosition::decode(&b[240..304])?),
            _ => bail!("invalid relocation cut tag"),
        };
        let m = Self {
            incarnation_high: u64_at(b, 16),
            incarnation_low: u64_at(b, 24),
            generation: u64_at(b, 32),
            allocation_frontier: u64_at(b, 40),
            directory_frontier: u64_at(b, 48),
            directory_count: u64_at(b, 56),
            cuts_count: u64_at(b, 64),
            directory_root: GcPageRef::decode(&b[72..152])?,
            cuts_root: GcPageRef::decode(&b[152..232])?,
            relocation_cut,
        };
        m.validate()?;
        Ok(m)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DirectoryCutRoot {
    pub(crate) root: GcPageRef,
    pub(crate) count: u64,
}
pub(crate) struct DirectoryCutBuilder {
    tree: context::ContextBuilder,
    count: u64,
    previous: Option<(u32, u32)>,
}
impl DirectoryCutBuilder {
    pub(crate) fn new() -> Self {
        Self {
            tree: context::ContextBuilder::new(context::ContextTag::DirectoryCuts),
            count: 0,
            previous: None,
        }
    }
    pub(crate) fn push(
        &mut self,
        store: &mut impl GcPageStore,
        cut: ClosedLogPosition,
    ) -> Result<()> {
        ensure!(
            cut.region == 0 && is_directory_application_stream(cut.stream),
            "cut tree contains unsupported/maintenance stream"
        );
        let key = (cut.region, cut.stream);
        ensure!(
            self.previous.is_none_or(|p| p < key),
            "directory cuts must be strictly sorted"
        );
        self.tree.write(store, &cut.encode())?;
        self.count = self.count.checked_add(1).context("cut count overflow")?;
        self.previous = Some(key);
        Ok(())
    }
    pub(crate) fn release_buffers(&mut self) -> Result<()> {
        self.tree.release_buffers()
    }
    pub(crate) fn bytes_written(&self) -> u64 {
        self.tree.bytes_written
    }
    pub(crate) fn finish(&mut self, store: &mut impl GcPageStore) -> Result<DirectoryCutRoot> {
        Ok(DirectoryCutRoot {
            root: self.tree.finish(store)?,
            count: self.count,
        })
    }
}
impl DirectoryCutRoot {
    pub(crate) fn entry_at(
        self,
        store: &mut impl GcPageStore,
        index: u64,
    ) -> Result<ClosedLogPosition> {
        ensure!(index < self.count, "directory cut index outside tree");
        let offset = index
            .checked_mul(64)
            .context("directory cut offset overflow")?;
        ensure!(
            context::tagged_blob_len(store, self.root, context::ContextTag::DirectoryCuts)?
                == self.count.checked_mul(64).context("cut length overflow")?,
            "directory cut tree count mismatch"
        );
        let (leaf, local) = context::read_tagged_blob_leaf(
            store,
            self.root,
            context::ContextTag::DirectoryCuts,
            offset,
        )?;
        ClosedLogPosition::decode(
            leaf.get(local..local + 64)
                .context("truncated directory cut")?,
        )
    }
    pub(crate) fn get(
        self,
        store: &mut impl GcPageStore,
        region: u32,
        stream: u32,
    ) -> Result<Option<ClosedLogPosition>> {
        self.validate(store)?;
        let mut lo = 0;
        let mut hi = self.count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let c = self.entry_at(store, mid)?;
            match (c.region, c.stream).cmp(&(region, stream)) {
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
                core::cmp::Ordering::Equal => return Ok(Some(c)),
            }
        }
        Ok(None)
    }
    pub(crate) fn contains_page_ref(
        self,
        store: &mut impl GcPageStore,
        r: GcPageRef,
    ) -> Result<bool> {
        self.validate(store)?;
        context::contains_tagged_page_ref(store, self.root, context::ContextTag::DirectoryCuts, r)
    }
}

/// Only the state layer holding exclusive maintenance admission may create/use
/// this session. Any failed storage operation poisons it until authoritative replay.
#[derive(Debug)]
pub(crate) struct DirectoryCheckpointSession {
    pub(crate) incarnation_high: u64,
    pub(crate) incarnation_low: u64,
    pub(crate) generation: u64,
    sequence: u64,
    txid: u32,
    poisoned: bool,
    prepared: Option<DirectoryCheckpointManifest>,
    captured: Option<Option<ClosedLogPosition>>,
    captured_app_cuts: Option<(u64, u32)>,
}
#[derive(Debug, Default)]
pub(crate) struct DirectoryCheckpointValidationCursor {
    manifest: Option<DirectoryCheckpointManifest>,
    index: u64,
    previous: Option<u32>,
    cut_hasher: crc32fast::Hasher,
    done: bool,
}
#[derive(Clone, Debug)]
pub(crate) struct CommittedDirectoryCheckpoint {
    anchor: GcManifestCandidate,
    manifest: DirectoryCheckpointManifest,
}
impl CommittedDirectoryCheckpoint {
    pub(crate) fn anchor(&self) -> GcManifestCandidate {
        self.anchor
    }
    pub(crate) fn manifest(&self) -> &DirectoryCheckpointManifest {
        &self.manifest
    }
}
pub(crate) struct DirectoryPageStore<'a> {
    log: &'a mut TxDurableLog,
    session: &'a mut DirectoryCheckpointSession,
}
impl GcPageStore for DirectoryPageStore<'_> {
    fn read_page(&mut self, r: GcPageRef) -> Result<Vec<u8>> {
        self.log.read_gc_page_ref(r)
    }
    fn append_page(&mut self, bytes: &[u8]) -> Result<GcPageRef> {
        ensure!(
            !self.session.poisoned && self.session.prepared.is_none(),
            "directory session sealed or poisoned"
        );
        self.session.poisoned = true;
        let mut store = self.log.gc_page_store(
            GC_DIRECTORY_STREAM,
            self.session.generation,
            self.session.sequence,
            self.session.txid,
        )?;
        let result = store.append_page(bytes)?;
        self.session.sequence = store.next_sequence();
        self.session.txid = store.next_txid();
        self.session.poisoned = false;
        Ok(result)
    }
    fn publish(&mut self, _: &[u8]) -> Result<GcPageRef> {
        bail!("directory publication requires validated typed manifest")
    }
}
impl TxDurableLog {
    pub(crate) fn begin_directory_checkpoint(
        &mut self,
        generation: u64,
    ) -> Result<DirectoryCheckpointSession> {
        ensure!(generation > 0, "directory generation must be nonzero");
        self.storage.ensure_gc_relocation_region(0)?;
        let inc = self.storage.gc_storage_incarnation(0)?;
        let txid = self.storage.gc_next_maintenance_txid(GC_DIRECTORY_STREAM)?;
        Ok(DirectoryCheckpointSession {
            incarnation_high: inc.high,
            incarnation_low: inc.low,
            generation,
            sequence: txid as u64,
            txid,
            poisoned: false,
            prepared: None,
            captured: None,
            captured_app_cuts: None,
        })
    }
    /// Requires a completed physical registry scan, including absent streams.
    pub(crate) fn certify_directory_capture(
        &self,
        session: &mut DirectoryCheckpointSession,
        capture: &crate::runtime::vm::block_region::DirectoryCutsCaptureCursor,
    ) -> Result<()> {
        ensure!(!session.poisoned, "directory capture session poisoned");
        let (inc, region) = capture.certified_identity()?;
        ensure!(
            region == 0
                && (inc.high, inc.low) == (session.incarnation_high, session.incarnation_low),
            "directory capture storage identity mismatch"
        );
        session.captured_app_cuts = Some(capture.certified_app_cuts()?);
        session.captured = Some(capture.relocation_cut()?);
        Ok(())
    }
    pub(crate) fn directory_page_store<'a>(
        &'a mut self,
        session: &'a mut DirectoryCheckpointSession,
    ) -> Result<DirectoryPageStore<'a>> {
        ensure!(!session.poisoned, "directory session requires replay");
        Ok(DirectoryPageStore { log: self, session })
    }
    pub(crate) fn scan_directory_manifests_step(
        &self,
        c: &mut GcManifestScanCursor,
        work: usize,
    ) -> Result<GcManifestScan> {
        self.gc_page_reader()?
            .scan_directory_manifests_step(c, work)
    }
    pub(crate) fn describe_directory_source(
        &self,
        l: PersistentRecoveredRecordLocation,
    ) -> Result<DirectorySourceRef> {
        self.gc_page_reader()?.describe_directory_source(l)
    }
    /// Directory entries/sources are validated during their incremental capture.
    /// This pass validates tree lengths and every exact cut, without old payloads.
    pub(crate) fn validate_directory_checkpoint_step(
        &self,
        session: &mut DirectoryCheckpointSession,
        m: DirectoryCheckpointManifest,
        c: &mut DirectoryCheckpointValidationCursor,
        work: usize,
    ) -> Result<bool> {
        ensure!(
            work > 0 && !session.poisoned,
            "invalid directory validation session"
        );
        let result = (|| {
            m.validate()?;
            ensure!(
                session.captured == Some(m.relocation_cut),
                "directory manifest lacks complete resolved cut capture"
            );
            ensure!(
                (m.incarnation_high, m.incarnation_low, m.generation)
                    == (
                        session.incarnation_high,
                        session.incarnation_low,
                        session.generation
                    ),
                "directory manifest/session identity mismatch"
            );
            if let Some(old) = c.manifest {
                ensure!(old == m, "directory manifest changed during validation");
            } else {
                c.manifest = Some(m);
            }
            let mut reader = self.gc_page_reader()?;
            if c.index == 0 {
                crate::runtime::transaction::durable_gc::directory::DirectoryRoot {
                    root: m.directory_root,
                    count: m.directory_count,
                }
                .validate(&mut reader)?;
                DirectoryCutRoot {
                    root: m.cuts_root,
                    count: m.cuts_count,
                }
                .validate(&mut reader)?;
                if let Some(cut) = m.relocation_cut {
                    reader.with_region_view(0, |v| cut.validate(v, 0))?;
                }
            }
            for _ in 0..work {
                if c.index == m.cuts_count {
                    ensure!(
                        session.captured_app_cuts
                            == Some((c.index, c.cut_hasher.clone().finalize())),
                        "directory cut tree differs from complete captured stream registry"
                    );
                    c.done = true;
                    session.prepared = Some(m);
                    break;
                }
                let cut = DirectoryCutRoot {
                    root: m.cuts_root,
                    count: m.cuts_count,
                }
                .entry_at(&mut reader, c.index)?;
                ensure!(
                    cut.region == 0
                        && is_directory_application_stream(cut.stream)
                        && c.previous.is_none_or(|s| s < cut.stream),
                    "invalid directory cut order/scope"
                );
                reader.with_region_view(0, |v| cut.validate(v, 0))?;
                c.cut_hasher.update(&cut.encode());
                c.previous = Some(cut.stream);
                c.index += 1;
            }
            Ok(c.done)
        })();
        if result.is_err() {
            session.poisoned = true;
        }
        result
    }
    pub(crate) fn publish_directory_checkpoint(
        &mut self,
        session: &mut DirectoryCheckpointSession,
        m: DirectoryCheckpointManifest,
    ) -> Result<CommittedDirectoryCheckpoint> {
        ensure!(
            !session.poisoned && session.prepared == Some(m),
            "directory manifest is not validated for publication"
        );
        session.poisoned = true;
        #[cfg(test)]
        if FAIL_BEFORE_DIRECTORY_COMMIT.with(|flag| flag.replace(false)) {
            bail!("injected failure before durable directory commit");
        }
        let mut store = self.gc_page_store(
            GC_DIRECTORY_STREAM,
            session.generation,
            session.sequence,
            session.txid,
        )?;
        let reference = store.publish(&m.encode()?)?;
        let position = store
            .last_commit_position()
            .context("directory commit receipt unavailable")?;
        let authority = CommittedDirectoryCheckpoint {
            anchor: GcManifestCandidate {
                reference,
                position,
            },
            manifest: m,
        };
        #[cfg(test)]
        if TAKE_DIRECTORY_ACK.with(|flag| flag.replace(false)) {
            bail!("injected lost acknowledgement after durable directory commit");
        }
        Ok(authority)
    }
    /// Recreate authority only after recovery has validated the complete base and
    /// reconciled its tail under the same exclusive admission as retirement.
    pub(crate) fn recovered_directory_checkpoint(
        &self,
        anchor: GcManifestCandidate,
        m: DirectoryCheckpointManifest,
    ) -> Result<CommittedDirectoryCheckpoint> {
        self.storage.verify_gc_manifest_candidate(anchor)?;
        ensure!(
            anchor.reference.stream == GC_DIRECTORY_STREAM
                && DirectoryCheckpointManifest::decode(&self.read_gc_page_ref(anchor.reference)?)?
                    == m,
            "directory recovery anchor mismatch"
        );
        Ok(CommittedDirectoryCheckpoint {
            anchor,
            manifest: m,
        })
    }
}
impl DirectoryCutRoot {
    pub(crate) fn validate(self, store: &mut impl GcPageStore) -> Result<()> {
        ensure!(
            self.root.stream == GC_DIRECTORY_STREAM
                && self.root.kind == 0
                && context::tagged_blob_len(store, self.root, context::ContextTag::DirectoryCuts)?
                    == self.count.checked_mul(64).context("cut count overflow")?,
            "directory cut tree framing mismatch"
        );
        Ok(())
    }
}
#[cfg(test)]
thread_local! {static TAKE_DIRECTORY_ACK:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}
#[cfg(test)]
thread_local! {static FAIL_BEFORE_DIRECTORY_COMMIT:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}
#[cfg(test)]
pub(crate) struct DirectoryBeforeCommitFailureGuard(bool);
#[cfg(test)]
impl Drop for DirectoryBeforeCommitFailureGuard {
    fn drop(&mut self) {
        FAIL_BEFORE_DIRECTORY_COMMIT.with(|v| v.set(self.0));
    }
}
#[cfg(test)]
pub(crate) struct DirectoryCommitAckFailureGuard(bool);
#[cfg(test)]
impl Drop for DirectoryCommitAckFailureGuard {
    fn drop(&mut self) {
        TAKE_DIRECTORY_ACK.with(|v| v.set(self.0));
    }
}
#[cfg(test)]
impl TxDurableLog {
    pub(crate) fn force_gc_stream_rollover_for_test(
        &mut self,
        stream: u32,
        logs: bool,
        data: bool,
    ) -> Result<()> {
        self.storage
            .force_gc_stream_rollover_for_test(stream, logs, data)
    }
    pub(crate) fn fail_before_next_directory_commit_for_test() -> DirectoryBeforeCommitFailureGuard
    {
        DirectoryBeforeCommitFailureGuard(FAIL_BEFORE_DIRECTORY_COMMIT.with(|v| v.replace(true)))
    }
    pub(crate) fn fail_after_next_directory_commit_for_test() -> DirectoryCommitAckFailureGuard {
        DirectoryCommitAckFailureGuard(TAKE_DIRECTORY_ACK.with(|v| v.replace(true)))
    }
}

#[cfg(test)]
mod tests;
