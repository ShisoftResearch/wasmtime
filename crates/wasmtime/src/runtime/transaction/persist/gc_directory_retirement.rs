//! Physical retirement authorized by one frozen, committed directory base.
use super::*;
use crate::runtime::vm::block_region::{
    GcBlockKind as BlockKind, GcDataRecordHeader as DataHeader, GcDataRecordRole as DataRole,
};

#[derive(Debug)]
pub(crate) struct DirectoryRetirementCursor {
    anchor: GcManifestCandidate,
    phase: u8,
    block: u32,
    entry: u32,
    offset: usize,
    check_block: u32,
    check_entry: u32,
    checking: bool,
    protect_copy_tail: bool,
    history: GcHistoryRetirementCursor,
    pub(crate) done: bool,
}
impl DirectoryRetirementCursor {
    pub(crate) fn new(authority: &CommittedDirectoryCheckpoint) -> Self {
        let anchor = authority.anchor();
        Self {
            anchor,
            phase: 0,
            block: 0,
            entry: 0,
            offset: 0,
            check_block: 0,
            check_entry: 0,
            checking: false,
            protect_copy_tail: true,
            history: GcHistoryRetirementCursor::new(anchor),
            done: false,
        }
    }
    fn next(&mut self, n: u32) -> Result<()> {
        self.block = self
            .block
            .checked_add(n)
            .context("directory retirement block overflow")?;
        self.entry = 0;
        self.offset = 0;
        self.check_block = 0;
        self.check_entry = 0;
        self.checking = false;
        Ok(())
    }
}
impl TxDurableLog {
    /// Callbacks may read only independently owned immutable mappings. False is
    /// an exact proof of absence, never an unknown/missing-page result. Admission
    /// also excludes cache/view pins and all uncheckpointed copy operations.
    pub(crate) fn retire_directory_dependencies_step(
        &mut self,
        a: &CommittedDirectoryCheckpoint,
        c: &mut DirectoryRetirementCursor,
        work: usize,
        retain_page: &mut dyn FnMut(GcPageRef) -> Result<bool>,
        retain_source: &mut dyn FnMut(DirectorySourceRef) -> Result<bool>,
    ) -> Result<GcRetirementReport> {
        ensure!(
            a.anchor() == c.anchor,
            "directory retirement authority changed"
        );
        self.storage.verify_gc_manifest_candidate(a.anchor())?;
        ensure!(
            DirectoryCheckpointManifest::decode(&self.read_gc_page_ref(a.anchor().reference)?)?
                == *a.manifest(),
            "directory authority manifest changed"
        );
        ensure!(
            self.storage.gc_next_maintenance_txid(GC_DIRECTORY_STREAM)?
                == a.anchor()
                    .reference
                    .txid
                    .checked_add(1)
                    .context("directory txid exhausted")?,
            "new directory publication invalidated retirement authority"
        );
        let expected = a.manifest().relocation_cut.map_or(Ok(1), |p| {
            p.final_txid
                .checked_add(1)
                .context("relocation txid exhausted")
        })?;
        let actual = self
            .storage
            .gc_next_maintenance_txid(GC_RELOCATION_STREAM)?;
        ensure!(
            actual >= expected,
            "relocation stream regressed below checkpoint cut"
        );
        c.protect_copy_tail = actual != expected;
        self.storage
            .retire_directory_dependencies_step(a, c, work, retain_page, retain_source)
    }
}
pub(super) fn retire_in_region<R: DurableRegionStorage>(
    log: &mut DurableRegionLog<R>,
    a: &CommittedDirectoryCheckpoint,
    c: &mut DirectoryRetirementCursor,
    work: usize,
    retain_page: &mut dyn FnMut(GcPageRef) -> Result<bool>,
    retain_source: &mut dyn FnMut(DirectorySourceRef) -> Result<bool>,
) -> Result<GcRetirementReport> {
    ensure!(
        a.anchor().reference.region == 0,
        "directory retirement only supports region zero"
    );
    if let Some(cut) = a.manifest().relocation_cut {
        cut.validate(&log.region.view(), 0)?;
    }
    let mut result = GcRetirementReport::default();
    while !c.done && result.work < work {
        if c.phase == 3 && c.protect_copy_tail {
            c.done = true;
            break;
        }
        if c.phase == 2 {
            let r = gc_retirement::retire_history_in_region(
                log,
                &mut c.history,
                work - result.work,
                retain_page,
            )?;
            result.work += r.work;
            result.retired_log_blocks.extend(r.retired_log_blocks);
            result.retired_data_chunks.extend(r.retired_data_chunks);
            if r.done {
                c.phase = 3;
                c.block = 0;
            } else {
                break;
            }
            continue;
        }
        let view = log.region.view();
        if c.block as usize >= view.num_blocks() {
            c.phase += 1;
            c.block = 0;
            c.entry = 0;
            c.offset = 0;
            c.checking = false;
            c.check_block = 0;
            c.check_entry = 0;
            if c.phase >= 4 {
                c.done = true;
            }
            continue;
        }
        result.work += 1;
        let meta = view.block_meta(c.block)?;
        if !meta.is_active_or_sealed()? || meta.chunk_start != c.block {
            c.next(1)?;
            continue;
        }
        if c.phase == 0 {
            let Some(cut) = a.manifest().relocation_cut else {
                c.phase = 1;
                c.block = 0;
                continue;
            };
            if meta.kind()? != BlockKind::Log {
                c.next(1)?;
                continue;
            }
            let h = view.log_block_header(c.block)?;
            if h.stream_id != GC_RELOCATION_STREAM || h.block_seq >= cut.block_sequence {
                c.next(1)?;
                continue;
            }
            if c.entry < h.entry_count {
                let e = view.log_block_entry(c.block, c.entry)?;
                ensure!(
                    e.validate_crc32() && e.role()? == TxLogEntryRole::Gc && e.tx_meta & 1 != 0,
                    "mixed or provisional relocation log cannot be retired"
                );
                // Covered decision payloads may already have no live endpoint.
                // Validation uses the committed log envelope only.
                c.entry += 1;
                continue;
            }
            if log
                .region
                .gc_retire_generation(c.block, meta.generation, true)?
            {
                result.retired_log_blocks.push(c.block);
            }
            c.next(1)?;
            continue;
        }
        if meta.kind()? != BlockKind::ObjectData || meta.chunk_blocks > 16 {
            c.next(1)?;
            continue;
        }
        let h = view.data_chunk_header(c.block)?;
        let stream = if c.phase == 1 {
            GC_RELOCATION_STREAM
        } else {
            GC_COPY_STREAM
        };
        if h.stream_id != (0x4000_0000 | stream) || log.region.gc_chunk_is_writable(c.block)? {
            c.next(meta.chunk_blocks)?;
            continue;
        }
        ensure!(
            h.magic == 0x5444_4154 && h.chunk_blocks == meta.chunk_blocks,
            "retirement chunk identity mismatch"
        );
        if c.phase == 3 {
            let tail = h.tail_block_delta as usize * view.block_size() + h.tail_in_block as usize;
            if c.offset == 0 {
                c.offset = core::mem::size_of_val(&h);
            }
            if c.offset < tail {
                ensure!(
                    c.offset.checked_add(24).is_some_and(|n| n <= tail),
                    "truncated copy record"
                );
                let bytes = view.read(c.block as usize * view.block_size() + c.offset, 24)?;
                let d = DataHeader::from_bytes(&bytes)?;
                ensure!(d.role()? == DataRole::TObjectPub, "mixed copy chunk");
                let len = 24usize
                    .checked_add(d.payload_len as usize)
                    .context("copy record overflow")?;
                ensure!(
                    c.offset.checked_add(len).is_some_and(|n| n <= tail)
                        && len <= MAX_GC_OBJECT_COPY_BYTES,
                    "invalid copy extent"
                );
                let (domain, id) = crate::runtime::vm::unpack_object_granule_id(d.logical_id)?;
                let r = DirectorySourceRef {
                    incarnation_high: log.storage_incarnation.high,
                    incarnation_low: log.storage_incarnation.low,
                    region: 0,
                    chunk: c.block,
                    block: c.block + (c.offset / view.block_size()) as u32,
                    generation: meta.generation,
                    offset: (c.offset % view.block_size()) as u32,
                    record_len: d.payload_len as u64,
                    object: id,
                    version: d.version,
                    layout: d.type_info,
                    kind: match domain {
                        PackedGranuleDomain::TStruct => 6,
                        PackedGranuleDomain::TArray => 7,
                        _ => bail!("invalid copy domain"),
                    },
                };
                // Fixed-size headers only; exact directory membership names all
                // required current sources. Current raw tail is always pinned.
                gc_directory::source_bounds(&view, r)?;
                if retain_source(r)? {
                    c.next(meta.chunk_blocks)?;
                } else {
                    c.offset += len;
                }
                continue;
            }
            if log
                .region
                .gc_retire_generation(c.block, meta.generation, false)?
            {
                result.retired_data_chunks.push(c.block);
            }
            c.next(meta.chunk_blocks)?;
            continue;
        }
        // GCRL DATA: scan every surviving log pointer before freeing a chunk.
        // Cut-block records remain pinned even if logically covered.
        if (c.check_block as usize) < view.num_blocks() {
            let lm = view.block_meta(c.check_block)?;
            if !lm.is_active_or_sealed()? || lm.kind()? != BlockKind::Log {
                c.check_block += 1;
                c.check_entry = 0;
                continue;
            }
            let lh = view.log_block_header(c.check_block)?;
            if c.check_entry >= lh.entry_count {
                c.check_block += 1;
                c.check_entry = 0;
                continue;
            }
            let e = view.log_block_entry(c.check_block, c.check_entry)?;
            ensure!(
                e.validate_crc32(),
                "corrupt surviving log during retirement"
            );
            c.check_entry += 1;
            if e.data_block >= c.block
                && e.data_block < c.block + meta.chunk_blocks
                && e.data_block_generation() == meta.generation
            {
                c.next(meta.chunk_blocks)?;
            }
            continue;
        }
        if log
            .region
            .gc_retire_generation(c.block, meta.generation, false)?
        {
            result.retired_data_chunks.push(c.block);
        }
        c.next(meta.chunk_blocks)?;
    }
    result.done = c.done;
    Ok(result)
}
